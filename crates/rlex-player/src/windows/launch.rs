//! Windows decoder launching and the AppContainer boundary.

use std::ffi::c_void;
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::fs::File;
use std::io;
use std::os::windows::{
    io::{AsRawHandle, OwnedHandle},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::Once;
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(test)]
use std::time::{Duration, Instant};

use super::audio::{Audio, audio_pipe, play_audio};
#[cfg(test)]
use super::audio::{PipeEvent, ReadOutcome, read_chunk, wait_for_client};
#[cfg(test)]
use super::create_event;
use super::{Pipe, check, owned, pair, sid_string, wide};
use crate::remote::CAPACITY;
use anyhow::{Context as _, ensure};
use windows_sys::Win32::{
    Foundation::*,
    Security::{
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        *,
    },
    System::{Diagnostics::Debug::ReadProcessMemory, JobObjects::*, Memory::*, Threading::*},
};
#[cfg(test)]
use windows_sys::Win32::{Storage::FileSystem::*, System::Pipes::*};

pub(crate) struct Session {
    process: OwnedHandle,
    job: OwnedHandle,
    _sid: Sid,
    audio: Audio,
    audio_thread: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    pub(crate) fn running(&mut self) -> bool {
        // SAFETY: `process` is a live process handle.
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.audio.stop();
        // SAFETY: wait for the worker to go before deleting its profile.
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
            WaitForSingleObject(self.process.as_raw_handle(), 2000);
        }
        if let Some(thread) = self.audio_thread.take() {
            thread.join().ok();
        }
    }
}

pub(crate) struct Frame(OwnedHandle);
impl Frame {
    pub(crate) unsafe fn copy(&self, into: *mut u8, n: usize) -> bool {
        // Use a kernel copy. A compromised worker can write these bytes at
        // any time. Never create a Rust slice over them.
        // SAFETY: the caller says `into` holds `n` bytes. The view is checked, read by
        // the kernel and unmapped here.
        unsafe {
            let view = MapViewOfFile(self.0.as_raw_handle(), FILE_MAP_READ, 0, 0, n);
            if view.Value.is_null() {
                return false;
            }
            let ok = ReadProcessMemory(GetCurrentProcess(), view.Value, into.cast(), n, null_mut());
            UnmapViewOfFile(view);
            ok != 0
        }
    }
}

struct Sid(PSID, Vec<u16>);
impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: the SID and the profile name are ours, and are released once.
        unsafe {
            FreeSid(self.0);
            DeleteAppContainerProfile(self.1.as_ptr());
        }
    }
}
impl Sid {
    fn new() -> anyhow::Result<Self> {
        let name = wide(format!("Rlex.Video.{:032x}", rand::random::<u128>()));
        let mut sid = null_mut();
        // One throwaway profile. No capabilities, including network access.
        ensure!(
            // SAFETY: the names are NUL-terminated and live through the call, which writes `sid`.
            unsafe {
                CreateAppContainerProfile(
                    name.as_ptr(),
                    name.as_ptr(),
                    name.as_ptr(),
                    null(),
                    0,
                    &mut sid,
                )
            } == 0,
            "Windows couldn't create a decoder SID"
        );
        Ok(Self(sid, name))
    }

    fn string(&self) -> io::Result<String> {
        sid_string(self.0)
    }
}

/// Lets sandboxed apps read and run these files, as they can anything in Program Files.
/// Copying them for each video instead makes antivirus scan all 98 MB again every time.
fn share(files: &[PathBuf]) -> anyhow::Result<()> {
    let tool = PathBuf::from(std::env::var_os("SystemRoot").context("Missing Windows folder")?)
        .join("System32/icacls.exe");
    for file in files.iter().filter(|file| file.exists()) {
        // S-1-15-2-2 is ALL RESTRICTED APPLICATION PACKAGES.
        let result = Command::new(&tool)
            .creation_flags(CREATE_NO_WINDOW)
            .arg(file)
            .args(["/grant", "*S-1-15-2-2:RX"])
            .output()?;
        // Only an administrator can change Program Files, which already allows this.
        // If it's needed and missing, the worker can't start and nothing plays.
        if !result.status.success() {
            log::warn!("couldn't share {} with the video player", file.display());
        }
    }
    Ok(())
}

struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialised by `InitializeProcThreadAttributeList`, deleted once.
        unsafe { DeleteProcThreadAttributeList(self.0) }
    }
}

pub(crate) fn spawn() -> anyhow::Result<(Session, Pipe, Pipe, Frame, Audio)> {
    let (mut session, control, input, frame, audio, pipe_handle) = launch(None)?;
    let ctrl = audio.0.clone();
    session.audio_thread = Some(
        std::thread::Builder::new()
            .name("rlex-audio".into())
            .spawn(move || play_audio(pipe_handle, ctrl))?,
    );
    Ok((session, control, input, frame, audio))
}

struct ProbeEnv<'a> {
    dir: &'a Path,
    port: u16,
    other_pipe: &'a str,
    mode: &'a str,
}

fn launch(
    probe: Option<ProbeEnv<'_>>,
) -> anyhow::Result<(Session, Pipe, Pipe, Frame, Audio, OwnedHandle)> {
    let image = std::env::current_exe()?;
    static SHARED: Once = Once::new();
    SHARED.call_once(|| {
        let dll = |name| image.with_file_name(name);
        let sandbox = image.with_file_name("sandbox");
        let files = [
            image.clone(),
            dll("libmpv-2.dll"),
            dll("vcruntime140.dll"),
            sandbox.clone(),
            sandbox.join("vulkan-1.dll"),
        ];
        if let Err(err) = share(&files) {
            log::warn!("couldn't share Rlex with the video player: {err}");
        }
    });
    let system = std::env::var_os("SystemRoot").context("Missing Windows folder")?;
    let sid = Sid::new()?;
    let (audio_name, audio_server) = audio_pipe(&sid.string()?)?;
    let (control, commands) = pair().context("Connect decoder pipes")?;
    let (input, stream) = pair().context("Connect decoder pipes")?;
    // SAFETY: each successful creation transfers one owned handle. The
    // attribute list and everything it references outlive CreateProcessW.
    unsafe {
        let frame = Frame(owned(CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            null(),
            PAGE_READWRITE,
            0,
            CAPACITY as u32,
            null(),
        ))?);
        let handles = [
            commands.as_raw_handle(),
            stream.as_raw_handle(),
            frame.0.as_raw_handle(),
        ];
        for handle in handles {
            check(SetHandleInformation(
                handle,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ))?;
        }
        let job = owned(CreateJobObjectW(null(), null()))?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = 4usize << 30;
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        let jobs = [job.as_raw_handle()];
        let caps = SECURITY_CAPABILITIES {
            AppContainerSid: sid.0,
            ..Default::default()
        };
        // DEP, disable extension points, prohibit dynamic code and remote images.
        let mitigations = 1u64 | 1 << 32 | 1 << 36 | 1 << 52;
        let no_children = 1u32;
        let restricted = 1u32;
        fn value<T>(v: &T) -> (*const c_void, usize) {
            ((v as *const T).cast(), size_of_val(v))
        }
        let attributes = [
            (PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, value(&caps)),
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, value(&handles)),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, value(&jobs)),
            (PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, value(&mitigations)),
            (
                PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
                value(&no_children),
            ),
            (
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
                value(&restricted),
            ),
        ];
        let count = attributes.len() as u32;
        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
        ensure!(size > 0);
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let ptr = storage.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(ptr, count, 0, &mut size))?;
        let list = Attributes(ptr);
        for (attr, (data, len)) in attributes {
            check(UpdateProcThreadAttribute(
                list.0,
                0,
                attr as usize,
                data,
                len,
                null_mut(),
                null(),
            ))
            .with_context(|| format!("Process attribute {attr}"))?;
        }
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of_val(&startup) as u32;
        startup.lpAttributeList = list.0;
        let mut desktop = wide(r"WinSta0\Default");
        startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        let mut info = PROCESS_INFORMATION::default();
        let args = if cfg!(test) {
            "rlex.exe --exact remote::decode --ignored --nocapture"
        } else {
            "rlex.exe --decode"
        };
        let mut command = wide(args);
        let mut env = wide(format!(
            "RLEX_CHILD=1\0RLEX_CONTROL={}\0RLEX_INPUT={}\0RLEX_PIXELS={}\0RLEX_AUDIO_PIPE={audio_name}\0",
            handles[0] as usize, handles[1] as usize, handles[2] as usize,
        ));
        env.pop();
        if let Some(p) = probe {
            env.extend(wide(format!("RLEX_PORT={}", p.port)));
            env.extend(wide(format!("RLEX_PROBE_MODE={}", p.mode)));
            env.extend(wide(format!("RLEX_OTHER_PIPE={}", p.other_pipe)));
            env.extend(wide("RLEX_PROBE="));
            env.pop();
            env.extend(wide(p.dir));
        }
        env.extend(wide("SystemRoot="));
        env.pop();
        env.extend(wide(&system));
        for key in [
            "LOCALAPPDATA",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "APPDATA",
            "SystemDrive",
            "windir",
        ] {
            if let Some(val) = std::env::var_os(key) {
                env.extend(wide(format!("{key}=")));
                env.pop();
                env.extend(wide(val));
            }
        }
        env.push(0);
        check(CreateProcessW(
            wide(&image).as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT | DETACHED_PROCESS,
            env.as_ptr().cast(),
            wide(&system).as_ptr(),
            &startup.StartupInfo,
            &mut info,
        ))
        .context("Start AppContainer")?;
        drop(owned(info.hThread)?);
        let audio = Audio::new()?;
        let session = Session {
            process: owned(info.hProcess)?,
            job,
            _sid: sid,
            audio: audio.clone(),
            audio_thread: None,
        };
        check(SetHandleInformation(
            frame.0.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            0,
        ))?;
        Ok((session, control, input, frame, audio, audio_server))
    }
}

fn inherited(name: &str) -> anyhow::Result<OwnedHandle> {
    // SAFETY: these handles come from the launcher's explicit handle list.
    let raw = std::env::var(name)?.parse::<usize>()?;
    // SAFETY: the launcher passed this handle to this process to own.
    Ok(unsafe { owned(raw as HANDLE)? })
}

pub(crate) fn inside() -> anyhow::Result<(Pipe, Pipe)> {
    // Verify the token independently before reading any file bytes.
    // SAFETY: queries this process's own token into locals of the sizes given.
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = owned(token)?;
        let mut sandboxed = 0u32;
        let mut n = 0;
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenIsAppContainer,
            (&raw mut sandboxed).cast(),
            4,
            &mut n,
        ))?;
        ensure!(sandboxed == 1);
    }
    #[cfg(test)]
    if let Some(dir) = std::env::var_os("RLEX_PROBE") {
        use std::io::Write;
        let mode = std::env::var("RLEX_PROBE_MODE").unwrap_or_default();
        let mut pipe = File::from(inherited("RLEX_CONTROL")?);
        if mode == "backpressure" {
            let audio_name = std::env::var("RLEX_AUDIO_PIPE")?;
            let mut audio = open_pipe_for_mpv_write(&audio_name)?;
            // Write more than the 4 KiB pipe buffer; this must block until the parent reads.
            let payload = vec![0x5au8; 32 * 1024];
            let t0 = Instant::now();
            audio.write_all(&payload)?;
            let elapsed_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
            pipe.write_all(&elapsed_ms.to_le_bytes())?;
            std::process::exit(0);
        }
        let other = std::env::var("RLEX_OTHER_PIPE").unwrap_or_default();
        let audio = std::env::var("RLEX_AUDIO_PIPE").ok();
        let result = probe(
            Path::new(&dir),
            std::env::var("RLEX_PORT")?.parse()?,
            &other,
            audio.as_deref(),
        );
        pipe.write_all(&result.map(u8::from))?;
        std::process::exit(0);
    }
    Ok((
        inherited("RLEX_CONTROL")?.into(),
        inherited("RLEX_INPUT")?.into(),
    ))
}

pub(crate) fn pixels() -> anyhow::Result<*mut c_void> {
    let frame = inherited("RLEX_PIXELS")?;
    // SAFETY: a live mapping handle of `CAPACITY` bytes; the view is checked below.
    let view = unsafe { MapViewOfFile(frame.as_raw_handle(), FILE_MAP_WRITE, 0, 0, CAPACITY) };
    ensure!(!view.Value.is_null());
    Ok(view.Value)
}

/// Opens a named pipe with the exact Win32 flags UCRT `_wfopen(path, L"wb")` uses
/// (GENERIC_WRITE + CREATE_ALWAYS, without Rust's extra FileEndOfFileInfo truncation).
#[cfg(test)]
fn open_pipe_for_mpv_write(name: &str) -> io::Result<File> {
    // SAFETY: the name is NUL-terminated and lives through the call.
    let handle = unsafe {
        CreateFileW(
            wide(name).as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    // SAFETY: `handle` was just created and nothing else owns it.
    unsafe { owned(handle).map(File::from) }
}

#[cfg(test)]
fn probe(dir: &Path, port: u16, other_pipe: &str, audio_pipe_name: Option<&str>) -> [bool; 8] {
    use std::io::Write;
    let marker = fs::read(dir.join("marker")).is_ok();
    // Winsock initialization itself can be denied. Rust's socket wrapper
    // asserts that it succeeds, so check it first.
    use windows_sys::Win32::Networking::WinSock::{WSACleanup, WSADATA, WSAStartup};
    // SAFETY: `WSADATA` is writable for the whole call.
    let initialized = unsafe { WSAStartup(0x202, &mut WSADATA::default()) } == 0;
    let socket = initialized
        && std::net::TcpStream::connect_timeout(
            &([127, 0, 0, 1], port).into(),
            Duration::from_secs(2),
        )
        .is_ok();
    if initialized {
        // SAFETY: balances the successful `WSAStartup` above.
        unsafe {
            WSACleanup();
        }
    }
    let process = Command::new("cmd.exe")
        .args(["/c", "exit", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok();
    let write = fs::write(dir.join("created"), b"probe").is_ok();
    let settings = fs::read(dir.join("settings.json")).is_ok();
    let other = open_pipe_for_mpv_write(other_pipe).is_ok();
    let audio_read =
        audio_pipe_name.is_some_and(|name| File::options().read(true).open(name).is_ok());
    let audio_write = audio_pipe_name.is_some_and(|name| {
        open_pipe_for_mpv_write(name)
            .and_then(|mut f| f.write_all(b"pcm!"))
            .is_ok()
    });
    [
        marker,
        socket,
        process,
        write,
        settings,
        other,
        audio_read,
        audio_write,
    ]
}

#[cfg(test)]
#[test]
#[ignore = "needs Windows AppContainer"]
fn decoder_cant_reach_files_sockets_or_other_processes() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("marker"), b"marker").unwrap();
    fs::write(dir.path().join("settings.json"), b"fake settings").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let other_name = format!(r"\\.\pipe\rlex-other-{:032x}", rand::random::<u128>());
    // SAFETY: the name is NUL-terminated; the new handle is owned here.
    let _other_server = unsafe {
        owned(CreateNamedPipeW(
            wide(&other_name).as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            2,
            0,
            4096,
            0,
            null(),
        ))
        .unwrap()
    };
    let outside = probe(dir.path(), port, &other_name, None);
    println!("outside {outside:?}");
    assert_eq!(&outside[..6], &[true; 6]);
    // Recreate a fresh instance for the sandboxed child to try opening.
    drop(_other_server);
    // SAFETY: the name is NUL-terminated; the new handle is owned here.
    let _other_server = unsafe {
        owned(CreateNamedPipeW(
            wide(&other_name).as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            4096,
            0,
            null(),
        ))
        .unwrap()
    };
    let (session, mut pipe, _, _, _, audio_server) = launch(Some(ProbeEnv {
        dir: dir.path(),
        port,
        other_pipe: &other_name,
        mode: "containment",
    }))
    .unwrap();
    let ctrl = session.audio.0.clone();
    let audio_reader = std::thread::spawn(move || {
        let io_event = create_event(true).unwrap();
        if !matches!(
            wait_for_client(
                audio_server.as_raw_handle(),
                io_event.as_raw_handle(),
                &ctrl
            ),
            PipeEvent::Connected
        ) {
            return Vec::new();
        }
        let mut got = [0u8; 4];
        match read_chunk(
            audio_server.as_raw_handle(),
            io_event.as_raw_handle(),
            &ctrl,
            &mut got,
        ) {
            ReadOutcome::Data(n) => got[..n].to_vec(),
            _ => Vec::new(),
        }
    });
    assert_eq!(
        // SAFETY: a live process handle.
        unsafe { WaitForSingleObject(session.process.as_raw_handle(), 15000) },
        WAIT_OBJECT_0
    );
    let mut code = 0;
    // SAFETY: a live process handle, and `code` is writable.
    unsafe {
        GetExitCodeProcess(session.process.as_raw_handle(), &mut code);
    }
    assert_eq!(code, 0, "worker returned {code:#x}");
    let mut result = [0u8; 8];
    pipe.read_exact(&mut result).unwrap();
    println!("inside {result:?}");
    if result[7] == 0 {
        session.audio.stop();
    }
    let got_audio = audio_reader.join().unwrap();
    // Marker, socket, process, write, settings, other pipe, audio read: all denied.
    // Only writing to this worker's own audio pipe succeeds.
    assert_eq!(result, [0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(got_audio, b"pcm!");
}

#[cfg(test)]
#[test]
#[ignore = "needs Windows AppContainer"]
fn decoder_audio_pipe_blocks_when_full() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let (session, mut pipe, _, _, _, audio_server) = launch(Some(ProbeEnv {
        dir: dir.path(),
        port: 0,
        other_pipe: "",
        mode: "backpressure",
    }))
    .unwrap();
    let io_event = create_event(true).unwrap();
    let ctrl = session.audio.0.clone();
    let watch_ctrl = ctrl.clone();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        watch_ctrl.stop.store(true, Ordering::SeqCst);
        watch_ctrl.wake();
    });
    assert!(matches!(
        wait_for_client(
            audio_server.as_raw_handle(),
            io_event.as_raw_handle(),
            &ctrl
        ),
        PipeEvent::Connected
    ));
    // Hold the server without reading for 400 ms so the 4 KiB pipe fills and blocks the writer.
    std::thread::sleep(Duration::from_millis(400));
    let mut total = 0usize;
    let mut buf = [0u8; 4096];
    while total < 32 * 1024 {
        match read_chunk(
            audio_server.as_raw_handle(),
            io_event.as_raw_handle(),
            &ctrl,
            &mut buf,
        ) {
            ReadOutcome::Data(n) => total += n,
            _ => break,
        }
    }
    drop(watchdog);
    assert_eq!(total, 32 * 1024);
    assert_eq!(
        // SAFETY: a live process handle.
        unsafe { WaitForSingleObject(session.process.as_raw_handle(), 15000) },
        WAIT_OBJECT_0
    );
    let mut ms_bytes = [0u8; 4];
    pipe.read_exact(&mut ms_bytes).unwrap();
    let elapsed_ms = u32::from_le_bytes(ms_bytes);
    println!("backpressure write blocked for {elapsed_ms}ms");
    assert!(
        elapsed_ms >= 300,
        "expected pipe write to block while full, got {elapsed_ms}ms"
    );
}
