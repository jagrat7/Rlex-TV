//! The icon in the window's title bar, the taskbar and Alt+Tab. Windows doesn't take it
//! from the exe: a window without its own shows a blank one.

use rune::WindowHandle;
use rune::raw_window_handle::RawWindowHandle;

/// The icon's number in the exe, which `winresource` gives it in build.rs.
const ICON: usize = 1;

pub fn set(window: &WindowHandle) {
    let set = window.with_raw_handle(|handle| {
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        rlex_platform::windows_set_window_icon(handle.hwnd.get(), ICON);
    });
    if let Err(err) = set {
        log::warn!("the window has no icon: {err}");
    }
}
