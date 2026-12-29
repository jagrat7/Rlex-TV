//! One capability-free AppContainer per video, with a one-process job.
//! Give its SID read and execute access only to temporary copies of Rlex
//! and the two DLLs. Never change permissions on the installation or profile.

use std::ffi::{OsStr, c_void};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::CommandExt,
};
use std::path::Path;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use super::remote::CAPACITY;
use anyhow::{Context as _, ensure};
use windows_sys::Win32::{
    Foundation::*,
    Media::Audio::{
        CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEHDR, WHDR_DONE, waveOutClose,
        waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
    },
    Security::{
        Authorization::ConvertSidToStringSidW,
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        *,
    },
    Storage::FileSystem::*,
    System::{
        Diagnostics::Debug::ReadProcessMemory, JobObjects::*, Memory::*, Pipes::*, Threading::*,
    },
};

pub(super) type Pipe = File;

static DIAG: OnceLock<(Instant, Mutex<File>)> = OnceLock::new();

pub(super) fn diag(msg: &str) {
    let Some((t0, file)) = DIAG.get() else {
        return;
    };
    if let Ok(mut file) = file.lock() {
        let _ = writeln!(file, "+{:6}ms {msg}", t0.elapsed().as_millis());
    }
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// SAFETY: callers transfer ownership of a newly created kernel handle.
unsafe fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn pair() -> io::Result<(Pipe, Pipe)> {
    let name = format!(r"\\.\pipe\rlex-{:032x}", rand::random::<u128>());
    // SAFETY: the name is terminated, and there is one local instance.
    // Only the client end goes to the worker. Both ends are open before
    // the decoder starts, so it doesn't need permission to open pipes.
    let server = unsafe {
        owned(CreateNamedPipeW(
            wide(&name).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            null(),
        ))?
    };
    let client = File::options().read(true).write(true).open(name)?;
    Ok((server.into(), client))
}

pub(super) struct Session {
    process: OwnedHandle,
    job: OwnedHandle,
    _files: tempfile::TempDir,
    _sid: Sid,
    audio_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _audio: Option<std::thread::JoinHandle<()>>,
}

fn shared_read(path: &Path) -> io::Result<File> {
    let handle = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    unsafe { owned(handle).map(File::from) }
}

fn play_audio(path: std::path::PathBuf, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 192_000,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let mut device: HWAVEOUT = std::ptr::null_mut();
    let opened = unsafe { waveOutOpen(&mut device, u32::MAX, &format, 0, 0, CALLBACK_NULL) } == 0;
    if !opened {
        log::warn!("Windows audio output is unavailable; continuing without sound");
    }
    let mut bytes = vec![0u8; 38_400];
    let mut input = loop {
        if let Ok(file) = shared_read(&path) {
            break file;
        }
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let mut offset = 0u64;
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let _ = input.seek(SeekFrom::Start(offset));
        let mut used = 0;
        while used < bytes.len() {
            match input.read(&mut bytes[used..]) {
                Ok(0) => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    break;
                }
                Ok(n) => used += n,
                Err(err) => {
                    log::debug!("audio pipe stopped: {err}");
                    used = 0;
                    break;
                }
            }
        }
        if used == 0 {
            continue;
        }
        offset += used as u64;
        if !opened {
            continue;
        }
        let mut header = WAVEHDR {
            lpData: bytes.as_mut_ptr().cast(),
            dwBufferLength: used as u32,
            ..Default::default()
        };
        let ok = unsafe {
            waveOutPrepareHeader(device, &mut header, size_of::<WAVEHDR>() as u32) == 0
                && waveOutWrite(device, &mut header, size_of::<WAVEHDR>() as u32) == 0
        };
        if !ok {
            log::warn!("Windows audio output rejected PCM; continuing without sound");
            unsafe {
                waveOutReset(device);
            }
            break;
        }
        loop {
            let flags = unsafe { std::ptr::addr_of!(header.dwFlags).read_unaligned() };
            if flags & WHDR_DONE != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        unsafe {
            waveOutUnprepareHeader(device, &mut header, size_of::<WAVEHDR>() as u32);
        }
    }
    if opened {
        unsafe {
            waveOutClose(device);
        }
    }
}
impl Session {
    pub(super) fn running(&mut self) -> bool {
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: wait for the image to be released before removing the copies.
        self.audio_stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
            WaitForSingleObject(self.process.as_raw_handle(), 2000);
        }
    }
}

pub(super) struct Frame(OwnedHandle);
impl Frame {
    pub(super) unsafe fn copy(&self, into: *mut u8, n: usize) -> bool {
        // Use a kernel copy. A compromised worker can write these bytes at
        // any time. Never create a Rust slice over them.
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
    fn grant(&self, dir: &std::path::Path) -> anyhow::Result<()> {
        let mut raw = null_mut();
        // SAFETY: the system returns a terminated ASCII SID string.
        let sid = unsafe {
            check(ConvertSidToStringSidW(self.0, &mut raw))?;
            let mut len = 0;
            while *raw.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(raw, len));
            LocalFree(raw.cast());
            text
        };
        let tool = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").context("Missing Windows folder")?,
        )
        .join("System32/icacls.exe");
        let result = Command::new(tool)
            .creation_flags(CREATE_NO_WINDOW)
            .arg(dir)
            .arg("/grant")
            .arg(format!("*{sid}:(OI)(CI)RX"))
            .arg("/T")
            .output()?;
        ensure!(
            result.status.success(),
            "Couldn't let the video player read its files"
        );
        Ok(())
    }
    fn grant_audio(&self, file: &std::path::Path) -> anyhow::Result<()> {
        let mut raw = null_mut();
        let sid = unsafe {
            check(ConvertSidToStringSidW(self.0, &mut raw))?;
            let mut len = 0;
            while *raw.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(raw, len));
            LocalFree(raw.cast());
            text
        };
        let tool = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").context("Missing Windows folder")?,
        )
        .join("System32/icacls.exe");
        let result = Command::new(tool)
            .creation_flags(CREATE_NO_WINDOW)
            .arg(file)
            .arg("/grant")
            .arg(format!("*{sid}:(M)"))
            .output()?;
        ensure!(
            result.status.success(),
            "Couldn't create the isolated audio channel"
        );
        Ok(())
    }
}

struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0) }
    }
}

pub(super) fn spawn() -> anyhow::Result<(Session, Pipe, Pipe, Frame)> {
    launch(None)
}

fn launch(probe: Option<(&Path, u16)>) -> anyhow::Result<(Session, Pipe, Pipe, Frame)> {
    let t0 = Instant::now();
    log::warn!("[parent +0ms] launch: start");
    let dir = tempfile::tempdir()?;
    let exe = std::env::current_exe()?;
    let image = dir.path().join("rlex.exe");
    fs::copy(&exe, &image)?;
    for dll in ["libmpv-2.dll", "vcruntime140.dll"] {
        let source = exe.with_file_name(dll);
        if source.exists() {
            fs::copy(source, dir.path().join(dll))?;
        }
    }
    log::warn!(
        "[parent +{}ms] launch: copied exe+dlls to {}",
        t0.elapsed().as_millis(),
        dir.path().display()
    );
    let audio_path = dir.path().join("audio.pcm");
    File::create(&audio_path)?;
    let sid = Sid::new()?;
    log::warn!(
        "[parent +{}ms] launch: Sid::new ok",
        t0.elapsed().as_millis()
    );
    sid.grant(dir.path())
        .context("Grant access to the decoder files")?;
    sid.grant_audio(&audio_path)
        .context("Grant access to the decoder audio channel")?;
    log::warn!(
        "[parent +{}ms] launch: icacls grants ok",
        t0.elapsed().as_millis()
    );
    let (control, commands) = pair().context("Connect decoder pipes")?;
    let (input, stream) = pair().context("Connect decoder pipes")?;
    let (diag_rx, diag_tx) = pair().context("Connect diag pipe")?;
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
            diag_tx.as_raw_handle(),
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
            "rlex.exe --exact player::remote::decode --ignored --nocapture"
        } else {
            "rlex.exe --decode"
        };
        let mut command = wide(args);
        let mut env = wide(format!(
            "RLEX_CHILD=1\0RLEX_CONTROL={}\0RLEX_INPUT={}\0RLEX_PIXELS={}\0RLEX_DIAG={}\0RLEX_AUDIO_FILE={}\0",
            handles[0] as usize,
            handles[1] as usize,
            handles[2] as usize,
            handles[3] as usize,
            audio_path.display()
        ));
        env.pop();
        if let Some(ao) = std::env::var_os("RLEX_DIAG_AO") {
            env.extend(wide("RLEX_DIAG_AO="));
            env.pop();
            env.extend(wide(ao));
        }
        if let Some((path, port)) = probe {
            env.extend(wide(format!("RLEX_PORT={port}")));
            env.extend(wide("RLEX_PROBE="));
            env.pop();
            env.extend(wide(path));
        }
        env.extend(wide("SystemRoot="));
        env.pop();
        env.extend(wide(
            std::env::var_os("SystemRoot").context("Missing Windows folder")?,
        ));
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
            wide(dir.path()).as_ptr(),
            &startup.StartupInfo,
            &mut info,
        ))
        .context("Start AppContainer")?;
        drop(diag_tx);
        log::warn!(
            "[parent +{}ms] launch: CreateProcessW ok pid={}",
            t0.elapsed().as_millis(),
            info.dwProcessId
        );
        std::thread::spawn(move || {
            let mut reader = BufReader::new(diag_rx);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                log::warn!(
                    "[worker @+{}ms] {}",
                    t0.elapsed().as_millis(),
                    line.trim_end()
                );
                line.clear();
            }
            log::warn!("[worker @+{}ms] diag pipe closed", t0.elapsed().as_millis());
        });
        drop(owned(info.hThread)?);
        let audio_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let session = Session {
            process: owned(info.hProcess)?,
            job,
            _files: dir,
            _sid: sid,
            audio_stop: audio_stop.clone(),
            _audio: Some(std::thread::spawn(move || {
                play_audio(audio_path, audio_stop)
            })),
        };
        check(SetHandleInformation(
            frame.0.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            0,
        ))?;
        Ok((session, control, input, frame))
    }
}

fn inherited(name: &str) -> anyhow::Result<OwnedHandle> {
    // SAFETY: these handles come from the launcher's explicit handle list.
    let raw = std::env::var(name)?.parse::<usize>()?;
    Ok(unsafe { owned(raw as HANDLE)? })
}

pub(super) fn inside() -> anyhow::Result<(Pipe, Pipe)> {
    if let Ok(diag_handle) = inherited("RLEX_DIAG") {
        let _ = DIAG.set((Instant::now(), Mutex::new(diag_handle.into())));
    }
    diag("inside: start");
    // Verify the token independently before reading any file bytes.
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
        let result = probe(Path::new(&dir), std::env::var("RLEX_PORT")?.parse()?);
        let mut pipe = File::from(inherited("RLEX_CONTROL")?);
        pipe.write_all(&result.map(u8::from))?;
        std::process::exit(0);
    }
    diag("inside: TokenIsAppContainer verified");
    Ok((
        inherited("RLEX_CONTROL")?.into(),
        inherited("RLEX_INPUT")?.into(),
    ))
}

pub(super) fn pixels() -> anyhow::Result<*mut c_void> {
    let frame = inherited("RLEX_PIXELS")?;
    let view = unsafe { MapViewOfFile(frame.as_raw_handle(), FILE_MAP_WRITE, 0, 0, CAPACITY) };
    ensure!(!view.Value.is_null());
    Ok(view.Value)
}

#[cfg(test)]
fn probe(dir: &Path, port: u16) -> [bool; 5] {
    let marker = fs::read(dir.join("marker")).is_ok();
    // Winsock initialization itself can be denied. Rust's socket wrapper
    // asserts that it succeeds, so check it first.
    use windows_sys::Win32::Networking::WinSock::{WSACleanup, WSADATA, WSAStartup};
    let initialized = unsafe { WSAStartup(0x202, &mut WSADATA::default()) } == 0;
    let socket = initialized
        && std::net::TcpStream::connect_timeout(
            &([127, 0, 0, 1], port).into(),
            std::time::Duration::from_secs(2),
        )
        .is_ok();
    if initialized {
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
    [marker, socket, process, write, settings]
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
    let outside = probe(dir.path(), port);
    println!("outside {outside:?}");
    assert_eq!(outside, [true; 5]);
    let (session, mut pipe, _, _) = launch(Some((dir.path(), port))).unwrap();
    let mut result = [0; 5];
    assert_eq!(
        unsafe { WaitForSingleObject(session.process.as_raw_handle(), 10000) },
        WAIT_OBJECT_0
    );
    let mut code = 0;
    unsafe {
        GetExitCodeProcess(session.process.as_raw_handle(), &mut code);
    }
    assert_eq!(code, 0, "worker returned {code:#x}");
    pipe.read_exact(&mut result).unwrap();
    println!("inside {result:?}");
    assert_eq!(result, [0; 5]);
}
