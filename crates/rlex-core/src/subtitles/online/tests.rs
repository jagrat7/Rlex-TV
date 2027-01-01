use super::*;
use crate::subtitles::{Refused, archive, text};
use crate::tracks::{TrackKind, Wanted};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Response, StatusCode, header};
use std::sync::{Arc, Mutex};

/// A server that answers by path and remembers what it was asked for.
struct Server {
    base: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn new(answers: impl Fn(&str, &str) -> Option<Vec<u8>> + Send + Sync + 'static) -> Self {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen, home, answers) = (asked.clone(), base.clone(), Arc::new(answers));
        let app = axum::Router::new().fallback(move |request: Request| {
            let path = request.uri().path().to_string();
            let query = request.uri().query().unwrap_or_default();
            let key = request
                .headers()
                .get("Api-Key")
                .map(|key| key.to_str().unwrap().to_owned());
            let key = key.map(|key| format!(" [{key}]")).unwrap_or_default();
            seen.lock().unwrap().push(format!("{path}?{query}{key}"));
            let answer = answers(&path, &home);
            async move {
                let response = Response::builder();
                match answer {
                    Some(to) if to.starts_with(b"redirect ") => response
                        .status(StatusCode::FOUND)
                        .header(header::LOCATION, &to[9..])
                        .body(Body::empty()),
                    Some(bytes) => response.body(Body::from(bytes)),
                    None => response.status(StatusCode::NOT_FOUND).body(Body::empty()),
                }
                .unwrap()
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self { base, asked }
    }

    fn client(&self) -> Client {
        let at = |path: &str| format!("{}{path}", self.base);
        Client::at(Places {
            stremio: at("/stremio"),
            subdl: at("/subdl"),
            subdl_files: at("/files/"),
            opensubtitles: at("/os"),
        })
    }

    fn asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut *self.asked.lock().unwrap());
        asked.sort();
        asked
    }
}

fn search(video_id: &str) -> Search {
    Search {
        kind: if video_id.contains(':') {
            "series"
        } else {
            "movie"
        }
        .into(),
        video_id: video_id.into(),
        release: "Film.2010.1080p.mkv".into(),
        language: "English".into(),
    }
}

fn keys() -> Keys {
    Keys {
        subdl: Some("SUBDL-KEY".into()),
        opensubtitles: Some("OS-KEY".into()),
    }
}

fn web(url: String, source: &str) -> Offer {
    Offer {
        lang: None,
        name: None,
        for_deaf: false,
        origin: Origin::Web {
            url,
            source: source.into(),
        },
    }
}

#[tokio::test]
async fn lists_stremios_addon_and_the_users_sources_without_a_key() {
    let server = Server::new(|path, home| match path {
        "/stremio/subtitles/movie/tt1.json" => Some(
            json!({"subtitles": [
                {"id": "1", "url": format!("{home}/1"), "lang": "pob"},
                {"id": "2", "url": format!("{home}/2"), "lang": "eng", "subtitleFileName": "Film.2010.DVDRip.srt"},
                {"id": "3", "lang": "eng"}, {"url": 5, "lang": "eng"}, "nonsense",
                {"url": format!("{home}/4"), "lang": "eng", "subtitleFileName": "Film.2010.1080p\u{202e}.srt"},
            ]})
            .to_string()
            .into(),
        ),
        // The same file again, and one more.
        "/mine/subtitles/movie/tt1.json" => Some(
            json!({"subtitles": [
                {"url": format!("{home}/2"), "lang": "eng"}, {"url": format!("{home}/5"), "lang": "fre"}
            ]})
            .to_string()
            .into(),
        ),
        _ => None,
    })
    .await;
    let source = format!("{}/mine", server.base);
    let found = server
        .client()
        .find(
            &search("tt1"),
            vec![source, "http://127.0.0.1:9".into()],
            &Keys::default(),
        )
        .await
        .unwrap();
    let listed: Vec<_> = found
        .iter()
        .map(|o| (o.lang.as_deref().unwrap(), o.name.as_deref()))
        .collect();
    assert_eq!(
        listed,
        [
            ("eng", Some("Film.2010.1080p")),
            ("eng", Some("Film.2010.DVDRip")),
            ("fre", None),
            ("pt-BR", None),
        ]
    );
    // What was chosen before picks among them as it does among a video's tracks.
    let tracks: Vec<_> = (0..)
        .zip(&found)
        .map(|(id, offer)| offer.track(id))
        .collect();
    let best = |lang| Wanted::in_language(lang).best(&tracks, TrackKind::Sub);
    assert_eq!(
        (best("en"), best("fra"), best("por"), best("ger")),
        (Some(0), Some(2), Some(3), None)
    );
    assert_eq!(server.asked().len(), 2, "nothing was downloaded");
}

#[tokio::test]
async fn episodes_are_asked_for_by_number_and_keys_stay_in_their_place() {
    let server = Server::new(|path, home| {
        Some(match path {
            "/os/subtitles" => json!({"data": [{"attributes": {
                "language": "en", "release": "Show.S01E02", "hearing_impaired": true,
                "files": [{"file_id": 7, "file_name": "x.srt"}]}}]})
            .to_string()
            .into(),
            "/os/download" => json!({"link": format!("{home}/elsewhere")}).to_string().into(),
            "/elsewhere" => text::tests::SRT.into(),
            "/subdl/subtitles" => json!({"subtitles": [
                {"release_name": "Show.S01E02.WEB", "language": "EN", "url": "/files/a.zip", "episode": 2},
                {"release_name": "Show.S01.Complete", "language": "BR_PT", "url": "/files/b.zip"},
                {"release_name": "Show.S01E03", "language": "EN", "url": "/files/c.zip", "episode": 3},
                {"language": "EN", "url": "/files/d.zip", "episode_from": 4, "episode_end": 8}]})
            .to_string()
            .into(),
            "/files/b.zip" => archive::tests::zip(&[
                ("Show.S01E01.srt", b"MZ"),
                ("Show.S01E02.srt", text::tests::SRT.as_bytes()),
            ]),
            _ => return None,
        })
    })
    .await;
    let client = server.client();
    let found = client
        .find(&search("tt0042:1:2"), vec![], &keys())
        .await
        .unwrap();
    let asked = server.asked();
    assert_eq!(
        asked,
        [
            "/os/subtitles?episode_number=2&languages=en&parent_imdb_id=42&season_number=1 [OS-KEY]",
            "/os/subtitles?episode_number=2&parent_imdb_id=42&season_number=1 [OS-KEY]",
            "/stremio/subtitles/series/tt0042:1:2.json?",
            "/subdl/subtitles?api_key=SUBDL-KEY&imdb_id=tt0042&type=tv&subs_per_page=30&season_number=1&episode_number=2",
            "/subdl/subtitles?api_key=SUBDL-KEY&imdb_id=tt0042&type=tv&subs_per_page=30&season_number=1&episode_number=2&languages=EN",
        ]
    );
    assert_eq!(found.len(), 3, "{found:?}");
    for offer in &found {
        let fetched = client.fetch(offer, &keys()).await;
        let missing =
            matches!(&offer.origin, Origin::SubDl { path, .. } if path.ends_with("a.zip"));
        assert_eq!(fetched.is_ok(), !missing, "{offer:?}: {fetched:?}");
    }
    assert!(
        server
            .asked()
            .iter()
            .all(|asked| !asked.starts_with("/elsewhere") || !asked.contains("KEY"))
    );
}

#[tokio::test]
async fn without_an_imdb_id_only_the_users_sources_are_asked() {
    let server = Server::new(|_, _| Some(br#"{"subtitles": []}"#.to_vec())).await;
    let client = server.client();
    for id in ["local:film", "kitsu:1:2", "tt", "tt1/../x", "ttx"] {
        assert!(
            client
                .find(&search(id), vec![], &keys())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(server.asked().is_empty(), "{id}");
    }
    let own = vec![format!("{}/own", server.base)];
    client
        .find(&search("kitsu:1:2"), own, &keys())
        .await
        .unwrap();
    assert_eq!(server.asked(), ["/own/subtitles/series/kitsu:1:2.json?"]);
    let nobody = Server::new(|_, _| None).await;
    assert!(
        nobody
            .client()
            .find(&search("tt1"), vec![], &Keys::default())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn only_subtitles_from_safe_addresses_are_fetched() {
    let other = Server::new(|_, _| Some(text::tests::SRT.into())).await;
    let away = format!("redirect {}/good", other.base);
    let server = Server::new(move |path, _| {
        Some(match path {
            "/good" => text::tests::SRT.into(),
            "/moved" => b"redirect /good".to_vec(),
            "/away" => away.clone().into(),
            "/program" => b"MZ\x90\0".to_vec(),
            "/page" => b"<html>Not found</html>".to_vec(),
            "/huge" => vec![b'1'; MAX_BYTES + 1],
            _ => return None,
        })
    })
    .await;
    let client = server.client();
    let fetch = async |url: String| {
        client
            .fetch(&web(url, &server.base), &Keys::default())
            .await
    };
    for good in ["good", "moved"] {
        assert!(
            fetch(format!("{}/{good}", server.base)).await.is_ok(),
            "{good}"
        );
    }
    for bad in ["program", "page"] {
        let err = fetch(format!("{}/{bad}", server.base)).await.unwrap_err();
        assert_eq!(err.downcast_ref(), Some(&Refused::Disguised), "{bad}");
    }
    for bad in ["away", "huge", "missing"] {
        assert!(
            fetch(format!("{}/{bad}", server.base)).await.is_err(),
            "{bad}"
        );
    }
    // Another address has to be a secure one, and never a file.
    for bad in [
        format!("{}/good", other.base),
        "file:///etc/passwd".into(),
        "edl://x".into(),
        "x".into(),
    ] {
        assert!(fetch(bad.clone()).await.is_err(), "{bad}");
    }
    assert!(other.asked().is_empty());
}

#[tokio::test]
async fn errors_dont_repeat_the_key() {
    let client = Client::at(Places {
        stremio: "http://127.0.0.1:9".into(),
        subdl: "http://127.0.0.1:9".into(),
        subdl_files: "http://127.0.0.1:9".into(),
        opensubtitles: "http://127.0.0.1:9".into(),
    });
    let err = client
        .subdl("SUBDL-KEY", "tt1", None, None)
        .await
        .unwrap_err();
    assert!(!format!("{err:#} {err:?}").contains("KEY"), "{err:?}");
}

/// Asks the real one: `cargo test -p rlex-core -- --ignored live_subtitles`.
#[tokio::test]
#[ignore = "needs the network"]
async fn live_subtitles() {
    let client = Client::default();
    for id in ["tt0133093", "tt0903747:1:1"] {
        let found = client
            .find(&search(id), vec![], &Keys::default())
            .await
            .unwrap();
        assert_eq!(found[0].lang.as_deref(), Some("eng"));
        let text = client.fetch(&found[0], &Keys::default()).await.unwrap();
        assert!(text.as_str().contains("-->"));
    }
}
