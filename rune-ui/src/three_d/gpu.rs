//! Headless `wgpu 31` 3D renderer + CPU software rasterizer fallback + PNG encoder.
//!
//! Used identically by both the interactive Rune viewport (publishing frames to
//! `rune::native_surface::NativeSurface` via `Format::Rgbx` at up to 60 fps) and
//! offscreen `render_png` snapshots.
//!
//! Features:
//! - Warm-studio 3-point (key/fill/rim) + hemisphere + ambient PBR/Blinn-Phong
//!   lighting matching `crates/desktop/ui/src/components/model3d/theme.ts`
//! - ACES Filmic tone mapping (`exposure = 1.05`) + linear-to-sRGB output
//!   matching `StageCanvas.tsx`
//! - Procedural anti-aliased power-of-10 ground grid (`fwidth` cell + section lines
//!   with smooth radial distance fade) matching drei `<Grid>`
//! - 4x MSAA + `Depth32Float` depth buffer
//! - Zero optional GPU features (`wgpu::Features::empty()`): wireframe is drawn
//!   via a portable `LineList` pipeline so it works on 100% of Metal/Vulkan/DX12 GPUs
//! - Cached GPU render targets & scene vertex/index buffers so camera orbit/zoom
//!   performs zero per-frame GPU buffer allocations

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use bytemuck::{Pod, Zeroable};

use crate::three_d::camera::{
    CameraSpec, camera_position, grid_sizing, normalize3, project_world_to_pixel, view_proj_f32,
};
use crate::three_d::geometry::{LineVertex, MeshVertex, PointInstance, RenderScene};
use crate::three_d::theme::{ModelTheme, linear_to_srgb_channel, srgb_to_linear};

const MSAA_SAMPLES: u32 = 4;

/// Uniform buffer uploaded once per frame to all shaders (std140-aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct FrameUniforms {
    view_proj: [[f32; 4]; 4],
    /// `[eye.x, eye.y, eye.z, exposure]`
    eye_exposure: [f32; 4],
    /// `[viewport_w, viewport_h, dpr, ambient_intensity]`
    viewport_ambient: [f32; 4],
    /// `[hemi_sky.rgb, hemi_intensity]` (linear RGB)
    hemi_sky: [f32; 4],
    /// `[hemi_ground.rgb, 0.0]` (linear RGB)
    hemi_ground: [f32; 4],
    /// `[key_dir.xyz, key_intensity]`
    key_dir: [f32; 4],
    /// `[key_color.rgb, 0.0]` (linear RGB)
    key_color: [f32; 4],
    /// `[fill_dir.xyz, fill_intensity]`
    fill_dir: [f32; 4],
    /// `[fill_color.rgb, 0.0]` (linear RGB)
    fill_color: [f32; 4],
    /// `[rim_dir.xyz, rim_intensity]`
    rim_dir: [f32; 4],
    /// `[rim_color.rgb, 0.0]` (linear RGB)
    rim_color: [f32; 4],
    /// `[grid_y, cell_size, section_size, fade_distance]`
    grid_params: [f32; 4],
    /// `[grid_cell_lin.rgb, grid_center_x]`
    grid_cell: [f32; 4],
    /// `[grid_section_lin.rgb, grid_center_z]`
    grid_section: [f32; 4],
}

/// Parameters controlling a single rendered frame.
pub struct RenderParams<'a> {
    pub scene: &'a RenderScene,
    pub camera: &'a CameraSpec,
    pub theme: &'a ModelTheme,
    pub width: u32,
    pub height: u32,
    pub dpr: f32,
    pub wireframe: bool,
    pub overlay_lines: &'a [LineVertex],
}

struct RenderTargets {
    width: u32,
    height: u32,
    padded_row: u32,
    _msaa_tex: wgpu::Texture,
    msaa_view: wgpu::TextureView,
    resolve_tex: wgpu::Texture,
    resolve_view: wgpu::TextureView,
    _depth_tex: wgpu::Texture,
    depth_view: wgpu::TextureView,
    readback_buf: wgpu::Buffer,
}

struct CachedSceneBuffers {
    revision: u64,
    vertex_buf: Option<wgpu::Buffer>,
    index_buf: Option<wgpu::Buffer>,
    index_count: u32,
    wire_buf: Option<wgpu::Buffer>,
    wire_count: u32,
    line_buf: Option<wgpu::Buffer>,
    line_count: u32,
    point_buf: Option<wgpu::Buffer>,
    point_count: u32,
}

struct GpuState {
    device: wgpu::Device,
    queue: wgpu::Queue,
    lost: Arc<AtomicBool>,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    mesh_pipeline: wgpu::RenderPipeline,
    grid_pipeline: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    point_pipeline: wgpu::RenderPipeline,
    targets: Option<RenderTargets>,
    cached_scene: Option<CachedSceneBuffers>,
}

enum GpuSlot {
    Uninitialized,
    Ready(GpuState),
    Unavailable(String),
}

static GPU: OnceLock<Mutex<GpuSlot>> = OnceLock::new();

fn gpu_slot() -> &'static Mutex<GpuSlot> {
    GPU.get_or_init(|| Mutex::new(GpuSlot::Uninitialized))
}

/// Render a 3D frame into tightly packed RGBA8 pixels (`width * height * 4` bytes, top-to-bottom).
/// Uses shared headless `wgpu 31` when a GPU adapter is present, and seamlessly falls back
/// to the built-in software 3D rasterizer on headless systems without a GPU.
pub fn render_frame_rgba(params: &RenderParams<'_>) -> Result<Vec<u8>, String> {
    let w = params.width.clamp(16, 4096);
    let h = params.height.clamp(16, 4096);

    let mut guard = gpu_slot()
        .lock()
        .map_err(|_| "GPU mutex poisoned".to_owned())?;

    if matches!(*guard, GpuSlot::Uninitialized) {
        match init_gpu() {
            Ok(state) => *guard = GpuSlot::Ready(state),
            Err(err) => *guard = GpuSlot::Unavailable(err),
        }
    }

    if let GpuSlot::Ready(state) = &mut *guard {
        if state.lost.load(Ordering::Acquire) {
            match init_gpu() {
                Ok(new_state) => *state = new_state,
                Err(err) => {
                    *guard = GpuSlot::Unavailable(err);
                }
            }
        }
    }

    match &mut *guard {
        GpuSlot::Ready(state) => match render_wgpu(state, params, w, h) {
            Ok(rgba) => Ok(rgba),
            Err(_) => Ok(render_cpu_fallback(params, w, h)),
        },
        GpuSlot::Unavailable(_) | GpuSlot::Uninitialized => {
            Ok(render_cpu_fallback(params, w, h))
        }
    }
}

/// Encode tightly packed RGBA8 pixel data into PNG bytes via `png 0.18`.
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((width * height) as usize);
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG header failed: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG encode failed: {e}"))?;
    }
    Ok(out)
}

fn init_gpu() -> Result<GpuState, String> {
    let backends = wgpu::Backends::METAL | wgpu::Backends::VULKAN | wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
        ..Default::default()
    }))
    .map_err(|e| format!("No wgpu adapter available: {e}"))?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("theuth-rune-3d-device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .map_err(|e| format!("wgpu request_device failed: {e}"))?;

    let lost = Arc::new(AtomicBool::new(false));
    let lost_cb = lost.clone();
    device.set_device_lost_callback(move |_reason, _msg| {
        lost_cb.store(true, Ordering::Release);
    });

    let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("theuth-3d-uniform-layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });

    let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("theuth-3d-uniforms"),
        size: std::mem::size_of::<FrameUniforms>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("theuth-3d-uniform-bg"),
        layout: &uniform_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buf.as_entire_binding(),
        }],
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("theuth-3d-pipeline-layout"),
        bind_group_layouts: &[Some(&uniform_layout)],
        immediate_size: 0,
    });

    let shader_mesh = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("theuth-3d-mesh-wgsl"),
        source: wgpu::ShaderSource::Wgsl(MESH_WGSL.into()),
    });
    let shader_grid = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("theuth-3d-grid-wgsl"),
        source: wgpu::ShaderSource::Wgsl(GRID_WGSL.into()),
    });
    let shader_line = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("theuth-3d-line-wgsl"),
        source: wgpu::ShaderSource::Wgsl(LINE_WGSL.into()),
    });
    let shader_point = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("theuth-3d-point-wgsl"),
        source: wgpu::ShaderSource::Wgsl(POINT_WGSL.into()),
    });

    let color_target = wgpu::ColorTargetState {
        format: wgpu::TextureFormat::Rgba8Unorm,
        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
        write_mask: wgpu::ColorWrites::ALL,
    };

    let msaa_state = wgpu::MultisampleState {
        count: MSAA_SAMPLES,
        mask: !0,
        alpha_to_coverage_enabled: false,
    };

    let depth_state = |depth_write: bool| {
        Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        })
    };

    // 1. Shaded mesh pipeline
    let mesh_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<MeshVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 12,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 24,
                shader_location: 2,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 40,
                shader_location: 3,
            },
        ],
    };

    let mesh_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("theuth-3d-mesh-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader_mesh,
            entry_point: Some("vs_main"),
            buffers: &[Some(mesh_layout)],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader_mesh,
            entry_point: Some("fs_main"),
            targets: &[Some(color_target.clone())],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None, // Double-sided like Three.js DoubleSide
            polygon_mode: wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: depth_state(true),
        multisample: msaa_state,
        multiview_mask: None,
        cache: None,
    });

    // 2. Procedural power-of-10 ground grid pipeline (6-vertex fullscreen-sized world quad)
    let grid_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("theuth-3d-grid-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader_grid,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader_grid,
            entry_point: Some("fs_main"),
            targets: &[Some(color_target.clone())],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: depth_state(false),
        multisample: msaa_state,
        multiview_mask: None,
        cache: None,
    });

    // 3. Colored LineList pipeline (wireframe, axes, polylines, hover highlights, measure)
    let line_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<LineVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 12,
                shader_location: 1,
            },
        ],
    };

    let line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("theuth-3d-line-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader_line,
            entry_point: Some("vs_main"),
            buffers: &[Some(line_layout)],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader_line,
            entry_point: Some("fs_main"),
            targets: &[Some(color_target.clone())],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::LineList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: depth_state(true),
        multisample: msaa_state,
        multiview_mask: None,
        cache: None,
    });

    // 4. Instanced anti-aliased circular point sprites pipeline
    let point_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<PointInstance>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32,
                offset: 12,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 16,
                shader_location: 2,
            },
        ],
    };

    let point_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("theuth-3d-point-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader_point,
            entry_point: Some("vs_main"),
            buffers: &[Some(point_layout)],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader_point,
            entry_point: Some("fs_main"),
            targets: &[Some(color_target)],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: depth_state(true),
        multisample: msaa_state,
        multiview_mask: None,
        cache: None,
    });

    Ok(GpuState {
        device,
        queue,
        lost,
        uniform_buf,
        uniform_bg,
        mesh_pipeline,
        grid_pipeline,
        line_pipeline,
        point_pipeline,
        targets: None,
        cached_scene: None,
    })
}

fn ensure_targets<'a>(state: &'a mut GpuState, width: u32, height: u32) -> &'a RenderTargets {
    let need_rebuild = state
        .targets
        .as_ref()
        .is_none_or(|t| t.width != width || t.height != height);
    if need_rebuild {
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let msaa_tex = state.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("theuth-3d-msaa"),
            size: extent,
            mip_level_count: 1,
            sample_count: MSAA_SAMPLES,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let msaa_view = msaa_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let resolve_tex = state.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("theuth-3d-resolve"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let resolve_view = resolve_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let depth_tex = state.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("theuth-3d-depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: MSAA_SAMPLES,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let unpadded_row = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_row = unpadded_row.div_ceil(align) * align;

        let readback_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("theuth-3d-readback"),
            size: (padded_row as u64) * (height as u64),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        state.targets = Some(RenderTargets {
            width,
            height,
            padded_row,
            _msaa_tex: msaa_tex,
            msaa_view,
            resolve_tex,
            resolve_view,
            _depth_tex: depth_tex,
            depth_view,
            readback_buf,
        });
    }
    state.targets.as_ref().expect("targets initialized")
}

fn create_data_buffer(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    usage: wgpu::BufferUsages,
    bytes: &[u8],
) -> Option<wgpu::Buffer> {
    if bytes.is_empty() {
        return None;
    }
    let size = (bytes.len() as u64).max(4);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buf, 0, bytes);
    Some(buf)
}

fn ensure_scene_buffers(state: &mut GpuState, scene: &RenderScene) {
    let need_upload = state
        .cached_scene
        .as_ref()
        .is_none_or(|c| c.revision != scene.revision);
    if !need_upload {
        return;
    }

    let vertex_buf = create_data_buffer(
        &state.device,
        &state.queue,
        "theuth-3d-verts",
        wgpu::BufferUsages::VERTEX,
        bytemuck::cast_slice(&scene.vertices),
    );
    let index_buf = create_data_buffer(
        &state.device,
        &state.queue,
        "theuth-3d-indices",
        wgpu::BufferUsages::INDEX,
        bytemuck::cast_slice(&scene.indices),
    );
    let wire_buf = create_data_buffer(
        &state.device,
        &state.queue,
        "theuth-3d-wire",
        wgpu::BufferUsages::VERTEX,
        bytemuck::cast_slice(&scene.wire_edges),
    );
    let line_buf = create_data_buffer(
        &state.device,
        &state.queue,
        "theuth-3d-lines",
        wgpu::BufferUsages::VERTEX,
        bytemuck::cast_slice(&scene.lines),
    );
    let point_buf = create_data_buffer(
        &state.device,
        &state.queue,
        "theuth-3d-points",
        wgpu::BufferUsages::VERTEX,
        bytemuck::cast_slice(&scene.points),
    );

    state.cached_scene = Some(CachedSceneBuffers {
        revision: scene.revision,
        vertex_buf,
        index_buf,
        index_count: scene.indices.len() as u32,
        wire_buf,
        wire_count: scene.wire_edges.len() as u32,
        line_buf,
        line_count: scene.lines.len() as u32,
        point_buf,
        point_count: scene.points.len() as u32,
    });
}

fn render_wgpu(
    state: &mut GpuState,
    params: &RenderParams<'_>,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    ensure_scene_buffers(state, params.scene);
    let _ = ensure_targets(state, width, height);

    let aspect = width as f64 / height as f64;
    let vp = view_proj_f32(params.camera, &params.scene.bounds, aspect);
    let eye = camera_position(params.camera);
    let theme = params.theme;

    let key_d = normalize3([
        theme.key.position[0] as f64,
        theme.key.position[1] as f64,
        theme.key.position[2] as f64,
    ]);
    let fill_d = normalize3([
        theme.fill.position[0] as f64,
        theme.fill.position[1] as f64,
        theme.fill.position[2] as f64,
    ]);
    let rim_d = normalize3([
        theme.rim.position[0] as f64,
        theme.rim.position[1] as f64,
        theme.rim.position[2] as f64,
    ]);

    let (cell_size, section_size, fade_dist) = grid_sizing(&params.scene.bounds);
    let center = params.scene.bounds.sanitized().center();

    let hemi_sky = srgb_to_linear(theme.hemi.sky);
    let hemi_gnd = srgb_to_linear(theme.hemi.ground);
    let key_col = srgb_to_linear(theme.key.color);
    let fill_col = srgb_to_linear(theme.fill.color);
    let rim_col = srgb_to_linear(theme.rim.color);
    let cell_col = srgb_to_linear(theme.grid_cell);
    let sec_col = srgb_to_linear(theme.grid_section);

    let uniforms = FrameUniforms {
        view_proj: vp,
        eye_exposure: [eye[0] as f32, eye[1] as f32, eye[2] as f32, 1.05],
        viewport_ambient: [
            width as f32,
            height as f32,
            params.dpr.clamp(1.0, 2.0),
            theme.ambient_intensity,
        ],
        hemi_sky: [hemi_sky[0], hemi_sky[1], hemi_sky[2], theme.hemi.intensity],
        hemi_ground: [hemi_gnd[0], hemi_gnd[1], hemi_gnd[2], 0.0],
        key_dir: [key_d[0] as f32, key_d[1] as f32, key_d[2] as f32, theme.key.intensity],
        key_color: [key_col[0], key_col[1], key_col[2], 0.0],
        fill_dir: [fill_d[0] as f32, fill_d[1] as f32, fill_d[2] as f32, theme.fill.intensity],
        fill_color: [fill_col[0], fill_col[1], fill_col[2], 0.0],
        rim_dir: [rim_d[0] as f32, rim_d[1] as f32, rim_d[2] as f32, theme.rim.intensity],
        rim_color: [rim_col[0], rim_col[1], rim_col[2], 0.0],
        grid_params: [params.scene.grid_y, cell_size, section_size, fade_dist],
        grid_cell: [cell_col[0], cell_col[1], cell_col[2], center[0] as f32],
        grid_section: [sec_col[0], sec_col[1], sec_col[2], center[2] as f32],
    };
    state
        .queue
        .write_buffer(&state.uniform_buf, 0, bytemuck::bytes_of(&uniforms));

    let overlay_buf = create_data_buffer(
        &state.device,
        &state.queue,
        "theuth-3d-overlay-lines",
        wgpu::BufferUsages::VERTEX,
        bytemuck::cast_slice(params.overlay_lines),
    );

    let bg = params.scene.bg_override.unwrap_or(theme.bg);
    let targets = state.targets.as_ref().expect("targets");
    let cached = state.cached_scene.as_ref().expect("cached scene");

    let mut encoder = state
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("theuth-3d-encoder"),
        });

    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("theuth-3d-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &targets.msaa_view,
                depth_slice: None,
                resolve_target: Some(&targets.resolve_view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(bg[0]),
                        g: f64::from(bg[1]),
                        b: f64::from(bg[2]),
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &targets.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        // 1. Procedural ground grid (underneath geometry, depth-tested without writing depth)
        if params.scene.show_grid {
            pass.set_pipeline(&state.grid_pipeline);
            pass.set_bind_group(0, &state.uniform_bg, &[]);
            pass.draw(0..6, 0..1);
        }

        // 2. Shaded meshes (unless wireframe-only is toggled)
        if !params.wireframe {
            if let (Some(vb), Some(ib)) = (&cached.vertex_buf, &cached.index_buf) {
                if cached.index_count > 0 {
                    pass.set_pipeline(&state.mesh_pipeline);
                    pass.set_bind_group(0, &state.uniform_bg, &[]);
                    pass.set_vertex_buffer(0, vb.slice(..));
                    pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..cached.index_count, 0, 0..1);
                }
            }
        }

        // 3. Wireframe edges (when wireframe mode active)
        if params.wireframe {
            if let Some(wb) = &cached.wire_buf {
                if cached.wire_count > 0 {
                    pass.set_pipeline(&state.line_pipeline);
                    pass.set_bind_group(0, &state.uniform_bg, &[]);
                    pass.set_vertex_buffer(0, wb.slice(..));
                    pass.draw(0..cached.wire_count, 0..1);
                }
            }
        }

        // 4. Scene lines (polylines, axes frame, ticks, graph edges)
        if let Some(lb) = &cached.line_buf {
            if cached.line_count > 0 {
                pass.set_pipeline(&state.line_pipeline);
                pass.set_bind_group(0, &state.uniform_bg, &[]);
                pass.set_vertex_buffer(0, lb.slice(..));
                pass.draw(0..cached.line_count, 0..1);
            }
        }

        // 5. Point sprites
        if let Some(pb) = &cached.point_buf {
            if cached.point_count > 0 {
                pass.set_pipeline(&state.point_pipeline);
                pass.set_bind_group(0, &state.uniform_bg, &[]);
                pass.set_vertex_buffer(0, pb.slice(..));
                pass.draw(0..6, 0..cached.point_count);
            }
        }

        // 6. Dynamic overlay lines (hover highlight, measurement points & line)
        if let Some(ob) = &overlay_buf {
            if !params.overlay_lines.is_empty() {
                pass.set_pipeline(&state.line_pipeline);
                pass.set_bind_group(0, &state.uniform_bg, &[]);
                pass.set_vertex_buffer(0, ob.slice(..));
                pass.draw(0..params.overlay_lines.len() as u32, 0..1);
            }
        }
    }

    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &targets.resolve_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &targets.readback_buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(targets.padded_row),
                rows_per_image: Some(height),
            },
        },
        extent,
    );

    state.queue.submit(Some(encoder.finish()));

    let slice = targets.readback_buf.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    state
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("GPU poll failed: {e:?}"))?;
    rx.recv()
        .map_err(|_| "GPU readback channel closed".to_owned())?
        .map_err(|e| format!("GPU map_async failed: {e}"))?;

    if state.lost.load(Ordering::Acquire) {
        targets.readback_buf.unmap();
        return Err("GPU device lost during frame readback".to_owned());
    }

    let mapped = slice
        .get_mapped_range()
        .map_err(|e| format!("get_mapped_range failed: {e}"))?;
    let unpadded_row = (width * 4) as usize;
    let padded_row = targets.padded_row as usize;
    let mut out = vec![0u8; unpadded_row * height as usize];
    for row in 0..height as usize {
        let src = row * padded_row;
        let dst = row * unpadded_row;
        out[dst..dst + unpadded_row].copy_from_slice(&mapped[src..src + unpadded_row]);
    }
    drop(mapped);
    targets.readback_buf.unmap();
    Ok(out)
}

// ── WGSL Shaders ───────────────────────────────────────────────────────────

const UNIFORMS_WGSL: &str = r#"
struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_exposure: vec4<f32>,
    viewport_ambient: vec4<f32>,
    hemi_sky: vec4<f32>,
    hemi_ground: vec4<f32>,
    key_dir: vec4<f32>,
    key_color: vec4<f32>,
    fill_dir: vec4<f32>,
    fill_color: vec4<f32>,
    rim_dir: vec4<f32>,
    rim_color: vec4<f32>,
    grid_params: vec4<f32>,
    grid_cell: vec4<f32>,
    grid_section: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: FrameUniforms;

fn aces_filmic(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

fn tonemap_srgb(hdr: vec3<f32>) -> vec3<f32> {
    return linear_to_srgb(aces_filmic(hdr * u.eye_exposure.w));
}
"#;

const MESH_WGSL: &str = const_cat_mesh();

const fn const_cat_mesh() -> &'static str {
    // Kept inline as a single WGSL source so zero runtime string allocations occur.
    r#"
struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_exposure: vec4<f32>,
    viewport_ambient: vec4<f32>,
    hemi_sky: vec4<f32>,
    hemi_ground: vec4<f32>,
    key_dir: vec4<f32>,
    key_color: vec4<f32>,
    fill_dir: vec4<f32>,
    fill_color: vec4<f32>,
    rim_dir: vec4<f32>,
    rim_color: vec4<f32>,
    grid_params: vec4<f32>,
    grid_cell: vec4<f32>,
    grid_section: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: FrameUniforms;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) mr: vec2<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) mr: vec2<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = u.view_proj * vec4<f32>(in.pos, 1.0);
    out.world_pos = in.pos;
    out.normal = in.normal;
    out.color = in.color;
    out.mr = in.mr;
    return out;
}

fn eval_dir_light(
    n: vec3<f32>,
    v: vec3<f32>,
    albedo: vec3<f32>,
    metallic: f32,
    roughness: f32,
    light_dir: vec3<f32>,
    light_color: vec3<f32>,
    intensity: f32,
) -> vec3<f32> {
    let l = normalize(light_dir);
    let ndotl = max(dot(n, l), 0.0);
    if (ndotl <= 0.0) {
        return vec3<f32>(0.0);
    }
    let h = normalize(l + v);
    let ndoth = max(dot(n, h), 0.0);
    let shininess = mix(128.0, 6.0, roughness * roughness);
    let spec_strength = mix(0.04, 0.85, metallic) * (1.0 - 0.65 * roughness);
    let spec_col = mix(vec3<f32>(1.0), albedo, metallic);
    let diff = albedo * (1.0 - 0.7 * metallic) * ndotl;
    let spec = spec_col * pow(ndoth, shininess) * spec_strength * (0.25 + 0.75 * ndotl);
    return (diff + spec) * light_color * intensity * 0.45;
}

fn aces_filmic(x: vec3<f32>) -> vec3<f32> {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    var n = normalize(in.normal);
    if (!front) {
        n = -n;
    }
    let v = normalize(u.eye_exposure.xyz - in.world_pos);
    let albedo = in.color.rgb;
    let metallic = clamp(in.mr.x, 0.0, 1.0);
    let roughness = clamp(in.mr.y, 0.06, 1.0);

    // Ambient + hemisphere studio environment
    let hemi_t = n.y * 0.5 + 0.5;
    let hemi = mix(u.hemi_ground.rgb, u.hemi_sky.rgb, hemi_t) * u.hemi_sky.w;
    var lit = albedo * (u.viewport_ambient.w * 0.42 + hemi * 0.48);

    // 3-point studio lighting (key, fill, rim)
    lit += eval_dir_light(n, v, albedo, metallic, roughness, u.key_dir.xyz, u.key_color.rgb, u.key_dir.w);
    lit += eval_dir_light(n, v, albedo, metallic, roughness, u.fill_dir.xyz, u.fill_color.rgb, u.fill_dir.w);
    lit += eval_dir_light(n, v, albedo, metallic, roughness, u.rim_dir.xyz, u.rim_color.rgb, u.rim_dir.w);

    // Subtle Fresnel rim polish
    let fresnel = pow(1.0 - max(dot(n, v), 0.0), 3.5);
    lit += u.hemi_sky.rgb * fresnel * (0.08 + 0.14 * metallic) * (1.0 - 0.5 * roughness);

    let srgb = linear_to_srgb(aces_filmic(lit * u.eye_exposure.w));
    return vec4<f32>(srgb, in.color.a);
}
"#
}

const GRID_WGSL: &str = r#"
struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_exposure: vec4<f32>,
    viewport_ambient: vec4<f32>,
    hemi_sky: vec4<f32>,
    hemi_ground: vec4<f32>,
    key_dir: vec4<f32>,
    key_color: vec4<f32>,
    fill_dir: vec4<f32>,
    fill_color: vec4<f32>,
    rim_dir: vec4<f32>,
    rim_color: vec4<f32>,
    grid_params: vec4<f32>,
    grid_cell: vec4<f32>,
    grid_section: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: FrameUniforms;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_xz: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var quad = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    let extent = max(u.grid_params.w * 1.15, 20.0);
    let center = vec2<f32>(u.grid_cell.w, u.grid_section.w);
    let xz = center + quad[vid] * extent;
    let world = vec3<f32>(xz.x, u.grid_params.x, xz.y);
    var out: VsOut;
    out.clip_pos = u.view_proj * vec4<f32>(world, 1.0);
    out.world_xz = xz;
    return out;
}

fn grid_mask(coord: vec2<f32>, step: f32, thickness: f32) -> f32 {
    let p = coord / max(step, 1e-4);
    let fw = max(fwidth(p), vec2<f32>(1e-4));
    let g = abs(fract(p - 0.5) - 0.5) / fw;
    let line = min(g.x, g.y);
    return 1.0 - clamp(line / thickness, 0.0, 1.0);
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let cell = grid_mask(in.world_xz, u.grid_params.y, 1.15);
    let sect = grid_mask(in.world_xz, u.grid_params.z, 1.5);
    let center = vec2<f32>(u.grid_cell.w, u.grid_section.w);
    let dist = length(in.world_xz - center);
    let fade = 1.0 - smoothstep(u.grid_params.w * 0.25, u.grid_params.w, dist);
    let alpha = max(cell * 0.55, sect * 0.90) * fade;
    if (alpha < 0.01) {
        discard;
    }
    let col_lin = mix(u.grid_cell.rgb, u.grid_section.rgb, clamp(sect, 0.0, 1.0));
    return vec4<f32>(linear_to_srgb(col_lin), alpha);
}
"#;

const LINE_WGSL: &str = r#"
struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_exposure: vec4<f32>,
    viewport_ambient: vec4<f32>,
    hemi_sky: vec4<f32>,
    hemi_ground: vec4<f32>,
    key_dir: vec4<f32>,
    key_color: vec4<f32>,
    fill_dir: vec4<f32>,
    fill_color: vec4<f32>,
    rim_dir: vec4<f32>,
    rim_color: vec4<f32>,
    grid_params: vec4<f32>,
    grid_cell: vec4<f32>,
    grid_section: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: FrameUniforms;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = u.view_proj * vec4<f32>(in.pos, 1.0);
    // Tiny depth bias so wireframe/overlay lines sit cleanly on coplanar triangles
    out.clip_pos.z = max(out.clip_pos.z - 0.00015 * out.clip_pos.w, 0.0);
    out.color = in.color;
    return out;
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(linear_to_srgb(in.color.rgb), in.color.a);
}
"#;

const POINT_WGSL: &str = r#"
struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_exposure: vec4<f32>,
    viewport_ambient: vec4<f32>,
    hemi_sky: vec4<f32>,
    hemi_ground: vec4<f32>,
    key_dir: vec4<f32>,
    key_color: vec4<f32>,
    fill_dir: vec4<f32>,
    fill_color: vec4<f32>,
    rim_dir: vec4<f32>,
    rim_color: vec4<f32>,
    grid_params: vec4<f32>,
    grid_cell: vec4<f32>,
    grid_section: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: FrameUniforms;

struct InstIn {
    @location(0) pos: vec3<f32>,
    @location(1) size_px: f32,
    @location(2) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, inst: InstIn) -> VsOut {
    var quad = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    let corner = quad[vid];
    let center = u.view_proj * vec4<f32>(inst.pos, 1.0);
    let radius_px = inst.size_px * 0.5 * u.viewport_ambient.z;
    let ndc_off = vec2<f32>(
        corner.x * radius_px * 2.0 / max(u.viewport_ambient.x, 1.0),
        corner.y * radius_px * 2.0 / max(u.viewport_ambient.y, 1.0),
    );
    var out: VsOut;
    out.clip_pos = vec4<f32>(center.xy + ndc_off * center.w, center.z, center.w);
    out.uv = corner;
    out.color = inst.color;
    return out;
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let r2 = dot(in.uv, in.uv);
    if (r2 > 1.0) {
        discard;
    }
    let aa = 1.0 - smoothstep(0.72, 1.0, sqrt(r2));
    // Subtle spherical shading on point discs
    let shade = 0.78 + 0.25 * max(0.0, 1.0 - r2 * 0.6);
    let srgb = linear_to_srgb(in.color.rgb * shade);
    return vec4<f32>(srgb, in.color.a * aa);
}
"#;

#[allow(dead_code)]
const _KEEP_UNIFORMS_REF: &str = UNIFORMS_WGSL;

// ── CPU Software 3D Rasterizer Fallback (Headless / No-GPU Safety) ─────────

fn render_cpu_fallback(params: &RenderParams<'_>, width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let wf = width as f32;
    let hf = height as f32;

    let bg = params.scene.bg_override.unwrap_or(params.theme.bg);
    let bg_u8 = [
        (bg[0].clamp(0.0, 1.0) * 255.0) as u8,
        (bg[1].clamp(0.0, 1.0) * 255.0) as u8,
        (bg[2].clamp(0.0, 1.0) * 255.0) as u8,
        255u8,
    ];
    let mut rgba = vec![0u8; w * h * 4];
    for px in rgba.chunks_exact_mut(4) {
        px.copy_from_slice(&bg_u8);
    }
    let mut zbuf = vec![1.0_f32; w * h];

    let aspect = wf as f64 / hf as f64;
    let vp = view_proj_f32(params.camera, &params.scene.bounds, aspect);
    let key_dir = normalize3([
        params.theme.key.position[0] as f64,
        params.theme.key.position[1] as f64,
        params.theme.key.position[2] as f64,
    ]);
    let kd = [key_dir[0] as f32, key_dir[1] as f32, key_dir[2] as f32];

    // Draw triangles when not wireframe
    if !params.wireframe {
        for tri in params.scene.indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= params.scene.vertices.len()
                || i1 >= params.scene.vertices.len()
                || i2 >= params.scene.vertices.len()
            {
                continue;
            }
            let v0 = params.scene.vertices[i0];
            let v1 = params.scene.vertices[i1];
            let v2 = params.scene.vertices[i2];
            let (Some(p0), Some(p1), Some(p2)) = (
                project_world_to_pixel(&vp, v0.pos, wf, hf),
                project_world_to_pixel(&vp, v1.pos, wf, hf),
                project_world_to_pixel(&vp, v2.pos, wf, hf),
            ) else {
                continue;
            };

            let nx = (v0.normal[0] + v1.normal[0] + v2.normal[0]) / 3.0;
            let ny = (v0.normal[1] + v1.normal[1] + v2.normal[1]) / 3.0;
            let nz = (v0.normal[2] + v1.normal[2] + v2.normal[2]) / 3.0;
            let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-5);
            let ndotl = ((nx * kd[0] + ny * kd[1] + nz * kd[2]) / nl).abs();
            let shade = 0.35 + 0.65 * ndotl;

            let col_u8 = [
                (linear_to_srgb_channel(v0.color[0] * shade) * 255.0) as u8,
                (linear_to_srgb_channel(v0.color[1] * shade) * 255.0) as u8,
                (linear_to_srgb_channel(v0.color[2] * shade) * 255.0) as u8,
                (v0.color[3].clamp(0.0, 1.0) * 255.0) as u8,
            ];
            raster_tri(&mut rgba, &mut zbuf, w, h, p0, p1, p2, col_u8);
        }
    } else {
        raster_lines(&mut rgba, &mut zbuf, w, h, &vp, &params.scene.wire_edges);
    }

    raster_lines(&mut rgba, &mut zbuf, w, h, &vp, &params.scene.lines);
    raster_lines(&mut rgba, &mut zbuf, w, h, &vp, params.overlay_lines);

    for pt in &params.scene.points {
        if let Some(p) = project_world_to_pixel(&vp, pt.pos, wf, hf) {
            let r = (pt.size_px * 0.5 * params.dpr).clamp(1.0, 12.0) as i32;
            let cx = p[0] as i32;
            let cy = p[1] as i32;
            let col = [
                (linear_to_srgb_channel(pt.color[0]) * 255.0) as u8,
                (linear_to_srgb_channel(pt.color[1]) * 255.0) as u8,
                (linear_to_srgb_channel(pt.color[2]) * 255.0) as u8,
                255u8,
            ];
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx * dx + dy * dy > r * r {
                        continue;
                    }
                    let x = cx + dx;
                    let y = cy + dy;
                    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                        let idx = (y as usize) * w + (x as usize);
                        if p[2] <= zbuf[idx] {
                            zbuf[idx] = p[2];
                            rgba[idx * 4..idx * 4 + 4].copy_from_slice(&col);
                        }
                    }
                }
            }
        }
    }

    rgba
}

fn raster_tri(
    rgba: &mut [u8],
    zbuf: &mut [f32],
    w: usize,
    h: usize,
    p0: [f32; 3],
    p1: [f32; 3],
    p2: [f32; 3],
    col: [u8; 4],
) {
    let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
    let max_x = p0[0].max(p1[0]).max(p2[0]).ceil().min((w - 1) as f32) as usize;
    let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
    let max_y = p0[1].max(p1[1]).max(p2[1]).ceil().min((h - 1) as f32) as usize;
    if min_x > max_x || min_y > max_y {
        return;
    }

    let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0]);
    if area.abs() < 1e-4 {
        return;
    }
    let inv_area = 1.0 / area;

    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let w0 = ((p1[0] - px) * (p2[1] - py) - (p1[1] - py) * (p2[0] - px)) * inv_area;
            let w1 = ((p2[0] - px) * (p0[1] - py) - (p2[1] - py) * (p0[0] - px)) * inv_area;
            let w2 = 1.0 - w0 - w1;
            if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                let z = w0 * p0[2] + w1 * p1[2] + w2 * p2[2];
                let idx = y * w + x;
                if z < zbuf[idx] {
                    zbuf[idx] = z;
                    rgba[idx * 4..idx * 4 + 4].copy_from_slice(&col);
                }
            }
        }
    }
}

fn raster_lines(
    rgba: &mut [u8],
    zbuf: &mut [f32],
    w: usize,
    h: usize,
    vp: &[[f32; 4]; 4],
    lines: &[LineVertex],
) {
    let wf = w as f32;
    let hf = h as f32;
    for seg in lines.chunks_exact(2) {
        let (Some(a), Some(b)) = (
            project_world_to_pixel(vp, seg[0].pos, wf, hf),
            project_world_to_pixel(vp, seg[1].pos, wf, hf),
        ) else {
            continue;
        };
        let col = [
            (linear_to_srgb_channel(seg[0].color[0]) * 255.0) as u8,
            (linear_to_srgb_channel(seg[0].color[1]) * 255.0) as u8,
            (linear_to_srgb_channel(seg[0].color[2]) * 255.0) as u8,
            255u8,
        ];
        let steps = ((b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil() as i32).clamp(1, 2048);
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let x = (a[0] + (b[0] - a[0]) * t) as i32;
            let y = (a[1] + (b[1] - a[1]) * t) as i32;
            let z = a[2] + (b[2] - a[2]) * t;
            if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                let idx = (y as usize) * w + (x as usize);
                if z <= zbuf[idx] + 0.002 {
                    zbuf[idx] = z;
                    rgba[idx * 4..idx * 4 + 4].copy_from_slice(&col);
                }
            }
        }
    }
}
