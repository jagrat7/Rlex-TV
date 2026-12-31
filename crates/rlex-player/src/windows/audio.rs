//! Windows audio for an isolated decoder: one bounded named pipe, paced by
//! waveOut so a compromised worker cannot write anywhere else.

use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{addr_of, null_mut};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use super::{check, create_event, current_user_sid, owned, wide};
use anyhow::Context as _;
use windows_sys::Win32::{
    Foundation::*,
    Media::Audio::{
        CALLBACK_EVENT, HWAVEOUT, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEHDR, WHDR_DONE, waveOutClose,
        waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
    },
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        *,
    },
    Storage::FileSystem::*,
    System::{IO::*, Pipes::*, Threading::*},
};

// 48 kHz, stereo, signed 16-bit PCM = 192,000 bytes/s (192 bytes/ms).
const AUDIO_BYTES_PER_SEC: usize = 48_000 * 2 * 2;
const AUDIO_CHUNK: usize = 3_840; // 20 ms per waveOut buffer (4-byte aligned).
const AUDIO_BUFFERS: usize = 4; // 80 ms queued across 4 buffers to avoid gaps.
const AUDIO_PIPE_BUFFER: u32 = 4_096; // ~21 ms kernel pipe buffer for real-time pacing.

/// Creates a bounded, one-way (worker -> parent) named pipe whose security
/// descriptor grants write access only to `sid` (at Low integrity for the
/// LPAC AppContainer) and full access to the current user.
pub(super) fn audio_pipe(worker: &str) -> anyhow::Result<(String, OwnedHandle)> {
    let owner = current_user_sid().context("Query current user SID")?;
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

pub(super) struct AudioControl {
    pub(super) stop: AtomicBool,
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

    pub(super) fn wake(&self) {
        // SAFETY: event is a live manual-reset Win32 event handle.
        unsafe {
            SetEvent(self.event.as_raw_handle());
        }
    }
}

#[derive(Clone)]
pub(crate) struct Audio(pub(super) Arc<AudioControl>);

impl Audio {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self(Arc::new(AudioControl::new()?)))
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.0.paused.store(paused, Ordering::SeqCst);
        if paused {
            self.0.reset.store(true, Ordering::SeqCst);
        }
        self.0.wake();
    }

    pub(crate) fn reset(&self) {
        self.0.reset.store(true, Ordering::SeqCst);
        self.0.wake();
    }

    pub(super) fn stop(&self) {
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
    // SAFETY: a live pipe handle; only the byte count is written, to `avail`.
    while unsafe { PeekNamedPipe(pipe, null_mut(), 0, null_mut(), &mut avail, null_mut()) } != 0
        && avail > 0
    {
        let to_read = (avail as usize).min(scratch.len()) as u32;
        let mut ov = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };
        let mut got = 0u32;
        // SAFETY: a live event handle.
        unsafe {
            ResetEvent(io_event);
        }
        // SAFETY: `scratch` holds `to_read` bytes, and it and `ov` outlive the read,
        // which is waited for below.
        let ok = unsafe { ReadFile(pipe, scratch.as_mut_ptr(), to_read, &mut got, &mut ov) };
        if ok == 0 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
            if err == ERROR_IO_PENDING {
                // SAFETY: `ov` belongs to this operation and lives until it has finished.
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

pub(super) enum PipeEvent {
    Connected,
    Stopped,
    Failed,
}

pub(super) fn wait_for_client(pipe: HANDLE, io_event: HANDLE, ctrl: &AudioControl) -> PipeEvent {
    let mut ov = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    // SAFETY: a live event handle.
    unsafe {
        ResetEvent(io_event);
    }
    // SAFETY: `ov` lives until the connection completes or is cancelled.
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
        // SAFETY: every handle in `handles` is a live event for the whole wait.
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        if wait == WAIT_OBJECT_0 {
            // SAFETY: a live event handle.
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
            // SAFETY: `ov` belongs to this operation and lives until it has finished.
            if unsafe { GetOverlappedResult(pipe, &ov, &mut ignored, 0) } != 0 {
                return PipeEvent::Connected;
            }
            return PipeEvent::Failed;
        }
        cancel_io(pipe, &ov);
        return PipeEvent::Failed;
    }
}

pub(super) enum ReadOutcome {
    Data(usize),
    Control,
    Disconnected,
}

pub(super) fn read_chunk(
    pipe: HANDLE,
    io_event: HANDLE,
    ctrl: &AudioControl,
    buf: &mut [u8],
) -> ReadOutcome {
    let mut ov = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    // SAFETY: a live event handle.
    unsafe {
        ResetEvent(io_event);
    }
    let mut got = 0u32;
    // SAFETY: `buf` and `ov` outlive the read: a pending one is waited for or
    // cancelled before this returns.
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
    // SAFETY: every handle in `handles` is a live event for the whole wait.
    let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
    if wait == WAIT_OBJECT_0 {
        cancel_io(pipe, &ov);
        return ReadOutcome::Control;
    }
    if wait == WAIT_OBJECT_0 + 1
        // SAFETY: `ov` belongs to this operation and lives until it has finished.
        && unsafe { GetOverlappedResult(pipe, &ov, &mut got, 0) } != 0
        && got > 0
    {
        return ReadOutcome::Data(got as usize);
    }
    cancel_io(pipe, &ov);
    ReadOutcome::Disconnected
}

pub(super) fn play_audio(pipe: OwnedHandle, ctrl: Arc<AudioControl>) {
    // Keep the audio pump responsive even under heavy software video rendering.
    // SAFETY: raises the priority of this thread only.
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
    // SAFETY: `format` and the event outlive the call; `device` receives the handle.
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
            // SAFETY: a live event handle.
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
                // SAFETY: every handle in `handles` is a live event for the whole wait.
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
                            // SAFETY: every handle in `handles` is a live event for the whole wait.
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
                // SAFETY: every handle in `handles` is a live event for the whole wait.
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
                // SAFETY: the header points at `slot.data`, and both are boxed, so they stay
                // put until the buffer is unprepared.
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
                    // SAFETY: `device` is open, and every buffer on it was just reclaimed.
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

        // SAFETY: a live pipe handle that this thread owns.
        unsafe {
            DisconnectNamedPipe(pipe.as_raw_handle());
        }
        // Prevent a hostile worker from spinning the audio thread with empty connects.
        if !received_any && !ctrl.stop.load(Ordering::SeqCst) {
            let handles = [ctrl.event.as_raw_handle()];
            // SAFETY: every handle in `handles` is a live event for the whole wait.
            unsafe {
                WaitForMultipleObjects(1, handles.as_ptr(), 0, 5);
            }
        }
    }

    if opened {
        reset_device(device, &mut slots);
        // SAFETY: `device` is open, and every buffer on it was just reclaimed.
        unsafe {
            waveOutClose(device);
        }
    }
    // SAFETY: a live pipe handle that this thread owns.
    unsafe {
        DisconnectNamedPipe(pipe.as_raw_handle());
    }
}
