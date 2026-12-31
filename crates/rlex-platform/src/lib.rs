//! Small OS-specific helpers that need platform FFI.

#![cfg_attr(windows, allow(unsafe_code))]
#![cfg_attr(not(windows), forbid(unsafe_code))]

#[cfg(windows)]
mod taskbar;
#[cfg(windows)]
pub use taskbar::windows_cover_taskbar;

/// A file's volume and full 128-bit file ID, the same for every hard link to it. The older
/// 64-bit file index isn't unique on ReFS (Dev Drives), where it could merge two videos.
#[cfg(windows)]
pub fn windows_file_id(path: &std::path::Path) -> Option<String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    // No access rights are needed to read a file's ID.
    let file = std::fs::OpenOptions::new().access_mode(0).open(path).ok()?;
    // SAFETY: FILE_ID_INFO is plain data, and the call writes at most its size.
    let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open, and `info` is writable for the size given.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    (ok != 0).then(|| {
        let id = u128::from_le_bytes(info.FileId.Identifier);
        format!("{}:{id:x}", info.VolumeSerialNumber)
    })
}

/// Keeps the display and system awake on the current Windows thread.
#[cfg(windows)]
pub fn windows_keep_awake() {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    // SAFETY: SetThreadExecutionState takes bitflags only and needs no pointers.
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
}

/// Releases the current Windows thread's awake request.
#[cfg(windows)]
pub fn windows_allow_sleep() {
    use windows_sys::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};
    // SAFETY: SetThreadExecutionState takes bitflags only and needs no pointers.
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS);
    }
}

/// Applies the executable's embedded icon resource to a live Win32 window handle.
#[cfg(windows)]
pub fn windows_set_window_icon(hwnd: isize, resource_id: usize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXICON,
        SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW, WM_SETICON,
    };
    for (kind, width, height) in [
        (ICON_BIG, SM_CXICON, SM_CYICON),
        (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
    ] {
        // SAFETY: the caller borrows the live window for this call, an integer
        // resource ID stands in for a name with LoadImageW, and LR_SHARED icons
        // stay valid for the lifetime of the process.
        unsafe {
            let icon = LoadImageW(
                GetModuleHandleW(std::ptr::null()),
                resource_id as *const u16,
                IMAGE_ICON,
                GetSystemMetrics(width),
                GetSystemMetrics(height),
                LR_SHARED,
            );
            SendMessageW(hwnd as _, WM_SETICON, kind as usize, icon as isize);
        }
    }
}
