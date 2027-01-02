//! mpv's Direct3D 11 renderer, on the card Rune's Direct3D 12 device uses. Its
//! pictures cross over as shared textures, each with a fence, so neither card
//! nor window ever waits here.

use std::ffi::{c_int, c_void};
use std::ptr::null_mut;

use anyhow::{Context as _, bail};
use rune::NativeSurface;
use rune::native_surface::windows::{D3d11FrameBridge, adapter_luid};
use rune_gpu::d3d11_interop::{D3d11Device, create_d3d11_device_for_luid};
use rune_gpu::win_com::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC, DxWrapper,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use rune_win32::Win32::Foundation::LUID;

use super::{DEPTH, PARAM_DEPTH, create_render_context};
use crate::Handle;
use crate::mpv::*;

const PARAM_D3D11_INIT: c_int = 21;
const PARAM_D3D11_FBO: c_int = 22;

/// A Direct3D 11 device and the texture mpv draws into.
pub(crate) struct Gpu {
    target: Option<([u32; 2], ID3D11Texture2D)>,
    /// Hands copies of `target` to the window, and reuses those it's done with.
    bridge: D3d11FrameBridge,
    context: ID3D11DeviceContext,
    d3d: D3d11Device,
}

/// `mpv_d3d11_init_params` and `mpv_d3d11_fbo`: one COM pointer each.
#[repr(C)]
struct Com(*mut c_void);

impl Gpu {
    /// On the card the window draws with, once there's a window.
    pub(crate) fn open() -> anyhow::Result<Self> {
        let (high, low) = adapter_luid().context("no window uses Direct3D 12")?;
        Self::open_on(LUID {
            LowPart: low,
            HighPart: high,
        })
    }

    pub(crate) fn open_on(adapter: LUID) -> anyhow::Result<Self> {
        // Not every card decodes video. It can still draw it.
        let d3d = create_d3d11_device_for_luid(adapter, true, true)
            .or_else(|_| create_d3d11_device_for_luid(adapter, false, true))
            .map_err(anyhow::Error::msg)?;
        let context: ID3D11DeviceContext = d3d
            .context
            .cast()
            .map_err(|err| anyhow::anyhow!("Direct3D 11 context: {err}"))?;
        let bridge = D3d11FrameBridge::new(&d3d.device).map_err(anyhow::Error::msg)?;
        Ok(Self {
            target: None,
            bridge,
            context,
            d3d,
        })
    }

    /// mpv's renderer on this device.
    pub(crate) fn context(&self, api: &Api, mpv: Handle) -> anyhow::Result<Handle> {
        let mut init = Com(self.d3d.device.as_raw());
        let params = [
            Param(PARAM_API_TYPE, c"d3d11".as_ptr() as *mut c_void),
            Param(PARAM_D3D11_INIT, (&raw mut init).cast()),
        ];
        // SAFETY: every parameter outlives the call. mpv takes its own reference
        // to the device.
        unsafe { create_render_context(api, mpv, &params, "Direct3D") }
    }

    /// Has `render` draw a picture of `size`, and shows it on `surface`.
    pub(crate) fn draw(
        &mut self,
        size: [u32; 2],
        surface: &NativeSurface,
        id: u64,
        render: impl FnOnce(&mut [Param]) -> Result<(), String>,
    ) -> anyhow::Result<()> {
        if let Some(why) = surface.last_error() {
            bail!("the window can't show its pictures: {why}");
        }
        let target = self.target(size)?;
        self.fill(&target, render)?;
        let frame = self
            .bridge
            .import_slice(&self.context, &target, 0)
            .map_err(anyhow::Error::msg)?
            .direct_sample(true);
        surface.push_shared(frame, id).map_err(anyhow::Error::msg)
    }

    fn fill(
        &self,
        target: &ID3D11Texture2D,
        render: impl FnOnce(&mut [Param]) -> Result<(), String>,
    ) -> anyhow::Result<()> {
        let mut fbo = Com(target.as_raw());
        let mut depth = DEPTH;
        render(&mut [
            Param(PARAM_D3D11_FBO, (&raw mut fbo).cast()),
            Param(PARAM_DEPTH, (&raw mut depth).cast()),
            Param(0, null_mut()),
        ])
        .map_err(|err| anyhow::anyhow!("mpv couldn't draw: {err}"))?;
        // SAFETY: a plain query on a live device. mpv doesn't report a card that
        // was reset or unplugged.
        unsafe { self.d3d.device.GetDeviceRemovedReason() }
            .map_err(|err| anyhow::anyhow!("the graphics card is gone: {err}"))
    }

    fn target(&mut self, size: [u32; 2]) -> anyhow::Result<ID3D11Texture2D> {
        if let Some((of, target)) = &self.target
            && *of == size
        {
            return Ok(target.clone());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0],
            Height: size[1],
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut target = None;
        // SAFETY: the device is live, and the description and result outlive the call.
        unsafe {
            self.d3d
                .device
                .CreateTexture2D(&desc, None, Some(&mut target))
        }
        .map_err(|err| anyhow::anyhow!("no video memory for {}x{}: {err}", size[0], size[1]))?;
        let target = target.context("no video memory")?;
        self.target = Some((size, target.clone()));
        Ok(target)
    }
}
