//! Getting the taskbar out of a full-screen window's way.

use std::time::Duration;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{ITaskbarList2, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongW, GetWindowRect, WS_EX_TOPMOST,
};
use windows::core::{PCWSTR, w};

/// Pauses before each look at the taskbar, in milliseconds. The first is
/// usually the last.
const LOOKS: [u64; 6] = [100, 100, 200, 400, 800, 800];

/// Has the taskbar go behind a window that just became full screen.
///
/// Windows does that by itself when a full-screen window comes to the front, but
/// for one already there it has to be told (`MarkFullscreenWindow`). winit tells
/// it in the middle of the change, and Explorer forgets what it hears then: the
/// taskbar stays over the bottom of the video. It also ignores being told the
/// same thing twice, so this takes it back before saying it again, once the
/// change is over, until the taskbar is seen to go.
///
/// Takes up to a few seconds, so call it on a thread of its own.
pub fn windows_cover_taskbar(hwnd: isize) -> Result<(), String> {
    let window = HWND(hwnd as *mut _);
    // SAFETY: undone below on this thread, after the last use of COM.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .map_err(|err| err.to_string())?;
    let done = cover(window).map_err(|err| err.to_string());
    // SAFETY: balances the call above; `cover` has let go of its interface.
    unsafe { CoUninitialize() };
    done
}

fn cover(window: HWND) -> windows::core::Result<()> {
    // SAFETY: COM is set up on this thread, and `HrInit` comes first, as it must.
    let taskbar: ITaskbarList2 = unsafe {
        let taskbar: ITaskbarList2 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        taskbar
    };
    for pause in LOOKS {
        std::thread::sleep(Duration::from_millis(pause));
        // Behind another window, the taskbar belongs on top. It goes by itself
        // when this one comes back.
        // SAFETY: a plain query.
        let in_front = unsafe { GetForegroundWindow() } == window;
        if !in_front || !fills_its_screen(window) || !taskbar_is_on_top(window) {
            break;
        }
        // SAFETY: only the handle is passed on, and Explorer ignores one that's gone.
        unsafe {
            taskbar.MarkFullscreenWindow(window, false)?;
            taskbar.MarkFullscreenWindow(window, true)?;
        }
        if !fills_its_screen(window) {
            // It left full screen in the meantime.
            // SAFETY: as above.
            unsafe { taskbar.MarkFullscreenWindow(window, false)? };
            break;
        }
    }
    Ok(())
}

fn fills_its_screen(window: HWND) -> bool {
    let mut screen = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut rect = RECT::default();
    // SAFETY: both structures outlive the calls that fill them in.
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        GetWindowRect(window, &mut rect).is_ok()
            && GetMonitorInfoW(monitor, &mut screen).as_bool()
            && rect == screen.rcMonitor
    }
}

/// Whether the taskbar of the screen `window` is on stays above other windows.
fn taskbar_is_on_top(window: HWND) -> bool {
    // SAFETY: plain queries about windows. A handle that went stale fails them.
    unsafe {
        let screen = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
            let mut last = None;
            while let Ok(taskbar) = FindWindowExW(None, last, class, PCWSTR::null()) {
                if MonitorFromWindow(taskbar, MONITOR_DEFAULTTONEAREST) == screen {
                    let style = GetWindowLongW(taskbar, GWL_EXSTYLE) as u32;
                    return style & WS_EX_TOPMOST.0 != 0;
                }
                last = Some(taskbar);
            }
        }
    }
    false
}
