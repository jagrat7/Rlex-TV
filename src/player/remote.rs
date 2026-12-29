//! One child for one video. Three inherited descriptors carry commands and
//! status, raw pixels and file reads. No path, address or key goes to mpv.

use super::*;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::sync::mpsc;
use std::time::Instant;

const CAPACITY: usize = 64 << 20;
const FAILED: &str = "The isolated video player stopped. Check bubblewrap and libmpv.";

fn send(pipe: &mut UnixStream, value: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    anyhow::ensure!(bytes.len() <= 65536);
    pipe.write_all(&(bytes.len() as u32).to_le_bytes())?;
    pipe.write_all(&bytes)?;
    Ok(())
}

fn receive<T: serde::de::DeserializeOwned>(pipe: &mut UnixStream) -> anyhow::Result<T> {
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

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn sound(cmd: &mut Command) -> anyhow::Result<(tempfile::TempDir, Process)> {
    // mpv writes headerless, stereo 48 kHz s16 to a private FIFO. pacat
    // accepts only samples, never a device name or an audio server command.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sound");
    let name = CString::new(path.as_os_str().as_encoded_bytes())?;
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let input = File::options().read(true).write(true).open(&path)?;
    cmd.arg("--bind").arg(path).arg("/audio");
    let child = Command::new("/usr/bin/pacat")
        .args([
            "--playback",
            "--raw",
            "--rate=48000",
            "--channels=2",
            "--format=s16le",
            "--latency-msec=40",
            "--client-name=Rlex",
        ])
        .stdin(input)
        .spawn()
        .context("Install pacat for sound from another computer")?;
    Ok((dir, Process(child)))
}

pub(super) fn start(
    launch: &Launch,
    changed: impl Fn() + Send + Sync + 'static,
) -> anyhow::Result<Player> {
    let mut cmd = linux::command()?;
    let mut audio = if cfg!(test) || rune::is_headless() {
        None
    } else {
        Some(sound(&mut cmd)?)
    };
    let (mut control, child_control) = UnixStream::pair()?;
    let (input, child_input) = UnixStream::pair()?;
    // SAFETY: the name is a static C string. Only a successful call owns a descriptor.
    let fd = unsafe {
        libc::memfd_create(
            c"pixels".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let frame = unsafe { File::from_raw_fd(fd) };
    frame.set_len(CAPACITY as u64)?;
    anyhow::ensure!(
        unsafe {
            libc::fcntl(
                fd,
                libc::F_ADD_SEALS,
                libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL,
            )
        } == 0
    );
    #[cfg(test)]
    cmd.args(["--setenv", "RLEX_CHILD", "1"]);
    cmd.args(["--remount-ro", "/", "/rlex"]);
    #[cfg(test)]
    cmd.args([
        "--exact",
        "player::remote::decode",
        "--ignored",
        "--nocapture",
    ]);
    #[cfg(not(test))]
    cmd.arg("--decode");
    cmd.stdin(OwnedFd::from(child_control))
        .stdout(frame.try_clone()?)
        .stderr(OwnedFd::from(child_input));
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
        changed: Box::new(changed),
        #[cfg(test)]
        sent: Mutex::default(),
    });
    let player = Player(shared.clone());
    let (beat, watch) = mpsc::sync_channel(1);
    let pictures = shared.pictures.clone();
    std::thread::Builder::new().spawn(move || {
        // --die-with-parent follows the spawning thread. A Tokio blocking
        // thread can retire after ten idle seconds, so spawn here instead.
        let mut child = match cmd.spawn() {
            Ok(child) => Process(child),
            Err(err) => {
                let _ = started.send(Err(err));
                return;
            }
        };
        drop(cmd);
        let _ = started.send(Ok(()));
        while watch.recv_timeout(Duration::from_secs(10)).is_ok() {
            if child.0.try_wait().ok().flatten().is_some()
                || audio
                    .as_mut()
                    .is_some_and(|(_, a)| a.0.try_wait().ok().flatten().is_some())
            {
                break;
            }
        }
        drop(child);
        drop(audio);
        pictures.stop();
    })?;
    ready
        .recv()?
        .context("Install bubblewrap to isolate the video player")?;
    send(&mut control, &(launch.start, launch.volume, launch.muted))?;
    std::thread::Builder::new().spawn(move || {
        let _ = stream::serve(input, launch);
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
            // pread copies into it without trusting a shared pointer or length.
            n <= CAPACITY
                && unsafe { libc::pread(frame.as_raw_fd(), into.cast(), n, 0) } == n as isize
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
    pipe: &mut UnixStream,
    commands: mpsc::Receiver<Vec<String>>,
    surface: Arc<Mutex<Surface>>,
    beat: mpsc::SyncSender<()>,
) -> anyhow::Result<()> {
    let mut last = Instant::now();
    let mut second = 0.;
    let mut progress = last;
    let mut position = 0.;
    loop {
        let commands: Vec<_> = commands.try_iter().take(64).collect();
        if commands.iter().any(|c| c == &["quit"]) {
            return Ok(());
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
        )?;
        let (status, fresh): (Status, bool) = receive(pipe)?;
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

pub fn worker() -> ! {
    // Move the stream off stderr before any library can log to it.
    // SAFETY: fd 2 is the inherited socket. Replace it with a read-only
    // descriptor, so diagnostics never become file requests.
    let input = unsafe { libc::dup(2) };
    if input < 0
        || !File::open("/rlex").is_ok_and(|file| unsafe { libc::dup2(file.as_raw_fd(), 2) } >= 0)
    {
        std::process::exit(1);
    }
    if api().is_ok() && linux::restrict().is_ok() {
        // The worker has no UI, data folder, or single-instance listener.
        let mut pipe = unsafe { UnixStream::from_raw_fd(0) };
        if let Ok((start, volume, muted)) = receive(&mut pipe) {
            std::mem::forget(pipe);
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
    }
    std::process::exit(1)
}

pub(super) fn draw(
    player: Player,
    mut paint: impl FnMut([u32; 2], usize, *mut u8, bool) -> bool,
) -> anyhow::Result<()> {
    let mut pipe = unsafe { UnixStream::from_raw_fd(0) };
    let pixels = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            CAPACITY,
            libc::PROT_WRITE,
            libc::MAP_SHARED,
            1,
            0,
        )
    };
    anyhow::ensure!(pixels != libc::MAP_FAILED);
    loop {
        let Request {
            size,
            force,
            commands,
        } = receive(&mut pipe)?;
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
        send(&mut pipe, &(player.status(), fresh))?;
    }
}
