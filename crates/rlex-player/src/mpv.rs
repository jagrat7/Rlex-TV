//! What Rlex uses of libmpv's C API, and loading it.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;

#[cfg(windows)]
use anyhow::Context as _;
use anyhow::anyhow;

use super::Handle;

// What Rlex uses of mpv's client.h and render.h (client API 2.x, mpv 0.35 on).

pub(crate) const EVENT_SHUTDOWN: c_int = 1;
pub(crate) const EVENT_LOG_MESSAGE: c_int = 2;
pub(crate) const EVENT_COMMAND_REPLY: c_int = 5;
pub(crate) const EVENT_END_FILE: c_int = 7;
pub(crate) const EVENT_SEEK: c_int = 20;
pub(crate) const EVENT_PLAYBACK_RESTART: c_int = 21;
pub(crate) const EVENT_PROPERTY_CHANGE: c_int = 22;

pub(crate) const END_EOF: c_int = 0;
pub(crate) const END_ERROR: c_int = 4;

pub(crate) const ERROR_LOADING_FAILED: c_int = -13;
pub(crate) const ERROR_NOTHING_TO_PLAY: c_int = -16;
pub(crate) const ERROR_UNKNOWN_FORMAT: c_int = -17;

pub(crate) const FORMAT_STRING: c_int = 1;
pub(crate) const FORMAT_FLAG: c_int = 3;
pub(crate) const FORMAT_INT64: c_int = 4;
pub(crate) const FORMAT_DOUBLE: c_int = 5;

pub(crate) const PARAM_API_TYPE: c_int = 1;
pub(crate) const PARAM_SW_SIZE: c_int = 17;
pub(crate) const PARAM_SW_FORMAT: c_int = 18;
pub(crate) const PARAM_SW_STRIDE: c_int = 19;
pub(crate) const PARAM_SW_POINTER: c_int = 20;
pub(crate) const PARAM_RENDERER: c_int = 23;

/// Client API 2.7 added `MPV_RENDER_PARAM_RENDERER` (`"gpu-next"` / `"gpu"`).
pub(crate) const CLIENT_API_2_7: u64 = (2 << 16) | 7;

/// Marks the reply to setting `AS_CODED`; other commands have 0.
pub(crate) const FILTER_SET: u64 = 1;
/// Seek command replies carry serials from here, clear of every other use.
pub(crate) const SEEK_ID_BASE: u64 = 100;

pub(crate) const UPDATE_FRAME: u64 = 1;

/// The properties `Status` follows; an event names one by its place here.
pub(crate) const OBSERVED: [(&CStr, c_int); 14] = [
    (c"time-pos", FORMAT_DOUBLE),
    (c"duration", FORMAT_DOUBLE),
    (c"volume", FORMAT_DOUBLE),
    (c"pause", FORMAT_FLAG),
    (c"mute", FORMAT_FLAG),
    (c"paused-for-cache", FORMAT_FLAG),
    (c"track-list", FORMAT_STRING),
    (c"video-params/sig-peak", FORMAT_DOUBLE),
    (c"video-params/gamma", FORMAT_STRING),
    (c"video-params/w", FORMAT_INT64),
    (c"video-params/h", FORMAT_INT64),
    (c"video-format", FORMAT_STRING),
    (c"hwdec-current", FORMAT_STRING),
    (c"frame-drop-count", FORMAT_INT64),
];

/// `mpv_event`.
#[repr(C)]
pub(crate) struct Event {
    pub(crate) id: c_int,
    pub(crate) error: c_int,
    pub(crate) userdata: u64,
    pub(crate) data: *mut c_void,
}

/// `mpv_event_property`.
#[repr(C)]
pub(crate) struct Property {
    pub(crate) name: *const c_char,
    pub(crate) format: c_int,
    pub(crate) data: *mut c_void,
}

/// The start of `mpv_event_end_file`.
#[repr(C)]
pub(crate) struct EndFile {
    pub(crate) reason: c_int,
    pub(crate) error: c_int,
}

/// The start of `mpv_event_log_message`.
#[repr(C)]
pub(crate) struct LogMessage {
    pub(crate) prefix: *const c_char,
    pub(crate) level: *const c_char,
    pub(crate) text: *const c_char,
}

/// `mpv_render_param`: a type and a pointer to its value.
#[repr(C)]
pub(crate) struct Param(pub(crate) c_int, pub(crate) *mut c_void);

pub(crate) type Mpv = *mut c_void;
pub(crate) type Render = *mut c_void;

macro_rules! functions {
    ($($field:ident = $symbol:literal: fn($($arg:ty),*) $(-> $out:ty)?;)*) => {
        pub(crate) struct Api {
            $(pub(crate) $field: unsafe extern "C" fn($($arg),*) $(-> $out)?,)*
            pub(crate) _library: libloading::Library,
        }

        impl Api {
            /// # Safety
            /// `library` is libmpv.
            unsafe fn load(library: libloading::Library) -> Result<Self, libloading::Error> {
                Ok(Self {
                    // SAFETY: the caller says this is libmpv, where each symbol
                    // has the signature declared below.
                    $($field: *unsafe { library.get(concat!($symbol, "\0").as_bytes()) }?,)*
                    _library: library,
                })
            }
        }
    };
}

functions! {
    client_api_version = "mpv_client_api_version": fn() -> u64;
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
    pub(crate) unsafe fn command(&self, mpv: Handle, id: u64, args: &[&str]) -> c_int {
        let args: Result<Vec<_>, _> = args.iter().map(|a| CString::new(*a)).collect();
        let Ok(args) = args else { return -1 };
        let mut pointers: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: a null-terminated list of C strings, which mpv copies.
        unsafe { (self.command_async)(mpv.0, id, pointers.as_mut_ptr()) }
    }

    pub(crate) fn error(&self, code: c_int) -> String {
        // SAFETY: returns a static string for any code.
        unsafe { string((self.error_string)(code)) }
    }
}

/// Preloads Rlex's manifest-free `sandbox\vulkan-1.dll` stub so `libmpv-2.dll`'s
/// static Vulkan imports resolve inside Windows LPAC (where `System32\vulkan-1.dll`
/// is denied) and on systems without a Vulkan ICD loader.
#[cfg(windows)]
fn preload_vulkan_stub(exe: &Path) -> bool {
    static VULKAN_STUB: OnceLock<libloading::Library> = OnceLock::new();
    if VULKAN_STUB.get().is_some() {
        return true;
    }
    let stub = exe.with_file_name("sandbox").join("vulkan-1.dll");
    // SAFETY: `sandbox\vulkan-1.dll` is Rlex's own manifest-free Vulkan stub DLL.
    match unsafe { libloading::Library::new(&stub) } {
        Ok(library) => {
            let _ = VULKAN_STUB.set(library);
            true
        }
        Err(err) => {
            log::debug!("{}: {err}", stub.display());
            false
        }
    }
}

/// libmpv, loaded the first time it's needed. A failure isn't kept, so
/// installing it is enough to play the next video.
pub(crate) fn api() -> anyhow::Result<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    #[cfg(windows)]
    let (exe, path, missing) = {
        // By its full path, so a file of that name elsewhere is never loaded.
        let exe = std::env::current_exe().context("can't find rlex.exe's folder")?;
        (
            exe.clone(),
            exe.with_file_name("libmpv-2.dll"),
            "libmpv-2.dll is missing. It has to be in the same folder as rlex.exe.",
        )
    };
    #[cfg(not(windows))]
    let (path, missing): (std::path::PathBuf, &str) = if cfg!(target_os = "macos") {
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
    #[cfg(windows)]
    let library = {
        let isolated = std::env::var_os("RLEX_CHILD").is_some();
        if isolated {
            preload_vulkan_stub(&exe);
        }
        // SAFETY: loads libmpv from beside `rlex.exe`.
        match unsafe { libloading::Library::new(&path) } {
            Ok(library) => Ok(library),
            Err(err) if !isolated && preload_vulkan_stub(&exe) => {
                // SAFETY: retries loading libmpv with the preloaded Vulkan stub.
                unsafe { libloading::Library::new(&path) }.or(Err(err))
            }
            Err(err) => Err(err),
        }
    };
    #[cfg(not(windows))]
    // SAFETY: loads libmpv by its platform library name or Homebrew path.
    let library = unsafe { libloading::Library::new(&path) };
    // SAFETY: `library` is libmpv and each symbol matches its header signature.
    let api = library
        .and_then(|library| unsafe { Api::load(library) })
        .map_err(|err| {
            log::error!("{}: {err}", path.display());
            anyhow!(missing)
        })?;
    Ok(API.get_or_init(|| api))
}

/// # Safety
/// `text` is null or a C string.
pub(crate) unsafe fn string(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: not null, so by this function's contract it's a C string.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}
