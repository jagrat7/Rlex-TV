//! Plays video with libmpv. For linked videos it runs in a separate worker.
//! For local files and addon streams it runs here. It reads the file or
//! stream, decodes it and plays the sound, and draws each picture for the
//! interface to show ([`Pictures`]).
//!
//! libmpv is loaded when the first video plays, so Rlex starts without it.
//! Linux uses the system's; on Windows it ships next to `rlex.exe`.
//!
//! Each [`Player`] has two threads: one hears mpv's events and keeps
//! [`Status`] up to date, the other draws. Commands are queued to mpv, so
//! calling one never waits.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use serde::{Deserialize, Serialize};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use linux as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;
#[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
mod platform {
    pub type Pipe = ();
}
#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
mod remote;
#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
mod stream;
#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
pub use remote::worker;

mod canvas;
mod mpv;
pub mod picture;
#[cfg(test)]
mod tests;
mod video;

use crate::canvas::Canvas;
use crate::picture::{Hdr, Pictures, PixelFormat};
pub use crate::video::VideoInfo;
use mpv::*;

#[derive(Clone, Debug)]
pub struct Launch {
    /// A local path, or an `http(s)` URL.
    pub target: String,
    /// Lets this in at the target, when it's on another of the user's computers.
    pub token: Option<String>,
    /// Seconds to resume from.
    pub start: Option<f64>,
    /// 0–100.
    pub volume: f64,
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// Seconds into the video, and its length (0 when unknown).
    pub position: f64,
    pub duration: f64,
    pub paused: bool,
    /// Opening, seeking, or waiting for more of the stream.
    pub loading: bool,
    /// 0–100.
    pub volume: f64,
    pub muted: bool,
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub video: Option<VideoInfo>,
    /// How its colours are coded, when that isn't as a screen shows them.
    pub hdr: Option<Hdr>,
    /// The seek serial mpv last restarted playback for.
    pub settled: u64,
    /// Set once: it played to the end, or why it couldn't play.
    pub ended: Option<Result<(), String>>,
}

pub use rlex_core::tracks::{Track, TrackKind};

/// For a file on another computer, which may not be what it says it is: mpv
/// plays that one file as a video, or not at all. Without these, a playlist
/// named `.mkv` could ask mpv to open whatever it lists.
const ONLY_THE_VIDEO: [(&str, &str); 4] = [
    ("access-references", "no"),
    ("ordered-chapters", "no"),
    // What VIDEO_EXTENSIONS hold. HLS and the like fetch more files.
    (
        "demuxer-lavf-o",
        "format_whitelist=[matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,asf,mpegts,mpeg,flv,ogg]",
    ),
    // Fonts are files too, and a way in through the font reader.
    ("embeddedfonts", "no"),
];

/// Has mpv hand over an HDR picture's colours as they're coded, for the GPU to
/// convert ([`Hdr`]). mpv's own conversion here turns everything brighter than
/// 100 cd/m² white, and takes twice as long to draw a 4K picture.
const AS_CODED: &str = "format:gamma=bt.1886:primaries=bt.709";
/// How often to log how playback goes, at the debug level.
const REPORT_EVERY: Duration = Duration::from_secs(10);

/// One video, playing until it ends or this is dropped.
pub struct Player(Arc<Shared>, bool);

static LIVE_PLAYERS: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// Waits, briefly, for mpv to shut down. Call it once the app is done: a
/// process that exits while mpv is decoding can crash in the video driver.
pub fn finish() {
    let (count, changed) = &LIVE_PLAYERS;
    changed
        .wait_timeout_while(count.lock().unwrap(), Duration::from_secs(2), |n| *n > 0)
        .ok();
}

#[derive(Clone, Serialize, Deserialize)]
struct PlayerCommand {
    id: u64,
    args: Vec<String>,
}

struct Shared {
    pictures: Arc<Pictures>,
    status: Mutex<Status>,
    /// `None` once mpv has shut down (and in UI tests, which play nothing).
    mpv: Mutex<Option<Handle>>,
    commands: Option<std::sync::mpsc::SyncSender<PlayerCommand>>,
    seek_id: Mutex<u64>,
    /// Quit must get through even if the command queue is full.
    closing: std::sync::atomic::AtomicBool,
    changed: Box<dyn Fn() + Send + Sync>,
    #[cfg(any(test, feature = "test-support"))]
    sent: Mutex<Vec<String>>,
}

/// An `mpv_handle`, or an `mpv_render_context`.
#[derive(Clone, Copy)]
struct Handle(*mut c_void);
// SAFETY: libmpv's client and render functions may be called from any thread.
unsafe impl Send for Handle {}

impl Player {
    /// Starts playing `launch`. `changed` is called, on another thread, each
    /// time [`Self::status`] changes; the position counts once a second.
    pub fn open(
        launch: &Launch,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        if launch.token.is_some() {
            #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
            return remote::start(launch, changed);
            #[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
            bail!(
                "This build can't isolate the decoder. Playing from another computer is disabled."
            );
        }
        Self::open_mpv(launch, changed, None)
    }

    fn open_mpv(
        launch: &Launch,
        changed: impl Fn() + Send + Sync + 'static,
        input: Option<platform::Pipe>,
    ) -> anyhow::Result<Self> {
        let isolated = input.is_some();
        let local = !launch.target.contains("://");
        if local && !Path::new(&launch.target).exists() {
            bail!("{} no longer exists", launch.target);
        }
        let api = api()?;
        // SAFETY: the calls follow client.h: options, then initialize, then the
        // render context, which has to exist before a file loads.
        unsafe {
            let mpv = (api.create)();
            if mpv.is_null() {
                bail!("libmpv didn't start");
            }
            let fail = |err: anyhow::Error| {
                (api.terminate_destroy)(mpv);
                Err(err)
            };
            let start = launch.start.map(|s| format!("{s:.0}"));
            let silent = cfg!(test) || (!isolated && rune::is_headless());
            let audio_pipe = if isolated && cfg!(windows) && !silent {
                std::env::var("RLEX_AUDIO_PIPE").ok()
            } else {
                None
            };
            let use_pcm = isolated
                && ((cfg!(target_os = "linux") && Path::new("/audio").exists())
                    || (cfg!(windows) && audio_pipe.is_some()));
            let options = [
                ("vo", Some("libmpv")),
                // Decodes on the GPU where that's reliable, then copies back.
                (
                    "hwdec",
                    Some(if isolated { "no" } else { "auto-copy-safe" }),
                ),
                (
                    "ao",
                    if use_pcm {
                        Some("pcm")
                    } else {
                        (silent || isolated).then_some("null")
                    },
                ),
                (
                    "ao-pcm-file",
                    if use_pcm && cfg!(target_os = "linux") {
                        Some("/audio")
                    } else if use_pcm && cfg!(windows) {
                        audio_pipe.as_deref()
                    } else {
                        None
                    },
                ),
                ("ao-pcm-waveheader", use_pcm.then_some("no")),
                ("audio-format", isolated.then_some("s16")),
                ("audio-channels", isolated.then_some("stereo")),
                ("audio-samplerate", isolated.then_some("48000")),
                ("pause", (!isolated && rune::is_headless()).then_some("yes")),
                ("audio-client-name", Some("Rlex")),
                ("osd-level", Some("0")),
                ("ytdl", Some("no")),
                ("volume-max", Some("100")),
                ("volume", Some(&*format!("{:.0}", launch.volume))),
                ("mute", launch.muted.then_some("yes")),
                ("start", start.as_deref()),
            ];
            for (name, value) in options {
                let Some(value) = value else { continue };
                let (name_c, value_c) = (CString::new(name)?, CString::new(value)?);
                let code = (api.set_option_string)(mpv, name_c.as_ptr(), value_c.as_ptr());
                if code < 0 {
                    // The Windows DLL omits the YouTube hook entirely.
                    if isolated && name != "ytdl" {
                        return fail(anyhow!("unsupported worker option {name}"));
                    }
                    // An older or trimmed libmpv may lack one; it still plays.
                    log::warn!("mpv option {name}: {}", api.error(code));
                }
            }
            let (zimg_name, zimg_auto) = (CString::new("zimg-threads")?, CString::new("auto")?);
            let zimg = (api.set_option_string)(mpv, zimg_name.as_ptr(), zimg_auto.as_ptr());
            if zimg < 0 {
                for (name, value) in [("sws-fast", "yes"), ("sws-scaler", "fast-bilinear")] {
                    let (name_c, value_c) = (CString::new(name)?, CString::new(value)?);
                    let code = (api.set_option_string)(mpv, name_c.as_ptr(), value_c.as_ptr());
                    if code < 0 {
                        log::warn!("mpv option {name}: {}", api.error(code));
                    }
                }
            }
            for (name, value) in ONLY_THE_VIDEO.iter().filter(|_| isolated) {
                let (name_c, value_c) = (CString::new(*name)?, CString::new(*value)?);
                let code = (api.set_option_string)(mpv, name_c.as_ptr(), value_c.as_ptr());
                if code < 0 {
                    return fail(anyhow!(
                        "this libmpv is too old to play safely from another computer ({name}: {})",
                        api.error(code)
                    ));
                }
            }
            (api.request_log_messages)(mpv, c"warn".as_ptr());
            let code = (api.initialize)(mpv);
            if code < 0 {
                return fail(anyhow!("libmpv didn't start: {}", api.error(code)));
            }
            #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
            if let Some(pipe) = input {
                stream::register(api, mpv, pipe)?;
            }
            for (id, (name, format)) in OBSERVED.iter().enumerate() {
                (api.observe_property)(mpv, id as u64, name.as_ptr(), *format);
            }

            let mut render = std::ptr::null_mut();
            let mut params = [
                Param(PARAM_API_TYPE, c"sw".as_ptr() as *mut c_void),
                Param(0, std::ptr::null_mut()),
            ];
            let code = (api.render_create)(&mut render, mpv, params.as_mut_ptr());
            if code < 0 {
                return fail(anyhow!("libmpv can't draw here: {}", api.error(code)));
            }

            let shared = Arc::new(Shared {
                pictures: Arc::default(),
                status: Mutex::new(Status {
                    loading: true,
                    position: launch.start.unwrap_or_default(),
                    volume: launch.volume,
                    muted: launch.muted,
                    ..Status::default()
                }),
                commands: None,
                seek_id: Mutex::new(SEEK_ID_BASE),
                closing: Default::default(),
                mpv: Mutex::new(Some(Handle(mpv))),
                changed: Box::new(changed),
                #[cfg(any(test, feature = "test-support"))]
                sent: Mutex::default(),
            });
            (api.render_set_update_callback)(
                render,
                picture_due,
                Arc::as_ptr(&shared) as *mut c_void,
            );
            let (mpv, render) = (Handle(mpv), Handle(render));
            let painter = std::thread::Builder::new()
                .name("rlex-video".into())
                .spawn({
                    let shared = shared.clone();
                    move || shared.paint(api, render, isolated)
                })?;
            *LIVE_PLAYERS.0.lock().unwrap() += 1;
            std::thread::Builder::new().name("rlex-mpv".into()).spawn({
                let shared = shared.clone();
                move || {
                    shared.listen(api, mpv);
                    shared.pictures.stop();
                    painter.join().ok();
                    shared.mpv.lock().unwrap().take();
                    // SAFETY: the render context is freed, and nothing else holds the handle.
                    (api.terminate_destroy)({ mpv }.0);
                    *LIVE_PLAYERS.0.lock().unwrap() -= 1;
                    LIVE_PLAYERS.1.notify_all();
                }
            })?;
            let player = Self(shared, local);
            player.command(&["loadfile", &launch.target]);
            Ok(player)
        }
    }

    pub fn pictures(&self) -> &Arc<Pictures> {
        &self.0.pictures
    }

    pub fn status(&self) -> Status {
        self.0.status.lock().unwrap().clone()
    }

    pub fn is_local(&self) -> bool {
        self.1
    }

    pub fn toggle_pause(&self) {
        self.command(&["cycle", "pause"]);
    }

    /// Seeks exactly, answering the serial mpv's restart will settle when it
    /// accepted the command.
    pub fn seek_to(&self, seconds: f64) -> Option<u64> {
        self.seek_command(&["seek", &format!("{seconds:.2}"), "absolute+exact"])
    }

    /// Seeks to the nearest keyframe, for places where exactness costs a wait.
    pub fn seek_to_keyframes(&self, seconds: f64) -> Option<u64> {
        self.seek_command(&["seek", &format!("{seconds:.2}"), "absolute+keyframes"])
    }

    pub fn seek_by(&self, seconds: f64) -> Option<u64> {
        self.seek_command(&["seek", &format!("{seconds:.2}"), "relative+exact"])
    }

    pub fn set_volume(&self, volume: f64) {
        self.command(&["set", "volume", &format!("{volume:.0}")]);
    }

    pub fn set_muted(&self, muted: bool) {
        self.command(&["set", "mute", if muted { "yes" } else { "no" }]);
    }

    /// Moves subtitles above the controls, or back to the bottom.
    pub fn raise_subtitles(&self, raised: bool) {
        self.command(&["set", "sub-pos", if raised { "85" } else { "100" }]);
    }

    /// Switches to a track, or turns that kind off with `None`.
    pub fn select(&self, kind: TrackKind, id: Option<i64>) {
        let property = if kind == TrackKind::Audio {
            "aid"
        } else {
            "sid"
        };
        let id = id.map_or("no".to_string(), |id| id.to_string());
        self.command(&["set", property, &id]);
    }

    pub fn quit(&self) {
        if self.0.commands.is_some() {
            self.0
                .closing
                .store(true, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        self.command(&["quit"]);
    }

    fn command(&self, args: &[&str]) {
        let _ = self.send(args);
    }

    /// Queues a command the parent already numbered. Only the isolated worker
    /// uses this; public seeks take their own serials.
    fn command_with_id(&self, id: u64, args: &[&str]) {
        let mpv = self.0.mpv.lock().unwrap();
        let Some(handle) = *mpv else { return };
        if let Ok(api) = api() {
            // SAFETY: the handle stays live while `mpv` is locked.
            unsafe { api.command(handle, id, args) };
        }
    }

    fn seek_command(&self, args: &[&str]) -> Option<u64> {
        self.send(args)
    }

    /// Queues `args`, answering a serial only for a seek mpv or the worker
    /// accepted. The serial's lock makes remote sends atomic: a dropped one
    /// neither takes nor answers a number.
    fn send(&self, args: &[&str]) -> Option<u64> {
        #[cfg(any(test, feature = "test-support"))]
        self.0.sent.lock().unwrap().push(args.join(" "));
        let seek = matches!(args.first(), Some(&"seek"));
        if let Some(commands) = &self.0.commands {
            let mut next = self.0.seek_id.lock().unwrap();
            let id = seek.then_some(*next);
            let command = PlayerCommand {
                id: id.unwrap_or(0),
                args: args.iter().map(|s| s.to_string()).collect(),
            };
            if commands.try_send(command).is_err() {
                return None;
            }
            if id.is_some() {
                *next += 1;
            }
            return id;
        }
        let mpv = self.0.mpv.lock().unwrap();
        let Some(handle) = *mpv else {
            #[cfg(any(test, feature = "test-support"))]
            if seek {
                let mut next = self.0.seek_id.lock().unwrap();
                let id = *next;
                *next += 1;
                return Some(id);
            }
            return None;
        };
        let Ok(api) = api() else { return None };
        let mut next = self.0.seek_id.lock().unwrap();
        let id = seek.then_some(*next);
        // SAFETY: the handle stays live while `mpv` is locked.
        let code = unsafe { api.command(handle, id.unwrap_or(0), args) };
        if code < 0 {
            return None;
        }
        if id.is_some() {
            *next += 1;
        }
        id
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn silent(status: Status) -> Self {
        Self::silent_as(status, true)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn silent_as(status: Status, local: bool) -> Self {
        Self(
            Arc::new(Shared {
                pictures: Arc::default(),
                status: Mutex::new(status),
                commands: None,
                seek_id: Mutex::new(SEEK_ID_BASE),
                closing: Default::default(),
                mpv: Mutex::new(None),
                changed: Box::new(|| {}),
                sent: Mutex::default(),
            }),
            local,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sent(&self) -> Vec<String> {
        std::mem::take(&mut self.0.sent.lock().unwrap())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_status(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.0.status.lock().unwrap());
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.quit();
    }
}

impl Shared {
    fn paint(self: &Arc<Self>, api: &Api, render: Handle, isolated: bool) {
        let mut canvas = Canvas::default();
        let mut pixel_format = None;
        let mut draw = move |[w, h]: [u32; 2],
                             mut stride: usize,
                             into: *mut u8,
                             resized: bool|
              -> Option<PixelFormat> {
            // SAFETY: only this thread uses the render context.
            let fresh = unsafe { (api.render_update)(render.0) } & UPDATE_FRAME != 0;
            if !fresh && !resized {
                return None;
            }
            let mut wh = [w as c_int, h as c_int];
            let len = stride * h as usize;
            let memory = if isolated { into } else { canvas.memory(len) };
            let preferred = pixel_format.unwrap_or(PixelFormat::Rgb30);
            let order = match preferred {
                PixelFormat::Rgb30 => [
                    (PixelFormat::Rgb30, c"rgb30".as_ptr()),
                    (PixelFormat::Bgr0, c"bgr0".as_ptr()),
                ],
                PixelFormat::Bgr0 => [
                    (PixelFormat::Bgr0, c"bgr0".as_ptr()),
                    (PixelFormat::Rgb30, c"rgb30".as_ptr()),
                ],
            };
            let tries = if pixel_format.is_some() { 1 } else { 2 };
            for (format, name) in &order[..tries] {
                let mut params = [
                    Param(PARAM_SW_SIZE, wh.as_mut_ptr().cast()),
                    Param(PARAM_SW_FORMAT, (*name).cast::<c_void>() as *mut c_void),
                    Param(PARAM_SW_STRIDE, (&raw mut stride).cast()),
                    Param(PARAM_SW_POINTER, memory.cast()),
                    Param(0, std::ptr::null_mut()),
                ];
                // SAFETY: `memory` holds `stride * h` bytes, and every
                // parameter outlives the call. It returns when the picture
                // should show.
                let code = unsafe { (api.render)(render.0, params.as_mut_ptr()) };
                if code >= 0 {
                    pixel_format = Some(*format);
                    if !isolated {
                        // SAFETY: both pointers hold `len` bytes: the canvas by
                        // allocation and the GPU page by `Pictures`, and they
                        // can't overlap. One sequential copy keeps mpv's
                        // read-modify-write subtitle work out of write-combined memory.
                        unsafe { std::ptr::copy_nonoverlapping(memory, into, len) };
                    }
                    return Some(*format);
                }
                log::warn!("mpv couldn't draw: {}", api.error(code));
            }
            None
        };
        #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
        if isolated {
            remote::draw(Player(self.clone(), false), &mut draw).ok();
            std::process::exit(1);
        }
        self.pictures.paint(&mut draw);
        // SAFETY: the context's last use, before the mpv handle goes.
        unsafe { (api.render_free)(render.0) };
    }

    fn listen(&self, api: &Api, mpv: Handle) {
        let (mut seeking, mut buffering) = (true, false);
        // The last seek mpv accepted, and the one whose restart is still running.
        let (mut accepted, mut running) = (0, 0);
        // How the file codes brightness, its peak, and whether `AS_CODED` applies.
        let (mut coded, mut peak, mut as_coded) = (String::new(), None, false);
        let (mut video_width, mut video_height) = (0, 0);
        let mut video_codec = String::new();
        let mut video_hwdec = None;
        let mut report = Instant::now();
        loop {
            // SAFETY: only this thread waits for events. An event and what it
            // points at stay valid until the next wait.
            let event = unsafe { &*(api.wait_event)(mpv.0, -1.0) };
            let before = self.status.lock().unwrap().clone();
            let mut now = before.clone();
            match event.id {
                EVENT_SHUTDOWN => break,
                EVENT_LOG_MESSAGE => {
                    // SAFETY: this event's data is an `mpv_event_log_message`, whose
                    // strings are valid until the next wait.
                    let (prefix, text) = unsafe {
                        let message = &*(event.data as *const LogMessage);
                        (string(message.prefix), string(message.text))
                    };
                    log::warn!("mpv {prefix}: {}", text.trim_end());
                }
                // Not `video-out-params`: mpv 0.37 doesn't update it for this.
                EVENT_COMMAND_REPLY if event.userdata == FILTER_SET => as_coded = event.error >= 0,
                EVENT_COMMAND_REPLY if event.userdata >= SEEK_ID_BASE => {
                    accepted = event.userdata;
                }
                EVENT_SEEK => {
                    seeking = true;
                    running = accepted;
                }
                EVENT_PLAYBACK_RESTART => {
                    seeking = false;
                    now.settled = running;
                }
                EVENT_END_FILE => {
                    // SAFETY: this event's data is an `mpv_event_end_file`.
                    let end = unsafe { &*(event.data as *const EndFile) };
                    match end.reason {
                        END_EOF => now.ended = Some(Ok(())),
                        END_ERROR => now.ended = Some(Err(reason(api, end.error))),
                        // Stopped by Rlex, or a playlist that led elsewhere.
                        _ => {}
                    }
                }
                EVENT_PROPERTY_CHANGE => {
                    // SAFETY: this event's data is an `mpv_event_property`.
                    let property = unsafe { &*(event.data as *const Property) };
                    let name = OBSERVED[event.userdata as usize].0;
                    // `None` while mpv has no value, such as before the file opens.
                    let number = || {
                        (property.format == FORMAT_DOUBLE)
                            // SAFETY: a double property's data points at a double.
                            .then(|| unsafe { *(property.data as *const f64) })
                    };
                    let flag = || {
                        (property.format == FORMAT_FLAG)
                            // SAFETY: a flag property's data points at an int.
                            .then(|| unsafe { *(property.data as *const c_int) } != 0)
                    };
                    let integer = || {
                        (property.format == FORMAT_INT64)
                            // SAFETY: an integer property's data points at an i64.
                            .then(|| unsafe { *(property.data as *const i64) })
                    };
                    let text = || {
                        (property.format == FORMAT_STRING)
                            // SAFETY: a string property's data points at a C string.
                            .then(|| unsafe { string(*(property.data as *const *const c_char)) })
                    };
                    match name.to_bytes() {
                        b"time-pos" => now.position = number().unwrap_or(now.position),
                        b"duration" => now.duration = number().unwrap_or(now.duration),
                        b"volume" => now.volume = number().unwrap_or(now.volume),
                        b"pause" => now.paused = flag().unwrap_or(now.paused),
                        b"mute" => now.muted = flag().unwrap_or(now.muted),
                        b"paused-for-cache" => buffering = flag().unwrap_or(false),
                        b"video-params/sig-peak" => peak = number().or(peak),
                        b"video-params/w" => {
                            if let Some(width) = integer().and_then(|v| u32::try_from(v).ok()) {
                                video_width = width;
                            }
                        }
                        b"video-params/h" => {
                            if let Some(height) = integer().and_then(|v| u32::try_from(v).ok()) {
                                video_height = height;
                            }
                        }
                        b"video-format" => {
                            if let Some(codec) = text() {
                                video_codec = codec;
                            }
                        }
                        b"hwdec-current" => {
                            if let Some(hwdec) = text() {
                                video_hwdec = (hwdec != "no" && !hwdec.is_empty()).then_some(hwdec);
                            }
                        }
                        b"video-params/gamma" if property.format == FORMAT_STRING => {
                            let was = Hdr::new(&coded, None).is_some();
                            // SAFETY: a string property's data points at a C string.
                            coded = unsafe { string(*(property.data as *const *const c_char)) };
                            let is = Hdr::new(&coded, None).is_some();
                            if is != was {
                                let filter = if is { AS_CODED } else { "" };
                                // SAFETY: this thread destroys the handle, after this loop.
                                unsafe { api.command(mpv, FILTER_SET, &["vf", "set", filter]) };
                                as_coded = false;
                            }
                        }
                        b"track-list" if property.format == FORMAT_STRING => {
                            // SAFETY: a string property's data points at a C string.
                            let json = unsafe { string(*(property.data as *const *const c_char)) };
                            now.tracks = parse_tracks(&json);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            now.video = video_info(video_width, video_height, &video_codec, &video_hwdec);
            now.hdr = Hdr::new(&coded, peak).filter(|_| as_coded);
            if now.hdr != before.hdr {
                self.pictures.set_hdr(now.hdr);
            }
            if log::log_enabled!(log::Level::Debug) && report.elapsed() >= REPORT_EVERY {
                report = Instant::now();
                self.report(api, mpv);
            }
            now.loading = seeking || buffering;
            if now == before {
                continue;
            }
            let within_same_second = Status {
                position: before.position,
                ..now.clone()
            } == before
                && now.position.floor() == before.position.floor();
            *self.status.lock().unwrap() = now;
            if !within_same_second {
                (self.changed)();
            }
        }
    }
}

impl Shared {
    /// Says where pictures were lost, if they were: mpv skips those it can't
    /// decode or draw in time, and the window those it doesn't get to.
    fn report(&self, api: &Api, mpv: Handle) {
        let get = |name: &CStr| {
            // SAFETY: called on the thread that destroys the handle, before it does.
            unsafe {
                let value = (api.get_property_string)(mpv.0, name.as_ptr());
                let text = string(value);
                (api.free)(value.cast());
                text
            }
        };
        let (tally, size) = self.pictures.tally();
        log::debug!(
            "playback: {} {}x{} {} fps, {}, decoder {}; drawn at {}x{}: {}, not shown: {}, window drawn: {}; \
             since the start, late: {}, not decoded: {}",
            get(c"video-format"),
            get(c"video-params/w"),
            get(c"video-params/h"),
            get(c"container-fps"),
            get(c"video-params/gamma"),
            get(c"hwdec-current"),
            size[0],
            size[1],
            tally.drawn,
            tally.unseen,
            tally.window,
            get(c"frame-drop-count"),
            get(c"decoder-frame-drop-count"),
        );
    }
}

/// mpv has a picture ready. Called from mpv's threads, which mustn't wait.
unsafe extern "C" fn picture_due(shared: *mut c_void) {
    // SAFETY: the drawing thread holds the `Arc` until it frees the context.
    let shared = unsafe { &*(shared as *const Shared) };
    shared.pictures.due();
}

fn reason(api: &Api, code: c_int) -> String {
    match code {
        ERROR_LOADING_FAILED => "it couldn't be opened. The source may be offline.".into(),
        ERROR_NOTHING_TO_PLAY => "it has no picture or sound Rlex can play.".into(),
        ERROR_UNKNOWN_FORMAT => "it isn't a video Rlex can read.".into(),
        _ => api.error(code),
    }
}

fn video_info(width: u32, height: u32, codec: &str, hwdec: &Option<String>) -> Option<VideoInfo> {
    (width > 0 && height > 0).then(|| VideoInfo {
        width,
        height,
        codec: codec.into(),
        hwdec: hwdec.clone(),
    })
}

fn parse_tracks(json: &str) -> Vec<Track> {
    let mut tracks: Vec<Track> = serde_json::from_str(json).unwrap_or_else(|err| {
        log::warn!("mpv track list: {err}");
        Vec::new()
    });
    tracks.retain(|t| t.kind != TrackKind::Other);
    tracks
}
