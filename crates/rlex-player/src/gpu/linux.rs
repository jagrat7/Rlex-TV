//! mpv's OpenGL renderer, drawing into buffers Rune's Vulkan device reads in
//! place. GBM makes the buffers in a layout both understand, and EGL has mpv
//! draw into them, on the same card as the window.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail, ensure};
use rune::NativeSurface;
use rune::native_surface::linux::{
    DRM_FORMAT_XRGB8888, Dmabuf, DmabufBuffer, DmabufPlane, import_formats, import_target,
};

use super::{DEPTH, PARAM_DEPTH};
use crate::Handle;
use crate::mpv::*;

/// One to draw into, one waiting for the window, one on screen and one the
/// window is letting go of.
const PAGES: usize = 4;
/// How long to wait for one of them before leaving a picture out.
const PATIENCE: Duration = Duration::from_millis(100);

const PARAM_OPENGL_INIT: c_int = 2;
const PARAM_OPENGL_FBO: c_int = 3;
const PARAM_FLIP_Y: c_int = 4;
const PARAM_DRM_DISPLAY: c_int = 16;

const GBM_USE_RENDERING: u32 = 1 << 2;

const EGL_PLATFORM_GBM: u32 = 0x31D7;
const EGL_OPENGL_API: u32 = 0x30A2;
const EGL_LINUX_DMA_BUF: u32 = 0x3270;
const EGL_NONE: isize = 0x3038;
const EGL_WIDTH: isize = 0x3057;
const EGL_HEIGHT: isize = 0x3056;
const EGL_LINUX_DRM_FOURCC: isize = 0x3271;
/// The file, offset, stride, and low and high halves of the modifier of each plane.
const EGL_PLANES: [[isize; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];
/// Core OpenGL 3.2, which drivers answer with the newest they have.
const EGL_CONTEXT: [c_int; 7] = [0x3098, 3, 0x30FB, 2, 0x30FD, 1, 0x3038];

const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_RGBA8: c_int = 0x8058;

type Ptr = *mut c_void;

/// Declares a table of C functions, filled by looking up each name.
macro_rules! functions {
    ($table:ident { $($field:ident = $symbol:literal: fn($($arg:ty),*) $(-> $out:ty)?;)* }) => {
        struct $table {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $out)?,)*
        }

        impl $table {
            /// # Safety
            /// `find` answers the C function of that name, or null.
            unsafe fn load(find: impl Fn(&CStr) -> Ptr) -> anyhow::Result<Self> {
                Ok(Self {
                    $($field: {
                        let name = concat!($symbol, "\0");
                        let at = find(CStr::from_bytes_with_nul(name.as_bytes())?);
                        ensure!(!at.is_null(), "no {}", $symbol);
                        // SAFETY: not null, and by the caller's word the function
                        // of this name, whose signature is declared below.
                        unsafe {
                            std::mem::transmute::<Ptr, unsafe extern "C" fn($($arg),*) $(-> $out)?>(at)
                        }
                    },)*
                })
            }
        }
    };
}

functions! { Gbm {
    create_device = "gbm_create_device": fn(c_int) -> Ptr;
    destroy_device = "gbm_device_destroy": fn(Ptr);
    create = "gbm_bo_create_with_modifiers2":
        fn(Ptr, u32, u32, u32, *const u64, u32, u32) -> Ptr;
    destroy = "gbm_bo_destroy": fn(Ptr);
    modifier = "gbm_bo_get_modifier": fn(Ptr) -> u64;
    planes = "gbm_bo_get_plane_count": fn(Ptr) -> c_int;
    fd = "gbm_bo_get_fd_for_plane": fn(Ptr, c_int) -> c_int;
    stride = "gbm_bo_get_stride_for_plane": fn(Ptr, c_int) -> u32;
    offset = "gbm_bo_get_offset": fn(Ptr, c_int) -> u32;
} }

functions! { Egl {
    display = "eglGetPlatformDisplay": fn(u32, Ptr, *const isize) -> Ptr;
    initialize = "eglInitialize": fn(Ptr, *mut c_int, *mut c_int) -> u32;
    terminate = "eglTerminate": fn(Ptr) -> u32;
    bind_api = "eglBindAPI": fn(u32) -> u32;
    create_context = "eglCreateContext": fn(Ptr, Ptr, Ptr, *const c_int) -> Ptr;
    destroy_context = "eglDestroyContext": fn(Ptr, Ptr) -> u32;
    make_current = "eglMakeCurrent": fn(Ptr, Ptr, Ptr, Ptr) -> u32;
    create_image = "eglCreateImage": fn(Ptr, Ptr, u32, Ptr, *const isize) -> Ptr;
    destroy_image = "eglDestroyImage": fn(Ptr, Ptr) -> u32;
    error = "eglGetError": fn() -> c_int;
} }

functions! { Gl {
    gen_textures = "glGenTextures": fn(c_int, *mut u32);
    delete_textures = "glDeleteTextures": fn(c_int, *const u32);
    bind_texture = "glBindTexture": fn(u32, u32);
    image_texture = "glEGLImageTargetTexture2DOES": fn(u32, Ptr);
    gen_framebuffers = "glGenFramebuffers": fn(c_int, *mut u32);
    delete_framebuffers = "glDeleteFramebuffers": fn(c_int, *const u32);
    bind_framebuffer = "glBindFramebuffer": fn(u32, u32);
    attach = "glFramebufferTexture2D": fn(u32, u32, u32, u32, c_int);
    check_framebuffer = "glCheckFramebufferStatus": fn(u32) -> u32;
    finish = "glFinish": fn();
} }

type GetProc = unsafe extern "C" fn(*const c_char) -> Ptr;

/// `mpv_opengl_init_params`.
#[repr(C)]
struct InitParams {
    get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> Ptr,
    context: *mut c_void,
}

/// `mpv_opengl_drm_params_v2`, of which only the render node matters here.
#[repr(C)]
struct DrmParams {
    fd: c_int,
    crtc: c_int,
    connector: c_int,
    atomic: *mut c_void,
    render_fd: c_int,
}

/// `mpv_opengl_fbo`.
#[repr(C)]
struct Fbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    format: c_int,
}

/// An OpenGL context with no window, current on the thread that opened it. All
/// of it, dropping included, stays on that thread.
pub(crate) struct Gpu {
    size: [u32; 2],
    pages: Vec<Page>,
    /// The layouts Rune can read.
    modifiers: Vec<u64>,
    gl: Gl,
    context: Context,
}

/// Dropped after the pages, which are made with it.
struct Context {
    get_proc: GetProc,
    gbm: Gbm,
    egl: Egl,
    device: Ptr,
    display: Ptr,
    context: Ptr,
    node: File,
    /// The same card opened again, for VA-API. Drivers sharing one open file free
    /// each other's memory, since that's what its handles belong to.
    video_node: File,
    _libraries: [libloading::Library; 2],
}

/// A buffer mpv draws into and Rune shows.
struct Page {
    /// `None` only while it's being made.
    buffer: Option<Arc<DmabufBuffer>>,
    bo: Ptr,
    image: Ptr,
    texture: u32,
    fbo: u32,
    /// Alive for as long as Rune may read it.
    shown: Weak<()>,
}

unsafe extern "C" fn proc_address(get: *mut c_void, name: *const c_char) -> Ptr {
    // SAFETY: `get` is the `GetProc` that `Gpu::context` handed over.
    let get = unsafe { std::mem::transmute::<Ptr, GetProc>(get) };
    // SAFETY: EGL's lookup, with the C string mpv gives.
    unsafe { get(name) }
}

impl Gpu {
    /// On the card the window draws with, once there's a window.
    pub(crate) fn open() -> anyhow::Result<Self> {
        let target = import_target().context("the window's graphics card shares no pictures")?;
        let node = target
            .render_node
            .context("the window's graphics card has no render node")?;
        let modifiers = import_formats()
            .into_iter()
            .filter(|(format, _)| *format == DRM_FORMAT_XRGB8888)
            .map(|(_, modifier)| modifier)
            .collect();
        Self::open_on(&node, modifiers)
    }

    pub(crate) fn open_on(node: &str, modifiers: Vec<u64>) -> anyhow::Result<Self> {
        ensure!(!modifiers.is_empty(), "no layout to share pictures in");
        let context = Context::new(node)?;
        // SAFETY: the context just became current, and this is EGL's own lookup.
        let gl = unsafe { Gl::load(|name| (context.get_proc)(name.as_ptr())) }?;
        Ok(Self {
            size: [0, 0],
            pages: Vec::new(),
            modifiers,
            gl,
            context,
        })
    }

    /// mpv's renderer in this context.
    pub(crate) fn context(&self, api: &Api, mpv: Handle) -> anyhow::Result<Handle> {
        let mut init = InitParams {
            get_proc_address: proc_address,
            context: self.context.get_proc as Ptr,
        };
        // Lets VA-API's pictures be drawn from where they were decoded.
        let mut drm = DrmParams {
            fd: -1,
            crtc: -1,
            connector: -1,
            atomic: null_mut(),
            render_fd: self.context.video_node.as_raw_fd(),
        };
        let mut params = [
            Param(PARAM_API_TYPE, c"opengl".as_ptr() as *mut c_void),
            Param(PARAM_OPENGL_INIT, (&raw mut init).cast()),
            Param(PARAM_DRM_DISPLAY, (&raw mut drm).cast()),
            Param(0, null_mut()),
        ];
        let mut render = null_mut();
        // SAFETY: every parameter outlives the call, mpv copies what it keeps, and
        // the context is current.
        let code = unsafe { (api.render_create)(&mut render, mpv.0, params.as_mut_ptr()) };
        ensure!(code >= 0, "mpv's OpenGL renderer: {}", api.error(code));
        Ok(Handle(render))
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
        if self.size != size {
            self.clear();
            self.size = size;
        }
        let Some(at) = self.free_page()? else {
            return Ok(());
        };
        self.fill(at, render)?;
        let page = &mut self.pages[at];
        let Some(buffer) = page.buffer.clone() else {
            return Ok(());
        };
        let lease = Arc::new(());
        page.shown = Arc::downgrade(&lease);
        // Holds the lease until the window has read the picture for the last
        // time, or never will.
        let frame = Dmabuf::new(buffer).on_read(move |_| drop(lease));
        surface.push_dmabuf(frame, id).map_err(anyhow::Error::msg)
    }

    /// Has `render` draw into a page, and waits until the card is done.
    fn fill(
        &self,
        at: usize,
        render: impl FnOnce(&mut [Param]) -> Result<(), String>,
    ) -> anyhow::Result<()> {
        let mut fbo = Fbo {
            fbo: self.pages[at].fbo as c_int,
            w: self.size[0] as c_int,
            h: self.size[1] as c_int,
            format: GL_RGBA8,
        };
        let (mut flip, mut depth) = (0, DEPTH);
        render(&mut [
            Param(PARAM_OPENGL_FBO, (&raw mut fbo).cast()),
            Param(PARAM_FLIP_Y, (&raw mut flip).cast()),
            Param(PARAM_DEPTH, (&raw mut depth).cast()),
            Param(0, null_mut()),
        ])
        .map_err(|err| anyhow::anyhow!("mpv couldn't draw: {err}"))?;
        // SAFETY: the context is current.
        unsafe { (self.gl.finish)() };
        Ok(())
    }

    /// One Rune isn't reading. `None` if it won't let go of any.
    fn free_page(&mut self) -> anyhow::Result<Option<usize>> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let free = self.pages.iter().position(|p| p.shown.strong_count() == 0);
            if free.is_some() {
                return Ok(free);
            }
            if self.pages.len() < PAGES {
                let page = self.context.page(&self.gl, self.size, &self.modifiers)?;
                self.pages.push(page);
                return Ok(Some(self.pages.len() - 1));
            }
            if Instant::now() > deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn clear(&mut self) {
        for page in self.pages.drain(..) {
            self.context.destroy(&self.gl, page);
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Context {
    fn new(node: &str) -> anyhow::Result<Self> {
        let open = || {
            let file = File::options().read(true).write(true).open(node);
            file.with_context(|| format!("open {node}"))
        };
        let (node, video_node) = (open()?, open()?);
        // SAFETY: these are the system's GBM and EGL, whose functions are looked
        // up by their names in their headers.
        let (gbm_library, egl_library) = unsafe {
            (
                libloading::Library::new("libgbm.so.1").context("libgbm is missing")?,
                libloading::Library::new("libEGL.so.1").context("libEGL is missing")?,
            )
        };
        let symbol = |library: &libloading::Library, name: &CStr| {
            // SAFETY: only the address is taken.
            unsafe { library.get::<Ptr>(name.to_bytes_with_nul()) }.map_or(null_mut(), |at| *at)
        };
        // SAFETY: as above; each is looked up in the library its header is of.
        let (gbm, egl) = unsafe {
            (
                Gbm::load(|name| symbol(&gbm_library, name))?,
                Egl::load(|name| symbol(&egl_library, name))?,
            )
        };
        // SAFETY: EGL's lookup function, with the signature in egl.h.
        let get_proc = unsafe { *egl_library.get::<GetProc>(b"eglGetProcAddress\0")? };
        let mut made = Self {
            get_proc,
            gbm,
            egl,
            device: null_mut(),
            display: null_mut(),
            context: null_mut(),
            node,
            video_node,
            _libraries: [gbm_library, egl_library],
        };
        // SAFETY: the calls follow egl.h, each result is checked, and dropping
        // `made` undoes those that succeeded.
        unsafe {
            made.device = (made.gbm.create_device)(made.node.as_raw_fd());
            ensure!(!made.device.is_null(), "GBM can't use the graphics card");
            let display = (made.egl.display)(EGL_PLATFORM_GBM, made.device, null());
            ensure!(
                !display.is_null() && (made.egl.initialize)(display, null_mut(), null_mut()) != 0,
                "EGL can't use the graphics card: {:#x}",
                (made.egl.error)()
            );
            made.display = display;
            ensure!(
                (made.egl.bind_api)(EGL_OPENGL_API) != 0,
                "EGL has no OpenGL"
            );
            made.context =
                (made.egl.create_context)(display, null_mut(), null_mut(), EGL_CONTEXT.as_ptr());
            ensure!(
                !made.context.is_null()
                    && (made.egl.make_current)(display, null_mut(), null_mut(), made.context) != 0,
                "no OpenGL context: {:#x}",
                (made.egl.error)()
            );
        }
        Ok(made)
    }

    /// A new buffer of `size` in one of `modifiers`, set up for mpv to draw into.
    fn page(&self, gl: &Gl, size: [u32; 2], modifiers: &[u64]) -> anyhow::Result<Page> {
        let mut page = Page {
            buffer: None,
            bo: null_mut(),
            image: null_mut(),
            texture: 0,
            fbo: 0,
            shown: Weak::new(),
        };
        match self.fill_in(&mut page, gl, size, modifiers) {
            Ok(()) => Ok(page),
            Err(err) => {
                self.destroy(gl, page);
                Err(err)
            }
        }
    }

    fn fill_in(
        &self,
        page: &mut Page,
        gl: &Gl,
        [w, h]: [u32; 2],
        modifiers: &[u64],
    ) -> anyhow::Result<()> {
        // SAFETY: the device is live, and `modifiers` holds as many as it says.
        page.bo = unsafe {
            (self.gbm.create)(
                self.device,
                w,
                h,
                DRM_FORMAT_XRGB8888,
                modifiers.as_ptr(),
                modifiers.len() as u32,
                GBM_USE_RENDERING,
            )
        };
        ensure!(!page.bo.is_null(), "no video memory for {w}x{h}");
        let planes = self.planes(page.bo)?;
        let mut attributes = vec![
            EGL_WIDTH,
            w as isize,
            EGL_HEIGHT,
            h as isize,
            EGL_LINUX_DRM_FOURCC,
            DRM_FORMAT_XRGB8888 as isize,
        ];
        for (plane, names) in planes.iter().zip(EGL_PLANES) {
            let values = [
                plane.fd.as_raw_fd() as isize,
                plane.offset as isize,
                plane.stride as isize,
                (plane.modifier & 0xffff_ffff) as isize,
                (plane.modifier >> 32) as isize,
            ];
            attributes.extend(names.into_iter().zip(values).flat_map(<[isize; 2]>::from));
        }
        attributes.push(EGL_NONE);
        // SAFETY: the display and context are live and current, and the list ends
        // with `EGL_NONE`. EGL only borrows the files. The names are written to
        // the `u32`s given for them.
        unsafe {
            page.image = (self.egl.create_image)(
                self.display,
                null_mut(),
                EGL_LINUX_DMA_BUF,
                null_mut(),
                attributes.as_ptr(),
            );
            ensure!(
                !page.image.is_null(),
                "EGL can't draw into shared memory: {:#x}",
                (self.egl.error)()
            );
            (gl.gen_textures)(1, &mut page.texture);
            (gl.bind_texture)(GL_TEXTURE_2D, page.texture);
            (gl.image_texture)(GL_TEXTURE_2D, page.image);
            (gl.gen_framebuffers)(1, &mut page.fbo);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, page.fbo);
            (gl.attach)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                page.texture,
                0,
            );
            let state = (gl.check_framebuffer)(GL_FRAMEBUFFER);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.bind_texture)(GL_TEXTURE_2D, 0);
            ensure!(
                state == GL_FRAMEBUFFER_COMPLETE,
                "OpenGL can't draw into shared memory: {state:#x}"
            );
        }
        let buffer = DmabufBuffer::from_planes(planes, [w, h], DRM_FORMAT_XRGB8888);
        page.buffer = Some(Arc::new(buffer.map_err(anyhow::Error::msg)?));
        Ok(())
    }

    fn planes(&self, bo: Ptr) -> anyhow::Result<Vec<DmabufPlane>> {
        // SAFETY: `bo` is live. Each file is new and ours to close.
        unsafe {
            let modifier = (self.gbm.modifier)(bo);
            (0..(self.gbm.planes)(bo))
                .map(|at| {
                    let fd = (self.gbm.fd)(bo, at);
                    ensure!(fd >= 0, "GBM can't share video memory");
                    Ok(DmabufPlane {
                        fd: OwnedFd::from_raw_fd(fd),
                        offset: (self.gbm.offset)(bo, at),
                        stride: (self.gbm.stride)(bo, at),
                        modifier,
                    })
                })
                .collect()
        }
    }

    /// Rune keeps the memory of a page it still shows.
    fn destroy(&self, gl: &Gl, page: Page) {
        // SAFETY: made in this context, which is current, and dropped once. GL
        // ignores the name 0.
        unsafe {
            (gl.delete_framebuffers)(1, &page.fbo);
            (gl.delete_textures)(1, &page.texture);
            if !page.image.is_null() {
                (self.egl.destroy_image)(self.display, page.image);
            }
            if !page.bo.is_null() {
                (self.gbm.destroy)(page.bo);
            }
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: undoes what `new` got done, once each, in reverse.
        unsafe {
            if !self.context.is_null() {
                (self.egl.make_current)(self.display, null_mut(), null_mut(), null_mut());
                (self.egl.destroy_context)(self.display, self.context);
            }
            if !self.display.is_null() {
                (self.egl.terminate)(self.display);
            }
            if !self.device.is_null() {
                (self.gbm.destroy_device)(self.device);
            }
        }
    }
}
