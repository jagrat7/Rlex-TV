//! What Rlex's window needs from Windows that Rune doesn't ask for.

use std::cell::OnceCell;

use rune::WindowHandle;
use rune::raw_window_handle::RawWindowHandle;

/// The icon's number in the exe, which `winresource` gives it in build.rs.
const ICON: usize = 1;

thread_local! {
    static WINDOW: OnceCell<WindowHandle> = const { OnceCell::new() };
}

/// The window opened. Gives it its icon in the title bar, the taskbar and
/// Alt+Tab: Windows doesn't take it from the exe, and shows a blank one.
pub fn opened(window: &WindowHandle) {
    WINDOW.with(|cell| cell.set(window.clone()).ok());
    with_hwnd(window, |hwnd| {
        rlex_platform::windows_set_window_icon(hwnd, ICON);
    });
}

/// The window is full screen now: the taskbar goes behind it.
pub fn cover_taskbar() {
    let Some(window) = WINDOW.with(|cell| cell.get().cloned()) else {
        return;
    };
    with_hwnd(&window, |hwnd| {
        std::thread::spawn(move || {
            if let Err(err) = rlex_platform::windows_cover_taskbar(hwnd) {
                log::warn!("the taskbar may cover the video: {err}");
            }
        });
    });
}

fn with_hwnd(window: &WindowHandle, act: impl FnOnce(isize)) {
    let done = window.with_raw_handle(|handle| {
        if let RawWindowHandle::Win32(handle) = handle.as_raw() {
            act(handle.hwnd.get());
        }
    });
    if let Err(err) = done {
        log::warn!("the window can't be reached: {err}");
    }
}
