//! One capability-free AppContainer per video, with a one-process job.
//! It runs the installed Rlex and its two DLLs, which sandboxed apps may read
//! but not change, and can write to one bounded audio named pipe.
//! Never give it anything else in the installation or profile.

use std::ffi::{OsStr, c_void};
#[cfg(test)]
use std::fs;
use std::fs::File;
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{addr_of, null, null_mut};
use std::sync::{
    Arc, Once,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use super::remote::CAPACITY;
use anyhow::{Context as _, ensure};
use windows_sys::Win32::{
    Foundation::*,
    Media::Audio::{
        CALLBACK_EVENT, HWAVEOUT, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEHDR, WHDR_DONE, waveOutClose,
        waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        *,
    },
    Storage::FileSystem::*,
    System::{
        Diagnostics::Debug::ReadProcessMemory, IO::*, JobObjects::*, Memory::*, Pipes::*,
        Threading::*,
    },
};

pub(super) type Pipe = File;

// 48 kHz, stereo, signed 16-bit PCM = 192,000 bytes/s (192 bytes/ms).
const AUDIO_BYTES_PER_SEC: usize = 48_000 * 2 * 2;
const AUDIO_CHUNK: usize = 3_840; // 20 ms per waveOut buffer (4-byte aligned).
const AUDIO_BUFFERS: usize = 4; // 80 ms queued across 4 buffers to avoid gaps.
const AUDIO_PIPE_BUFFER: u32 = 4_096; // ~21 ms kernel pipe buffer for real-time pacing.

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

fn create_event(manual_reset: bool) -> io::Result<OwnedHandle> {
    // SAFETY: creates an unnamed event owned by this process.
    unsafe { owned(CreateEventW(null(), i32::from(manual_reset), 0, null())) }
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut raw = null_mut();
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated wide string freed with LocalFree.
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut raw))?;
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(raw, len));
        LocalFree(raw.cast());
        Ok(text)
    }
}

fn current_user_sid() -> io::Result<String> {
    // SAFETY: queries the current process token for its user SID.
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = owned(token)?;
        let mut needed = 0u32;
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ))?;
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        sid_string(user.User.Sid)
    }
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

/// Creates a bounded, one-way (worker -> parent) named pipe whose security
/// descriptor grants write access only to `sid` (at Low integrity for the
/// LPAC AppContainer) and full access to the current user.
fn audio_pipe(sid: &Sid) -> anyhow::Result<(String, OwnedHandle)> {
    let owner = current_user_sid().context("Query current user SID")?;
    let worker = sid.string().context("Format worker AppContainer SID")?;
    // 0x00120196 = FILE_GENERIC_WRITE (0x00120116) | FILE_READ_ATTRIBUTES (0x00000080).
    // Windows requires FILE_READ_ATTRIBUTES when a client opens a named pipe for writing,
    // while PIPE_ACCESS_INBOUND and omitting FILE_READ_DATA keep the pipe strictly write-only.
    let sddl = format!("D:P(A;;GA;;;{owner})(A;;0x00120196;;;{worker})S:(ML;;NW;;;LW)");
    let name = format!(r"\\.\pipe\rlex-audio-{:032x}", rand::random::<u128>());
    // SAFETY: SDDL is NUL-terminated; the allocated security descriptor is freed
    // immediately after CreateNamedPipeW copies it.
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(&sddl).as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        ))
        .context("Build audio pipe security descriptor")?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let pipe = owned(CreateNamedPipeW(
            wide(&name).as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            AUDIO_PIPE_BUFFER,
            0,
            &sa,
        ));
        LocalFree(sd);
        Ok((name, pipe.context("Create isolated audio pipe")?))
    }
}

struct AudioControl {
    stop: AtomicBool,
    paused: AtomicBool,
    reset: AtomicBool,
    event: OwnedHandle,
}

impl AudioControl {
    fn new() -> io::Result<Self> {
        Ok(Self {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            reset: AtomicBool::new(false),
            event: create_event(true)?,
        })
    }

    fn wake(&self) {
        // SAFETY: event is a live manual-reset Win32 event handle.
        unsafe {
            SetEvent(self.event.as_raw_handle());
        }
    }
}

#[derive(Clone)]
pub(super) struct Audio(Arc<AudioControl>);

impl Audio {
    pub(super) fn set_paused(&self, paused: bool) {
        self.0.paused.store(paused, Ordering::SeqCst);
        if paused {
            self.0.reset.store(true, Ordering::SeqCst);
        }
        self.0.wake();
    }

    pub(super) fn reset(&self) {
        self.0.reset.store(true, Ordering::SeqCst);
        self.0.wake();
    }

    fn stop(&self) {
        self.0.stop.store(true, Ordering::SeqCst);
        self.0.wake();
    }
}

struct Slot {
    data: Box<[u8; AUDIO_CHUNK]>,
    header: Box<WAVEHDR>,
    in_flight: bool,
}

impl Slot {
    fn new() -> Self {
        Self {
            data: Box::new([0u8; AUDIO_CHUNK]),
            header: Box::new(WAVEHDR::default()),
            in_flight: false,
        }
    }

    fn is_done(&self) -> bool {
        // SAFETY: WAVEHDR is packed; read dwFlags unaligned.
        unsafe { addr_of!(self.header.dwFlags).read_unaligned() & WHDR_DONE != 0 }
    }
}

fn reclaim_slots(device: HWAVEOUT, slots: &mut [Slot]) {
    for slot in slots.iter_mut() {
        if slot.in_flight && slot.is_done() {
            // SAFETY: header was prepared on `device` and WinMM has marked it done.
            unsafe {
                waveOutUnprepareHeader(device, slot.header.as_mut(), size_of::<WAVEHDR>() as u32);
            }
            slot.in_flight = false;
        }
    }
}

fn reset_device(device: HWAVEOUT, slots: &mut [Slot]) {
    // SAFETY: `device` is open and owned exclusively by this audio thread.
    unsafe {
        waveOutReset(device);
    }
    for slot in slots.iter_mut() {
        if slot.in_flight {
            // SAFETY: waveOutReset marks all pending buffers WHDR_DONE before returning.
            unsafe {
                waveOutUnprepareHeader(device, slot.header.as_mut(), size_of::<WAVEHDR>() as u32);
            }
            slot.in_flight = false;
        }
    }
}

fn cancel_io(pipe: HANDLE, ov: &OVERLAPPED) {
    // SAFETY: waits for cancellation to complete before the caller reuses or drops
    // the overlapped structure and its buffer.
    unsafe {
        CancelIoEx(pipe, ov);
        let mut ignored = 0u32;
        GetOverlappedResult(pipe, ov, &mut ignored, 1);
    }
}

fn drain_pipe(pipe: HANDLE, io_event: HANDLE) {
    let mut scratch = [0u8; 4096];
    let mut avail = 0u32;
    while unsafe { PeekNamedPipe(pipe, null_mut(), 0, null_mut(), &mut avail, null_mut()) } != 0
        && avail > 0
    {
        let to_read = (avail as usize).min(scratch.len()) as u32;
        let mut ov = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };
        let mut got = 0u32;
        unsafe {
            ResetEvent(io_event);
        }
        let ok = unsafe { ReadFile(pipe, scratch.as_mut_ptr(), to_read, &mut got, &mut ov) };
        if ok == 0 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
            if err == ERROR_IO_PENDING {
                if unsafe { GetOverlappedResult(pipe, &ov, &mut got, 1) } == 0 {
                    break;
                }
            } else {
                break;
            }
        }
        if got == 0 {
            break;
        }
    }
}

enum PipeEvent {
    Connected,
    Stopped,
    Failed,
}

fn wait_for_client(pipe: HANDLE, io_event: HANDLE, ctrl: &AudioControl) -> PipeEvent {
    let mut ov = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    unsafe {
        ResetEvent(io_event);
    }
    if unsafe { ConnectNamedPipe(pipe, &mut ov) } != 0 {
        return PipeEvent::Connected;
    }
    let err = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
    if err == ERROR_PIPE_CONNECTED || err == ERROR_NO_DATA {
        return PipeEvent::Connected;
    }
    if err != ERROR_IO_PENDING {
        return PipeEvent::Failed;
    }
    let handles = [ctrl.event.as_raw_handle(), io_event];
    loop {
        if ctrl.stop.load(Ordering::SeqCst) {
            cancel_io(pipe, &ov);
            return PipeEvent::Stopped;
        }
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        if wait == WAIT_OBJECT_0 {
            unsafe {
                ResetEvent(ctrl.event.as_raw_handle());
            }
            if ctrl.stop.load(Ordering::SeqCst) {
                cancel_io(pipe, &ov);
                return PipeEvent::Stopped;
            }
            continue;
        }
        if wait == WAIT_OBJECT_0 + 1 {
            let mut ignored = 0u32;
            if unsafe { GetOverlappedResult(pipe, &ov, &mut ignored, 0) } != 0 {
                return PipeEvent::Connected;
            }
            return PipeEvent::Failed;
        }
        cancel_io(pipe, &ov);
        return PipeEvent::Failed;
    }
}

enum ReadOutcome {
    Data(usize),
    Control,
    Disconnected,
}

fn read_chunk(pipe: HANDLE, io_event: HANDLE, ctrl: &AudioControl, buf: &mut [u8]) -> ReadOutcome {
    let mut ov = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    unsafe {
        ResetEvent(io_event);
    }
    let mut got = 0u32;
    if unsafe { ReadFile(pipe, buf.as_mut_ptr(), buf.len() as u32, &mut got, &mut ov) } != 0 {
        return if got == 0 {
            ReadOutcome::Disconnected
        } else {
            ReadOutcome::Data(got as usize)
        };
    }
    let err = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
    if err != ERROR_IO_PENDING {
        return ReadOutcome::Disconnected;
    }
    let handles = [ctrl.event.as_raw_handle(), io_event];
    let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
    if wait == WAIT_OBJECT_0 {
        cancel_io(pipe, &ov);
        return ReadOutcome::Control;
    }
    if wait == WAIT_OBJECT_0 + 1
        && unsafe { GetOverlappedResult(pipe, &ov, &mut got, 0) } != 0
        && got > 0
    {
        return ReadOutcome::Data(got as usize);
    }
    cancel_io(pipe, &ov);
    ReadOutcome::Disconnected
}

fn play_audio(pipe: OwnedHandle, ctrl: Arc<AudioControl>) {
    // Keep the audio pump responsive even under heavy software video rendering.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let Ok(io_event) = create_event(true) else {
        return;
    };
    let Ok(wave_event) = create_event(false) else {
        return;
    };
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: AUDIO_BYTES_PER_SEC as u32,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let mut device: HWAVEOUT = null_mut();
    let mut opened = unsafe {
        waveOutOpen(
            &mut device,
            u32::MAX,
            &format,
            wave_event.as_raw_handle() as usize,
            0,
            CALLBACK_EVENT,
        )
    } == 0;
    if !opened {
        log::warn!("Windows audio output is unavailable; continuing without sound");
    }
    let mut slots: Vec<Slot> = (0..AUDIO_BUFFERS).map(|_| Slot::new()).collect();
    let mut pending = [0u8; 4];
    let mut pending_len = 0usize;

    'connections: while !ctrl.stop.load(Ordering::SeqCst) {
        match wait_for_client(pipe.as_raw_handle(), io_event.as_raw_handle(), &ctrl) {
            PipeEvent::Connected => {}
            PipeEvent::Stopped | PipeEvent::Failed => break 'connections,
        }
        let mut received_any = false;
        let mut was_paused = false;
        let mut paced_at = Instant::now();
        let mut paced_bytes = 0usize;

        'stream: loop {
            unsafe {
                ResetEvent(ctrl.event.as_raw_handle());
            }
            if ctrl.stop.load(Ordering::SeqCst) {
                break 'connections;
            }
            let paused = ctrl.paused.load(Ordering::SeqCst);
            let reset = ctrl.reset.swap(false, Ordering::SeqCst) || (paused && !was_paused);
            was_paused = paused;
            if reset {
                if opened {
                    reset_device(device, &mut slots);
                }
                drain_pipe(pipe.as_raw_handle(), io_event.as_raw_handle());
                pending_len = 0;
                paced_at = Instant::now();
                paced_bytes = 0;
            }
            if paused {
                let handles = [ctrl.event.as_raw_handle()];
                unsafe {
                    WaitForMultipleObjects(1, handles.as_ptr(), 0, INFINITE);
                }
                continue 'stream;
            }

            if !opened {
                let mut discard = [0u8; AUDIO_CHUNK];
                match read_chunk(
                    pipe.as_raw_handle(),
                    io_event.as_raw_handle(),
                    &ctrl,
                    &mut discard,
                ) {
                    ReadOutcome::Data(n) => {
                        received_any = true;
                        paced_bytes += n;
                        let target = Duration::from_secs_f64(
                            paced_bytes as f64 / AUDIO_BYTES_PER_SEC as f64,
                        );
                        if let Some(wait) = target.checked_sub(paced_at.elapsed()) {
                            let ms = wait.as_millis().min(50) as u32;
                            let handles = [ctrl.event.as_raw_handle()];
                            unsafe {
                                WaitForMultipleObjects(1, handles.as_ptr(), 0, ms);
                            }
                        }
                    }
                    ReadOutcome::Control => continue 'stream,
                    ReadOutcome::Disconnected => break 'stream,
                }
                continue 'stream;
            }

            reclaim_slots(device, &mut slots);
            let Some(slot_idx) = slots.iter().position(|s| !s.in_flight) else {
                let handles = [ctrl.event.as_raw_handle(), wave_event.as_raw_handle()];
                unsafe {
                    WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
                }
                continue 'stream;
            };

            let slot = &mut slots[slot_idx];
            slot.data[..pending_len].copy_from_slice(&pending[..pending_len]);
            let mut filled = pending_len;
            pending_len = 0;
            let mut disconnected = false;
            let mut interrupted = false;

            while filled < AUDIO_CHUNK {
                match read_chunk(
                    pipe.as_raw_handle(),
                    io_event.as_raw_handle(),
                    &ctrl,
                    &mut slot.data[filled..AUDIO_CHUNK],
                ) {
                    ReadOutcome::Data(n) => {
                        received_any = true;
                        filled += n;
                    }
                    ReadOutcome::Control => {
                        interrupted = true;
                        break;
                    }
                    ReadOutcome::Disconnected => {
                        disconnected = true;
                        break;
                    }
                }
            }

            if interrupted {
                continue 'stream;
            }

            let aligned = filled & !3;
            let rem = filled - aligned;
            if rem > 0 {
                pending[..rem].copy_from_slice(&slot.data[aligned..filled]);
                pending_len = rem;
            }
            if aligned > 0 {
                *slot.header = WAVEHDR {
                    lpData: slot.data.as_mut_ptr().cast(),
                    dwBufferLength: aligned as u32,
                    ..Default::default()
                };
                let ok = unsafe {
                    waveOutPrepareHeader(device, slot.header.as_mut(), size_of::<WAVEHDR>() as u32)
                        == 0
                        && waveOutWrite(device, slot.header.as_mut(), size_of::<WAVEHDR>() as u32)
                            == 0
                };
                if ok {
                    slot.in_flight = true;
                } else {
                    log::warn!("Windows audio output rejected PCM; continuing without sound");
                    reset_device(device, &mut slots);
                    unsafe {
                        waveOutClose(device);
                    }
                    opened = false;
                    paced_at = Instant::now();
                    paced_bytes = 0;
                }
            }

            if disconnected {
                break 'stream;
            }
        }

        unsafe {
            DisconnectNamedPipe(pipe.as_raw_handle());
        }
        // Prevent a hostile worker from spinning the audio thread with empty connects.
        if !received_any && !ctrl.stop.load(Ordering::SeqCst) {
            let handles = [ctrl.event.as_raw_handle()];
            unsafe {
                WaitForMultipleObjects(1, handles.as_ptr(), 0, 5);
            }
        }
    }

    if opened {
        reset_device(device, &mut slots);
        unsafe {
            waveOutClose(device);
        }
    }
    unsafe {
        DisconnectNamedPipe(pipe.as_raw_handle());
    }
}

pub(super) struct Session {
    process: OwnedHandle,
    job: OwnedHandle,
    _sid: Sid,
    audio: Audio,
    audio_thread: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    pub(super) fn running(&mut self) -> bool {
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
            let _ = thread.join();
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
        unsafe { DeleteProcThreadAttributeList(self.0) }
    }
}

pub(super) fn spawn() -> anyhow::Result<(Session, Pipe, Pipe, Frame, Audio)> {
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
        let files = [image.clone(), dll("libmpv-2.dll"), dll("vcruntime140.dll")];
        if let Err(err) = share(&files) {
            log::warn!("couldn't share Rlex with the video player: {err}");
        }
    });
    let system = std::env::var_os("SystemRoot").context("Missing Windows folder")?;
    let sid = Sid::new()?;
    let (audio_name, audio_server) = audio_pipe(&sid)?;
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
            "rlex.exe --exact player::remote::decode --ignored --nocapture"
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
        let audio = Audio(Arc::new(AudioControl::new()?));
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
    Ok(unsafe { owned(raw as HANDLE)? })
}

pub(super) fn inside() -> anyhow::Result<(Pipe, Pipe)> {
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

pub(super) fn pixels() -> anyhow::Result<*mut c_void> {
    let frame = inherited("RLEX_PIXELS")?;
    let view = unsafe { MapViewOfFile(frame.as_raw_handle(), FILE_MAP_WRITE, 0, 0, CAPACITY) };
    ensure!(!view.Value.is_null());
    Ok(view.Value)
}

/// Opens a named pipe with the exact Win32 flags UCRT `_wfopen(path, L"wb")` uses
/// (GENERIC_WRITE + CREATE_ALWAYS, without Rust's extra FileEndOfFileInfo truncation).
#[cfg(test)]
fn open_pipe_for_mpv_write(name: &str) -> io::Result<File> {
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
    unsafe { owned(handle).map(File::from) }
}

#[cfg(test)]
fn probe(dir: &Path, port: u16, other_pipe: &str, audio_pipe_name: Option<&str>) -> [bool; 8] {
    use std::io::Write;
    let marker = fs::read(dir.join("marker")).is_ok();
    // Winsock initialization itself can be denied. Rust's socket wrapper
    // asserts that it succeeds, so check it first.
    use windows_sys::Win32::Networking::WinSock::{WSACleanup, WSADATA, WSAStartup};
    let initialized = unsafe { WSAStartup(0x202, &mut WSADATA::default()) } == 0;
    let socket = initialized
        && std::net::TcpStream::connect_timeout(
            &([127, 0, 0, 1], port).into(),
            Duration::from_secs(2),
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
        unsafe { WaitForSingleObject(session.process.as_raw_handle(), 15000) },
        WAIT_OBJECT_0
    );
    let mut code = 0;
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
