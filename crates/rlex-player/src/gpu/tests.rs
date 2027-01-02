//! mpv's pictures, read back from the graphics card the way a window reads them.

use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use rune::compose::DeviceKey;
use rune::native_surface::{SurfaceImporter, note_device};
use rune::wgpu;

use crate::{Launch, Player, Status};

const CLIP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/test/clip.mkv");
const HDR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/test/hdr.mkv");

const COPY: &str = "
@group(0) @binding(0) var picture: texture_2d<f32>;
@vertex fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn pixel(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(picture, vec2<i32>(at.xy), 0);
}";

/// Stands in for Rlex's window: the same kind of device, told to Rune as one.
struct Window {
    device: wgpu::Device,
    queue: wgpu::Queue,
    importer: SurfaceImporter,
    bind_layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

/// A picture as it would reach the screen.
struct Shot {
    size: [u32; 2],
    rgba: Vec<u8>,
}

impl Shot {
    /// The colour at a place given as fractions of the picture.
    fn at(&self, x: f64, y: f64) -> [u8; 3] {
        let [w, h] = self.size.map(f64::from);
        let i = ((y * h) as usize * self.size[0] as usize + (x * w) as usize) * 4;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2]]
    }
}

impl Window {
    /// `None` where no graphics card can share pictures, as on some CI computers.
    fn open() -> Option<Self> {
        // One for all the tests, as one device draws all of Rlex.
        static DEVICE: OnceLock<Option<(wgpu::Device, wgpu::Queue)>> = OnceLock::new();
        let (device, queue) = DEVICE.get_or_init(Self::device).clone()?;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(COPY.into()),
        });
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bind_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&pipe_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("corner"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("pixel"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Some(Self {
            importer: SurfaceImporter::new(&device),
            device,
            queue,
            bind_layout,
            pipeline,
        })
    }

    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        wgpu::register_wgsl_compiler();
        let mut wanted = wgpu::InstanceDescriptor::new_without_display_handle();
        wanted.backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(wanted);
        let sharing = if cfg!(target_os = "linux") {
            wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF
        } else {
            wgpu::Features::empty()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (device, queue) = rt.block_on(async {
            let adapter = instance.request_adapter(&Default::default()).await.ok()?;
            eprintln!("on {}", adapter.get_info().name);
            let wanted = wgpu::DeviceDescriptor {
                required_features: adapter.features().contains(sharing).then_some(sharing)?,
                ..Default::default()
            };
            adapter.request_device(&wanted).await.ok()
        })?;
        note_device(&device, true);
        if let Err(err) = super::Gpu::open() {
            eprintln!("skipped: {err:#}");
            return None;
        }
        Some((device, queue))
    }

    /// The first picture of `size` that `right` accepts, or the last one there was.
    fn shot(&mut self, player: &Player, size: [u32; 2], right: impl Fn(&Shot) -> bool) -> Shot {
        player.pictures().resize(size);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(shot) = self.read(player)
                && shot.size == size
                && (right(&shot) || Instant::now() > deadline)
            {
                return shot;
            }
            let status = player.status();
            assert!(Instant::now() < deadline, "no picture: {status:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn read(&mut self, player: &Player) -> Option<Shot> {
        let surface = player.pictures().bell();
        let from = self.importer.import(&self.queue, surface).unwrap()?;
        let size = from.texture().size();
        let row = (size.width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let copy = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * size.height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.bind_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &from.texture().create_view(&Default::default()),
                ),
            }],
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.importer.encode_waits(&mut encoder);
        let view = copy.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Default::default(),
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        encoder.copy_texture_to_buffer(
            copy.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            size,
        );
        self.importer.submit(&self.queue, encoder);
        buffer.map_async(wgpu::MapMode::Read, .., |mapped| mapped.unwrap());
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let bytes = buffer.get_mapped_range(..).unwrap();
        let rgba = bytes
            .chunks(row as usize)
            .flat_map(|line| line[..size.width as usize * 4].to_vec())
            .collect();
        Some(Shot {
            size: [size.width, size.height],
            rgba,
        })
    }
}

/// Waits for mpv to go: a process that exits before can crash in the driver.
struct Playing(Player);

impl std::ops::Deref for Playing {
    type Target = Player;

    fn deref(&self) -> &Player {
        &self.0
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.0.quit();
        crate::finish();
    }
}

fn open(target: &str, start: f64) -> Playing {
    let launch = Launch {
        target: target.into(),
        token: None,
        start: Some(start),
        volume: 100.0,
        muted: false,
    };
    let player = Player::open(&launch, || {}).unwrap();
    assert!(player.pictures().on_gpu(), "drawn on the processor");
    Playing(player)
}

fn wait(player: &Player, what: &str, done: impl Fn(&Status) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(&player.status()) {
        assert!(Instant::now() < deadline, "{what}: {:?}", player.status());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The clip's bars halfway down, where nothing moves over them.
fn has_the_bars(shot: &Shot) -> bool {
    let bars = [
        (0.3125, [255, 0, 255]),
        (0.4375, [0, 0, 255]),
        (0.5625, [255, 255, 0]),
        (0.6875, [0, 255, 0]),
    ];
    bars.into_iter().all(|(x, want)| {
        let got = shot.at(x, 0.5);
        got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 6)
    })
}

#[test]
#[ignore = "needs libmpv and a graphics card"]
fn live_colours_reach_the_window_as_they_were_made() {
    let Some(mut window) = Window::open() else {
        return;
    };
    let player = open(CLIP, 0.0);
    let shot = window.shot(&player, [640, 360], has_the_bars);
    assert!(has_the_bars(&shot), "{:?}", shot.at(0.3125, 0.5));

    // Decoding on the card goes wrong seconds later if it shares an open file
    // with drawing.
    wait(&player, "six seconds", |s| s.position > 6.0);
    let later = window.shot(&player, [640, 360], has_the_bars);
    assert!(has_the_bars(&later), "{:?}", later.at(0.3125, 0.5));

    // A window that changes while the video is paused gets a picture its size,
    // with mpv's black bars where the shape differs.
    player.toggle_pause();
    wait(&player, "the pause", |s| s.paused);
    let tall = window.shot(&player, [640, 480], |shot| shot.at(0.5, 0.05) == [0; 3]);
    assert_eq!(tall.at(0.5, 0.05), [0; 3]);
    assert!(has_the_bars(&tall));
}

/// Grey bars of 10, 50, 100, 203, 400 and 1,000 cd/m². mpv tone maps them: every
/// one stays brighter than the last, and none gets a tint.
#[test]
#[ignore = "needs libmpv and a graphics card"]
fn live_hdr_keeps_its_highlights() {
    let Some(mut window) = Window::open() else {
        return;
    };
    let player = open(HDR, 0.0);
    let bars = |shot: &Shot| [0, 1, 2, 3, 4, 5].map(|i| shot.at((f64::from(i) + 0.5) / 6.0, 0.5));
    let rises = |shot: &Shot| bars(shot).windows(2).all(|two| two[0][1] < two[1][1]);
    let shot = window.shot(&player, [768, 432], rises);
    let bars = bars(&shot);
    println!("{bars:?}");
    assert!(rises(&shot), "{bars:?}");
    assert!(
        bars.iter()
            .all(|[r, g, b]| r.abs_diff(*g) <= 3 && b.abs_diff(*g) <= 3)
    );
    println!("decoded with {:?}", player.status().video);
    println!(
        "import path: {:?}",
        player.pictures().bell().last_import_path()
    );
    let hdr = player.status().hdr;
    assert!(hdr.is_some_and(|hdr| !hdr.hlg && (hdr.peak - 1000.0).abs() < 1.0));
}

/// Runs `picture.wgsl` on the real GPU to check SDR passthrough, HDR10 tone
/// mapping monotonicity, and smooth BT.2020 gamut compression.
#[test]
#[ignore = "needs a graphics card"]
fn live_cpu_shader_preserves_sdr_and_compresses_hdr10_gamut() {
    let Some(window) = Window::open() else {
        return;
    };
    let device = &window.device;
    let queue = &window.queue;

    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("picture test"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("picture test"),
        source: wgpu::ShaderSource::Wgsl(include_str!("../picture.wgsl").into()),
    });
    let pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("picture test"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("picture test"),
        layout: Some(&pipe_layout),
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
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    });
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 32,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let eval = |pixels: &[[f32; 3]], coded: f32, peak: f32| -> Vec<[u8; 3]> {
        let count = pixels.len() as u32;
        let extent = wgpu::Extent3d {
            width: count,
            height: 1,
            depth_or_array_layers: 1,
        };
        let src = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let row = (count * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let mut packed = vec![0u8; row as usize];
        for (i, [r, g, b]) in pixels.iter().enumerate() {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 1023.0).round() as u32;
            let word = q(*r) | (q(*g) << 10) | (q(*b) << 20) | (3 << 30);
            packed[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        queue.write_texture(
            src.as_image_copy(),
            &packed,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
            extent,
        );
        let place: [f32; 8] = [-1.0, 1.0, 1.0, -1.0, coded, peak, 203.0, 0.0];
        let mut ubytes = [0u8; 32];
        for (dst, val) in ubytes.as_chunks_mut::<4>().0.iter_mut().zip(place) {
            *dst = val.to_ne_bytes();
        }
        queue.write_buffer(&uniform, 0, &ubytes);
        let dst = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(
                        &src.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        let view = dst.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Default::default(),
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..4, 0..1);
        drop(pass);
        encoder.copy_texture_to_buffer(
            dst.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            extent,
        );
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |m| m.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let bytes = readback.get_mapped_range(..).unwrap();
        (0..count as usize)
            .map(|i| [bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2]])
            .collect()
    };

    // SDR passthrough stays bit-exact (within 10-bit -> 8-bit quantization).
    let sdr_in = [
        [0.0, 0.0, 0.0],
        [128.0 / 255.0, 64.0 / 255.0, 192.0 / 255.0],
        [1.0, 1.0, 1.0],
    ];
    let sdr_out = eval(&sdr_in, 0.0, 0.0);
    assert_eq!(sdr_out[0], [0, 0, 0]);
    assert!(
        sdr_out[1][0].abs_diff(128) <= 1
            && sdr_out[1][1].abs_diff(64) <= 1
            && sdr_out[1][2].abs_diff(192) <= 1
    );
    assert_eq!(sdr_out[2], [255, 255, 255]);

    // HDR10 PQ ramp + BT.2020 saturated primaries at 1000-nit peak.
    let pq = |nits: f32| -> f32 {
        let y = (nits / 10000.0).powf(2610.0 / 16384.0);
        ((3424.0 / 4096.0 + (2413.0 / 128.0) * y) / (1.0 + (2392.0 / 128.0) * y))
            .powf(2523.0 / 32.0)
    };
    let hdr_in = [
        [pq(5.0); 3],
        [pq(40.0); 3],
        [pq(100.0); 3],
        [pq(203.0); 3],
        [pq(400.0); 3],
        [pq(1000.0); 3],
        [pq(203.0), 0.0, 0.0],
        [0.0, pq(203.0), 0.0],
        [0.0, 0.0, pq(203.0)],
    ];
    let hdr_out = eval(&hdr_in, 1.0, 1000.0);
    println!("picture.wgsl HDR10: {hdr_out:?}");
    // Strictly rising grey ramp, neutral, diffuse white not blown out past 210.
    for w in hdr_out[..6].windows(2) {
        assert!(w[0][1] < w[1][1], "ramp not monotonic: {hdr_out:?}");
    }
    assert!(
        hdr_out[0][1] >= 55 && hdr_out[0][1] <= 66,
        "5 nits: {:?}",
        hdr_out[0]
    );
    assert!(
        hdr_out[1][1] >= 128 && hdr_out[1][1] <= 140,
        "40 nits: {:?}",
        hdr_out[1]
    );
    assert!(
        hdr_out[3][1] >= 195 && hdr_out[3][1] <= 210,
        "203 nits: {:?}",
        hdr_out[3]
    );
    assert!(hdr_out[5][1] >= 250, "1000 nits: {:?}", hdr_out[5]);
    // BT.2020 green is smoothly compressed without neon clipping or cyan shift.
    let green = hdr_out[7];
    assert!(
        green[1] < 220 && green[2] < 60 && green[0] > 0,
        "BT.2020 green: {green:?}"
    );
    let red = hdr_out[6];
    assert!(
        red[0] < 230 && red[2] < 65 && red[1] > 0,
        "BT.2020 red: {red:?}"
    );
}

/// A card that fails at once leaves the video to the processor.
#[test]
#[ignore = "needs libmpv and a graphics card"]
fn live_goes_on_without_the_card() {
    let Some(mut window) = Window::open() else {
        return;
    };
    let player = open(CLIP, 0.0);
    window.shot(&player, [640, 360], has_the_bars);
    let pictures = player.pictures();
    pictures.lost.store(true, Ordering::Relaxed);
    pictures.due();
    wait(&player, "the processor", |_| !pictures.on_gpu());
    pictures.show_on(DeviceKey::next(), &window.device);
    pictures.tally();
    wait(&player, "more pictures", |_| pictures.tally().0.drawn > 0);
}
