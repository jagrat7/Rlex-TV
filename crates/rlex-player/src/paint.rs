//! The thread that has mpv draw. On the graphics card mpv's own renderer does
//! it, and the pictures never leave the card ([`Gpu`]). Where that can't be, and
//! always in the isolated player, mpv draws on the processor into [`Pictures`].

use std::sync::mpsc;
use std::thread::JoinHandle;

use super::*;
use crate::canvas::Canvas;
use crate::gpu::{self, Gpu};
use crate::picture::PixelFormat;

/// Decodes on the graphics card where that's reliable, then copies back.
pub(crate) const HWDEC_COPY: &str = "auto-copy-safe";
/// The same without the copy, for a renderer that's on the card too.
const HWDEC: &str = "auto-safe";
/// A card that stops drawing sooner than this never worked.
const WORKED: Duration = Duration::from_secs(10);

enum Renderer {
    Gpu(Box<Gpu>, Handle),
    Cpu(Handle),
}

impl Renderer {
    /// mpv's renderer on the window's graphics card, or else one on the
    /// processor. For the thread that will draw with it.
    fn new(api: &Api, mpv: Handle, gpu: bool) -> anyhow::Result<Self> {
        if gpu && gpu::wanted() {
            let made = Gpu::open().and_then(|gpu| Ok((gpu.context(api, mpv)?, Box::new(gpu))));
            match made {
                Ok((render, gpu)) => return Ok(Self::Gpu(gpu, render)),
                Err(err) => log::warn!("video is drawn on the processor: {err:#}"),
            }
        }
        let mut render = std::ptr::null_mut();
        let mut params = [
            Param(PARAM_API_TYPE, c"sw".as_ptr() as *mut c_void),
            Param(0, std::ptr::null_mut()),
        ];
        // SAFETY: the parameters outlive the call, and mpv's handle is live.
        let code = unsafe { (api.render_create)(&mut render, mpv.0, params.as_mut_ptr()) };
        if code < 0 {
            bail!("libmpv can't draw here: {}", api.error(code));
        }
        Ok(Self::Cpu(Handle(render)))
    }

    fn handle(&self) -> Handle {
        match self {
            Self::Gpu(_, render) | Self::Cpu(render) => *render,
        }
    }

    fn free(self, api: &Api) {
        // SAFETY: the renderer's last use, on the thread that made it and before
        // mpv's handle and what it draws with go.
        unsafe { (api.render_free)(self.handle().0) };
    }
}

/// Draws one picture with `render`, answering the format that worked. A libmpv
/// that can't draw ten bits may only show it at the first real picture, since
/// clearing to black needs no conversion. So eight bits stay a way out for as
/// long as the player lives, and once taken it's kept.
pub(crate) fn draw_in(
    format: &mut PixelFormat,
    mut render: impl FnMut(PixelFormat) -> Result<(), String>,
) -> Option<PixelFormat> {
    loop {
        match render(*format) {
            Ok(()) => return Some(*format),
            Err(err) => log::warn!("mpv couldn't draw {format:?}: {err}"),
        }
        if *format == PixelFormat::Bgr0 {
            return None;
        }
        *format = PixelFormat::Bgr0;
    }
}

impl Shared {
    /// Starts drawing, once there's something to draw with.
    pub(crate) fn start_painting(
        self: Arc<Self>,
        api: &'static Api,
        mpv: Handle,
        isolated: bool,
    ) -> anyhow::Result<JoinHandle<()>> {
        let (tell, ready) = mpsc::channel();
        let painter = std::thread::Builder::new()
            .name("rlex-video".into())
            .spawn(move || match self.renderer(api, mpv, !isolated) {
                Ok(renderer) => {
                    tell.send(Ok(())).ok();
                    self.paint(api, mpv, renderer, isolated);
                }
                Err(err) => {
                    tell.send(Err(err)).ok();
                }
            })?;
        ready.recv()??;
        Ok(painter)
    }

    /// A renderer that reports to this player, with mpv set up to go with it.
    fn renderer(self: &Arc<Self>, api: &Api, mpv: Handle, gpu: bool) -> anyhow::Result<Renderer> {
        let renderer = Renderer::new(api, mpv, gpu)?;
        let on_gpu = matches!(renderer, Renderer::Gpu(..));
        self.pictures.set_on_gpu(on_gpu);
        if gpu {
            let hwdec = if on_gpu { HWDEC } else { HWDEC_COPY };
            // SAFETY: mpv's handle outlives this thread.
            unsafe { api.command(mpv, 0, &["set", "hwdec", hwdec]) };
        }
        // SAFETY: this thread holds the `Arc` until it has freed the renderer.
        unsafe {
            (api.render_set_update_callback)(
                renderer.handle().0,
                picture_due,
                Arc::as_ptr(self) as *mut c_void,
            );
        }
        Ok(renderer)
    }

    fn paint(self: &Arc<Self>, api: &Api, mpv: Handle, mut renderer: Renderer, isolated: bool) {
        loop {
            let started = Instant::now();
            let lost = match &mut renderer {
                Renderer::Cpu(render) => {
                    self.paint_on_cpu(api, *render, isolated);
                    break;
                }
                Renderer::Gpu(gpu, render) => match self.paint_on_gpu(api, gpu, *render) {
                    Ok(()) => break,
                    Err(err) => err,
                },
            };
            log::warn!("the graphics card stopped drawing video: {lost:#}");
            renderer.free(api);
            // One that worked was reset, or its driver updated, and does again.
            renderer = match self.renderer(api, mpv, started.elapsed() > WORKED) {
                Ok(renderer) => renderer,
                Err(err) => {
                    self.status.lock().unwrap().ended = Some(Err(err.to_string()));
                    (self.changed)();
                    return;
                }
            };
            let on_gpu = self.pictures.on_gpu();
            let coded = !on_gpu && self.status.lock().unwrap().hdr.is_some();
            // SAFETY: mpv's handle outlives this thread.
            unsafe {
                if !on_gpu {
                    api.command(mpv, 0, &["set", "hwdec", HWDEC_COPY]);
                }
                if coded {
                    api.command(mpv, FILTER_SET, &["vf", "set", AS_CODED]);
                }
                // Freeing a renderer turned the picture off, which "auto" leaves be.
                api.command(mpv, 0, &["set", "vid", "1"]);
            }
            // The view shows each kind of picture its own way.
            (self.changed)();
        }
        renderer.free(api);
    }

    /// Draws until the player stops, or the card does.
    fn paint_on_gpu(&self, api: &Api, gpu: &mut Gpu, render: Handle) -> anyhow::Result<()> {
        let mut drawn = [0, 0];
        let mut id = 0;
        while let Some(size) = self.pictures.next_due() {
            // SAFETY: only this thread uses the renderer.
            let fresh = unsafe { (api.render_update)(render.0) } & UPDATE_FRAME != 0;
            if !fresh && size == drawn {
                continue;
            }
            #[cfg(test)]
            anyhow::ensure!(
                !self
                    .pictures
                    .lost
                    .load(std::sync::atomic::Ordering::Relaxed),
                "a test lost it"
            );
            id += 1;
            gpu.draw(size, self.pictures.bell(), id, |params| {
                // SAFETY: as above, with parameters that outlive the call. It
                // returns when the picture should show.
                match unsafe { (api.render)(render.0, params.as_mut_ptr()) } {
                    code if code < 0 => Err(api.error(code)),
                    _ => Ok(()),
                }
            })?;
            drawn = size;
            self.pictures.count_drawn();
        }
        Ok(())
    }

    fn paint_on_cpu(self: &Arc<Self>, api: &Api, render: Handle, isolated: bool) {
        let mut canvas = Canvas::default();
        let mut pixel_format = PixelFormat::Rgb30;
        let mut draw = move |[w, h]: [u32; 2],
                             mut stride: usize,
                             into: *mut u8,
                             resized: bool|
              -> Option<PixelFormat> {
            // SAFETY: only this thread uses the render context.
            let fresh = unsafe { (api.render_update)(render.0) } & UPDATE_FRAME != 0;
            if !fresh && !resized {
                return None;
            }
            let mut wh = [w as c_int, h as c_int];
            let len = stride * h as usize;
            let memory = if isolated { into } else { canvas.memory(len) };
            let drawn = draw_in(&mut pixel_format, |format| {
                let name = match format {
                    PixelFormat::Rgb30 => c"rgb30",
                    PixelFormat::Bgr0 => c"bgr0",
                };
                let mut params = [
                    Param(PARAM_SW_SIZE, wh.as_mut_ptr().cast()),
                    Param(PARAM_SW_FORMAT, name.as_ptr() as *mut c_void),
                    Param(PARAM_SW_STRIDE, (&raw mut stride).cast()),
                    Param(PARAM_SW_POINTER, memory.cast()),
                    Param(0, std::ptr::null_mut()),
                ];
                // SAFETY: `memory` holds `stride * h` bytes, and every
                // parameter outlives the call. It returns when the picture
                // should show.
                let code = unsafe { (api.render)(render.0, params.as_mut_ptr()) };
                if code < 0 {
                    return Err(api.error(code));
                }
                Ok(())
            })?;
            if !isolated {
                // SAFETY: both pointers hold `len` bytes: the canvas by
                // allocation and the GPU page by `Pictures`, and they
                // can't overlap. One sequential copy keeps mpv's
                // read-modify-write subtitle work out of write-combined memory.
                unsafe { std::ptr::copy_nonoverlapping(memory, into, len) };
            }
            Some(drawn)
        };
        #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
        if isolated {
            remote::draw(Player(self.clone(), false), &mut draw).ok();
            std::process::exit(1);
        }
        self.pictures.paint(&mut draw);
    }
}

/// mpv has a picture ready. Called from mpv's threads, which mustn't wait.
unsafe extern "C" fn picture_due(shared: *mut c_void) {
    // SAFETY: the drawing thread holds the `Arc` until it frees the context.
    let shared = unsafe { &*(shared as *const Shared) };
    shared.pictures.due();
}
