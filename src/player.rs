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

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use serde::{Deserialize, Serialize};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use linux as platform;
#[cfg(windows)]
#[path = "player/windows.rs"]
mod platform;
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

use crate::picture::{Hdr, Pictures};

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
    /// How its colours are coded, when that isn't as a screen shows them.
    pub hdr: Option<Hdr>,
    /// Set once: it played to the end, or why it couldn't play.
    pub ended: Option<Result<(), String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    Audio,
    Sub,
    #[serde(other)]
    Other,
}

/// An audio or subtitle track, as mpv lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: TrackKind,
    pub title: Option<String>,
    pub lang: Option<String>,
    #[serde(default)]
    pub selected: bool,
    /// Subtitles for only the parts in another language.
    #[serde(default)]
    pub forced: bool,
}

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
pub struct Player(Arc<Shared>);

static LIVE_PLAYERS: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// Waits, briefly, for mpv to shut down. Call it once the app is done: a
/// process that exits while mpv is decoding can crash in the video driver.
pub fn finish() {
    let (count, changed) = &LIVE_PLAYERS;
    let _ = changed.wait_timeout_while(count.lock().unwrap(), Duration::from_secs(2), |n| *n > 0);
}

struct Shared {
    pictures: Arc<Pictures>,
    status: Mutex<Status>,
    /// `None` once mpv has shut down (and in UI tests, which play nothing).
    mpv: Mutex<Option<Handle>>,
    commands: Option<std::sync::mpsc::SyncSender<Vec<String>>>,
    /// Quit must get through even if the command queue is full.
    closing: std::sync::atomic::AtomicBool,
    changed: Box<dyn Fn() + Send + Sync>,
    #[cfg(test)]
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
                closing: Default::default(),
                mpv: Mutex::new(Some(Handle(mpv))),
                changed: Box::new(changed),
                #[cfg(test)]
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
                    let _ = painter.join();
                    shared.mpv.lock().unwrap().take();
                    // SAFETY: the render context is freed, and nothing else holds the handle.
                    (api.terminate_destroy)({ mpv }.0);
                    *LIVE_PLAYERS.0.lock().unwrap() -= 1;
                    LIVE_PLAYERS.1.notify_all();
                }
            })?;
            let player = Self(shared);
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

    pub fn toggle_pause(&self) {
        self.command(&["cycle", "pause"]);
    }

    pub fn seek_to(&self, seconds: f64) {
        self.command(&["seek", &format!("{seconds:.2}"), "absolute+exact"]);
    }

    pub fn seek_by(&self, seconds: f64) {
        self.command(&["seek", &format!("{seconds:.2}"), "relative+exact"]);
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
        #[cfg(test)]
        self.0.sent.lock().unwrap().push(args.join(" "));
        if let Some(commands) = &self.0.commands {
            let _ = commands.try_send(args.iter().map(|s| s.to_string()).collect());
            return;
        }
        let mpv = self.0.mpv.lock().unwrap();
        let Some(handle) = *mpv else {
            return;
        };
        if let Ok(api) = api() {
            // SAFETY: the handle stays live while `mpv` is locked.
            unsafe { api.command(handle, 0, args) };
        }
    }

    #[cfg(test)]
    pub fn silent(status: Status) -> Self {
        Self(Arc::new(Shared {
            pictures: Arc::default(),
            status: Mutex::new(status),
            commands: None,
            closing: Default::default(),
            mpv: Mutex::new(None),
            changed: Box::new(|| {}),
            sent: Mutex::default(),
        }))
    }

    #[cfg(test)]
    pub fn sent(&self) -> Vec<String> {
        std::mem::take(&mut self.0.sent.lock().unwrap())
    }

    #[cfg(test)]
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
    fn paint(self: &Arc<Self>, api: &Api, render: Handle, _isolated: bool) {
        let draw = |[w, h]: [u32; 2], mut stride: usize, into: *mut u8, resized: bool| {
            // SAFETY: only this thread uses the render context.
            let fresh = unsafe { (api.render_update)(render.0) } & UPDATE_FRAME != 0;
            if !fresh && !resized {
                return false;
            }
            let mut wh = [w as c_int, h as c_int];
            let mut params = [
                Param(PARAM_SW_SIZE, wh.as_mut_ptr().cast()),
                Param(PARAM_SW_FORMAT, c"bgr0".as_ptr() as *mut c_void),
                Param(PARAM_SW_STRIDE, (&raw mut stride).cast()),
                Param(PARAM_SW_POINTER, into.cast()),
                Param(0, std::ptr::null_mut()),
            ];
            // SAFETY: `into` holds `stride * h` bytes, and every parameter
            // outlives the call. It returns when the picture should show.
            let code = unsafe { (api.render)(render.0, params.as_mut_ptr()) };
            if code < 0 {
                log::warn!("mpv couldn't draw: {}", api.error(code));
            }
            code >= 0
        };
        #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
        if _isolated {
            let _ = remote::draw(Player(self.clone()), draw);
            std::process::exit(1);
        }
        self.pictures.paint(draw);
        // SAFETY: the context's last use, before the mpv handle goes.
        unsafe { (api.render_free)(render.0) };
    }

    fn listen(&self, api: &Api, mpv: Handle) {
        let (mut seeking, mut buffering) = (true, false);
        // How the file codes brightness, its peak, and whether `AS_CODED` applies.
        let (mut coded, mut peak, mut as_coded) = (String::new(), None, false);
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
                    let message = unsafe { &*(event.data as *const LogMessage) };
                    let (prefix, text) = unsafe { (string(message.prefix), string(message.text)) };
                    log::warn!("mpv {prefix}: {}", text.trim_end());
                }
                // Not `video-out-params`: mpv 0.37 doesn't update it for this.
                EVENT_COMMAND_REPLY if event.userdata == FILTER_SET => as_coded = event.error >= 0,
                EVENT_SEEK => seeking = true,
                EVENT_PLAYBACK_RESTART => seeking = false,
                EVENT_END_FILE => {
                    let end = unsafe { &*(event.data as *const EndFile) };
                    match end.reason {
                        END_EOF => now.ended = Some(Ok(())),
                        END_ERROR => now.ended = Some(Err(reason(api, end.error))),
                        // Stopped by Rlex, or a playlist that led elsewhere.
                        _ => {}
                    }
                }
                EVENT_PROPERTY_CHANGE => {
                    let property = unsafe { &*(event.data as *const Property) };
                    let name = OBSERVED[event.userdata as usize].0;
                    // `None` while mpv has no value, such as before the file opens.
                    let number = || {
                        (property.format == FORMAT_DOUBLE)
                            .then(|| unsafe { *(property.data as *const f64) })
                    };
                    let flag = || {
                        (property.format == FORMAT_FLAG)
                            .then(|| unsafe { *(property.data as *const c_int) } != 0)
                    };
                    match name.to_bytes() {
                        b"time-pos" => now.position = number().unwrap_or(now.position),
                        b"duration" => now.duration = number().unwrap_or(now.duration),
                        b"volume" => now.volume = number().unwrap_or(now.volume),
                        b"pause" => now.paused = flag().unwrap_or(now.paused),
                        b"mute" => now.muted = flag().unwrap_or(now.muted),
                        b"paused-for-cache" => buffering = flag().unwrap_or(false),
                        b"video-params/sig-peak" => peak = number().or(peak),
                        b"video-params/gamma" if property.format == FORMAT_STRING => {
                            let was = Hdr::new(&coded, None).is_some();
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
                            let json = unsafe { string(*(property.data as *const *const c_char)) };
                            now.tracks = parse_tracks(&json);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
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

fn parse_tracks(json: &str) -> Vec<Track> {
    let mut tracks: Vec<Track> = serde_json::from_str(json).unwrap_or_else(|err| {
        log::warn!("mpv track list: {err}");
        Vec::new()
    });
    tracks.retain(|t| t.kind != TrackKind::Other);
    tracks
}

/// # Safety
/// `text` is null or a C string.
unsafe fn string(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

// What Rlex uses of mpv's client.h and render.h (client API 2.x, mpv 0.35 on).

const EVENT_SHUTDOWN: c_int = 1;
const EVENT_LOG_MESSAGE: c_int = 2;
const EVENT_COMMAND_REPLY: c_int = 5;
const EVENT_END_FILE: c_int = 7;
const EVENT_SEEK: c_int = 20;
const EVENT_PLAYBACK_RESTART: c_int = 21;
const EVENT_PROPERTY_CHANGE: c_int = 22;

const END_EOF: c_int = 0;
const END_ERROR: c_int = 4;

const ERROR_LOADING_FAILED: c_int = -13;
const ERROR_NOTHING_TO_PLAY: c_int = -16;
const ERROR_UNKNOWN_FORMAT: c_int = -17;

const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;

const PARAM_API_TYPE: c_int = 1;
const PARAM_SW_SIZE: c_int = 17;
const PARAM_SW_FORMAT: c_int = 18;
const PARAM_SW_STRIDE: c_int = 19;
const PARAM_SW_POINTER: c_int = 20;

/// Marks the reply to setting [`AS_CODED`]; other commands have 0.
const FILTER_SET: u64 = 1;

const UPDATE_FRAME: u64 = 1;

/// The properties [`Status`] follows; an event names one by its place here.
const OBSERVED: [(&CStr, c_int); 9] = [
    (c"time-pos", FORMAT_DOUBLE),
    (c"duration", FORMAT_DOUBLE),
    (c"volume", FORMAT_DOUBLE),
    (c"pause", FORMAT_FLAG),
    (c"mute", FORMAT_FLAG),
    (c"paused-for-cache", FORMAT_FLAG),
    (c"track-list", FORMAT_STRING),
    (c"video-params/sig-peak", FORMAT_DOUBLE),
    (c"video-params/gamma", FORMAT_STRING),
];

/// `mpv_event`.
#[repr(C)]
struct Event {
    id: c_int,
    error: c_int,
    userdata: u64,
    data: *mut c_void,
}

/// `mpv_event_property`.
#[repr(C)]
struct Property {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

/// The start of `mpv_event_end_file`.
#[repr(C)]
struct EndFile {
    reason: c_int,
    error: c_int,
}

/// The start of `mpv_event_log_message`.
#[repr(C)]
struct LogMessage {
    prefix: *const c_char,
    level: *const c_char,
    text: *const c_char,
}

/// `mpv_render_param`: a type and a pointer to its value.
#[repr(C)]
struct Param(c_int, *mut c_void);

type Mpv = *mut c_void;
type Render = *mut c_void;

macro_rules! functions {
    ($($field:ident = $symbol:literal: fn($($arg:ty),*) $(-> $out:ty)?;)*) => {
        struct Api {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $out)?,)*
            _library: libloading::Library,
        }

        impl Api {
            /// # Safety
            /// `library` is libmpv.
            unsafe fn load(library: libloading::Library) -> Result<Self, libloading::Error> {
                Ok(Self {
                    $($field: *unsafe { library.get(concat!($symbol, "\0").as_bytes()) }?,)*
                    _library: library,
                })
            }
        }
    };
}

functions! {
    create = "mpv_create": fn() -> Mpv;
    initialize = "mpv_initialize": fn(Mpv) -> c_int;
    terminate_destroy = "mpv_terminate_destroy": fn(Mpv);
    set_option_string = "mpv_set_option_string": fn(Mpv, *const c_char, *const c_char) -> c_int;
    request_log_messages = "mpv_request_log_messages": fn(Mpv, *const c_char) -> c_int;
    observe_property = "mpv_observe_property": fn(Mpv, u64, *const c_char, c_int) -> c_int;
    command_async = "mpv_command_async": fn(Mpv, u64, *mut *const c_char) -> c_int;
    wait_event = "mpv_wait_event": fn(Mpv, f64) -> *mut Event;
    get_property_string = "mpv_get_property_string": fn(Mpv, *const c_char) -> *mut c_char;
    free = "mpv_free": fn(*mut c_void);
    error_string = "mpv_error_string": fn(c_int) -> *const c_char;
    render_create = "mpv_render_context_create": fn(*mut Render, Mpv, *mut Param) -> c_int;
    render_set_update_callback = "mpv_render_context_set_update_callback":
        fn(Render, unsafe extern "C" fn(*mut c_void), *mut c_void);
    render_update = "mpv_render_context_update": fn(Render) -> u64;
    render = "mpv_render_context_render": fn(Render, *mut Param) -> c_int;
    render_free = "mpv_render_context_free": fn(Render);
}

impl Api {
    /// Queues a command. Its reply carries `id`.
    ///
    /// # Safety
    /// `mpv` hasn't been destroyed.
    unsafe fn command(&self, mpv: Handle, id: u64, args: &[&str]) {
        let args: Result<Vec<_>, _> = args.iter().map(|a| CString::new(*a)).collect();
        let Ok(args) = args else { return };
        let mut pointers: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: a null-terminated list of C strings, which mpv copies.
        unsafe { (self.command_async)(mpv.0, id, pointers.as_mut_ptr()) };
    }

    fn error(&self, code: c_int) -> String {
        // SAFETY: returns a static string for any code.
        unsafe { string((self.error_string)(code)) }
    }
}

/// libmpv, loaded the first time it's needed. A failure isn't kept, so
/// installing it is enough to play the next video.
fn api() -> anyhow::Result<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    let (path, missing) = if cfg!(windows) {
        // By its full path, so a file of that name elsewhere is never loaded.
        let exe = std::env::current_exe().context("can't find rlex.exe's folder")?;
        (
            exe.with_file_name("libmpv-2.dll"),
            "libmpv-2.dll is missing. It has to be in the same folder as rlex.exe.",
        )
    } else if cfg!(target_os = "macos") {
        // dyld doesn't look in Homebrew's folder on Apple Silicon.
        let homebrew = Path::new("/opt/homebrew/lib/libmpv.2.dylib");
        let path = if homebrew.exists() {
            homebrew.into()
        } else {
            "libmpv.2.dylib".into()
        };
        (path, "libmpv is missing. Install mpv.")
    } else {
        (
            "libmpv.so.2".into(),
            "libmpv is missing. Install mpv (Debian and Ubuntu: libmpv2).",
        )
    };
    // SAFETY: loads libmpv and looks up functions by their names in its headers.
    let api = unsafe { libloading::Library::new(&path).and_then(|library| Api::load(library)) }
        .map_err(|err| {
            log::error!("{}: {err}", path.display());
            anyhow!(missing)
        })?;
    Ok(API.get_or_init(|| api))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mpv_track_lists() {
        let tracks = parse_tracks(
            r#"[{"id":1,"type":"video","selected":true},
                {"id":1,"type":"audio","lang":"eng","selected":true,"codec":"ac3"},
                {"id":2,"type":"sub","title":"SDH","selected":false}]"#,
        );
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].kind, TrackKind::Audio);
        assert_eq!(tracks[0].lang.as_deref(), Some("eng"));
        assert!(tracks[0].selected);
        assert_eq!(tracks[1].title.as_deref(), Some("SDH"));
    }
}

#[cfg(test)]
mod live_tests {
    use std::io::{Read as _, Write as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    const CLIP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/test/clip.mkv");

    fn open(target: &str, start: Option<f64>) -> Player {
        open_with(target, start, None)
    }

    fn open_with(target: &str, start: Option<f64>, token: Option<&str>) -> Player {
        let launch = Launch {
            target: target.into(),
            token: token.map(String::from),
            start,
            volume: 100.0,
            muted: false,
        };
        Player::open(&launch, || {}).unwrap()
    }

    fn wait(player: &Player, what: &str, done: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = player.status();
            if done(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "waiting for {what}: {status:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_plays_seeks_and_switches_tracks() {
        check_controls(open(CLIP, Some(4.0)));
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    fn live_controls_on_another_computer() {
        check_controls(open_with(&serve_clip().0, Some(4.), Some("key")));
    }

    fn check_controls(player: Player) {
        let status = wait(&player, "the start", |s| !s.loading && s.duration > 0.0);
        assert!(status.position >= 3.9, "resumed at {}", status.position);
        assert!((status.duration - 12.0).abs() < 0.5);
        let titles: Vec<_> = status.tracks.iter().map(|t| (t.kind, t.id)).collect();
        assert_eq!(
            titles,
            [
                (TrackKind::Audio, 1),
                (TrackKind::Audio, 2),
                (TrackKind::Sub, 1)
            ]
        );

        player.toggle_pause();
        wait(&player, "the pause", |s| s.paused);
        player.seek_to(8.0);
        wait(&player, "the seek", |s| {
            !s.loading && (s.position - 8.0).abs() < 0.2
        });
        player.seek_by(-5.0);
        wait(&player, "the skip back", |s| {
            !s.loading && (s.position - 3.0).abs() < 0.2
        });

        let selected = |s: &Status, kind, id| {
            s.tracks
                .iter()
                .any(|t| t.kind == kind && t.id == id && t.selected)
        };
        player.select(TrackKind::Audio, Some(2));
        wait(&player, "the other audio", |s| {
            selected(s, TrackKind::Audio, 2)
        });
        player.select(TrackKind::Sub, Some(1));
        wait(&player, "subtitles", |s| selected(s, TrackKind::Sub, 1));
        player.select(TrackKind::Sub, None);
        wait(&player, "no subtitles", |s| !selected(s, TrackKind::Sub, 1));

        player.set_volume(40.0);
        player.set_muted(true);
        wait(&player, "the volume", |s| s.volume == 40.0 && s.muted);

        player.seek_to(11.0);
        player.toggle_pause();
        let status = wait(&player, "the end", |s| s.ended.is_some());
        assert_eq!(status.ended, Some(Ok(())));
        assert!(status.position > 11.0, "ended at {}", status.position);
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_streams_over_http() {
        for token in [None, Some("key")] {
            if token.is_some()
                && !cfg!(any(
                    windows,
                    all(target_os = "linux", target_arch = "x86_64")
                ))
            {
                let launch = Launch {
                    target: serve_clip().0,
                    token: Some("key".into()),
                    volume: 100.,
                    start: None,
                    muted: false,
                };
                assert!(Player::open(&launch, || {}).is_err());
                continue;
            }
            let player = open_with(&serve_clip().0, None, token);
            wait(&player, "the stream", |s| !s.loading && s.position > 0.5);
            player.seek_to(9.0);
            wait(&player, "the seek", |s| !s.loading && s.position >= 9.0);
        }
    }

    #[test]
    #[ignore = "needs libmpv"]
    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    fn live_another_computer_cant_send_mpv_elsewhere() {
        let (elsewhere, asked) = serve_clip();
        for answer in [
            format!("#EXTM3U\n{elsewhere}\n"),
            format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:12\n#EXTINF:12,\n{elsewhere}\n#EXT-X-ENDLIST\n"
            ),
            format!("# mpv EDL v0\n{elsewhere}\n"),
            format!("[playlist]\nFile1={elsewhere}\nNumberOfEntries=1\n"),
        ] {
            let (url, _) = serve(answer.clone().into(), None);
            let player = open_with(&url, None, Some("key"));
            let status = wait(&player, "the refusal", |s| s.ended.is_some());
            assert!(status.ended.unwrap().is_err(), "{answer}");
        }

        let (url, _) = serve(Vec::new(), Some(elsewhere));
        let player = open_with(&url, None, Some("key"));
        wait(&player, "the end", |s| s.ended.is_some() || !s.loading);
        assert!(matches!(player.status().ended, Some(Err(_))));
        assert_eq!(asked.load(Ordering::Relaxed), 0);
    }

    /// Played here and, over HTTP with a key, in a worker.
    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    fn live_leaves_hdr_for_the_gpu() {
        const HDR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/test/hdr.mkv");
        let hdr = wait(&open(HDR, None), "HDR", |s| s.hdr.is_some()).hdr;
        // What the clip says it was mastered on.
        assert!(hdr.is_some_and(|hdr| !hdr.hlg && (hdr.peak - 1000.0).abs() < 1.0));
        #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
        {
            let (url, _) = serve(std::fs::read(HDR).unwrap(), None);
            let player = open_with(&url, None, Some("key"));
            assert_eq!(wait(&player, "HDR", |s| s.hdr.is_some()).hdr, hdr);
        }
        let player = open(CLIP, None);
        let status = wait(&player, "SDR", |s| !s.loading && s.position > 0.5);
        assert_eq!(status.hdr, None);
    }

    #[test]
    #[ignore = "needs libmpv"]
    fn live_says_why_it_cant_play() {
        let player = open("http://127.0.0.1:9/nothing.mkv", None);
        let status = wait(&player, "the failure", |s| s.ended.is_some());
        assert!(
            status
                .ended
                .unwrap()
                .unwrap_err()
                .contains("couldn't be opened")
        );

        let player = open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"), None);
        let status = wait(&player, "the failure", |s| s.ended.is_some());
        assert!(status.ended.unwrap().is_err());
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    #[test]
    #[ignore = "needs libmpv and bubblewrap"]
    fn live_continues_after_a_broken_connection() {
        let (url, asked) = serve_inner(std::fs::read(CLIP).unwrap(), None, true);
        let player = open_with(&url, None, Some("key"));
        wait(&player, "playback after the drop", |s| s.position > 0.5);
        assert!(asked.load(Ordering::Relaxed) >= 2);
    }

    fn serve_clip() -> (String, Arc<AtomicUsize>) {
        serve(std::fs::read(CLIP).unwrap(), None)
    }

    /// Serves `clip`, or sends whoever asks to `elsewhere`, and counts them.
    fn serve(clip: Vec<u8>, elsewhere: Option<String>) -> (String, Arc<AtomicUsize>) {
        serve_inner(clip, elsewhere, false)
    }

    fn serve_inner(
        clip: Vec<u8>,
        elsewhere: Option<String>,
        interrupt: bool,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/clip.mkv", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, clip) = (stream.unwrap(), clip.clone());
                let first = count.fetch_add(1, Ordering::Relaxed) == 0;
                let elsewhere = elsewhere.clone();
                std::thread::spawn(move || {
                    let mut request = [0; 4096];
                    let n = stream.read(&mut request).unwrap_or(0);
                    if let Some(elsewhere) = elsewhere {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 302 Found\r\nLocation: {elsewhere}\r\n\
                             Content-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        return;
                    }
                    let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
                    let from: usize = request
                        .split("range: bytes=")
                        .nth(1)
                        .and_then(|r| r.split('-').next()?.parse().ok())
                        .unwrap_or(0);
                    let body = &clip[from.min(clip.len())..];
                    let _ = write!(
                        stream,
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\n\
                         Accept-Ranges: bytes\r\nContent-Range: bytes {from}-{}/{}\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n",
                        clip.len() - 1,
                        clip.len(),
                        body.len()
                    );
                    let body = if interrupt && first {
                        &body[..1024]
                    } else {
                        body
                    };
                    let _ = stream.write_all(body);
                });
            }
        });
        (url, asked)
    }
}
