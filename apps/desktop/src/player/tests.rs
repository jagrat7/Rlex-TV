use super::*;

#[test]
fn names_tracks() {
    let track = |title: Option<&str>, lang: Option<&str>| Track {
        id: 1,
        kind: TrackKind::Sub,
        title: title.map(str::to_string),
        lang: lang.map(str::to_string),
        selected: false,
        forced: false,
    };
    assert_eq!(track_name(&track(None, Some("eng")), 1), "English");
    assert_eq!(
        track_name(&track(Some("SDH"), Some("en-US")), 1),
        "English · SDH"
    );
    assert_eq!(
        track_name(&track(Some("English (SDH)"), Some("eng")), 1),
        "English (SDH)"
    );
    assert_eq!(
        track_name(&track(Some("Commentary"), None), 1),
        "Commentary"
    );
    assert_eq!(track_name(&track(None, Some("tlh")), 1), "TLH");
    assert_eq!(track_name(&track(None, None), 2), "Track 2");
}

#[test]
fn numbers_tracks_of_the_same_name() {
    let tracks = [Some("eng"), Some("fre"), Some("eng"), None, None].map(|lang| Track {
        id: 0,
        kind: TrackKind::Audio,
        title: None,
        lang: lang.map(str::to_string),
        selected: false,
        forced: false,
    });
    let tracks: Vec<Track> = (1..).zip(tracks).map(|(id, t)| Track { id, ..t }).collect();
    let names = (1..=5).map(|id| choice_name(&tracks, TrackKind::Audio, Some(id)));
    assert_eq!(
        names.collect::<Vec<_>>(),
        ["English", "French", "English 2", "Track 4", "Track 5"]
    );
}

use crate::tests::{key, playing, sent};

fn set_loading(rt: &mut rune::Runtime<App>, loading: bool) {
    rt.update(move |s, tx| {
        let player = s.player.as_ref().unwrap().player.clone();
        player.set_status(|status| status.loading = loading);
        s.player_changed(tx);
    });
}

#[test]
fn local_drags_preview_keyframes_and_land_exactly() {
    let mut rt = playing();
    rt.update(|s, tx| {
        s.play_cmd(Cmd::DragSeek(Some(0.3)), tx);
        s.play_cmd(Cmd::DragSeek(Some(0.31)), tx);
    });
    assert_eq!(sent(&rt), ["seek 180.00 absolute+keyframes"]);
    for _ in 0..7 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, tx| s.play_cmd(Cmd::DragSeek(Some(0.32)), tx));
    assert_eq!(sent(&rt), ["seek 192.00 absolute+keyframes"]);
    rt.update(|s, tx| s.play_cmd(Cmd::SeekTo(0.32), tx));
    assert_eq!(sent(&rt), ["seek 192.00 absolute+exact"]);
}

#[test]
fn streams_wait_for_the_drop_and_cancel_only_local_drags() {
    let mut rt = playing();
    rt.update(|s, _| s.player.as_mut().unwrap().is_local = false);
    rt.update(|s, tx| {
        s.play_cmd(Cmd::DragSeek(Some(0.3)), tx);
        s.play_cmd(Cmd::DragSeek(Some(0.4)), tx);
        s.play_cmd(Cmd::SeekTo(0.4), tx);
    });
    assert_eq!(sent(&rt), ["seek 240.00 absolute+keyframes"]);

    let mut rt = playing();
    rt.update(|s, tx| {
        s.play_cmd(Cmd::DragSeek(Some(0.4)), tx);
        s.play_cmd(Cmd::DragSeek(None), tx);
    });
    assert_eq!(
        sent(&rt),
        [
            "seek 240.00 absolute+keyframes",
            "seek 100.00 absolute+exact"
        ]
    );
}

#[test]
fn landing_clears_only_when_its_seek_settles() {
    let mut rt = playing();
    rt.update(|s, tx| s.play_cmd(Cmd::SeekTo(0.5), tx));
    let serial = rt.state.player.as_ref().unwrap().landing_serial().unwrap();
    for (settled, stays) in [(serial - 1, true), (serial, false)] {
        rt.update(move |s, tx| {
            let player = s.player.as_ref().unwrap().player.clone();
            player.set_status(|status| status.settled = settled);
            s.player_changed(tx);
        });
        assert_eq!(
            rt.state.player.as_ref().unwrap().landing_serial().is_some(),
            stays
        );
    }
}

/// Says mpv is at `position`, with every seek so far settled or not.
fn report(rt: &mut rune::Runtime<App>, position: f64, settled: bool) {
    rt.update(move |s, tx| {
        let screen = s.player.as_ref().unwrap();
        let serial = screen.landing_serial();
        screen.player.set_status(|status| {
            status.position = position;
            if let Some(serial) = serial {
                status.settled = serial - u64::from(!settled);
            }
        });
        s.player_changed(tx);
    });
}

#[test]
fn a_drag_past_the_end_that_is_cancelled_saves_nothing() {
    let mut rt = playing();
    report(&mut rt, 110.0, true);
    let saved = |rt: &rune::Runtime<App>| {
        let entries = &rt.state.history.watch().entries;
        let entry = entries.values().next().expect("the video is recorded");
        (entry.position, entry.watched)
    };
    assert_eq!(saved(&rt), (110.0, false));

    // The preview gets to 95%, and the way back is still under way.
    rt.update(|s, tx| s.play_cmd(Cmd::DragSeek(Some(0.95)), tx));
    report(&mut rt, 570.0, true);
    assert_eq!(saved(&rt), (110.0, false));
    rt.update(|s, tx| s.play_cmd(Cmd::DragSeek(None), tx));
    report(&mut rt, 570.0, false);
    assert_eq!(saved(&rt), (110.0, false));
    report(&mut rt, 116.0, true);
    assert_eq!(saved(&rt), (116.0, false));

    // Closing in the middle of a drag, too.
    rt.update(|s, tx| s.play_cmd(Cmd::DragSeek(Some(0.95)), tx));
    report(&mut rt, 570.0, true);
    rt.update(|s, tx| s.play_cmd(Cmd::Close, tx));
    assert_eq!(saved(&rt), (116.0, false));

    // Letting go there means it.
    let mut rt = playing();
    rt.update(|s, tx| s.play_cmd(Cmd::SeekTo(0.95), tx));
    report(&mut rt, 570.0, true);
    assert_eq!(saved(&rt), (570.0, true));
}

#[test]
fn the_spinner_waits_for_a_slow_load() {
    let mut rt = playing();
    set_loading(&mut rt, true);
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("loading").is_none());
    set_loading(&mut rt, false);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("loading").is_none());
    set_loading(&mut rt, true);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("loading").is_some());
}

#[test]
fn the_video_quality_label_sits_with_the_player_controls() {
    let mut rt = playing();
    rt.update(|s, tx| {
        let player = s.player.as_ref().unwrap().player.clone();
        player.set_status(|status| {
            status.video = Some(rlex_player::VideoInfo {
                width: 3840,
                height: 1608,
                codec: "hevc".into(),
                hwdec: None,
            });
            status.hdr = Some(rlex_player::picture::Hdr {
                hlg: false,
                peak: 1000.0,
            });
        });
        s.player_changed(tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("video-info").is_some());
}

#[test]
fn native_fullscreen_outlives_pause_and_escape_leaves_it() {
    let mut rt = playing();
    key(&mut rt, Key::Text("f".into()));
    assert_eq!(rt.state.full.want, Some(true));
    assert!(rt.state.full.ours);
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(sent(&rt), ["cycle pause"]);
    assert_eq!(rt.state.full.want, Some(true));
    rt.update(|s, tx| {
        s.fullscreen_geometry(true, tx);
    });
    assert_eq!((rt.state.full.on, rt.state.full.want), (true, None));
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.full.want, Some(false));
    assert!(rt.state.player.is_some());
    rt.update(|s, tx| {
        s.fullscreen_geometry(false, tx);
    });
    key(&mut rt, Key::Escape);
    assert!(rt.state.player.is_none());
}

#[test]
fn closing_leaves_only_the_fullscreen_rlex_made() {
    let mut rt = playing();
    rt.update(|s, tx| {
        s.fullscreen_geometry(true, tx);
    });
    rt.update(|s, tx| s.play_cmd(Cmd::Close, tx));
    assert!(rt.state.player.is_none());
    assert_eq!((rt.state.full.on, rt.state.full.want), (true, None));

    let mut rt = playing();
    key(&mut rt, Key::Text("f".into()));
    rt.update(|s, tx| {
        s.fullscreen_geometry(true, tx);
    });
    rt.update(|s, tx| s.play_cmd(Cmd::Close, tx));
    assert_eq!(rt.state.full.want, Some(false));
}

#[test]
fn a_resize_on_the_way_in_leaves_fullscreen_rlexs_own() {
    let mut rt = playing();
    key(&mut rt, Key::Text("f".into()));
    // The window says where it is before it gets there.
    rt.update(|s, tx| {
        s.fullscreen_geometry(false, tx);
    });
    assert_eq!((rt.state.full.want, rt.state.full.ours), (Some(true), true));
    rt.update(|s, tx| {
        s.fullscreen_geometry(true, tx);
    });
    rt.update(|s, tx| s.play_cmd(Cmd::Close, tx));
    assert_eq!(rt.state.full.want, Some(false));
    rt.update(|s, tx| {
        s.fullscreen_geometry(false, tx);
    });
    assert!(!rt.state.full.ours);
}

#[test]
fn a_fullscreen_answer_that_never_comes_times_out() {
    let mut rt = playing();
    key(&mut rt, Key::Text("f".into()));
    for _ in 0..70 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.full.want, None);
    // So if the window manager does it later, it isn't Rlex's to undo.
    assert!(!rt.state.full.ours);
    rt.update(|s, tx| {
        s.fullscreen_geometry(true, tx);
    });
    rt.update(|s, tx| s.play_cmd(Cmd::Close, tx));
    assert_eq!((rt.state.full.on, rt.state.full.want), (true, None));
}

#[test]
fn default_language_applies_on_start_and_manual_choice_is_never_overridden() {
    let mut rt = playing();
    rt.state.prefs.set_default_language(Some("fr")).unwrap();
    let tracks = vec![
        Track {
            id: 1,
            kind: TrackKind::Audio,
            title: None,
            lang: Some("eng".into()),
            selected: true,
            forced: false,
        },
        Track {
            id: 2,
            kind: TrackKind::Audio,
            title: None,
            lang: Some("fre".into()),
            selected: false,
            forced: false,
        },
    ];
    rt.update(|s, tx| {
        let player = s.player.as_ref().unwrap().player.clone();
        player.set_status(|status| status.tracks = tracks.clone());
        s.player_changed(tx);
    });
    assert_eq!(sent(&rt), ["set aid 2"]);

    rt.update(|s, tx| {
        s.play_cmd(Cmd::Select(Choice::Track(TrackKind::Audio, Some(1))), tx);
    });
    assert_eq!(sent(&rt), ["set aid 1"]);

    rt.update(|s, tx| {
        let player = s.player.as_ref().unwrap().player.clone();
        player.set_status(|status| {
            status.tracks.push(Track {
                id: 3,
                kind: TrackKind::Audio,
                title: None,
                lang: Some("ger".into()),
                selected: false,
                forced: false,
            });
        });
        s.player_changed(tx);
    });
    assert_eq!(sent(&rt), Vec::<String>::new());
}
