//! The video's way to the screen. Pictures mpv drew on the graphics card
//! ([`crate::gpu`]) are on [`Pictures::bell`], which Rune shows by itself.
//!
//! The rest of this is for those drawn on the processor. mpv draws each one
//! straight into memory the GPU reads, on the player's own thread; the window's
//! thread only tells the GPU to fetch it. A 4K picture is 33 MB, so allocating
//! or copying one there would cost more than a 60 Hz frame allows.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use rune::compose::{Compositor, DeviceKey, Frame};
use rune::{El, NativeSurface, NativeSurfaceId, SurfaceFit, wgpu};
use serde::{Deserialize, Serialize};

use crate::present::{PresentCounter, PresentTally, PresentTracker};

/// One to draw into, one waiting for the window, two being fetched.
const PAGES: usize = 4;
/// The shared-memory frame's largest size for linked playback.
pub(crate) const FRAME_CAPACITY: usize = 64 << 20;
const MAX_SIDE: u32 = 8192;

/// How mpv packs one pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PixelFormat {
    /// Ten bits a colour, red in the high bits on little-endian CPUs.
    Rgb30,
    /// Eight bits a colour, blue first.
    #[default]
    Bgr0,
}

impl PixelFormat {
    fn texture_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgb30 => wgpu::TextureFormat::Rgb10a2Unorm,
            Self::Bgr0 => wgpu::TextureFormat::Bgra8Unorm,
        }
    }

    fn swaps_red_blue(self) -> f32 {
        match self {
            Self::Rgb30 => 1.0,
            Self::Bgr0 => 0.0,
        }
    }
}

/// The colours of a picture made for HDR screens. Its pixels hold them as they
/// were coded, in BT.2020, and `picture.wgsl` brings them down to what other
/// screens show.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hdr {
    /// Coded as hybrid log-gamma, as broadcasts are; otherwise as PQ (HDR10).
    pub hlg: bool,
    /// The brightest it gets, in cd/m².
    pub peak: f32,
}

impl Hdr {
    /// `gamma` and `peak` (in units of SDR white) are as mpv names them.
    pub fn new(gamma: &str, peak: Option<f64>) -> Option<Self> {
        let hlg = match gamma {
            "pq" => false,
            "hlg" => true,
            _ => return None,
        };
        // Without a peak in the file, mpv may say PQ's own, which nothing is made for.
        let nits = peak.map(|p| p as f32 * SDR_WHITE).filter(|p| *p < 9999.0);
        Some(Self {
            hlg,
            peak: nits.unwrap_or(1000.0).max(SDR_WHITE),
        })
    }
}

/// How bright plain white is in HDR video, in cd/m² (ITU-R BT.2408).
const SDR_WHITE: f32 = 203.0;

/// Where a player's pictures wait to be shown.
#[derive(Default)]
pub struct Pictures {
    state: Mutex<State>,
    changed: Condvar,
    /// Whether mpv draws on the graphics card.
    on_gpu: AtomicBool,
    /// Holds the picture mpv drew on the graphics card. It never holds one drawn
    /// on the processor: then it's in the view so that clearing it draws the
    /// window that shows it.
    bell: NativeSurface,
    /// Window presentation counts for frames sampled from `bell`.
    present: Arc<PresentCounter>,
    /// Has the graphics card fail at the next picture.
    #[cfg(test)]
    pub(crate) lost: AtomicBool,
}

#[derive(Default)]
struct State {
    size: [u32; 2],
    due: bool,
    /// Draw even if the video hasn't moved on: a window has no picture yet.
    blank: bool,
    stop: bool,
    /// The GPU that draws the window; `None` until it has drawn once.
    gpu: Option<(DeviceKey, wgpu::Device)>,
    free: Vec<Page>,
    newest: Option<Page>,
    /// How many pages exist, wherever they are.
    pages: usize,
    hdr: Option<Hdr>,
    /// Pictures drawn, and those the window didn't get to before the next one.
    tally: Tally,
    /// How often the window had shown the graphics card's pictures at the last one.
    shown: u64,
}

/// How showing the pictures went, counted since the last look.
#[derive(Clone, Copy, Default)]
pub struct Tally {
    /// Pictures mpv drew.
    pub drawn: u32,
    /// Those the window didn't get to before the next one.
    pub unseen: u32,
    /// Times the window was drawn.
    pub window: u32,
}

/// Memory for one picture, which the CPU and the GPU take turns with.
pub struct Page {
    buffer: wgpu::Buffer,
    gpu: DeviceKey,
    size: [u32; 2],
    format: PixelFormat,
}

fn stride([w, _]: [u32; 2]) -> u32 {
    stride_bytes(w) as u32
}

fn stride_bytes(w: u32) -> u64 {
    (u64::from(w) * 4).next_multiple_of(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
}

fn frame_bytes(size: [u32; 2]) -> u64 {
    stride_bytes(size[0]).saturating_mul(u64::from(size[1]))
}

fn fits(size: [u32; 2]) -> bool {
    size[0] <= MAX_SIDE && size[1] <= MAX_SIDE && frame_bytes(size) <= FRAME_CAPACITY as u64
}

fn clamped_size(size: [u32; 2]) -> [u32; 2] {
    let [w, h] = size;
    if w == 0 || h == 0 {
        return size;
    }
    if fits(size) {
        return size;
    }
    let mut low = 1;
    let mut high = w.min(MAX_SIDE);
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let scaled_h = ((u64::from(mid) * u64::from(h)) / u64::from(w)).max(1) as u32;
        if fits([mid, scaled_h]) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let scaled_h = ((u64::from(low) * u64::from(h)) / u64::from(w)).max(1) as u32;
    let scaled = [low, scaled_h];
    if fits(scaled) {
        scaled
    } else {
        [low.min(MAX_SIDE), scaled_h.min(MAX_SIDE)]
    }
}

impl Pictures {
    /// Pictures are drawn at `size` device pixels from now on.
    pub fn resize(&self, size: [u32; 2]) {
        self.change(|s| {
            if size != s.size && size[0] > 0 && size[1] > 0 {
                s.size = size;
                s.due = true;
            }
        });
    }

    /// There's a new picture to draw.
    pub fn due(&self) {
        self.change(|s| s.due = true);
    }

    /// How the pictures' colours are coded from now on.
    pub fn set_hdr(&self, hdr: Option<Hdr>) {
        let old = std::mem::replace(&mut self.state.lock().unwrap().hdr, hdr);
        if old != hdr {
            self.bell.clear();
        }
    }

    /// The counts since the last call, and the pictures' size.
    pub fn tally(&self) -> (Tally, [u32; 2]) {
        let mut s = self.state.lock().unwrap();
        (std::mem::take(&mut s.tally), s.size)
    }

    pub(crate) fn present_counter(&self) -> &Arc<PresentCounter> {
        &self.present
    }

    pub(crate) fn take_present_tally(&self) -> PresentTally {
        self.present.take()
    }

    pub fn stop(&self) {
        self.change(|s| s.stop = true);
    }

    pub(crate) fn set_on_gpu(&self, on: bool) {
        self.on_gpu.store(on, Ordering::Relaxed);
        if !on {
            self.bell.clear();
        }
    }

    pub(crate) fn on_gpu(&self) -> bool {
        self.on_gpu.load(Ordering::Relaxed)
    }

    /// Waits until a picture is due, and answers the size to draw it at; `None`
    /// to stop. For pictures drawn on the graphics card.
    pub(crate) fn next_due(&self) -> Option<[u32; 2]> {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.stop {
                return None;
            }
            if s.due && s.size != [0, 0] {
                s.due = false;
                return Some(s.size);
            }
            s = self.changed.wait(s).unwrap();
        }
    }

    /// Another picture went to the window from the graphics card.
    pub(crate) fn count_drawn(&self) {
        let (shown, _) = self.bell.counts();
        let mut s = self.state.lock().unwrap();
        s.tally.drawn += 1;
        s.tally.unseen += u32::from(s.shown == shown);
        s.shown = shown;
    }

    pub fn bell(&self) -> &NativeSurface {
        &self.bell
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
        self.changed.notify_one();
    }

    /// Draws with `paint` whenever a picture is due, until [`Self::stop`]. It
    /// gets the size, the bytes from one row to the next, and where to draw.
    /// `None` means it left the picture as it was; otherwise it answers how
    /// the pixels are packed.
    pub fn paint(
        &self,
        mut paint: impl FnMut([u32; 2], usize, *mut u8, bool) -> Option<PixelFormat>,
    ) {
        let mut drawn = [0, 0];
        while let Some((mut page, blank)) = self.page() {
            let size = page.size;
            let painted = match page.buffer.get_mapped_range_mut(..) {
                Ok(mut view) => {
                    let into = view.as_mut_ptr();
                    paint(size, stride(size) as usize, into, blank || size != drawn)
                }
                Err(err) => {
                    log::warn!("video memory: {err}");
                    None
                }
            };
            let Some(format) = painted else {
                self.change(|s| s.free.push(page));
                continue;
            };
            page.format = format;
            drawn = size;
            self.change(|s| {
                let unseen = s.newest.replace(page);
                s.tally.drawn += 1;
                s.tally.unseen += u32::from(unseen.is_some());
                s.free.extend(unseen);
            });
            self.bell.clear();
        }
        let mut s = self.state.lock().unwrap();
        s.free.clear();
        s.gpu = None;
    }

    /// Waits until a picture is due and there's memory for it, and says whether
    /// a window is blank; `None` to stop.
    fn page(&self) -> Option<(Page, bool)> {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.stop {
                return None;
            }
            // The window can draw before its layout says how big the picture is.
            let ready = s.due && s.size != [0, 0];
            let Some((key, gpu)) = s.gpu.clone().filter(|_| ready) else {
                s = self.changed.wait(s).unwrap();
                continue;
            };
            let size = clamped_size(s.size);
            let had = s.free.len();
            s.free.retain(|p| p.size == size && p.gpu == key);
            s.pages -= had - s.free.len();
            if let Some(page) = s.free.pop() {
                s.due = false;
                return Some((page, std::mem::take(&mut s.blank)));
            }
            if s.pages < PAGES {
                s.pages += 1;
                s.due = false;
                let blank = std::mem::take(&mut s.blank);
                drop(s);
                let buffer = gpu.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("video picture"),
                    size: u64::from(stride(size)) * u64::from(size[1]),
                    usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                });
                let page = Page {
                    buffer,
                    gpu: key,
                    size,
                    format: PixelFormat::default(),
                };
                return Some((page, blank));
            }
            // All in use: the GPU gives one back when it's asked how far it is.
            drop(s);
            gpu.poll(wgpu::PollType::Poll).ok();
            s = self.state.lock().unwrap();
            if s.free.is_empty() {
                s = self
                    .changed
                    .wait_timeout(s, Duration::from_millis(1))
                    .unwrap()
                    .0;
            }
        }
    }

    /// A window that has no picture yet starts showing them, on this GPU.
    pub(crate) fn show_on(&self, key: DeviceKey, device: &wgpu::Device) {
        self.change(|s| {
            s.gpu = Some((key, device.clone()));
            s.blank = true;
            s.due = true;
        });
    }

    fn count_window(&self) {
        self.state.lock().unwrap().tally.window += 1;
    }

    /// The newest picture that hasn't been shown, and how its colours are coded.
    fn take(&self) -> (Option<Page>, Option<Hdr>) {
        let mut s = self.state.lock().unwrap();
        s.tally.window += 1;
        (s.newest.take(), s.hdr)
    }
}

/// Shows the pictures in `el`, in a window [`Screen`] draws.
pub fn picture(el: El, pictures: &Pictures) -> El {
    let el = el.native_surface(pictures.bell(), SurfaceFit::Fit);
    if pictures.on_gpu() { el } else { el.effect(0) }
}

/// Whose pictures a window shows.
pub trait Shows: 'static {
    fn pictures(&self) -> Option<Arc<Pictures>>;
}

/// Draws a window whose view may hold a [`picture`].
#[derive(Default)]
pub struct Screen {
    gpu: Option<Gpu>,
    /// The device last named as the window's.
    noted: Option<DeviceKey>,
    present: Option<PresentTracker>,
    watched: Option<NativeSurfaceId>,
}

impl Screen {
    pub fn with_present(present: PresentTracker) -> Self {
        Self {
            present: Some(present),
            ..Self::default()
        }
    }
}

struct Gpu {
    key: DeviceKey,
    /// Whose pictures it shows. It keeps none alive.
    pictures: Weak<Pictures>,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    place: wgpu::Buffer,
    pipeline: Option<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    shown: Option<(wgpu::Texture, wgpu::BindGroup, PixelFormat)>,
}

impl<S: Shows> Compositor<S> for Screen {
    fn render(&mut self, f: &mut Frame<'_, S>) {
        let key = f.device_key();
        if self.noted != Some(key) && !rune::is_headless() {
            self.noted = Some(key);
            // Rune doesn't say so for every way it makes one, and mpv has to draw
            // on the same card.
            rune::native_surface::note_device(f.device, true);
            crate::gpu::note_adapter(f.adapter());
        }
        let Some(pictures) = f.rt.state.pictures() else {
            self.gpu = None;
            return f.draw_ui();
        };
        // Black around the picture, without a layer of black under it.
        let black = [0.0, 0.0, 0.0, 1.0];
        if pictures.on_gpu() {
            self.gpu = None;
            if let Some(present) = &self.present {
                let id = pictures.bell().id();
                if self.watched != Some(id) {
                    present.watch(id, pictures.present_counter());
                    self.watched = Some(id);
                }
            }
            pictures.count_window();
            f.prepare_ui();
            return f.ui.draw_with(f.encoder, f.target, black, &mut |_, _| {});
        }
        // Another video may follow without a frame of anything else between them.
        if self
            .gpu
            .as_ref()
            .is_none_or(|g| g.key != key || !std::ptr::eq(g.pictures.as_ptr(), &*pictures))
        {
            self.gpu = Some(Gpu::new(key, f.device, &pictures));
            pictures.show_on(key, f.device);
        }
        let gpu = self.gpu.as_mut().expect("made above");
        let (page, hdr) = pictures.take();
        if let Some(page) = page {
            if page.gpu == key {
                gpu.fetch(f.device, f.encoder, page, pictures);
            } else {
                pictures.change(|s| s.free.push(page));
            }
        }
        let (device, queue) = (f.device, f.queue);
        f.ui.prepare(device, queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
        f.ui.draw_with(f.encoder, f.target, black, &mut |pass, site| {
            let [x, y, w, h] = site.instance.rect;
            let rect = [x - site.origin[0], y - site.origin[1], w, h];
            gpu.draw(device, queue, pass, rect, site.size, site.format, hdr);
        });
    }
}

impl Gpu {
    fn new(key: DeviceKey, device: &wgpu::Device, pictures: &Arc<Pictures>) -> Self {
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &[
                entry(
                    0,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(
                    1,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        Self {
            key,
            pictures: Arc::downgrade(pictures),
            layout,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            place: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("video place"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            pipeline: None,
            shown: None,
        }
    }

    /// Has the GPU copy a picture out of its page, which then goes back to be
    /// drawn into again.
    fn fetch(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        page: Page,
        pictures: Arc<Pictures>,
    ) {
        let [width, height] = page.size;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        if self
            .shown
            .as_ref()
            .is_none_or(|(t, _, format)| t.size() != size || *format != page.format)
        {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: page.format.texture_format(),
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.place.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.shown = Some((texture, bind, page.format));
        }
        let (texture, ..) = self.shown.as_ref().expect("made above");
        page.buffer.unmap();
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &page.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride(page.size)),
                    rows_per_image: None,
                },
            },
            texture.as_image_copy(),
            size,
        );
        let buffer = page.buffer.clone();
        encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Write, .., move |mapped| {
            pictures.change(|s| match mapped {
                Ok(()) => s.free.push(page),
                Err(_) => s.pages -= 1,
            });
        });
    }

    /// Draws the picture as large as fits `rect`, centred in it.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        [x, y, w, h]: [f32; 4],
        target: [u32; 2],
        format: wgpu::TextureFormat,
        hdr: Option<Hdr>,
    ) {
        let Some((texture, bind, pixels)) = &self.shown else {
            return;
        };
        let [pw, ph] = [texture.width() as f32, texture.height() as f32];
        let scale = (w / pw).min(h / ph);
        // Whole pixels, so a picture of the window's own size stays sharp.
        let [fw, fh] = [(pw * scale).round(), (ph * scale).round()];
        let [fx, fy] = [(x + (w - fw) / 2.0).round(), (y + (h - fh) / 2.0).round()];
        let [tw, th] = target.map(|v| v as f32);
        let corners = [
            fx / tw * 2.0 - 1.0,
            1.0 - fy / th * 2.0,
            (fx + fw) / tw * 2.0 - 1.0,
            1.0 - (fy + fh) / th * 2.0,
        ];
        let coded = hdr.map_or(0.0, |hdr| if hdr.hlg { 2.0 } else { 1.0 });
        let peak = hdr.map_or(0.0, |hdr| hdr.peak);
        let place = corners
            .into_iter()
            .chain([coded, peak, SDR_WHITE, pixels.swaps_red_blue()]);
        // On the stack: this runs on every frame the window draws.
        let mut bytes = [0u8; 32];
        for (into, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(place) {
            *into = value.to_ne_bytes();
        }
        queue.write_buffer(&self.place, 0, &bytes);
        if self.pipeline.as_ref().is_none_or(|(f, _)| *f != format) {
            self.pipeline = Some((format, pipeline(device, &self.layout, format)));
        }
        let (_, pipeline) = self.pipeline.as_ref().expect("made above");
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..4, 0..1);
    }
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    wgpu::register_wgsl_compiler();
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("video"),
        source: wgpu::ShaderSource::Wgsl(include_str!("picture.wgsl").into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("video"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("video"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("corner"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("pixel"),
            compilation_options: Default::default(),
            // Opaque: nothing under it shows, so there's nothing to blend.
            targets: &[Some(format.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[test]
    fn clamps_viewports_to_the_shared_frame_limits() {
        assert_eq!(clamped_size([1920, 1080]), [1920, 1080]);
        assert_eq!(clamped_size([16384, 8192]), [5761, 2880]);
        assert_eq!(clamped_size([8192, 8192]), [4096, 4096]);
        for size in [[12000, 12000], [8192, 16384], [u32::MAX, u32::MAX]] {
            let clamped = clamped_size(size);
            assert!(fits(clamped), "{size:?} clamped to {clamped:?}");
        }
    }

    #[tear_pbt::test]
    fn prop_hdr_peak_is_always_finite_and_in_valid_range() {
        let gamma = gens::one_of([
            gens::constant_from(["pq", "hlg", "bt.1886", "srgb", ""]).map(str::to_string),
            gens::ascii_printable().max_len(12),
        ]);
        let peak = gens::option(
            gens::f64()
                .allow_nan(true)
                .allow_infinity(true)
                .allow_neg_zero(true),
        );

        property((gamma, peak), |cx, (gamma, peak)| {
            let hdr = Hdr::new(&gamma, peak);
            match gamma.as_str() {
                "pq" => {
                    cx.collect("pq");
                    let hdr = hdr.expect("pq should produce Hdr");
                    prop_assert!(!hdr.hlg);
                    prop_assert!(hdr.peak.is_finite());
                    prop_assert!((SDR_WHITE..9999.0).contains(&hdr.peak));
                }
                "hlg" => {
                    cx.collect("hlg");
                    let hdr = hdr.expect("hlg should produce Hdr");
                    prop_assert!(hdr.hlg);
                    prop_assert!(hdr.peak.is_finite());
                    prop_assert!((SDR_WHITE..9999.0).contains(&hdr.peak));
                }
                _ => {
                    cx.collect("sdr");
                    prop_assert_eq!(hdr, None);
                }
            }
        })
        .check();
    }
}
