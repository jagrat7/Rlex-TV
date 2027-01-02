//! Manifest-free, zero-import `vulkan-1.dll` stub for the Windows LPAC isolated
//! CPU decoder worker. `libmpv-2.dll` statically imports these 9 Vulkan symbols,
//! while `System32\vulkan-1.dll` embeds an SxS manifest and lacks LPAC ACLs.

#![no_std]

use core::ffi::c_void;
use core::panic::PanicInfo;

const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {}
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_module: *mut c_void, _reason: u32, _reserved: *mut c_void) -> i32 {
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn vkGetInstanceProcAddr(
    _instance: *mut c_void,
    _name: *const u8,
) -> *mut c_void {
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub extern "system" fn vkCreateDisplayPlaneSurfaceKHR(
    _instance: *mut c_void,
    _create_info: *const c_void,
    _allocator: *const c_void,
    _surface: *mut c_void,
) -> i32 {
    VK_ERROR_INITIALIZATION_FAILED
}

#[unsafe(no_mangle)]
pub extern "system" fn vkEnumeratePhysicalDevices(
    _instance: *mut c_void,
    _count: *mut u32,
    _devices: *mut c_void,
) -> i32 {
    VK_ERROR_INITIALIZATION_FAILED
}

#[unsafe(no_mangle)]
pub extern "system" fn vkGetDisplayModePropertiesKHR(
    _phys: *mut c_void,
    _display: u64,
    _count: *mut u32,
    _props: *mut c_void,
) -> i32 {
    VK_ERROR_INITIALIZATION_FAILED
}

#[unsafe(no_mangle)]
pub extern "system" fn vkGetDisplayPlaneSupportedDisplaysKHR(
    _phys: *mut c_void,
    _plane_index: u32,
    _count: *mut u32,
    _displays: *mut u64,
) -> i32 {
    VK_ERROR_INITIALIZATION_FAILED
}

#[unsafe(no_mangle)]
pub extern "system" fn vkGetPhysicalDeviceDisplayPlanePropertiesKHR(
    _phys: *mut c_void,
    _count: *mut u32,
    _props: *mut c_void,
) -> i32 {
    VK_ERROR_INITIALIZATION_FAILED
}

#[unsafe(no_mangle)]
pub extern "system" fn vkGetPhysicalDeviceDisplayPropertiesKHR(
    _phys: *mut c_void,
    _count: *mut u32,
    _props: *mut c_void,
) -> i32 {
    VK_ERROR_INITIALIZATION_FAILED
}

#[unsafe(no_mangle)]
pub extern "system" fn vkGetPhysicalDeviceProperties(_phys: *mut c_void, _props: *mut c_void) {}

#[unsafe(no_mangle)]
pub extern "system" fn vkGetPhysicalDeviceProperties2(_phys: *mut c_void, _props: *mut c_void) {}
