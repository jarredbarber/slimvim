use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use slimvim_render::atlas::GlyphAtlas;
use slimvim_render::frame::{GLYPH_STRIDE_FLOATS, QUAD_STRIDE_FLOATS, RenderFrame};
use slimvim_render::primitives::PRIMITIVE_STRIDE_FLOATS;
use thiserror::Error;

const INITIAL_INSTANCE_CAP_BYTES: u64 = 4096;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    resolution: [f32; 2],
    alpha_scale: f32,
    _pad: f32,
}

const QUAD_WGSL: &str = r#"
struct Uniforms {
    resolution: vec2<f32>,
    alpha_scale: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(
    @location(0) pos: vec2<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) color: vec4<f32>,
) -> VsOut {
    var out: VsOut;
    let px = rect.xy + pos * rect.zw;
    let clip = (px / u.resolution) * 2.0 - 1.0;
    out.position = vec4<f32>(clip.x, -clip.y, 0.0, 1.0);
    out.color = color;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(in.color.rgb, in.color.a * u.alpha_scale);
}
"#;

const GLYPH_WGSL: &str = r#"
struct Uniforms {
    resolution: vec2<f32>,
    alpha_scale: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

@group(1) @binding(0)
var u_atlas: texture_2d<f32>;
@group(1) @binding(1)
var u_atlas_sampler: sampler;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(
    @location(0) pos: vec2<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) uv_rect: vec4<f32>,
    @location(3) color: vec4<f32>,
) -> VsOut {
    var out: VsOut;
    let px = rect.xy + pos * rect.zw;
    let clip = (px / u.resolution) * 2.0 - 1.0;
    out.position = vec4<f32>(clip.x, -clip.y, 0.0, 1.0);
    out.uv = mix(uv_rect.xy, uv_rect.zw, pos);
    out.color = color;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let alpha = textureSample(u_atlas, u_atlas_sampler, in.uv).r;
    return vec4<f32>(in.color.rgb, in.color.a * alpha);
}
"#;

const PRIMITIVE_WGSL: &str = r#"
struct Uniforms {
    resolution: vec2<f32>,
    alpha_scale: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VsOut {
    @builtin(position) frag_pos: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) prim_meta: vec4<f32>,
};

fn glsl_mod(x: f32, y: f32) -> f32 {
    return x - y * floor(x / y);
}

@vertex
fn vs_main(
    @location(0) pos: vec2<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) prim_meta: vec4<f32>,
) -> VsOut {
    var out: VsOut;
    let px = rect.xy + pos * rect.zw;
    let clip = (px / u.resolution) * 2.0 - 1.0;
    out.frag_pos = vec4<f32>(clip.x, -clip.y, 0.0, 1.0);
    out.local = pos;
    out.size = rect.zw;
    out.color = color;
    out.prim_meta = prim_meta;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let kind: i32 = i32(in.prim_meta.x + 0.5);
    var alpha: f32 = 1.0;

    if kind == 1 {
        let px_coord = floor(in.frag_pos.xy);
        let cell = vec2<f32>(glsl_mod(px_coord.x, 2.0), glsl_mod(px_coord.y, 2.0));
        if in.prim_meta.y < 0.35 {
            alpha = select(0.0, 1.0, cell.x < 0.5 && cell.y < 0.5);
        } else if in.prim_meta.y < 0.65 {
            alpha = select(0.0, 1.0, abs(cell.x - cell.y) < 0.5);
        } else {
            alpha = select(1.0, 0.0, cell.x < 0.5 && cell.y < 0.5);
        }
    } else if kind == 2 {
        let p = in.local * in.size;
        let half_t = max(0.5, in.prim_meta.z * 0.5);
        let a = select(vec2<f32>(0.0, 0.0), vec2<f32>(0.0, in.size.y), in.prim_meta.y < 0.5);
        let b = select(in.size, vec2<f32>(in.size.x, 0.0), in.prim_meta.y < 0.5);
        let ab = b - a;
        let t = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-5), 0.0, 1.0);
        let dist = length(p - (a + ab * t));
        alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
    } else if kind == 3 {
        let corner: i32 = i32(in.prim_meta.y + 0.5);
        let p = in.local * in.size;
        let half_t = max(0.5, in.prim_meta.z * 0.5);
        let flip_x = (corner == 1 || corner == 2);
        let flip_y = (corner == 2 || corner == 3);
        let q = vec2<f32>(
            select(p.x, in.size.x - p.x, flip_x),
            select(p.y, in.size.y - p.y, flip_y),
        );
        let mid = in.size * 0.5;
        let r = min(mid.x, mid.y);
        let c = mid + vec2<f32>(r, r);
        var dist: f32 = 0.0;
        if q.x <= c.x && q.y <= c.y {
            dist = abs(length(q - c) - r);
        } else {
            let d_h = select(
                length(q - vec2<f32>(c.x, mid.y)),
                abs(q.y - mid.y),
                q.x >= c.x && q.x <= in.size.x,
            );
            let d_v = select(
                length(q - vec2<f32>(mid.x, c.y)),
                abs(q.x - mid.x),
                q.y >= c.y && q.y <= in.size.y,
            );
            dist = min(d_h, d_v);
        }
        alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
    } else if kind == 4 {
        let p = in.local * in.size;
        let period = max(in.prim_meta.y, 2.0);
        let half_t = max(0.5, in.prim_meta.z * 0.5);
        let amp = max(0.5, in.size.y * 0.5 - half_t - 0.5);
        let freq = 6.2831853 / period;
        let phase = (p.x + in.prim_meta.w) * freq;
        let wave_y = in.size.y * 0.5 + amp * sin(phase);
        let slope = amp * freq * cos(phase);
        let dist = abs(p.y - wave_y) / sqrt(1.0 + slope * slope);
        alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
    } else if kind == 5 {
        let p = in.local * in.size;
        let pitch = max(in.prim_meta.y, 2.0);
        let radius = max(0.6, in.prim_meta.z);
        let cell_x = glsl_mod(p.x + in.prim_meta.w, pitch) - pitch * 0.5;
        let dist = length(vec2<f32>(cell_x, p.y - in.size.y * 0.5));
        alpha = 1.0 - smoothstep(radius - 0.5, radius + 0.5, dist);
    } else if kind == 6 {
        let p = in.local * in.size;
        let pitch = max(in.prim_meta.y, 2.0);
        let dash_w = pitch * in.prim_meta.z;
        let local_x = glsl_mod(p.x + in.prim_meta.w, pitch);
        let dist = max(local_x - dash_w, -local_x);
        alpha = 1.0 - smoothstep(-0.5, 0.5, dist);
    }

    if alpha <= 0.0 {
        discard;
    }
    return vec4<f32>(in.color.rgb, in.color.a * alpha);
}
"#;

#[derive(Debug, Error)]
pub enum OffscreenTargetError {
    #[error("no compatible wgpu adapter found")]
    NoAdapter,
    #[error("failed to request wgpu device: {0}")]
    RequestDevice(#[from] wgpu::RequestDeviceError),
    #[error("offscreen surface dimensions must be non-zero")]
    InvalidDimensions,
    #[error("failed to map GPU readback staging buffer: {0}")]
    BufferMap(String),
    #[error("GPU device poll failed: {0}")]
    DevicePoll(String),
    #[error("surface needs reconfiguration (lost or outdated)")]
    SurfaceReconfigureNeeded,
    #[error("surface validation failed")]
    SurfaceValidation,
    #[error("surface is incompatible with adapter")]
    IncompatibleSurface,
}

struct DynamicInstanceBuffer {
    buffer: wgpu::Buffer,
    capacity_bytes: u64,
}

impl DynamicInstanceBuffer {
    fn new(device: &wgpu::Device, label: &str) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: INITIAL_INSTANCE_CAP_BYTES,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            buffer,
            capacity_bytes: INITIAL_INSTANCE_CAP_BYTES,
        }
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, label: &str, floats: &[f32]) -> u64 {
        let bytes = bytemuck::cast_slice::<f32, u8>(floats);
        let needed = bytes.len() as u64;
        if needed == 0 {
            return 0;
        }
        if needed > self.capacity_bytes {
            let next_cap = needed.max(self.capacity_bytes.saturating_mul(2)).max(1024);
            self.buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: next_cap,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.capacity_bytes = next_cap;
        }
        queue.write_buffer(&self.buffer, 0, bytes);
        needed
    }
}

/// Shared `wgpu` Metal (on macOS) / Vulkan+GLES (on Linux) renderer driving both
/// `winit` window surfaces and headless offscreen RGBA texture readback.
pub struct WgpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    target_format: wgpu::TextureFormat,
    unit_quad_vbo: wgpu::Buffer,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    atlas_bind_group_layout: wgpu::BindGroupLayout,
    atlas_sampler: wgpu::Sampler,
    atlas_texture: Option<wgpu::Texture>,
    atlas_bind_group: Option<wgpu::BindGroup>,
    atlas_tex_width: u32,
    atlas_tex_height: u32,
    quad_pipeline: wgpu::RenderPipeline,
    glyph_pipeline: wgpu::RenderPipeline,
    primitive_pipeline: wgpu::RenderPipeline,
    bg_vbo: DynamicInstanceBuffer,
    glyph_vbo: DynamicInstanceBuffer,
    primitive_vbo: DynamicInstanceBuffer,
    overlay_vbo: DynamicInstanceBuffer,
}

impl WgpuRenderer {
    /// Preferred backends: Metal on macOS, Vulkan/GLES elsewhere.
    #[must_use]
    pub fn preferred_backends() -> wgpu::Backends {
        if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::VULKAN | wgpu::Backends::GL
        }
    }

    /// Construct a `wgpu::Instance` using `preferred_backends()`.
    #[must_use]
    pub fn create_instance() -> wgpu::Instance {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: Self::preferred_backends(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        })
    }

    /// Create a headless offscreen `WgpuRenderer` without a window surface.
    pub fn new_headless() -> Result<Self, OffscreenTargetError> {
        let instance = Self::create_instance();
        let adapter = pollster::block_on(request_adapter_with_fallback(&instance, None))
            .ok_or(OffscreenTargetError::NoAdapter)?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("slimvim-headless-device"),
            ..Default::default()
        }))?;
        Ok(Self::from_device(
            device,
            queue,
            wgpu::TextureFormat::Rgba8Unorm,
        ))
    }

    /// Create a `WgpuRenderer` + `SurfaceConfiguration` bound to a live `wgpu::Surface`.
    pub fn new_for_surface(
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'_>,
        width: u32,
        height: u32,
    ) -> Result<(Self, wgpu::SurfaceConfiguration), OffscreenTargetError> {
        let adapter = pollster::block_on(request_adapter_with_fallback(instance, Some(surface)))
            .ok_or(OffscreenTargetError::NoAdapter)?;
        let caps = surface.get_capabilities(&adapter);
        let format = select_surface_format(&caps.formats)
            .ok_or(OffscreenTargetError::IncompatibleSurface)?;
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes
                .first()
                .copied()
                .unwrap_or(wgpu::PresentMode::Fifo)
        };
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("slimvim-surface-device"),
            ..Default::default()
        }))?;

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode,
            alpha_mode,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let renderer = Self::from_device(device, queue, format);
        Ok((renderer, config))
    }

    #[must_use]
    pub const fn device(&self) -> &wgpu::Device {
        &self.device
    }

    #[must_use]
    pub const fn target_format(&self) -> wgpu::TextureFormat {
        self.target_format
    }

    fn from_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        target_format: wgpu::TextureFormat,
    ) -> Self {
        let unit_quad_data: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let unit_quad_bytes = bytemuck::cast_slice(&unit_quad_data);
        let unit_quad_vbo = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("slimvim-unit-quad-vbo"),
            size: unit_quad_bytes.len() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&unit_quad_vbo, 0, unit_quad_bytes);

        let initial_uniforms = Uniforms {
            resolution: [800.0, 600.0],
            alpha_scale: 1.0,
            _pad: 0.0,
        };
        let uniform_bytes = bytemuck::bytes_of(&initial_uniforms);
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("slimvim-uniforms"),
            size: uniform_bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform_buffer, 0, uniform_bytes);

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("slimvim-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(std::mem::size_of::<Uniforms>() as u64),
                },
                count: None,
            }],
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("slimvim-uniform-bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        let atlas_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("slimvim-atlas-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("slimvim-atlas-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let quad_pipeline = create_quad_pipeline(&device, &uniform_bgl, target_format);
        let glyph_pipeline = create_glyph_pipeline(
            &device,
            &uniform_bgl,
            &atlas_bind_group_layout,
            target_format,
        );
        let primitive_pipeline = create_primitive_pipeline(&device, &uniform_bgl, target_format);

        Self {
            bg_vbo: DynamicInstanceBuffer::new(&device, "slimvim-bg-vbo"),
            glyph_vbo: DynamicInstanceBuffer::new(&device, "slimvim-glyph-vbo"),
            primitive_vbo: DynamicInstanceBuffer::new(&device, "slimvim-primitive-vbo"),
            overlay_vbo: DynamicInstanceBuffer::new(&device, "slimvim-overlay-vbo"),
            device,
            queue,
            target_format,
            unit_quad_vbo,
            uniform_buffer,
            uniform_bind_group,
            atlas_bind_group_layout,
            atlas_sampler,
            atlas_texture: None,
            atlas_bind_group: None,
            atlas_tex_width: 0,
            atlas_tex_height: 0,
            quad_pipeline,
            glyph_pipeline,
            primitive_pipeline,
        }
    }

    /// Reconfigure a live `wgpu::Surface` after resize or scale-factor updates.
    pub fn configure_surface(&self, surface: &wgpu::Surface<'_>, config: &wgpu::SurfaceConfiguration) {
        surface.configure(&self.device, config);
    }

    /// Render `RenderFrame` onto a `wgpu::Surface` and present it.
    pub fn render_to_surface(
        &mut self,
        surface: &wgpu::Surface<'_>,
        width: u32,
        height: u32,
        frame: &RenderFrame,
        atlas: &mut GlyphAtlas,
    ) -> Result<(), OffscreenTargetError> {
        let output = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                return Err(OffscreenTargetError::SurfaceReconfigureNeeded);
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(OffscreenTargetError::SurfaceValidation);
            }
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.render_to_view(&view, width.max(1), height.max(1), frame, atlas);
        output.present();
        Ok(())
    }

    /// Render `RenderFrame` into an offscreen GPU texture and read back tightly-packed
    /// `width * height * 4` RGBA8 pixels to CPU memory.
    pub fn render_offscreen_rgba(
        &mut self,
        width: u32,
        height: u32,
        frame: &RenderFrame,
        atlas: &mut GlyphAtlas,
    ) -> Result<Vec<u8>, OffscreenTargetError> {
        if width == 0 || height == 0 {
            return Err(OffscreenTargetError::InvalidDimensions);
        }

        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("slimvim-offscreen-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        self.render_to_view(&view, width, height, frame, atlas);

        let unpadded_bpr = width.saturating_mul(4);
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align).saturating_mul(align);
        let buffer_size = u64::from(padded_bpr).saturating_mul(u64::from(height));

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("slimvim-offscreen-readback"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("slimvim-offscreen-copy"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|err| OffscreenTargetError::DevicePoll(err.to_string()))?;
        rx.recv()
            .map_err(|err| OffscreenTargetError::BufferMap(err.to_string()))?
            .map_err(|err| OffscreenTargetError::BufferMap(err.to_string()))?;

        let mapped = slice.get_mapped_range();
        let mut rgba = Vec::with_capacity((unpadded_bpr as usize).saturating_mul(height as usize));
        let is_bgra = matches!(
            self.target_format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );

        for row in 0..height {
            let row_start = (row as usize).saturating_mul(padded_bpr as usize);
            let row_end = row_start.saturating_add(unpadded_bpr as usize);
            if let Some(row_bytes) = mapped.get(row_start..row_end) {
                if is_bgra {
                    for px in row_bytes.chunks_exact(4) {
                        if let [b, g, r, a] = px {
                            rgba.extend_from_slice(&[*r, *g, *b, *a]);
                        }
                    }
                } else {
                    rgba.extend_from_slice(row_bytes);
                }
            }
        }
        drop(mapped);
        staging.unmap();
        Ok(rgba)
    }

    fn upload_atlas_if_dirty(&mut self, atlas: &mut GlyphAtlas) {
        let w = atlas.width.max(1);
        let h = atlas.height.max(1);
        let needs_recreate =
            self.atlas_texture.is_none() || self.atlas_tex_width != w || self.atlas_tex_height != h;

        if needs_recreate {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("slimvim-glyph-atlas"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("slimvim-atlas-bg"),
                layout: &self.atlas_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.atlas_sampler),
                    },
                ],
            });
            self.atlas_texture = Some(tex);
            self.atlas_bind_group = Some(bind_group);
            self.atlas_tex_width = w;
            self.atlas_tex_height = h;
        }

        if !atlas.dirty {
            return;
        }
        let Some(tex) = &self.atlas_texture else {
            return;
        };

        if needs_recreate || atlas.needs_full_upload {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &atlas.pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        } else {
            let y_min = atlas.dirty_y_min().min(h);
            let y_max = atlas.dirty_y_max().min(h);
            if y_max > y_min {
                let row_count = y_max.saturating_sub(y_min);
                let byte_start = (y_min as usize).saturating_mul(w as usize);
                let byte_end = (y_max as usize).saturating_mul(w as usize);
                if let Some(sub_pixels) = atlas.pixels.get(byte_start..byte_end) {
                    self.queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d {
                                x: 0,
                                y: y_min,
                                z: 0,
                            },
                            aspect: wgpu::TextureAspect::All,
                        },
                        sub_pixels,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(w),
                            rows_per_image: Some(row_count),
                        },
                        wgpu::Extent3d {
                            width: w,
                            height: row_count,
                            depth_or_array_layers: 1,
                        },
                    );
                }
            }
        }
        atlas.clear_dirty();
    }

    fn render_to_view(
        &mut self,
        view: &wgpu::TextureView,
        width: u32,
        height: u32,
        frame: &RenderFrame,
        atlas: &mut GlyphAtlas,
    ) {
        self.upload_atlas_if_dirty(atlas);

        let uniforms = Uniforms {
            resolution: [width as f32, height as f32],
            alpha_scale: 1.0,
            _pad: 0.0,
        };
        self.queue
            .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));

        let bg_count = (frame.bg_instances.len() / QUAD_STRIDE_FLOATS) as u32;
        let bg_bytes = if bg_count > 0 {
            self.bg_vbo.upload(
                &self.device,
                &self.queue,
                "slimvim-bg-vbo",
                &frame.bg_instances,
            )
        } else {
            0
        };

        let glyph_count = (frame.glyph_instances.len() / GLYPH_STRIDE_FLOATS) as u32;
        let glyph_bytes = if glyph_count > 0 {
            self.glyph_vbo.upload(
                &self.device,
                &self.queue,
                "slimvim-glyph-vbo",
                &frame.glyph_instances,
            )
        } else {
            0
        };

        let prim_count = (frame.primitive_instances.len() / PRIMITIVE_STRIDE_FLOATS) as u32;
        let prim_bytes = if prim_count > 0 {
            self.primitive_vbo.upload(
                &self.device,
                &self.queue,
                "slimvim-primitive-vbo",
                &frame.primitive_instances,
            )
        } else {
            0
        };

        let overlay_count = (frame.overlay_instances.len() / QUAD_STRIDE_FLOATS) as u32;
        let overlay_bytes = if overlay_count > 0 {
            self.overlay_vbo.upload(
                &self.device,
                &self.queue,
                "slimvim-overlay-vbo",
                &frame.overlay_instances,
            )
        } else {
            0
        };

        let [cr, cg, cb, ca] = frame.default_bg_rgba;
        let clear_color = wgpu::Color {
            r: f64::from(cr),
            g: f64::from(cg),
            b: f64::from(cb),
            a: f64::from(ca.max(1.0)),
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("slimvim-render-encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("slimvim-main-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if let Some((sx, sy, sw, sh)) = compute_scissor_rect(frame, width, height) {
                pass.set_scissor_rect(sx, sy, sw, sh);

                if bg_count > 0 && bg_bytes > 0 {
                    pass.set_pipeline(&self.quad_pipeline);
                    pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                    pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                    pass.set_vertex_buffer(1, self.bg_vbo.buffer.slice(..bg_bytes));
                    pass.draw(0..4, 0..bg_count);
                }

                if glyph_count > 0
                    && glyph_bytes > 0
                    && let Some(atlas_bg) = &self.atlas_bind_group
                {
                    pass.set_pipeline(&self.glyph_pipeline);
                    pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                    pass.set_bind_group(1, atlas_bg, &[]);
                    pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                    pass.set_vertex_buffer(1, self.glyph_vbo.buffer.slice(..glyph_bytes));
                    pass.draw(0..4, 0..glyph_count);
                }

                if prim_count > 0 && prim_bytes > 0 {
                    pass.set_pipeline(&self.primitive_pipeline);
                    pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                    pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                    pass.set_vertex_buffer(1, self.primitive_vbo.buffer.slice(..prim_bytes));
                    pass.draw(0..4, 0..prim_count);
                }

                if overlay_count > 0 && overlay_bytes > 0 {
                    pass.set_pipeline(&self.quad_pipeline);
                    pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                    pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                    pass.set_vertex_buffer(1, self.overlay_vbo.buffer.slice(..overlay_bytes));
                    pass.draw(0..4, 0..overlay_count);
                }
            }
        }

        self.queue.submit(Some(encoder.finish()));
    }
}

async fn request_adapter_with_fallback(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> Option<wgpu::Adapter> {
    if let Ok(adapter) = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: surface,
            force_fallback_adapter: false,
        })
        .await
    {
        return Some(adapter);
    }

    instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: surface,
            force_fallback_adapter: true,
        })
        .await
        .ok()
}

fn select_surface_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    // Prefer linear UNORM formats so hex theme colors match WebGL2 byte-for-byte without double gamma.
    for preferred in [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8Unorm,
    ] {
        if formats.contains(&preferred) {
            return Some(preferred);
        }
    }
    formats.first().copied()
}

fn compute_scissor_rect(frame: &RenderFrame, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let sx = frame.clip_rect.x.max(0.0).floor() as u32;
    let sy = frame.clip_rect.y.max(0.0).floor() as u32;
    let ex = (frame.clip_rect.x + frame.clip_rect.w)
        .max(0.0)
        .ceil()
        .min(width as f32) as u32;
    let ey = (frame.clip_rect.y + frame.clip_rect.h)
        .max(0.0)
        .ceil()
        .min(height as f32) as u32;
    let sw = ex.saturating_sub(sx);
    let sh = ey.saturating_sub(sy);
    if sw == 0 || sh == 0 || sx >= width || sy >= height {
        None
    } else {
        Some((sx, sy, sw, sh))
    }
}

fn unit_quad_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![0 => Float32x2];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<[f32; 2]>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &ATTRS,
    }
}

fn alpha_blend_target(format: wgpu::TextureFormat) -> wgpu::ColorTargetState {
    wgpu::ColorTargetState {
        format,
        blend: Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        }),
        write_mask: wgpu::ColorWrites::ALL,
    }
}

fn create_quad_pipeline(
    device: &wgpu::Device,
    uniform_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const INSTANCE_ATTRS: [wgpu::VertexAttribute; 2] =
        wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4];
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("slimvim-quad-shader"),
        source: wgpu::ShaderSource::Wgsl(QUAD_WGSL.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("slimvim-quad-layout"),
        bind_group_layouts: &[Some(uniform_bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("slimvim-quad-pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[
                unit_quad_vertex_layout(),
                wgpu::VertexBufferLayout {
                    array_stride: (QUAD_STRIDE_FLOATS * std::mem::size_of::<f32>()) as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &INSTANCE_ATTRS,
                },
            ],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(alpha_blend_target(format))],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn create_glyph_pipeline(
    device: &wgpu::Device,
    uniform_bgl: &wgpu::BindGroupLayout,
    atlas_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const INSTANCE_ATTRS: [wgpu::VertexAttribute; 3] =
        wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4, 3 => Float32x4];
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("slimvim-glyph-shader"),
        source: wgpu::ShaderSource::Wgsl(GLYPH_WGSL.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("slimvim-glyph-layout"),
        bind_group_layouts: &[Some(uniform_bgl), Some(atlas_bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("slimvim-glyph-pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[
                unit_quad_vertex_layout(),
                wgpu::VertexBufferLayout {
                    array_stride: (GLYPH_STRIDE_FLOATS * std::mem::size_of::<f32>()) as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &INSTANCE_ATTRS,
                },
            ],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(alpha_blend_target(format))],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn create_primitive_pipeline(
    device: &wgpu::Device,
    uniform_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const INSTANCE_ATTRS: [wgpu::VertexAttribute; 3] =
        wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4, 3 => Float32x4];
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("slimvim-primitive-shader"),
        source: wgpu::ShaderSource::Wgsl(PRIMITIVE_WGSL.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("slimvim-primitive-layout"),
        bind_group_layouts: &[Some(uniform_bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("slimvim-primitive-pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[
                unit_quad_vertex_layout(),
                wgpu::VertexBufferLayout {
                    array_stride: (PRIMITIVE_STRIDE_FLOATS * std::mem::size_of::<f32>()) as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &INSTANCE_ATTRS,
                },
            ],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(alpha_blend_target(format))],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}
