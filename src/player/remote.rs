//! One child for one video. Three inherited descriptors carry commands and
//! status, raw pixels and file reads. No path, address or key goes to mpv.

use super::platform::Pipe;
use super::*;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::Instant;

pub(super) const CAPACITY: usize = 64 << 20;
const FAILED: &str = "The isolated video player stopped. Check the sandbox and libmpv.";

fn send(pipe: &mut Pipe, value: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    anyhow::ensure!(bytes.len() <= 65536);
    pipe.write_all(&(bytes.len() as u32).to_le_bytes())?;
    pipe.write_all(&bytes)?;
    Ok(())
}

fn receive<T: serde::de::DeserializeOwned>(pipe: &mut Pipe) -> anyhow::Result<T> {
    let mut len = [0; 4];
    pipe.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    anyhow::ensure!(len <= 65536);
    let mut bytes = vec![0; len];
    pipe.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Serialize, Deserialize)]
struct Request {
    size: [u32; 2],
    force: bool,
    commands: Vec<Vec<String>>,
}

fn checked(mut status: Status) -> anyhow::Result<Status> {
    anyhow::ensure!(
        (0.0..=100.).contains(&status.volume)
            && [status.duration, status.position]
                .iter()
                .all(|t| (0.0..=31536000.).contains(t))
            && status.tracks.len() <= 128
    );
    for t in &mut status.tracks {
        anyhow::ensure!((1..=65535).contains(&t.id) && t.kind != TrackKind::Other);
        for name in [&mut t.title, &mut t.lang].into_iter().flatten() {
            *name = crate::library::plain(name, 100);
        }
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
        closing: Default::default(),
        changed: Box::new(changed),
        #[cfg(test)]
        sent: Mutex::default(),
    });
    let player = Player(shared.clone());
    let (beat, watch) = mpsc::sync_channel(1);
    let (cancel, stop) = tokio::sync::oneshot::channel();
    let pictures = shared.pictures.clone();
    std::thread::Builder::new().spawn(move || {
        // --die-with-parent follows the spawning thread. A Tokio blocking
        // thread can retire after ten idle seconds, so spawn here instead.
        let mut session = match platform::spawn() {
            Ok((session, control, input, frame)) => {
                *LIVE_PLAYERS.0.lock().unwrap() += 1;
                let _ = started.send(Ok((control, input, frame)));
                session
            }
            Err(err) => {
                let _ = started.send(Err(err));
                return;
            }
        };
        while watch.recv_timeout(Duration::from_secs(10)).is_ok() && session.running() {}
        drop(cancel);
        drop(session);
        *LIVE_PLAYERS.0.lock().unwrap() -= 1;
        LIVE_PLAYERS.1.notify_all();
        pictures.stop();
    })?;
    let (mut control, input, frame) = ready.recv()?.context("Couldn't isolate the video player")?;
    send(&mut control, &(launch.start, launch.volume, launch.muted))?;
    std::thread::Builder::new().spawn(move || {
        let t0 = Instant::now();
        log::warn!("[parent] stream::serve starting for {}", launch.target);
        match stream::serve(input, launch, stop) {
            Ok(()) => log::warn!(
                "[parent] stream::serve exited ok after {}ms",
                t0.elapsed().as_millis()
            ),
            Err(err) => log::warn!(
                "[parent] stream::serve error after {}ms: {err:#}",
                t0.elapsed().as_millis()
            ),
        }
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
                return false;
            }
            page.ready = false;
            let n = stride * size[1] as usize;
            // SAFETY: the GPU page size and stride both come from Pictures.
            // Only the OS reads the shared page, which can change at any time.
            n <= CAPACITY && unsafe { frame.copy(into, n) }
        });
    })?;
    shared.pictures.due();
    std::thread::Builder::new().spawn(move || {
        if let Err(err) = run(&shared, &mut control, rx, surface, beat) {
            log::warn!("isolated playback: {err}");
            shared.status.lock().unwrap().ended = Some(Err(FAILED.into()));
            (shared.changed)();
        }
    })?;
    Ok(player)
}

#[derive(Default)]
struct Surface {
    size: [u32; 2],
    force: bool,
    ready: bool,
}

fn run(
    shared: &Shared,
    pipe: &mut Pipe,
    commands: mpsc::Receiver<Vec<String>>,
    surface: Arc<Mutex<Surface>>,
    beat: mpsc::SyncSender<()>,
) -> anyhow::Result<()> {
    let mut last = Instant::now();
    let t0 = last;
    let mut second = 0.;
    let mut progress = last;
    let mut position = 0.;
    let mut iter = 0u64;
    let mut last_size = [0u32; 2];
    loop {
        if shared.closing.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let commands: Vec<_> = commands.try_iter().take(64).collect();
        let (size, force) = {
            let mut page = surface.lock().unwrap();
            if page.ready {
                ([0; 2], false)
            } else {
                (page.size, std::mem::take(&mut page.force))
            }
        };
        if iter == 0 || size != last_size || !commands.is_empty() {
            log::warn!(
                "[parent +{}ms] run: iter={iter} sending size={size:?} force={force} cmds={commands:?}",
                t0.elapsed().as_millis()
            );
            last_size = size;
        }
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
        )?;
        let (status, fresh): (Status, bool) = receive(pipe)?;
        if iter.is_multiple_of(200) || (fresh && iter < 20) {
            log::warn!(
                "[parent +{}ms] run: iter={iter} recv fresh={fresh} loading={} pos={:.2} dur={:.2} paused={} tracks={} ended={:?}",
                t0.elapsed().as_millis(),
                status.loading,
                status.position,
                status.duration,
                status.paused,
                status.tracks.len(),
                status.ended,
            );
        }
        iter += 1;
        let status = checked(status)?;
        let _ = beat.try_send(());
        if status.position != position || (status.paused && !status.loading) {
            progress = Instant::now();
            position = status.position;
        }
        anyhow::ensure!(progress.elapsed() < Duration::from_secs(65));
        if fresh && size[0] > 0 {
            let mut page = surface.lock().unwrap();
            if page.size == size {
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
    if let Ok((mut pipe, input)) = platform::inside() {
        platform::diag("worker: waiting for launch tuple");
        if let Ok((start, volume, muted)) = receive(&mut pipe) {
            platform::diag(&format!(
                "worker: got launch start={start:?} volume={volume} muted={muted}"
            ));
            *CONTROL.lock().unwrap() = Some(pipe);
            let launch = Launch {
                target: "rlex://video".into(),
                token: None,
                start,
                volume,
                muted,
            };
            match Player::open_mpv(&launch, || {}, Some(input)) {
                Ok(_player) => {
                    platform::diag("worker: open_mpv ok, parking main thread");
                    loop {
                        std::thread::park();
                    }
                }
                Err(err) => platform::diag(&format!("worker: open_mpv FAILED: {err:#}")),
            }
        } else {
            platform::diag("worker: receive launch failed");
        }
    }
    std::process::exit(1)
}

pub(super) fn draw(
    player: Player,
    mut paint: impl FnMut([u32; 2], usize, *mut u8, bool) -> bool,
) -> anyhow::Result<()> {
    platform::diag("draw: entered");
    let mut pipe = CONTROL
        .lock()
        .unwrap()
        .take()
        .context("missing control channel")?;
    let pixels = platform::pixels()?;
    platform::diag("draw: pixels mapped");
    let mut count = 0u64;
    loop {
        let Request {
            size,
            force,
            commands,
        } = receive(&mut pipe)?;
        if count == 0 || !commands.is_empty() {
            platform::diag(&format!(
                "draw: req #{count} size={size:?} force={force} cmds={commands:?}"
            ));
        }
        for command in commands {
            player.command(&command.iter().map(String::as_str).collect::<Vec<_>>());
        }
        let stride = (size[0] as usize).next_multiple_of(64) * 4;
        anyhow::ensure!(
            stride
                .checked_mul(size[1] as usize)
                .is_some_and(|n| n <= CAPACITY)
        );
        let fresh = size[0] > 0 && size[1] > 0 && paint(size, stride, pixels.cast(), force);
        if count == 0 || fresh {
            platform::diag(&format!("draw: resp #{count} fresh={fresh}"));
        }
        count += 1;
        send(&mut pipe, &(player.status(), fresh))?;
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
        let track = Track {
            id: 1,
            kind: TrackKind::Sub,
            title: Some("abc\n\u{202e}xyz".into()),
            lang: None,
            selected: true,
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
}
