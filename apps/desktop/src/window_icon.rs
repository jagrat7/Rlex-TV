//! The icon in the window's title bar, the taskbar and Alt+Tab. Windows doesn't take it
//! from the exe: a window without its own shows a blank one.

use rune::WindowHandle;
use rune::raw_window_handle::RawWindowHandle;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The icon's number in the exe, which `winresource` gives it in build.rs.
const ICON: usize = 1;

#[allow(unsafe_code)]
pub fn set(window: &WindowHandle) {
    let set = window.with_raw_handle(|handle| {
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        for (kind, width, height) in [
            (ICON_BIG, SM_CXICON, SM_CYICON),
            (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
        ] {
            // SAFETY: the window is alive for this call. A resource's number stands in for its
            // name, and a shared icon stays loaded as long as the process.
            unsafe {
                let icon = LoadImageW(
                    GetModuleHandleW(std::ptr::null()),
                    ICON as *const u16,
                    IMAGE_ICON,
                    GetSystemMetrics(width),
                    GetSystemMetrics(height),
                    LR_SHARED,
                );
                SendMessageW(
                    handle.hwnd.get() as _,
                    WM_SETICON,
                    kind as usize,
                    icon as isize,
                );
            }
        }
    });
    if let Err(err) = set {
        log::warn!("the window has no icon: {err}");
    }
}
