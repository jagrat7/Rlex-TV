use super::*;
use std::sync::mpsc;

use reqwest::RequestBuilder;

use crate::library::{Library, MatchRule, Place, Quality};
use crate::store::Store;
use crate::watch::WatchDelta;

/// A shared folder with one listed video of 1,000 bytes, and a secret.
struct Shared {
    dir: PathBuf,
    store: Store,
    port: u16,
    server: Option<Server>,
    told: mpsc::Receiver<Event>,
}

fn local_file(path: PathBuf, name: &str, size: u64) -> LocalFile {
    LocalFile {
        path,
        size,
        modified: 0,
        parsed: crate::library::parse_name(name),
        quality: Quality::default(),
        cluster: String::new(),
        matched: None,
        place: Place::default(),
        remote: None,
    }
}

impl Shared {
    fn start(devices: Vec<Device>) -> Self {
        let dir = std::env::temp_dir().join(format!("rlex-server-{:x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let video: Vec<u8> = (0..1000).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("a b&é.mkv"), video).unwrap();
        std::fs::write(dir.join("secret.txt"), "secret").unwrap();
        let store = Store::new(dir.clone());
        let library = Library {
            files: vec![local_file(dir.join("a b&é.mkv"), "a b", 1000)],
            ..Default::default()
        };
        store
            .save_library_scan(&library, &WatchDelta::default())
            .unwrap();
        let rule = MatchRule::new(dir.clone(), "secret rule", None);
        store
            .commit_match_change(
                Some(&[rule]),
                &[],
                &library.files,
                false,
                None,
                &WatchDelta::default(),
            )
            .unwrap();
        let (tell, told) = mpsc::channel();
        let server = Server::start(0, "Den".into(), devices, &store, move |event| {
            drop(tell.send(event))
        })
        .unwrap();
        let port = server.port();
        Self {
            dir,
            store,
            port,
            server: Some(server),
            told,
        }
    }

    fn code(&self) -> String {
        self.server.as_ref().unwrap().code()
    }

    fn url(&self, rest: &str) -> String {
        format!("http://127.0.0.1:{}{rest}", self.port)
    }

    fn file(&self, name: &str) -> RequestBuilder {
        let path = self.dir.join(name);
        let path = urlencoding::encode(path.to_str().unwrap()).into_owned();
        http().get(self.url(&format!("/file?path={path}")))
    }

    async fn pair(&self, code: &str) -> reqwest::Response {
        let url = self.url(&format!("/pair?code={code}&name=Couch"));
        http().post(url).send().await.unwrap()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.server.take();
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn status(request: RequestBuilder) -> u16 {
    request.send().await.unwrap().status().as_u16()
}

fn on_tokio(test: impl Future<Output = ()>) {
    Runtime::new().unwrap().block_on(test);
}

fn interface(name: &str, mac: &str, ip: [u8; 4]) -> NetworkInterface {
    let mut interface = NetworkInterface::new_afinet(name, ip.into(), None, None, 1, name == "lo");
    interface.mac_addr = Some(mac.to_string()).filter(|mac| !mac.is_empty());
    interface
}

#[test]
fn the_home_network_comes_before_vpns_and_virtual_machines() {
    let interfaces = [
        interface("lo", "00:00:00:00:00:00", [127, 0, 0, 1]),
        interface("NordLynx", "", [10, 5, 0, 2]),
        interface("Tailscale", "", [100, 99, 240, 110]),
        interface("vEthernet (WSL)", "00:15:5D:1A:2B:3C", [172, 28, 0, 1]),
        interface("Ethernet 2", "0A:00:27:00:00:0E", [192, 168, 56, 1]),
        interface("Wi-Fi", "9C:B6:D0:11:22:33", [192, 168, 0, 5]),
        interface("Ethernet", "D8:9E:F3:44:55:66", [10, 0, 0, 7]),
    ];
    let first = |used: [u8; 4]| {
        let addresses = likeliest_first(&interfaces, Some(used.into()));
        assert_eq!(
            addresses.len(),
            6,
            "all but this computer's own: {addresses:?}"
        );
        addresses[0].clone()
    };
    assert_eq!(first([10, 5, 0, 2]), "192.168.0.5", "with the VPN on");
    assert_eq!(first([192, 168, 0, 5]), "192.168.0.5", "over Wi-Fi");
    assert_eq!(first([10, 0, 0, 7]), "10.0.0.7", "over a cable");
    assert_eq!(
        likeliest_first(&interfaces[1..2], None),
        ["10.5.0.2"],
        "when there's nothing else"
    );
}

#[test]
fn a_code_lets_one_computer_in() {
    let s = Shared::start(Vec::new());
    on_tokio(async {
        let code = s.code();
        let paired: Paired = s.pair(&code).await.json().await.unwrap();
        assert_eq!(paired.name, "Den");
        let Event::LetIn(told) = s.told.recv().unwrap() else {
            panic!("it was let in");
        };
        assert_eq!(
            (told.name, told.token),
            ("Couch".into(), paired.token.clone())
        );
        assert_eq!(
            status(s.file("a b&é.mkv").bearer_auth(&paired.token)).await,
            200
        );

        assert_eq!(s.pair(&code).await.status(), 403, "a used code");
        assert_eq!(
            s.pair(&s.code()).await.status(),
            429,
            "too soon after a wrong one"
        );
        assert!(s.told.try_recv().is_err());
    });
}

#[test]
fn a_computer_that_asks_gets_in_only_when_allowed() {
    let s = Shared::start(Vec::new());
    let asked = || match s.told.recv_timeout(Duration::from_secs(5)) {
        Ok(Event::Asked(ask)) => ask,
        _ => panic!("the user hears who asks"),
    };
    let over = |id| {
        let event = s.told.recv_timeout(Duration::from_secs(5));
        assert!(matches!(event, Ok(Event::AskOver(over)) if over == id));
    };
    let ask = || {
        let url = s.url("/ask?name=Couch&number=4821");
        tokio::spawn(http().post(url).send())
    };
    let runtime = Runtime::new().unwrap();
    let _on_tokio = runtime.enter();

    let refused = ask();
    let first = asked();
    assert_eq!((first.name.as_str(), first.number), ("Couch", 4821));
    s.server.as_ref().unwrap().answer(first.id, false);
    assert_eq!(runtime.block_on(refused).unwrap().unwrap().status(), 403);
    over(first.id);

    let gave_up = ask();
    let second = asked();
    gave_up.abort();
    over(second.id);

    let allowed = ask();
    let third = asked();
    s.server.as_ref().unwrap().answer(third.id, true);
    runtime.block_on(async {
        let paired: Paired = allowed.await.unwrap().unwrap().json().await.unwrap();
        let file = s.file("a b&é.mkv").bearer_auth(paired.token);
        assert_eq!(status(file).await, 200);
    });
}

#[test]
fn only_a_few_can_ask_at_once() {
    let s = Shared::start(Vec::new());
    let runtime = Runtime::new().unwrap();
    let _on_tokio = runtime.enter();
    let url = s.url("/ask?name=Couch&number=1");
    let waiting: Vec<_> = (0..MOST_ASKS)
        .map(|_| tokio::spawn(http().post(&url).send()))
        .collect();
    for _ in &waiting {
        s.told.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert_eq!(runtime.block_on(status(http().post(&url))), 429);
}

#[test]
fn only_listed_videos_and_only_to_known_computers() {
    let device = Device {
        name: "Couch".into(),
        token: "key".into(),
    };
    let s = Shared::start(vec![device]);
    on_tokio(async {
        for request in [http().get(s.url("/library")), s.file("a b&é.mkv")] {
            let again = || request.try_clone().unwrap();
            assert_eq!(status(again()).await, 401);
            assert_eq!(status(again().bearer_auth("ke")).await, 401);
            assert_eq!(status(again().bearer_auth("")).await, 401);
            assert_eq!(status(again().bearer_auth("key")).await, 200);
        }
        let body = http()
            .get(s.url("/library"))
            .bearer_auth("key")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!body.contains("secret rule"));
        let parsed: Library = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert!(parsed.rules.is_empty());

        for unlisted in [
            "secret.txt",
            "rlex.db",
            "rlex.db-wal",
            "library.json",
            "../secret.txt",
            "gone.mkv",
        ] {
            assert_eq!(
                status(s.file(unlisted).bearer_auth("key")).await,
                404,
                "{unlisted}"
            );
        }
    });
}

#[test]
fn a_changed_library_changes_what_is_shared() {
    let device = Device {
        name: "Couch".into(),
        token: "key".into(),
    };
    let s = Shared::start(vec![device]);
    std::fs::write(s.dir.join("new.mkv"), "new").unwrap();
    let list = |name: &str| {
        let library = Library {
            files: vec![local_file(s.dir.join(name), name, 1)],
            ..Default::default()
        };
        s.store
            .save_library_scan(&library, &WatchDelta::default())
            .unwrap();
    };
    on_tokio(async {
        let answers = async || {
            let ask = |name| status(s.file(name).bearer_auth("key"));
            (ask("a b&é.mkv").await, ask("new.mkv").await)
        };
        assert_eq!(answers().await, (200, 404));
        assert_eq!(answers().await, (200, 404));
        list("new.mkv");
        assert_eq!(answers().await, (404, 200));
        s.store
            .save_library_scan(&Library::default(), &WatchDelta::default())
            .unwrap();
        assert_eq!(answers().await, (404, 404));
        #[cfg(unix)]
        {
            std::fs::remove_file(s.store.db_path()).unwrap();
            assert_eq!(answers().await, (404, 404));
            assert_eq!(
                status(http().get(s.url("/library")).bearer_auth("key")).await,
                404
            );
        }
    });
}

#[test]
fn sends_the_part_asked_for() {
    let device = Device {
        name: "Couch".into(),
        token: "key".into(),
    };
    let s = Shared::start(vec![device]);
    let all = std::fs::read(s.dir.join("a b&é.mkv")).unwrap();
    on_tokio(async {
        let ask = |range: &str| {
            let request = s.file("a b&é.mkv").bearer_auth("key");
            request.header("Range", range).send()
        };
        for (range, part) in [
            ("bytes=0-", &all[..]),
            ("bytes=990-", &all[990..]),
            ("bytes=10-19", &all[10..20]),
            ("bytes=-5", &all[995..]),
        ] {
            let answer = ask(range).await.unwrap();
            assert_eq!(answer.status(), 206, "{range}");
            assert_eq!(answer.bytes().await.unwrap(), part, "{range}");
        }
        assert_eq!(ask("bytes=1000-").await.unwrap().status(), 416);
    });
}

#[test]
fn stopping_ends_downloads_and_frees_the_port() {
    let device = Device {
        name: "Couch".into(),
        token: "key".into(),
    };
    let mut s = Shared::start(vec![device]);
    let big = std::fs::File::create(s.dir.join("a b&é.mkv")).unwrap();
    big.set_len(1 << 30).unwrap();
    let runtime = Runtime::new().unwrap();
    let request = s.file("a b&é.mkv").bearer_auth("key").send();
    let answer = runtime.block_on(request).unwrap();
    assert_eq!(answer.status(), 200);
    s.server.take();
    std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, s.port)).unwrap();
    assert!(runtime.block_on(answer.bytes()).is_err());
}

#[test]
fn scans_and_manual_placements_reach_the_paired_library_without_restarting() {
    use crate::services::{LibraryService, WatchService};
    use crate::sharing;

    let s = Shared::start(Vec::new());
    on_tokio(async {
        let peer = sharing::pair(&format!("127.0.0.1:{}", s.port), &s.code())
            .await
            .unwrap();
        let fetch = || sharing::files(&peer);
        assert_eq!(
            status(http().get(s.url("/library/changes?since=0"))).await,
            401
        );
        let first = sharing::list(&peer).await.unwrap();
        assert_eq!(first.files.len(), 1);
        let mut waiting = Box::pin(first.changes.unwrap().wait());
        assert!(
            tokio::time::timeout(Duration::from_millis(1300), &mut waiting)
                .await
                .is_err()
        );
        let paths = [
            r"C:\TV Shows\Été\Show - 03.MKV",
            "/tv shows/夏/Show - 02.mkv",
        ];
        let mut absolute = local_file(paths[0].into(), "Show - 03", 9000);
        absolute.quality.resolution = 1080;
        absolute.modified = 123;
        absolute.cluster = "series:show".into();
        let mut other = local_file(paths[1].into(), "Show - 02", 4000);
        let show = crate::library::Match {
            id: "tt12345678".into(),
            kind: "series".into(),
            name: "Show".into(),
            poster: None,
            background: None,
            year: Some("2026".into()),
        };
        other.matched = Some(show.clone());
        other.place.whole_name = Some(true);
        other.place.episode = Some((2, 2));
        let scan = Library {
            files: vec![absolute.clone(), other.clone()],
            ..Default::default()
        };
        s.store
            .save_library_scan(&scan, &WatchDelta::default())
            .unwrap();
        tokio::time::timeout(Duration::from_secs(4), waiting)
            .await
            .unwrap();
        let listing = sharing::list(&peer).await.unwrap();
        let fresh = listing.files;
        assert!(fresh[0].matched.is_none());
        assert_eq!(fresh[1].place, other.place);

        let mut owner = LibraryService::load(&s.store);
        let mut rule = MatchRule::new(paths[0].into(), "Show", Some(show));
        rule.season = Some(2);
        owner
            .apply_match_rules(&mut WatchService::load(&s.store), vec![rule])
            .unwrap();
        // The commit between listing and subscribing must not be lost.
        tokio::time::timeout(Duration::from_secs(4), listing.changes.unwrap().wait())
            .await
            .unwrap();
        let files = fetch().await.unwrap();
        assert_eq!(files[0].parsed, absolute.parsed);
        assert_eq!(files[0].quality, absolute.quality);
        assert_eq!(files[0].cluster, absolute.cluster);
        assert_eq!((files[0].size, files[0].modified), (9000, 123));
        assert!(files[0].place.by_hand);
        assert_eq!(files[0].place.season, Some(2));
        for (file, path) in files.iter().zip(paths) {
            assert_eq!(file.path.to_str(), Some(path));
            assert!(file.target().ends_with(urlencoding::encode(path).as_ref()));
            assert_eq!(file.remote.as_ref().unwrap().token, peer.token);
        }
        assert_eq!(files[0].file_name(), "Show - 03.MKV");
        assert_eq!(files[1].file_name(), "Show - 02.mkv");
        let store = Store::temporary();
        let mut client = LibraryService::load(&store);
        client.set_shared(&peer.token, files);
        let meta = serde_json::from_value(serde_json::json!({
            "id":"tt12345678","type":"series","name":"Show","videos":[
                {"id":"tt12345678:1:1","season":1,"episode":1},
                {"id":"tt12345678:1:2","season":1,"episode":2},
                {"id":"tt12345678:2:1","season":2,"episode":1}
            ]
        }))
        .unwrap();
        client.line_up(&mut WatchService::load(&store), &meta);
        for _ in 0..2 {
            let library = client.library();
            assert_eq!(library.titles().len(), 1);
            assert_eq!(library.titles()[0].videos().len(), 2);
            for ep in [1, 2] {
                let id = format!("tt12345678:2:{ep}");
                assert_eq!(library.files_for("tt12345678", Some(&id)).len(), 1);
            }
            client.set_shared(&peer.token, fetch().await.unwrap());
        }
        assert!(LibraryService::load(&store).library().titles().is_empty());
    });
}
