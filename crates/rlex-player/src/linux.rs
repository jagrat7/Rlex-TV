//! Bubblewrap gives the worker its own PID and network namespaces and a
//! read-only view of just the runtime, system fonts and executable. Once the
//! worker starts, seccomp allows only the calls needed for decoding.

use super::{api, remote::CAPACITY};
use anyhow::Context as _;
use std::ffi::CString;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
pub(super) use std::os::unix::net::UnixStream as Pipe;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

fn command() -> anyhow::Result<Command> {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear().args([
        "--unshare-all",
        "--new-session",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--chdir",
        "/",
        "--setenv",
        "LANG",
        "C.UTF-8",
    ]);
    for path in [
        "/lib",
        "/lib64",
        "/usr/lib",
        "/usr/lib64",
        "/etc/ld.so.cache",
        // Ubuntu links these libmpv dependencies through update-alternatives.
        "/etc/alternatives/libblas.so.3-x86_64-linux-gnu",
        "/etc/alternatives/liblapack.so.3-x86_64-linux-gnu",
        "/etc/fonts",
        "/usr/share/fonts",
        "/usr/share/fontconfig",
        "/var/cache/fontconfig",
    ] {
        cmd.args(["--ro-bind-try", path, path]);
    }
    cmd.arg("--ro-bind")
        .arg(std::env::current_exe()?)
        .arg("/rlex");
    // Even descriptors opened without CLOEXEC by a library must stay here.
    // SAFETY: the child only makes a syscall before exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(cmd)
}

fn restrict() -> std::io::Result<()> {
    use libc::*;
    // Classic BPF over struct seccomp_data. Reject other ABIs before looking
    // at the syscall number. Let glibc fall back from clone3 to clone, whose
    // thread flags we can check without following a pointer.
    let load = |k| sock_filter {
        code: 0x20,
        jt: 0,
        jf: 0,
        k,
    };
    let equal = |k, jf| sock_filter {
        code: 0x15,
        jt: 0,
        jf,
        k,
    };
    let ret = |k| sock_filter {
        code: 0x06,
        jt: 0,
        jf: 0,
        k,
    };
    let allow = ret(SECCOMP_RET_ALLOW);
    let deny = ret(SECCOMP_RET_ERRNO | EPERM as u32);
    let mut rules = vec![
        load(4), // arch
        sock_filter {
            jt: 1,
            ..equal(0xc000003e, 0)
        }, // x86-64
        ret(SECCOMP_RET_KILL_PROCESS),
        load(0), // syscall number
        equal(SYS_clone3 as u32, 1),
        ret(SECCOMP_RET_ERRNO | ENOSYS as u32),
        equal(SYS_clone as u32, 4),
        load(16),
        equal(
            (CLONE_VM
                | CLONE_FS
                | CLONE_FILES
                | CLONE_SIGHAND
                | CLONE_THREAD
                | CLONE_SYSVSEM
                | CLONE_SETTLS
                | CLONE_PARENT_SETTID
                | CLONE_CHILD_CLEARTID) as u32,
            1,
        ),
        allow,
        deny,
    ];
    for call in [
        SYS_read,
        SYS_write,
        SYS_readv,
        SYS_writev,
        SYS_pread64,
        SYS_close,
        SYS_openat,
        SYS_fstat,
        SYS_newfstatat,
        SYS_statx,
        SYS_access,
        SYS_faccessat,
        SYS_lseek,
        SYS_readlink,
        SYS_readlinkat,
        SYS_getdents64,
        SYS_fcntl,
        SYS_mmap,
        SYS_munmap,
        SYS_mremap,
        SYS_mprotect,
        SYS_madvise,
        SYS_brk,
        SYS_rt_sigaction,
        SYS_rt_sigprocmask,
        SYS_rt_sigreturn,
        SYS_sigaltstack,
        SYS_getpid,
        SYS_gettid,
        SYS_getuid,
        SYS_geteuid,
        SYS_getgid,
        SYS_getegid,
        SYS_futex,
        SYS_set_robust_list,
        SYS_rseq,
        SYS_sched_yield,
        SYS_sched_getaffinity,
        SYS_clock_gettime,
        SYS_gettimeofday,
        SYS_clock_nanosleep,
        SYS_nanosleep,
        SYS_getrandom,
        SYS_uname,
        SYS_sysinfo,
        SYS_getrusage,
        SYS_times,
        SYS_pipe2,
        SYS_eventfd2,
        SYS_poll,
        SYS_ppoll,
        SYS_select,
        SYS_pselect6,
        SYS_epoll_create1,
        SYS_epoll_ctl,
        SYS_epoll_wait,
        SYS_epoll_pwait,
        SYS_recvfrom,
        SYS_sendto,
        SYS_exit,
        SYS_exit_group,
    ] {
        rules.extend([equal(call as u32, 1), allow]);
    }
    rules.push(deny);
    let program = sock_fprog {
        len: rules.len() as u16,
        filter: rules.as_mut_ptr(),
    };
    // SAFETY: all pointers remain live through the syscalls. TSYNC covers
    // any threads already started by the runtime or library constructors.
    unsafe {
        for (resource, limit) in [(RLIMIT_CORE, 0), (RLIMIT_NOFILE, 128), (RLIMIT_AS, 4 << 30)] {
            if setrlimit(
                resource,
                &rlimit {
                    rlim_cur: limit,
                    rlim_max: limit,
                },
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        if prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || syscall(
                SYS_seccomp,
                SECCOMP_SET_MODE_FILTER,
                SECCOMP_FILTER_FLAG_TSYNC,
                &program,
            ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

fn sound(cmd: &mut Command) -> anyhow::Result<(tempfile::TempDir, Process)> {
    // mpv writes headerless, stereo 48 kHz s16 to a private FIFO. pacat
    // accepts only samples, never a device name or an audio server command.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sound");
    let name = CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: `name` is a C string that outlives the call.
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

pub(super) struct Session {
    child: Process,
    audio: Option<(tempfile::TempDir, Process)>,
}
impl Session {
    pub(super) fn running(&mut self) -> bool {
        self.child.0.try_wait().ok().flatten().is_none()
            && self
                .audio
                .as_mut()
                .is_none_or(|(_, a)| a.0.try_wait().ok().flatten().is_none())
    }
}
pub(super) struct Frame(File);
impl Frame {
    pub(super) unsafe fn copy(&self, into: *mut u8, n: usize) -> bool {
        // SAFETY: the caller says `into` holds `n` bytes.
        unsafe { libc::pread(self.0.as_raw_fd(), into.cast(), n, 0) == n as isize }
    }
}

pub(super) struct Audio;
impl Audio {
    pub(super) fn set_paused(&self, _: bool) {}
    pub(super) fn reset(&self) {}
}

pub(super) fn spawn() -> anyhow::Result<(Session, Pipe, Pipe, Frame, Audio)> {
    let mut cmd = command()?;
    let audio = if cfg!(test) || rune::is_headless() {
        None
    } else {
        Some(sound(&mut cmd)?)
    };
    let (control, child_control) = Pipe::pair()?;
    let (input, child_input) = Pipe::pair()?;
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
    // SAFETY: `memfd_create` succeeded, so this descriptor is ours alone.
    let frame = unsafe { File::from_raw_fd(fd) };
    frame.set_len(CAPACITY as u64)?;
    anyhow::ensure!(
        // SAFETY: seals our own descriptor; no pointers are passed.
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
    cmd.args(["--exact", "remote::decode", "--ignored", "--nocapture"]);
    #[cfg(not(test))]
    cmd.arg("--decode");
    cmd.stdin(OwnedFd::from(child_control))
        .stdout(frame.try_clone()?)
        .stderr(OwnedFd::from(child_input));

    let child = Process(
        cmd.spawn()
            .context("Install bubblewrap to isolate the video player")?,
    );
    Ok((
        Session { child, audio },
        control,
        input,
        Frame(frame),
        Audio,
    ))
}

pub(super) fn inside() -> anyhow::Result<(Pipe, Pipe)> {
    // Move the stream off stderr before any library can log to it.
    // SAFETY: fd 2 is the inherited socket. Replace it with a read-only
    // descriptor, so diagnostics never become file requests.
    let input = unsafe { libc::dup(2) };
    if input < 0
        // SAFETY: duplicates the descriptor just opened over fd 2.
        || !File::open("/rlex").is_ok_and(|file| unsafe { libc::dup2(file.as_raw_fd(), 2) } >= 0)
    {
        std::process::exit(1);
    }

    api()?;
    restrict()?;
    // SAFETY: the launcher supplies the two connected sockets.
    Ok(unsafe { (Pipe::from_raw_fd(0), Pipe::from_raw_fd(input)) })
}

pub(super) fn pixels() -> anyhow::Result<*mut std::ffi::c_void> {
    // SAFETY: maps the sealed memfd the launcher put on fd 1; the result is checked.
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
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    #[ignore = "run only as the decoder probe"]
    fn probe() {
        let Some(dir) = std::env::var_os("RLEX_PROBE") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        if std::env::var_os("RLEX_RESTRICT").is_some() {
            api().unwrap();
            restrict().unwrap();
        }
        let marker = fs::read(dir.join("marker")).is_ok();
        let socket = std::net::TcpListener::bind("127.0.0.1:0").is_ok();
        // Try creating a process even if there isn't a shell to execute.
        // SAFETY: the child only calls _exit.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: `_exit` is async-signal-safe and doesn't return.
            unsafe { libc::_exit(0) }
        }
        if pid > 0 {
            // SAFETY: waits for our own child; a null status is allowed.
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
        }
        let write = fs::write(dir.join("created"), b"probe").is_ok();
        let settings = fs::read(dir.join("settings.json")).is_ok();
        let allowed = [marker, socket, pid > 0, write, settings];
        println!("allowed: {allowed:?}");
        std::process::exit(if allowed == [false; 5] {
            0
        } else if allowed == [true; 5] {
            42
        } else {
            1
        });
    }

    #[test]
    #[ignore = "needs bubblewrap and unprivileged user namespaces"]
    fn decoder_cant_reach_files_sockets_or_other_processes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("marker"), b"marker").unwrap();
        fs::write(dir.path().join("settings.json"), b"fake settings").unwrap();
        for restricted in [false, true] {
            let mut cmd = if restricted {
                let mut cmd = command().unwrap();
                cmd.arg("--setenv").arg("RLEX_PROBE").arg(dir.path()).args([
                    "--setenv",
                    "RLEX_RESTRICT",
                    "1",
                    "--remount-ro",
                    "/",
                    "/rlex",
                ]);
                cmd
            } else {
                let mut cmd = Command::new(std::env::current_exe().unwrap());
                cmd.env_clear().env("RLEX_PROBE", dir.path());
                cmd
            };
            let status = cmd
                .args(["--exact", "linux::tests::probe", "--ignored", "--nocapture"])
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(if restricted { 0 } else { 42 }));
        }
    }
}
