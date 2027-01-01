use super::*;
use crate::events::parse_tracks;
use crate::paint::draw_in;
use crate::picture::PixelFormat;

#[test]
fn reads_mpv_track_lists() {
    let tracks = parse_tracks(
        r#"[{"id":1,"type":"video","selected":true},
            {"id":1,"type":"audio","lang":"eng","selected":true,"codec":"ac3"},
            {"id":2,"type":"sub","title":"SDH","selected":false}]"#,
    );
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].kind, TrackKind::Audio);
    assert_eq!(tracks[0].lang.as_deref(), Some("eng"));
    assert!(tracks[0].selected);
    assert_eq!(tracks[1].title.as_deref(), Some("SDH"));
}

/// A libmpv that can only clear to black in ten bits fails at the first
/// picture, not the first draw.
#[test]
fn ten_bits_give_way_to_eight_whenever_they_fail_and_for_good() {
    let mut format = PixelFormat::Rgb30;
    let mut tried = Vec::new();
    assert_eq!(draw_in(&mut format, |_| Ok(())), Some(PixelFormat::Rgb30));
    let drawn = draw_in(&mut format, |format| {
        tried.push(format);
        match format {
            PixelFormat::Rgb30 => Err("unsupported".into()),
            PixelFormat::Bgr0 => Ok(()),
        }
    });
    assert_eq!(drawn, Some(PixelFormat::Bgr0));
    assert_eq!(tried, [PixelFormat::Rgb30, PixelFormat::Bgr0]);

    tried.clear();
    let drawn = draw_in(&mut format, |format| {
        tried.push(format);
        Err("nothing works".into())
    });
    assert_eq!(drawn, None);
    assert_eq!(tried, [PixelFormat::Bgr0]);
}

#[test]
fn only_web_addresses_and_files_are_opened() {
    for target in [
        "edl://!/etc/passwd",
        "lavfi://testsrc",
        "file:///etc/passwd",
        "httpx://example.test/a.mkv",
    ] {
        let launch = Launch {
            target: target.into(),
            token: None,
            start: None,
            volume: 100.0,
            muted: false,
        };
        let opened = Player::open(&launch, || {});
        assert!(opened.is_err_and(|err| err.to_string().contains("web address")));
    }
}

mod live_tests {
    use std::io::{Read as _, Write as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    const CLIP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/test/clip.mkv");

    fn open(target: &str, start: Option<f64>) -> Player {
        open_with(target, start, None)
    }

    fn open_with(target: &str, start: Option<f64>, token: Option<&str>) -> Player {
        let launch = Launch {
            target: target.into(),
            token: token.map(String::from),
            start,
            volume: 100.0,
            muted: false,
        };
        Player::open(&launch, || {}).unwrap()
    }

    fn wait(player: &Player, what: &str, done: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = player.status();
            if done(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "waiting for {what}: {status:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_plays_seeks_and_switches_tracks() {
        check_controls(open(CLIP, Some(4.0)));
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    fn live_controls_on_another_computer() {
        check_controls(open_with(&serve_clip().0, Some(4.), Some("key")));
    }

    fn check_controls(player: Player) {
        let status = wait(&player, "the start", |s| !s.loading && s.duration > 0.0);
        assert!(status.position >= 3.9, "resumed at {}", status.position);
        assert!((status.duration - 12.0).abs() < 0.5);
        let video = status.video.expect("the video's size and codec");
        assert_eq!(
            (video.width, video.height, video.codec.as_str()),
            (320, 180, "h264")
        );
        let titles: Vec<_> = status.tracks.iter().map(|t| (t.kind, t.id)).collect();
        assert_eq!(
            titles,
            [
                (TrackKind::Audio, 1),
                (TrackKind::Audio, 2),
                (TrackKind::Sub, 1)
            ]
        );

        player.toggle_pause();
        wait(&player, "the pause", |s| s.paused);
        let serial = player
            .seek_to_keyframes(6.0)
            .expect("the keyframe seek was accepted");
        wait(&player, "the keyframe seek", |s| {
            !s.loading && s.settled >= serial
        });
        let serial = player.seek_to(8.0).expect("the seek was accepted");
        wait(&player, "the seek", |s| {
            !s.loading && s.settled >= serial && (s.position - 8.0).abs() < 0.2
        });
        let serial = player.seek_by(-5.0).expect("the skip was accepted");
        wait(&player, "the skip back", |s| {
            !s.loading && s.settled >= serial && (s.position - 3.0).abs() < 0.2
        });

        let selected = |s: &Status, kind, id| {
            s.tracks
                .iter()
                .any(|t| t.kind == kind && t.id == id && t.selected)
        };
        player.select(TrackKind::Audio, Some(2));
        wait(&player, "the other audio", |s| {
            selected(s, TrackKind::Audio, 2)
        });
        player.select(TrackKind::Sub, Some(1));
        wait(&player, "subtitles", |s| selected(s, TrackKind::Sub, 1));
        player.select(TrackKind::Sub, None);
        wait(&player, "no subtitles", |s| !selected(s, TrackKind::Sub, 1));

        player.set_volume(40.0);
        player.set_muted(true);
        wait(&player, "the volume", |s| s.volume == 40.0 && s.muted);

        player.seek_to(11.0);
        player.toggle_pause();
        let status = wait(&player, "the end", |s| s.ended.is_some());
        assert_eq!(status.ended, Some(Ok(())));
        assert!(status.position > 11.0, "ended at {}", status.position);
    }

    fn subtitles(cue: &str) -> SubtitleText {
        let text = format!("1\n00:00:00,000 --> 00:00:09,000\n{cue}\n");
        SubtitleText::read(text.as_bytes()).unwrap()
    }

    /// With an `A` that's a solid block in the font it carries.
    const WITH_FONT: &str = include_str!("../../../assets/test/font.ass");

    /// [`WITH_FONT`] as large as they come, by what a font ignores after its tables.
    fn with_large_font() -> String {
        let more = format!("{}\n", "M".repeat(80)).repeat((30 << 20) / 81);
        WITH_FONT.replace("\n\n[Events]", &format!("\n{more}\n[Events]"))
    }

    /// For a file, a stream, and a linked video in the worker, where a long one
    /// takes more than a pipe holds at once.
    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    fn live_adds_subtitles_to_every_kind_of_video() {
        for (target, token) in [
            (CLIP.to_string(), None),
            (serve_clip().0, None),
            (serve_clip().0, Some("key")),
        ] {
            let player = open_with(&target, None, token);
            wait(&player, "the start", |s| !s.loading && s.video.is_some());
            let before = player.status().tracks.len();
            player.add_subtitles(&subtitles("Hi 100% %41"), Some("Online"), Some("fre"));
            let status = wait(&player, "the subtitles", |s| {
                s.tracks.len() == before + 1 && s.tracks[before].selected
            });
            let added = &status.tracks[before];
            assert_eq!(added.kind, TrackKind::Sub);
            assert_eq!(added.title.as_deref(), Some("Online"));
            assert_eq!(added.lang.as_deref(), Some("fre"));

            let long = "00:00:10,000 --> 00:00:11,000\n\"Long\"\n\n".repeat(20_000);
            let long = SubtitleText::read(long.as_bytes()).unwrap();
            player.add_subtitles(&long, None, None);
            wait(&player, "the long ones", |s| s.tracks.len() == before + 2);
            let large = SubtitleText::read(with_large_font().as_bytes()).unwrap();
            player.add_subtitles(&large, None, None);
            wait(&player, "the large font", |s| {
                s.tracks.len() == before + 3 && s.tracks[before + 2].selected
            });
            let at = player.status().position;
            wait(&player, "playback to go on", |s| s.position > at);
        }
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_shows_subtitles_in_the_font_they_carry() {
        let dir = tempfile::tempdir().unwrap();
        let shot = |name: &str, ass: &str| {
            let text = SubtitleText::read(ass.as_bytes()).unwrap();
            let player = open(CLIP, None);
            wait(&player, "the start", |s| !s.loading && s.video.is_some());
            player.toggle_pause();
            wait(&player, "the pause", |s| s.paused);
            let serial = player.seek_to(2.0).expect("the seek was accepted");
            wait(&player, "the seek", |s| !s.loading && s.settled >= serial);
            player.add_subtitles(&text, Some(name), None);
            wait(&player, "the subtitles", |s| {
                let added = |t: &Track| t.title.as_deref() == Some(name) && t.selected;
                s.tracks.iter().any(added)
            });
            let path = dir.path().join(format!("{name}.png"));
            player.command(&["screenshot-to-file", path.to_str().unwrap(), "subtitles"]);
            let deadline = Instant::now() + Duration::from_secs(20);
            let png_end = b"IEND\xaeB`\x82";
            while !std::fs::read(&path).is_ok_and(|png| png.ends_with(png_end)) {
                assert!(Instant::now() < deadline, "no picture of {name}");
                std::thread::sleep(Duration::from_millis(20));
            }
            player.toggle_pause();
            wait(&player, "playback to go on", |s| s.position > 2.1);
            std::fs::read(path).unwrap()
        };
        let with = shot("with", WITH_FONT);
        assert!(
            with == shot("again", WITH_FONT),
            "pictures of the same differ"
        );
        let program = WITH_FONT.replace("\n!!%!!!!+", "\n46K1!!!!+");
        assert!(with != shot("without", &program), "the font isn't used");
        assert!(
            with == shot("large", &with_large_font()),
            "the large font isn't used"
        );
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_finds_the_subtitles_next_to_a_local_video() {
        let dir = tempfile::tempdir().unwrap();
        let film = dir.path().join("Film.mkv");
        std::fs::copy(CLIP, &film).unwrap();
        let ass = "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.00,0:00:03.00,Default,,0,0,0,,Hi\n";
        let files = [
            ("Film.srt", subtitles("one").as_str().to_owned()),
            ("Film.fr.srt", subtitles("two").as_str().to_owned()),
            ("Film.de.ass", ass.into()),
            ("Film.es.ssa", ass.into()),
            (
                "Film.it.vtt",
                "WEBVTT\n\n00:00.000 --> 00:03.000\nHi\n".into(),
            ),
            ("Another.srt", subtitles("no").as_str().to_owned()),
        ];
        for (name, text) in &files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let player = open(film.to_str().unwrap(), None);
        let status = wait(&player, "the start", |s| !s.loading && s.video.is_some());
        let subs = status.tracks.iter().filter(|t| t.kind == TrackKind::Sub);
        // The video has one of its own.
        assert_eq!(subs.count(), 1 + 5, "{:?}", status.tracks);
        drop(player);
        for (name, text) in files {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(name)).unwrap(),
                text
            );
        }
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_streams_over_http() {
        for token in [None, Some("key")] {
            if token.is_some()
                && !cfg!(any(
                    windows,
                    all(target_os = "linux", target_arch = "x86_64")
                ))
            {
                let launch = Launch {
                    target: serve_clip().0,
                    token: Some("key".into()),
                    volume: 100.,
                    start: None,
                    muted: false,
                };
                assert!(Player::open(&launch, || {}).is_err());
                continue;
            }
            let player = open_with(&serve_clip().0, None, token);
            wait(&player, "the stream", |s| !s.loading && s.position > 0.5);
            player.seek_to(9.0);
            wait(&player, "the seek", |s| !s.loading && s.position >= 9.0);
        }
    }

    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    fn live_another_computer_cant_send_mpv_elsewhere() {
        check_stays_put(Some("key"));
        let (elsewhere, asked) = serve_clip();
        let (url, _) = serve(Vec::new(), Some(elsewhere));
        let player = open_with(&url, None, Some("key"));
        wait(&player, "the end", |s| s.ended.is_some() || !s.loading);
        assert!(matches!(player.status().ended, Some(Err(_))));
        assert_eq!(asked.load(Ordering::Relaxed), 0);
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_a_stream_cant_send_mpv_elsewhere() {
        check_stays_put(None);
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_an_hls_stream_plays_what_the_web_has_and_no_files() {
        let (clip, _) = serve_clip();
        let list = |segment: &str| {
            let list = format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:12\n#EXTINF:12,\n{segment}\n#EXT-X-ENDLIST\n"
            );
            let (url, _) = serve(list.into(), None);
            open(&url.replace("clip.mkv", "list.m3u8"), None)
        };
        wait(&list(&clip), "the stream", |s| {
            !s.loading && s.position > 0.5
        });
        for local in [
            format!("file://{CLIP}"),
            CLIP.into(),
            format!("concat:{CLIP}"),
        ] {
            let status = wait(&list(&local), "the refusal", |s| s.ended.is_some());
            assert!(status.ended.unwrap().is_err(), "{local}");
        }
        let (url, _) = serve(format!("#EXTM3U\nfile://{CLIP}\n").into(), None);
        let player = open(&url.replace("clip.mkv", "list.m3u8"), None);
        let status = wait(&player, "the refusal", |s| s.ended.is_some());
        assert!(status.ended.unwrap().is_err());
    }

    /// Playlists of every kind, served as a video, are refused, and what they
    /// list is never asked for.
    fn check_stays_put(token: Option<&str>) {
        let (elsewhere, asked) = serve_clip();
        for answer in [
            format!("#EXTM3U\n{elsewhere}\n"),
            format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:12\n#EXTINF:12,\n{elsewhere}\n#EXT-X-ENDLIST\n"
            ),
            format!("# mpv EDL v0\n{elsewhere}\n"),
            format!("[playlist]\nFile1={elsewhere}\nNumberOfEntries=1\n"),
        ] {
            let (url, _) = serve(answer.clone().into(), None);
            let player = open_with(&url, None, token);
            let status = wait(&player, "the refusal", |s| s.ended.is_some());
            assert!(status.ended.unwrap().is_err(), "{answer}");
        }
        assert_eq!(asked.load(Ordering::Relaxed), 0);
    }

    /// Played here and, over HTTP with a key, in a worker.
    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    fn live_leaves_hdr_for_the_gpu() {
        const HDR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/test/hdr.mkv");
        let hdr = wait(&open(HDR, None), "HDR", |s| s.hdr.is_some()).hdr;
        // What the clip says it was mastered on.
        assert!(hdr.is_some_and(|hdr| !hdr.hlg && (hdr.peak - 1000.0).abs() < 1.0));
        #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
        {
            let (url, _) = serve(std::fs::read(HDR).unwrap(), None);
            let player = open_with(&url, None, Some("key"));
            assert_eq!(wait(&player, "HDR", |s| s.hdr.is_some()).hdr, hdr);
        }
        let player = open(CLIP, None);
        let status = wait(&player, "SDR", |s| !s.loading && s.position > 0.5);
        assert_eq!(status.hdr, None);
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_says_why_it_cant_play() {
        let player = open("http://127.0.0.1:9/nothing.mkv", None);
        let status = wait(&player, "the failure", |s| s.ended.is_some());
        assert!(
            status
                .ended
                .unwrap()
                .unwrap_err()
                .contains("couldn't be opened")
        );

        let player = open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"), None);
        let status = wait(&player, "the failure", |s| s.ended.is_some());
        assert!(status.ended.unwrap().is_err());
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    fn live_continues_after_a_broken_connection() {
        let (url, asked) = serve_inner(std::fs::read(CLIP).unwrap(), None, true);
        let player = open_with(&url, None, Some("key"));
        wait(&player, "playback after the drop", |s| s.position > 0.5);
        assert!(asked.load(Ordering::Relaxed) >= 2);
    }

    fn serve_clip() -> (String, Arc<AtomicUsize>) {
        serve(std::fs::read(CLIP).unwrap(), None)
    }

    /// Serves `clip`, or sends whoever asks to `elsewhere`, and counts them.
    fn serve(clip: Vec<u8>, elsewhere: Option<String>) -> (String, Arc<AtomicUsize>) {
        serve_inner(clip, elsewhere, false)
    }

    fn serve_inner(
        clip: Vec<u8>,
        elsewhere: Option<String>,
        interrupt: bool,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/clip.mkv", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, clip) = (stream.unwrap(), clip.clone());
                let first = count.fetch_add(1, Ordering::Relaxed) == 0;
                let elsewhere = elsewhere.clone();
                std::thread::spawn(move || {
                    let mut request = [0; 4096];
                    let n = stream.read(&mut request).unwrap_or(0);
                    if let Some(elsewhere) = elsewhere {
                        write!(
                            stream,
                            "HTTP/1.1 302 Found\r\nLocation: {elsewhere}\r\n\
                             Content-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .ok();
                        return;
                    }
                    let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
                    let from: usize = request
                        .split("range: bytes=")
                        .nth(1)
                        .and_then(|r| r.split('-').next()?.parse().ok())
                        .unwrap_or(0);
                    let body = &clip[from.min(clip.len())..];
                    write!(
                        stream,
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\n\
                         Accept-Ranges: bytes\r\nContent-Range: bytes {from}-{}/{}\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n",
                        clip.len() - 1,
                        clip.len(),
                        body.len()
                    )
                    .ok();
                    let body = if interrupt && first {
                        &body[..1024]
                    } else {
                        body
                    };
                    stream.write_all(body).ok();
                });
            }
        });
        (url, asked)
    }
}
