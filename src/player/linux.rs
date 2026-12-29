//! Bubblewrap gives the worker its own PID and network namespaces and a
//! read-only view of just the runtime, system fonts and executable. Once the
//! worker starts, seccomp allows only the calls needed for decoding.

use std::os::unix::process::CommandExt;
use std::process::Command;

pub(super) fn command() -> anyhow::Result<Command> {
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

pub(super) fn restrict() -> std::io::Result<()> {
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
            restrict().unwrap();
        }
        let marker = fs::read(dir.join("marker")).is_ok();
        let socket = std::net::TcpListener::bind("127.0.0.1:0").is_ok();
        // Try creating a process even if there isn't a shell to execute.
        // SAFETY: the child only calls _exit.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe { libc::_exit(0) }
        }
        if pid > 0 {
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
                .args([
                    "--exact",
                    "player::linux::tests::probe",
                    "--ignored",
                    "--nocapture",
                ])
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(if restricted { 0 } else { 42 }));
        }
    }
}
