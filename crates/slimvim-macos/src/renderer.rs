use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use slimvim_render::atlas::GlyphAtlas;
use slimvim_render::frame::{
    GLYPH_STRIDE_FLOATS, LayerKind, QUAD_STRIDE_FLOATS, RenderClipRect, RenderFrame,
};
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
    } else if kind == 7 {
        let half_size = in.size * 0.5;
        let p = abs(in.local * in.size - half_size);
        let half_t = max(0.5, in.prim_meta.z * 0.5);
        let r = clamp(in.prim_meta.y, half_t, min(half_size.x, half_size.y));
        let q = p - (half_size - vec2<f32>(r, r));
        let sdf = length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - r;
        let dist = abs(sdf + half_t);
        alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
    }

    if alpha <= 0.0 {
        discard;
    }
    return vec4<f32>(in.color.rgb, in.color.a * alpha);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlurUniforms {
    texel_dir: [f32; 2],
    _pad: [f32; 2],
}

const BLUR_WGSL: &str = r#"
struct BlurUniforms {
    texel_dir: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> bu: BlurUniforms;

@group(1) @binding(0)
var u_tex: texture_2d<f32>;
@group(1) @binding(1)
var u_tex_sampler: sampler;

struct FullscreenOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@location(0) pos: vec2<f32>) -> FullscreenOut {
    var out: FullscreenOut;
    out.position = vec4<f32>(pos.x * 2.0 - 1.0, 1.0 - pos.y * 2.0, 0.0, 1.0);
    out.uv = pos;
    return out;
}

@fragment
fn fs_main(in: FullscreenOut) -> @location(0) vec4<f32> {
    var sum = textureSample(u_tex, u_tex_sampler, in.uv) * 0.227027;
    sum += textureSample(u_tex, u_tex_sampler, in.uv + bu.texel_dir * 1.384615) * 0.316216;
    sum += textureSample(u_tex, u_tex_sampler, in.uv - bu.texel_dir * 1.384615) * 0.316216;
    sum += textureSample(u_tex, u_tex_sampler, in.uv + bu.texel_dir * 3.230769) * 0.070270;
    sum += textureSample(u_tex, u_tex_sampler, in.uv - bu.texel_dir * 3.230769) * 0.070270;
    return vec4<f32>(sum.rgb, 1.0);
}
"#;

const BLIT_WGSL: &str = r#"
@group(0) @binding(0)
var u_tex: texture_2d<f32>;
@group(0) @binding(1)
var u_tex_sampler: sampler;

struct FullscreenOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@location(0) pos: vec2<f32>) -> FullscreenOut {
    var out: FullscreenOut;
    out.position = vec4<f32>(pos.x * 2.0 - 1.0, 1.0 - pos.y * 2.0, 0.0, 1.0);
    out.uv = pos;
    return out;
}

@fragment
fn fs_main(in: FullscreenOut) -> @location(0) vec4<f32> {
    let c = textureSample(u_tex, u_tex_sampler, in.uv);
    return vec4<f32>(c.rgb, 1.0);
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

const DEFAULT_FLOATING_OPACITY: f32 = 0.90;

struct BlurTargets {
    width: u32,
    height: u32,
    blur_width: u32,
    blur_height: u32,
    scene_view: wgpu::TextureView,
    scene_bind_group: wgpu::BindGroup,
    blur_temp_view: wgpu::TextureView,
    blur_temp_bind_group: wgpu::BindGroup,
    blur_out_view: wgpu::TextureView,
    blur_out_bind_group: wgpu::BindGroup,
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
    float_uniform_buffer: wgpu::Buffer,
    float_uniform_bind_group: wgpu::BindGroup,
    blur_h_uniform_buffer: wgpu::Buffer,
    blur_h_bind_group: wgpu::BindGroup,
    blur_v_uniform_buffer: wgpu::Buffer,
    blur_v_bind_group: wgpu::BindGroup,
    atlas_bind_group_layout: wgpu::BindGroupLayout,
    atlas_sampler: wgpu::Sampler,
    linear_sampler: wgpu::Sampler,
    atlas_texture: Option<wgpu::Texture>,
    atlas_bind_group: Option<wgpu::BindGroup>,
    atlas_tex_width: u32,
    atlas_tex_height: u32,
    quad_pipeline: wgpu::RenderPipeline,
    glyph_pipeline: wgpu::RenderPipeline,
    primitive_pipeline: wgpu::RenderPipeline,
    blur_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,
    bg_vbo: DynamicInstanceBuffer,
    glyph_vbo: DynamicInstanceBuffer,
    primitive_vbo: DynamicInstanceBuffer,
    overlay_vbo: DynamicInstanceBuffer,
    shadow_vbo: DynamicInstanceBuffer,
    blur_targets: Option<BlurTargets>,
    floating_opacity: f32,
    backdrop_blur: bool,
    scale_factor: f32,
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

        let float_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("slimvim-float-uniforms"),
            size: uniform_bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&float_uniform_buffer, 0, uniform_bytes);
        let float_uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("slimvim-float-uniform-bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: float_uniform_buffer.as_entire_binding(),
            }],
        });

        let initial_blur = BlurUniforms {
            texel_dir: [0.0, 0.0],
            _pad: [0.0, 0.0],
        };
        let blur_bytes = bytemuck::bytes_of(&initial_blur);
        let blur_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("slimvim-blur-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(std::mem::size_of::<BlurUniforms>() as u64),
                },
                count: None,
            }],
        });
        let blur_h_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("slimvim-blur-h-uniforms"),
            size: blur_bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&blur_h_uniform_buffer, 0, blur_bytes);
        let blur_h_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("slimvim-blur-h-bg"),
            layout: &blur_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: blur_h_uniform_buffer.as_entire_binding(),
            }],
        });
        let blur_v_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("slimvim-blur-v-uniforms"),
            size: blur_bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&blur_v_uniform_buffer, 0, blur_bytes);
        let blur_v_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("slimvim-blur-v-bg"),
            layout: &blur_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: blur_v_uniform_buffer.as_entire_binding(),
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

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("slimvim-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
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
        let blur_pipeline = create_fullscreen_pipeline(
            &device,
            "slimvim-blur",
            BLUR_WGSL,
            &[Some(&blur_bgl), Some(&atlas_bind_group_layout)],
            target_format,
        );
        let blit_pipeline = create_fullscreen_pipeline(
            &device,
            "slimvim-blit",
            BLIT_WGSL,
            &[Some(&atlas_bind_group_layout)],
            target_format,
        );

        Self {
            bg_vbo: DynamicInstanceBuffer::new(&device, "slimvim-bg-vbo"),
            glyph_vbo: DynamicInstanceBuffer::new(&device, "slimvim-glyph-vbo"),
            primitive_vbo: DynamicInstanceBuffer::new(&device, "slimvim-primitive-vbo"),
            overlay_vbo: DynamicInstanceBuffer::new(&device, "slimvim-overlay-vbo"),
            shadow_vbo: DynamicInstanceBuffer::new(&device, "slimvim-shadow-vbo"),
            device,
            queue,
            target_format,
            unit_quad_vbo,
            uniform_buffer,
            uniform_bind_group,
            float_uniform_buffer,
            float_uniform_bind_group,
            blur_h_uniform_buffer,
            blur_h_bind_group,
            blur_v_uniform_buffer,
            blur_v_bind_group,
            atlas_bind_group_layout,
            atlas_sampler,
            linear_sampler,
            atlas_texture: None,
            atlas_bind_group: None,
            atlas_tex_width: 0,
            atlas_tex_height: 0,
            quad_pipeline,
            glyph_pipeline,
            primitive_pipeline,
            blur_pipeline,
            blit_pipeline,
            blur_targets: None,
            floating_opacity: DEFAULT_FLOATING_OPACITY,
            backdrop_blur: true,
            scale_factor: 1.0,
        }
    }

    pub fn set_scale_factor(&mut self, dpr: f32) {
        self.scale_factor = slimvim_render::atlas::clamp_dpr(dpr);
    }

    #[must_use]
    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub fn set_floating_opacity(&mut self, opacity: f32) {
        self.floating_opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            DEFAULT_FLOATING_OPACITY
        };
    }

    #[must_use]
    pub const fn floating_opacity(&self) -> f32 {
        self.floating_opacity
    }

    pub fn set_backdrop_blur(&mut self, enabled: bool) {
        self.backdrop_blur = enabled;
    }

    #[must_use]
    pub const fn backdrop_blur(&self) -> bool {
        self.backdrop_blur
    }

    fn ensure_blur_targets(&mut self, width: u32, height: u32) {
        let bw = (width / 2).max(1);
        let bh = (height / 2).max(1);
        if let Some(ref targets) = self.blur_targets
            && targets.width == width
            && targets.height == height
        {
            return;
        }
        let (scene_view, scene_bind_group) = self.create_render_target(width, height, "slimvim-scene");
        let (blur_temp_view, blur_temp_bind_group) =
            self.create_render_target(bw, bh, "slimvim-blur-temp");
        let (blur_out_view, blur_out_bind_group) =
            self.create_render_target(bw, bh, "slimvim-blur-out");
        self.blur_targets = Some(BlurTargets {
            width,
            height,
            blur_width: bw,
            blur_height: bh,
            scene_view,
            scene_bind_group,
            blur_temp_view,
            blur_temp_bind_group,
            blur_out_view,
            blur_out_bind_group,
        });
    }

    fn create_render_target(
        &self,
        width: u32,
        height: u32,
        label: &str,
    ) -> (wgpu::TextureView, wgpu::BindGroup) {
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.atlas_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });
        (view, bg)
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
                    let (pixels, _) = row_bytes.as_chunks::<4>();
                    for &[b, g, r, a] in pixels {
                        rgba.extend_from_slice(&[r, g, b, a]);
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

        let float_uniforms = Uniforms {
            resolution: [width as f32, height as f32],
            alpha_scale: self.floating_opacity,
            _pad: 0.0,
        };
        self.queue.write_buffer(
            &self.float_uniform_buffer,
            0,
            bytemuck::bytes_of(&float_uniforms),
        );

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

        let has_translucent_floats = frame
            .layers
            .iter()
            .any(|l| l.kind == LayerKind::Overlay && l.has_blend);

        let mut shadow_floats: Vec<f32> = Vec::new();
        let mut layer_shadows: Vec<(u32, u32)> = Vec::with_capacity(frame.layers.len());
        for layer in &frame.layers {
            if layer.kind == LayerKind::Overlay && layer.has_blend {
                let start = (shadow_floats.len() / QUAD_STRIDE_FLOATS) as u32;
                append_elevation_shadow_quads(&mut shadow_floats, &layer.clip_rect, self.scale_factor);
                let end = (shadow_floats.len() / QUAD_STRIDE_FLOATS) as u32;
                layer_shadows.push((start, end.saturating_sub(start)));
            } else {
                layer_shadows.push((0, 0));
            }
        }
        let shadow_bytes = if !shadow_floats.is_empty() {
            self.shadow_vbo.upload(
                &self.device,
                &self.queue,
                "slimvim-shadow-vbo",
                &shadow_floats,
            )
        } else {
            0
        };

        let use_blur = has_translucent_floats && self.backdrop_blur && self.floating_opacity < 1.0;
        if use_blur {
            self.ensure_blur_targets(width, height);
            let blur_radius_px = 1.5_f32;
            let safe_w = (width.max(1)) as f32;
            let safe_h = (height.max(1)) as f32;
            let h_uni = BlurUniforms {
                texel_dir: [blur_radius_px / safe_w, 0.0],
                _pad: [0.0, 0.0],
            };
            let v_uni = BlurUniforms {
                texel_dir: [0.0, blur_radius_px / safe_h],
                _pad: [0.0, 0.0],
            };
            self.queue
                .write_buffer(&self.blur_h_uniform_buffer, 0, bytemuck::bytes_of(&h_uni));
            self.queue
                .write_buffer(&self.blur_v_uniform_buffer, 0, bytemuck::bytes_of(&v_uni));
        }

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

        if frame.layers.is_empty() {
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

            if let Some((sx, sy, sw, sh)) = compute_rect_scissor(&frame.clip_rect, width, height) {
                pass.set_scissor_rect(sx, sy, sw, sh);
                self.draw_ranges(
                    &mut pass,
                    &self.uniform_bind_group,
                    0..bg_count,
                    0..glyph_count,
                    0..prim_count,
                    0..overlay_count,
                    bg_bytes,
                    glyph_bytes,
                    prim_bytes,
                    overlay_bytes,
                );
            }
            drop(pass);
            self.queue.submit(Some(encoder.finish()));
            return;
        }

        let targets_opt = if use_blur {
            self.blur_targets.as_ref()
        } else {
            None
        };
        let scene_target_view = targets_opt.map_or(view, |t| &t.scene_view);

        let mut next_load = wgpu::LoadOp::Clear(clear_color);
        let mut cursor = 0usize;
        let total_layers = frame.layers.len();

        while cursor < total_layers {
            if let Some(layer) = frame.layers.get(cursor)
                && layer.kind == LayerKind::Overlay
                && layer.has_blend
                && let Some(targets) = targets_opt
            {
                if matches!(next_load, wgpu::LoadOp::Clear(_)) {
                    let _empty_clear = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("slimvim-clear-pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: scene_target_view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: next_load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    next_load = wgpu::LoadOp::Load;
                }
                self.encode_blur_passes(&mut encoder, targets, &layer.clip_rect, width, height);
            }

            let mut seg_end = cursor + 1;
            if targets_opt.is_some() {
                while let Some(next_layer) = frame.layers.get(seg_end) {
                    if next_layer.kind == LayerKind::Overlay && next_layer.has_blend {
                        break;
                    }
                    seg_end += 1;
                }
            } else {
                seg_end = total_layers;
            }

            {
                let load = next_load;
                next_load = wgpu::LoadOp::Load;
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("slimvim-layer-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: scene_target_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });

                for idx in cursor..seg_end {
                    let Some(layer) = frame.layers.get(idx) else {
                        continue;
                    };
                    let is_float = layer.kind == LayerKind::Overlay && layer.has_blend;
                    if is_float {
                        if let Some(&(sh_start, sh_count)) = layer_shadows.get(idx)
                            && sh_count > 0
                            && shadow_bytes > 0
                        {
                            pass.set_scissor_rect(0, 0, width.max(1), height.max(1));
                            pass.set_pipeline(&self.quad_pipeline);
                            pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                            pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                            pass.set_vertex_buffer(1, self.shadow_vbo.buffer.slice(..shadow_bytes));
                            pass.draw(0..4, sh_start..sh_start.saturating_add(sh_count));
                        }

                        if let Some((sx, sy, sw, sh)) =
                            compute_rect_scissor(&layer.clip_rect, width, height)
                        {
                            if let Some(targets) = targets_opt {
                                pass.set_scissor_rect(sx, sy, sw, sh);
                                pass.set_pipeline(&self.blit_pipeline);
                                pass.set_bind_group(0, &targets.blur_out_bind_group, &[]);
                                pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                                pass.draw(0..4, 0..1);
                            }
                        } else {
                            continue;
                        }
                    }

                    if let Some((sx, sy, sw, sh)) =
                        compute_rect_scissor(&layer.clip_rect, width, height)
                    {
                        pass.set_scissor_rect(sx, sy, sw, sh);
                        let bg_uni = if is_float {
                            &self.float_uniform_bind_group
                        } else {
                            &self.uniform_bind_group
                        };
                        self.draw_ranges(
                            &mut pass,
                            bg_uni,
                            (layer.bg.start as u32)
                                ..(layer.bg.start.saturating_add(layer.bg.count) as u32),
                            (layer.glyph.start as u32)
                                ..(layer.glyph.start.saturating_add(layer.glyph.count) as u32),
                            (layer.primitive.start as u32)
                                ..(layer.primitive.start.saturating_add(layer.primitive.count)
                                    as u32),
                            (layer.overlay.start as u32)
                                ..(layer.overlay.start.saturating_add(layer.overlay.count) as u32),
                            bg_bytes,
                            glyph_bytes,
                            prim_bytes,
                            overlay_bytes,
                        );
                    }
                }
            }

            cursor = seg_end;
        }

        if let Some(targets) = targets_opt {
            let mut blit_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("slimvim-final-blit-pass"),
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
            blit_pass.set_scissor_rect(0, 0, width.max(1), height.max(1));
            blit_pass.set_pipeline(&self.blit_pipeline);
            blit_pass.set_bind_group(0, &targets.scene_bind_group, &[]);
            blit_pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
            blit_pass.draw(0..4, 0..1);
        }

        self.queue.submit(Some(encoder.finish()));
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ranges<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        bg_uniform_bg: &'a wgpu::BindGroup,
        bg_range: std::ops::Range<u32>,
        glyph_range: std::ops::Range<u32>,
        prim_range: std::ops::Range<u32>,
        overlay_range: std::ops::Range<u32>,
        bg_bytes: u64,
        glyph_bytes: u64,
        prim_bytes: u64,
        overlay_bytes: u64,
    ) {
        if !bg_range.is_empty() && bg_bytes > 0 {
            pass.set_pipeline(&self.quad_pipeline);
            pass.set_bind_group(0, bg_uniform_bg, &[]);
            pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
            pass.set_vertex_buffer(1, self.bg_vbo.buffer.slice(..bg_bytes));
            pass.draw(0..4, bg_range);
        }

        if !glyph_range.is_empty()
            && glyph_bytes > 0
            && let Some(atlas_bg) = &self.atlas_bind_group
        {
            pass.set_pipeline(&self.glyph_pipeline);
            pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            pass.set_bind_group(1, atlas_bg, &[]);
            pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
            pass.set_vertex_buffer(1, self.glyph_vbo.buffer.slice(..glyph_bytes));
            pass.draw(0..4, glyph_range);
        }

        if !prim_range.is_empty() && prim_bytes > 0 {
            pass.set_pipeline(&self.primitive_pipeline);
            pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
            pass.set_vertex_buffer(1, self.primitive_vbo.buffer.slice(..prim_bytes));
            pass.draw(0..4, prim_range);
        }

        if !overlay_range.is_empty() && overlay_bytes > 0 {
            pass.set_pipeline(&self.quad_pipeline);
            pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
            pass.set_vertex_buffer(1, self.overlay_vbo.buffer.slice(..overlay_bytes));
            pass.draw(0..4, overlay_range);
        }
    }

    fn encode_blur_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        targets: &BlurTargets,
        clip: &RenderClipRect,
        full_w: u32,
        full_h: u32,
    ) {
        let blur_radius_px = 1.5_f32;
        let pad_vert_full = (blur_radius_px * 3.5).ceil() + 10.0;
        let pad_out_full = 4.0_f32;

        // Horizontal pass: scene_view -> blur_temp_view
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("slimvim-blur-h-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &targets.blur_temp_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some((sx, sy, sw, sh)) = compute_blur_scissor_rect(
                clip,
                full_w,
                full_h,
                targets.blur_width,
                targets.blur_height,
                pad_out_full,
                pad_vert_full,
            ) {
                pass.set_scissor_rect(sx, sy, sw, sh);
                pass.set_pipeline(&self.blur_pipeline);
                pass.set_bind_group(0, &self.blur_h_bind_group, &[]);
                pass.set_bind_group(1, &targets.scene_bind_group, &[]);
                pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                pass.draw(0..4, 0..1);
            }
        }

        // Vertical pass: blur_temp_view -> blur_out_view
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("slimvim-blur-v-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &targets.blur_out_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some((sx, sy, sw, sh)) = compute_blur_scissor_rect(
                clip,
                full_w,
                full_h,
                targets.blur_width,
                targets.blur_height,
                pad_out_full,
                pad_out_full,
            ) {
                pass.set_scissor_rect(sx, sy, sw, sh);
                pass.set_pipeline(&self.blur_pipeline);
                pass.set_bind_group(0, &self.blur_v_bind_group, &[]);
                pass.set_bind_group(1, &targets.blur_temp_bind_group, &[]);
                pass.set_vertex_buffer(0, self.unit_quad_vbo.slice(..));
                pass.draw(0..4, 0..1);
            }
        }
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

fn append_elevation_shadow_quads(out: &mut Vec<f32>, rect: &RenderClipRect, dpr: f32) {
    let dpr = slimvim_render::atlas::clamp_dpr(dpr);
    let steps = [
        (-8.0_f32 * dpr, -3.0_f32 * dpr, 16.0_f32 * dpr, 18.0_f32 * dpr, 0.12_f32),
        (-4.0_f32 * dpr, -dpr, 8.0_f32 * dpr, 10.0_f32 * dpr, 0.18_f32),
        (-dpr, dpr, 2.0_f32 * dpr, 4.0_f32 * dpr, 0.24_f32),
    ];
    for (dx, dy, dw, dh, alpha) in steps {
        let w = (rect.w + dw).max(0.0);
        let h = (rect.h + dh).max(0.0);
        if w > 0.0 && h > 0.0 {
            out.extend_from_slice(&[rect.x + dx, rect.y + dy, w, h, 0.0, 0.0, 0.0, alpha]);
        }
    }
}

fn compute_rect_scissor(
    rect: &RenderClipRect,
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let sx = rect.x.max(0.0).floor() as u32;
    let sy = rect.y.max(0.0).floor() as u32;
    let ex = (rect.x + rect.w).max(0.0).ceil().min(width as f32) as u32;
    let ey = (rect.y + rect.h).max(0.0).ceil().min(height as f32) as u32;
    let sw = ex.saturating_sub(sx);
    let sh = ey.saturating_sub(sy);
    if sw == 0 || sh == 0 || sx >= width || sy >= height {
        None
    } else {
        Some((sx, sy, sw, sh))
    }
}

fn compute_blur_scissor_rect(
    rect: &RenderClipRect,
    full_w: u32,
    full_h: u32,
    blur_w: u32,
    blur_h: u32,
    pad_x_full: f32,
    pad_y_full: f32,
) -> Option<(u32, u32, u32, u32)> {
    if blur_w == 0 || blur_h == 0 || full_w == 0 || full_h == 0 {
        return None;
    }
    let scale_x = blur_w as f32 / full_w as f32;
    let scale_y = blur_h as f32 / full_h as f32;
    let x0 = (((rect.x - pad_x_full) * scale_x).floor() - 1.0)
        .max(0.0)
        .min(blur_w as f32) as u32;
    let x1 = (((rect.x + rect.w + pad_x_full) * scale_x).ceil() + 1.0)
        .max(0.0)
        .min(blur_w as f32) as u32;
    let y0 = (((rect.y - pad_y_full) * scale_y).floor() - 1.0)
        .max(0.0)
        .min(blur_h as f32) as u32;
    let y1 = (((rect.y + rect.h + pad_y_full) * scale_y).ceil() + 1.0)
        .max(0.0)
        .min(blur_h as f32) as u32;
    let sw = x1.saturating_sub(x0);
    let sh = y1.saturating_sub(y0);
    if sw == 0 || sh == 0 {
        None
    } else {
        Some((x0, y0, sw, sh))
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

fn create_instanced_pipeline(
    device: &wgpu::Device,
    prefix: &str,
    wgsl: &str,
    bind_group_layouts: &[Option<&wgpu::BindGroupLayout>],
    instance_stride_floats: usize,
    instance_attrs: &[wgpu::VertexAttribute],
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let shader_label = format!("{prefix}-shader");
    let layout_label = format!("{prefix}-layout");
    let pipeline_label = format!("{prefix}-pipeline");
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(&shader_label),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(&layout_label),
        bind_group_layouts,
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(&pipeline_label),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[
                unit_quad_vertex_layout(),
                wgpu::VertexBufferLayout {
                    array_stride: (instance_stride_floats * std::mem::size_of::<f32>()) as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: instance_attrs,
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

fn create_fullscreen_pipeline(
    device: &wgpu::Device,
    prefix: &str,
    wgsl: &str,
    bind_group_layouts: &[Option<&wgpu::BindGroupLayout>],
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let shader_label = format!("{prefix}-shader");
    let layout_label = format!("{prefix}-layout");
    let pipeline_label = format!("{prefix}-pipeline");
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(&shader_label),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(&layout_label),
        bind_group_layouts,
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(&pipeline_label),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[unit_quad_vertex_layout()],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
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

fn create_quad_pipeline(
    device: &wgpu::Device,
    uniform_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const INSTANCE_ATTRS: [wgpu::VertexAttribute; 2] =
        wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4];
    create_instanced_pipeline(
        device,
        "slimvim-quad",
        QUAD_WGSL,
        &[Some(uniform_bgl)],
        QUAD_STRIDE_FLOATS,
        &INSTANCE_ATTRS,
        format,
    )
}

fn create_glyph_pipeline(
    device: &wgpu::Device,
    uniform_bgl: &wgpu::BindGroupLayout,
    atlas_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const INSTANCE_ATTRS: [wgpu::VertexAttribute; 3] =
        wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4, 3 => Float32x4];
    create_instanced_pipeline(
        device,
        "slimvim-glyph",
        GLYPH_WGSL,
        &[Some(uniform_bgl), Some(atlas_bgl)],
        GLYPH_STRIDE_FLOATS,
        &INSTANCE_ATTRS,
        format,
    )
}

fn create_primitive_pipeline(
    device: &wgpu::Device,
    uniform_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const INSTANCE_ATTRS: [wgpu::VertexAttribute; 3] =
        wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4, 3 => Float32x4];
    create_instanced_pipeline(
        device,
        "slimvim-primitive",
        PRIMITIVE_WGSL,
        &[Some(uniform_bgl)],
        PRIMITIVE_STRIDE_FLOATS,
        &INSTANCE_ATTRS,
        format,
    )
}
