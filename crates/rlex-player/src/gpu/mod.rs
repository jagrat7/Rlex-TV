//! mpv's own renderer, on the graphics card the window draws with: its scaling,
//! colours, HDR tone mapping, dithering and subtitles are what the mpv player
//! shows. Each picture stays in video memory. mpv draws it into a texture Rune
//! can read, and Rune shows that at its own size, under the controls.
//!
//! On Windows it's mpv's Direct3D 11 renderer, on Linux its OpenGL one. The
//! isolated player for linked computers never comes here: a decoder that reads
//! someone else's bytes gets no graphics driver to attack.

use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::Gpu;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::Gpu;

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) use none::Gpu;

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests;

/// Whether the window's graphics card is the processor pretending to be one, as
/// in many virtual machines. mpv's own way of drawing there is faster.
static PRETENDED: AtomicBool = AtomicBool::new(false);

pub(crate) fn note_adapter(adapter: Option<&wgpu::Adapter>) {
    let pretended = adapter.is_some_and(|a| a.get_info().device_type == wgpu::DeviceType::Cpu);
    PRETENDED.store(pretended, Ordering::Relaxed);
}

/// Whether mpv should draw on the graphics card. `RLEX_VIDEO`, `gpu` or `cpu`,
/// decides for whoever sets it: a way around a driver that gets it wrong.
pub(crate) fn wanted() -> bool {
    match std::env::var("RLEX_VIDEO").as_deref() {
        Ok("gpu") => true,
        Ok("cpu") => false,
        _ => !PRETENDED.load(Ordering::Relaxed),
    }
}

/// The bits of each colour mpv dithers to, which are what the window shows.
#[cfg(any(windows, target_os = "linux"))]
const DEPTH: std::ffi::c_int = 8;
#[cfg(any(windows, target_os = "linux"))]
const PARAM_DEPTH: std::ffi::c_int = 5;

#[cfg(not(any(windows, target_os = "linux")))]
mod none {
    use rune::NativeSurface;

    use crate::Handle;
    use crate::mpv::{Api, Param};

    pub(crate) enum Gpu {}

    impl Gpu {
        pub(crate) fn open() -> anyhow::Result<Self> {
            anyhow::bail!("there's no GPU renderer for this system")
        }

        pub(crate) fn context(&self, _: &Api, _: Handle) -> anyhow::Result<Handle> {
            match *self {}
        }

        pub(crate) fn draw(
            &mut self,
            _: [u32; 2],
            _: &NativeSurface,
            _: u64,
            _: impl FnOnce(&mut [Param]) -> Result<(), String>,
        ) -> anyhow::Result<()> {
            match *self {}
        }
    }
}
