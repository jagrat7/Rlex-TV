//! One child for one video. Three inherited descriptors carry commands and
//! status, raw pixels and file reads. No path, address or key goes to mpv.

use super::platform::Pipe;
use super::*;
use crate::picture::{FRAME_CAPACITY, PixelFormat};
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::Instant;

pub(super) const CAPACITY: usize = FRAME_CAPACITY;
/// The most one message from the worker can be, which isn't to be trusted.
const STATUS_MAX: usize = 65536;
/// To the worker, a command can hold a subtitle file's text, written as JSON.
const REQUEST_MAX: usize = 3 * rlex_core::subtitles::MAX_BYTES;
const FAILED: &str = "The isolated video player stopped. Check the sandbox and libmpv.";

fn send(pipe: &mut Pipe, value: &impl Serialize, most: usize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    anyhow::ensure!(bytes.len() <= most);
    pipe.write_all(&(bytes.len() as u32).to_le_bytes())?;
    pipe.write_all(&bytes)?;
    Ok(())
}

fn receive<T: serde::de::DeserializeOwned>(pipe: &mut Pipe, most: usize) -> anyhow::Result<T> {
    let mut len = [0; 4];
    pipe.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    anyhow::ensure!(len <= most);
    let mut bytes = vec![0; len];
    pipe.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Serialize, Deserialize)]
struct Request {
    size: [u32; 2],
    force: bool,
    commands: Vec<PlayerCommand>,
}

fn checked(mut status: Status) -> anyhow::Result<Status> {
    anyhow::ensure!(
        (0.0..=100.).contains(&status.volume)
            && [status.duration, status.position]
                .iter()
                .all(|t| (0.0..=31536000.).contains(t))
            && status.tracks.len() <= 128
            && status
                .hdr
                .is_none_or(|hdr| (100.0..=10000.).contains(&hdr.peak))
    );
    for t in &mut status.tracks {
        anyhow::ensure!((1..=65535).contains(&t.id) && t.kind != TrackKind::Other);
        for name in [&mut t.title, &mut t.lang].into_iter().flatten() {
            *name = rlex_core::library::plain(name, 100);
        }
    }
    if let Some(video) = &mut status.video {
        anyhow::ensure!((1..=16384).contains(&video.width) && (1..=16384).contains(&video.height));
        video.codec = rlex_core::library::plain(&video.codec, 32);
        video.hwdec = video
            .hwdec
            .as_deref()
            .map(|hwdec| rlex_core::library::plain(hwdec, 32))
            .filter(|hwdec| !hwdec.is_empty());
    }
    if let Some(Err(err)) = &mut status.ended {
        *err = "The isolated player couldn't read this video.".into();
    }
    Ok(status)
}

pub(super) fn start(
    launch: &Launch,
    changed: impl Fn() + Send + Sync + 'static,
) -> anyhow::Result<Player> {
    let (started, ready) = mpsc::sync_channel(1);
    let launch = launch.clone();
    let (commands, rx) = mpsc::sync_channel(64);
    let shared = Arc::new(Shared {
        pictures: Arc::default(),
        status: Mutex::new(Status {
            loading: true,
            position: launch.start.unwrap_or_default(),
            volume: launch.volume,
            muted: launch.muted,
            ..Default::default()
        }),
        mpv: Mutex::new(None),
        commands: Some(commands),
        seek_id: Mutex::new(SEEK_ID_BASE),
        closing: Default::default(),
        changed: Box::new(changed),
        #[cfg(any(test, feature = "test-support"))]
        sent: Mutex::default(),
    });
    let player = Player(shared.clone(), false);
    let (beat, watch) = mpsc::sync_channel(1);
    let (cancel, stop) = tokio::sync::oneshot::channel();
    let pictures = shared.pictures.clone();
    let watchdog = shared.clone();
    std::thread::Builder::new().spawn(move || {
        // --die-with-parent follows the spawning thread. A Tokio blocking
        // thread can retire after ten idle seconds, so spawn here instead.
        let mut session = match platform::spawn() {
            Ok((session, control, input, frame, audio)) => {
                *LIVE_PLAYERS.0.lock().unwrap() += 1;
                started.send(Ok((control, input, frame, audio))).ok();
                session
            }
            Err(err) => {
                started.send(Err(err)).ok();
                return;
            }
        };
        // The first video after an install or update waits for antivirus to scan
        // libmpv, up to 81s on a slow Windows VM. Fail promptly if the worker exits;
        // once it answers, require a heartbeat every 10s.
        let startup = Instant::now() + Duration::from_secs(180);
        let mut answered = false;
        while Instant::now() < startup
            && session.running()
            && !watchdog.closing.load(std::sync::atomic::Ordering::Relaxed)
        {
            match watch.recv_timeout(Duration::from_millis(250)) {
                Ok(()) => {
                    answered = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if answered {
            while watch.recv_timeout(Duration::from_secs(10)).is_ok() && session.running() {}
        }
        drop(cancel);
        drop(session);
        *LIVE_PLAYERS.0.lock().unwrap() -= 1;
        LIVE_PLAYERS.1.notify_all();
        pictures.stop();
        if !watchdog.closing.load(std::sync::atomic::Ordering::Relaxed) {
            let mut status = watchdog.status.lock().unwrap();
            if status.ended.is_none() {
                status.ended = Some(Err(FAILED.into()));
                drop(status);
                (watchdog.changed)();
            }
        }
    })?;
    let (mut control, input, frame, audio) =
        ready.recv()?.context("Couldn't isolate the video player")?;
    send(
        &mut control,
        &(launch.start, launch.volume, launch.muted),
        REQUEST_MAX,
    )?;
    std::thread::Builder::new().spawn(move || {
        stream::serve(input, launch, stop).ok();
    })?;
    let surface = Arc::new(Mutex::new(Surface::default()));
    let copy = surface.clone();
    let pictures = shared.pictures.clone();
    std::thread::Builder::new().spawn(move || {
        pictures.paint(|size, stride, into, resized| {
            let mut page = copy.lock().unwrap();
            if page.size != size || !page.ready {
                page.size = size;
                page.force |= resized;
                page.ready = false;
                return None;
            }
            page.ready = false;
            let n = stride * size[1] as usize;
            // SAFETY: the GPU page size and stride both come from Pictures.
            // Only the OS reads the shared page, which can change at any time.
            (n <= CAPACITY && unsafe { frame.copy(into, n) })
                .then_some(page.format)
                .flatten()
        });
    })?;
    shared.pictures.due();
    std::thread::Builder::new().spawn(move || {
        if let Err(err) = run(&shared, &mut control, rx, surface, beat, audio) {
            log::warn!("isolated playback: {err}");
            let mut status = shared.status.lock().unwrap();
            if status.ended.is_none() {
                status.ended = Some(Err(FAILED.into()));
                drop(status);
                (shared.changed)();
            }
        }
    })?;
    Ok(player)
}

#[derive(Default)]
struct Surface {
    size: [u32; 2],
    force: bool,
    ready: bool,
    format: Option<PixelFormat>,
}

fn run(
    shared: &Shared,
    pipe: &mut Pipe,
    commands: mpsc::Receiver<PlayerCommand>,
    surface: Arc<Mutex<Surface>>,
    beat: mpsc::SyncSender<()>,
    audio: platform::Audio,
) -> anyhow::Result<()> {
    let mut last = Instant::now();
    let mut second = 0.;
    let mut progress = last;
    let mut started = false;
    let mut position = 0.;
    let mut was_paused = false;
    let mut was_loading = true;
    loop {
        if shared.closing.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let commands: Vec<_> = commands.try_iter().take(64).collect();
        let drops_audio = commands
            .iter()
            .any(|cmd| match cmd.args.first().map(String::as_str) {
                Some("seek") => true,
                Some("set") => matches!(cmd.args.get(1).map(String::as_str), Some("aid" | "mute")),
                _ => false,
            });
        if drops_audio {
            audio.reset();
        }
        let (size, force) = {
            let mut page = surface.lock().unwrap();
            if page.ready {
                ([0; 2], false)
            } else {
                (page.size, std::mem::take(&mut page.force))
            }
        };
        anyhow::ensure!(
            size[0] <= 8192
                && size[1] <= 8192
                && (size[0].next_multiple_of(64) * 4 * size[1]) as usize <= CAPACITY
        );
        send(
            pipe,
            &Request {
                size,
                force,
                commands,
            },
            REQUEST_MAX,
        )?;
        let (status, painted): (Status, Option<PixelFormat>) = receive(pipe, STATUS_MAX)?;
        let status = checked(status)?;
        shared.pictures.set_hdr(status.hdr);
        beat.try_send(()).ok();
        if !started {
            started = true;
            progress = Instant::now();
        }
        if status.paused != was_paused {
            audio.set_paused(status.paused);
            was_paused = status.paused;
        }
        if status.loading && !was_loading {
            audio.reset();
        }
        was_loading = status.loading;
        if status.position != position || (status.paused && !status.loading) {
            progress = Instant::now();
            position = status.position;
        }
        anyhow::ensure!(progress.elapsed() < Duration::from_secs(65));
        if let Some(format) = painted.filter(|_| size[0] > 0) {
            let mut page = surface.lock().unwrap();
            if page.size == size {
                page.format = Some(format);
                page.ready = true;
                shared.pictures.due();
            }
        }
        let ended = status.ended.is_some();
        let mut old = shared.status.lock().unwrap();
        let notify = ended
            || (last.elapsed() >= Duration::from_millis(50)
                && (second != status.position.floor()
                    || *old
                        != Status {
                            position: old.position,
                            ..status.clone()
                        }));
        if notify {
            second = status.position.floor();
            *old = status;
            drop(old);
            last = Instant::now();
            (shared.changed)();
        } else {
            old.position = status.position;
            drop(old);
        }
        if ended {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
#[test]
#[ignore]
fn decode() {
    if std::env::var_os("RLEX_CHILD").is_some() {
        worker()
    }
}

static CONTROL: Mutex<Option<Pipe>> = Mutex::new(None);

pub fn worker() -> ! {
    if let Ok((mut pipe, input)) = platform::inside()
        && let Ok((start, volume, muted)) = receive(&mut pipe, REQUEST_MAX)
    {
        *CONTROL.lock().unwrap() = Some(pipe);
        let launch = Launch {
            target: "rlex://video".into(),
            token: None,
            start,
            volume,
            muted,
        };
        if let Ok(_player) = Player::open_mpv(&launch, || {}, Some(input)) {
            loop {
                std::thread::park();
            }
        }
    }
    std::process::exit(1)
}

pub(super) fn draw(
    player: Player,
    mut paint: impl FnMut([u32; 2], usize, *mut u8, bool) -> Option<PixelFormat>,
) -> anyhow::Result<()> {
    let mut pipe = CONTROL
        .lock()
        .unwrap()
        .take()
        .context("missing control channel")?;
    let pixels = platform::pixels()?;
    loop {
        let Request {
            size,
            force,
            commands,
        } = receive(&mut pipe, REQUEST_MAX)?;
        for command in commands {
            let args: Vec<_> = command.args.iter().map(String::as_str).collect();
            player.command_with_id(command.id, &args);
        }
        let stride = (size[0] as usize).next_multiple_of(64) * 4;
        anyhow::ensure!(
            stride
                .checked_mul(size[1] as usize)
                .is_some_and(|n| n <= CAPACITY)
        );
        let painted = (size[0] > 0 && size[1] > 0)
            .then(|| paint(size, stride, pixels.cast(), force))
            .flatten();
        send(&mut pipe, &(player.status(), painted), STATUS_MAX)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_impossible_player_status() {
        let mut status = Status::default();
        for position in [f64::NAN, f64::INFINITY, -1.0, 1e15] {
            status.position = position;
            assert!(checked(status.clone()).is_err());
        }
        status.position = 0.;
        status.volume = 101.;
        assert!(checked(status.clone()).is_err());
        status.volume = 50.;
        for peak in [f32::NAN, f32::INFINITY, 0., -1.] {
            status.hdr = Some(crate::picture::Hdr { hlg: false, peak });
            assert!(checked(status.clone()).is_err());
        }
        status.hdr = None;
        let track = Track {
            id: 1,
            kind: TrackKind::Sub,
            title: Some("abc\n\u{202e}xyz".into()),
            lang: None,
            selected: true,
            forced: false,
        };
        status.tracks = vec![track; 129];
        assert!(checked(status.clone()).is_err());
        status.tracks.truncate(1);
        assert_eq!(
            checked(status.clone()).unwrap().tracks[0].title.as_deref(),
            Some("abcxyz")
        );
        status.tracks[0].id = -2;
        assert!(checked(status).is_err());
    }

    #[test]
    fn checked_clips_video_text_and_refuses_impossible_sizes() {
        let video = |width, height| VideoInfo {
            width,
            height,
            codec: "hevc\nmore-codec-than-any-codec-needs".into(),
            hwdec: Some("vaapi\u{202e}copy".into()),
        };
        let status = |video| Status {
            video: Some(video),
            ..Status::default()
        };
        let out = checked(status(video(3840, 1608))).unwrap().video.unwrap();
        assert_eq!(out.codec, "hevcmore-codec-than-any-codec-ne");
        assert_eq!(out.hwdec.as_deref(), Some("vaapicopy"));
        assert!(checked(status(video(0, 1608))).is_err());
        assert!(checked(status(video(3840, 16385))).is_err());
    }
}
