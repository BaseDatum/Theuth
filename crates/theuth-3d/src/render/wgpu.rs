//! Offscreen wgpu perspective/orthographic renderer with forma CPU fallback (design §7.2–§7.3).
//!
//! Creates at most one low-power headless [`wgpu::Device`] per process, renders to an
//! offscreen `Rgba8Unorm` target (4× MSAA resolved for deterministic anti-aliased output),
//! composites the SVG overlay from [`crate::render::labels`], and falls back cleanly to
//! the pure-Rust forma CPU renderer whenever no GPU adapter exists or the device is lost.

use std::f32::consts::TAU;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt as _;

use crate::backend::{CpuView, KernelError};
use crate::limits::{Appearance, HARD_MAX_PREVIEW_SIZE, MIN_PREVIEW_SIZE};
use crate::render::{Png, RenderOpts, cpu, labels};
use crate::scene::camera_math::{
    bar_footprint_width, camera_basis, clip_planes, default_camera_for_bounds, graph_node_radius,
    ortho_half_height, scene_bounds, surface_grid_xz, view_proj_f32,
};
use crate::scene::ramps::{
    min_max, parse_hex_rgba, resolve_point_colors, sample_ramp_rgba, scalar_for_point,
};
use crate::scene::{
    BBox, Camera, CameraMode, Color, GraphLayer, Layer, LinesLayer, Material, MeshLayer, Model,
    Palette, Part, PointsLayer, Scene3d, SurfaceLayer, Unit,
};
use crate::spec::{resolve_graph_layouts, validate};

/// Maximum primitives emitted on the forma CPU fallback path (design §7.3).
const CPU_FALLBACK_MAX_PRIMITIVES: usize = 5_000;
/// Fixed MSAA sample count for deterministic anti-aliased offscreen rendering.
const MSAA_SAMPLES: u32 = 4;

/// Uniform block shared by the mesh and instanced-point shaders.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct SceneUniforms {
    view_proj: [[f32; 4]; 4],
    viewport: [f32; 2],
    is_light: f32,
    _pad: f32,
}

/// Vertex for triangles (lit 3D geometry and unlit ribbons/grid/axes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct MeshVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    color: [f32; 4],
    shaded: f32,
}

impl MeshVertex {
    const ATTRS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
        0 => Float32x3,
        1 => Float32x3,
        2 => Float32x4,
        3 => Float32,
    ];

    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &Self::ATTRS,
    };
}

/// Unit quad corner vertex for instanced circular point billboards.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct QuadCorner {
    xy: [f32; 2],
}

impl QuadCorner {
    const ATTRS: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![0 => Float32x2];
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &Self::ATTRS,
    };
}

/// Per-instance data for one point in a [`PointsLayer`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct PointInstance {
    pos: [f32; 3],
    size_px: f32,
    color: [f32; 4],
}

impl PointInstance {
    const ATTRS: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![
        1 => Float32x3,
        2 => Float32,
        3 => Float32x4,
    ];
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &Self::ATTRS,
    };
}

const MESH_WGSL: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    viewport: vec2<f32>,
    is_light: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) shaded: f32,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) shaded: f32,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = u.view_proj * vec4<f32>(in.pos, 1.0);
    out.normal = in.normal;
    out.color = in.color;
    out.shaded = in.shaded;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if (in.shaded < 0.5) {
        return in.color;
    }
    let n_len = length(in.normal);
    let n = select(vec3<f32>(0.0, 1.0, 0.0), in.normal / n_len, n_len > 1e-5);
    let key_dir = normalize(vec3<f32>(0.55, 0.78, 0.62));
    let fill_dir = normalize(vec3<f32>(-0.65, 0.35, 0.45));
    let rim_dir = normalize(vec3<f32>(0.0, 0.45, -0.85));

    // Two-sided diffuse shading so open surfaces and thin meshes remain legible from both sides.
    let key = abs(dot(n, key_dir)) * 0.58;
    let fill = abs(dot(n, fill_dir)) * 0.24;
    let rim = abs(dot(n, rim_dir)) * 0.14;
    let ambient = select(0.30, 0.38, u.is_light > 0.5);
    let lit = clamp(ambient + key + fill + rim, 0.0, 1.15);
    let rgb = clamp(in.color.rgb * lit, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, in.color.a);
}
"#;

const POINT_WGSL: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    viewport: vec2<f32>,
    is_light: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VsIn {
    @location(0) corner: vec2<f32>,
    @location(1) pos: vec3<f32>,
    @location(2) size_px: f32,
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    let center = u.view_proj * vec4<f32>(in.pos, 1.0);
    let offset_ndc = (in.corner * in.size_px / u.viewport) * center.w;
    out.clip_pos = vec4<f32>(center.xy + offset_ndc, center.z, center.w);
    out.uv = in.corner;
    out.color = in.color;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let r2 = dot(in.uv, in.uv);
    if (r2 > 1.0) {
        discard;
    }
    return in.color;
}
"#;

const UNIT_QUAD: [QuadCorner; 6] = [
    QuadCorner { xy: [-1.0, -1.0] },
    QuadCorner { xy: [1.0, -1.0] },
    QuadCorner { xy: [1.0, 1.0] },
    QuadCorner { xy: [-1.0, -1.0] },
    QuadCorner { xy: [1.0, 1.0] },
    QuadCorner { xy: [-1.0, 1.0] },
];

struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    lost: Arc<AtomicBool>,
    uniform_layout: wgpu::BindGroupLayout,
    opaque_mesh_pipeline: wgpu::RenderPipeline,
    alpha_mesh_pipeline: wgpu::RenderPipeline,
    point_pipeline: wgpu::RenderPipeline,
    quad_vb: wgpu::Buffer,
}

enum GpuSlot {
    Uninitialized,
    Ready(GpuContext),
    Unavailable(String),
}

static GPU_SLOT: OnceLock<Mutex<GpuSlot>> = OnceLock::new();
static DEVICE_INIT_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum ForcedGpuFailure {
    NoAdapter,
    DeviceError,
    Panic,
}

#[cfg(test)]
thread_local! {
    static FORCED_GPU_FAILURE: std::cell::Cell<Option<ForcedGpuFailure>> =
        const { std::cell::Cell::new(None) };
}

fn force_no_adapter_env() -> bool {
    std::env::var("THEUTH_3D_FORCE_NO_ADAPTER")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

/// Number of times this process has initialized a headless wgpu device.
pub fn gpu_device_init_count() -> usize {
    DEVICE_INIT_COUNT.load(Ordering::Acquire)
}

/// Name of the active GPU adapter if one has been initialized and is healthy.
pub fn gpu_adapter_name() -> Option<String> {
    let mutex = GPU_SLOT.get_or_init(|| Mutex::new(GpuSlot::Uninitialized));
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    ensure_gpu_locked(&mut guard).ok()?;
    match &*guard {
        GpuSlot::Ready(ctx) if !ctx.lost.load(Ordering::Acquire) => Some(ctx.adapter_name.clone()),
        _ => None,
    }
}

fn ensure_gpu_locked(slot: &mut GpuSlot) -> Result<(), String> {
    ensure_gpu_locked_with(slot, create_gpu_context)
}

fn ensure_gpu_locked_with(
    slot: &mut GpuSlot,
    init: impl FnOnce() -> Result<GpuContext, String>,
) -> Result<(), String> {
    match slot {
        GpuSlot::Ready(ctx) => {
            if ctx.lost.load(Ordering::Acquire) {
                return Err("GPU device was lost".to_owned());
            }
            Ok(())
        }
        GpuSlot::Unavailable(reason) => Err(reason.clone()),
        GpuSlot::Uninitialized => match catch_unwind(AssertUnwindSafe(init)) {
            Ok(Ok(ctx)) => {
                DEVICE_INIT_COUNT.fetch_add(1, Ordering::AcqRel);
                *slot = GpuSlot::Ready(ctx);
                Ok(())
            }
            Ok(Err(reason)) => {
                *slot = GpuSlot::Unavailable(reason.clone());
                Err(reason)
            }
            Err(payload) => {
                let reason = format!(
                    "GPU initialization panicked: {}",
                    panic_payload_message(payload)
                );
                tracing::warn!(
                    target: "theuth_3d",
                    reason = %reason,
                    "offscreen wgpu init panicked; falling back to CPU renderer"
                );
                *slot = GpuSlot::Unavailable(reason.clone());
                Err(reason)
            }
        },
    }
}

fn create_gpu_context() -> Result<GpuContext, String> {
    #[cfg(target_os = "ios")]
    let backends = wgpu::Backends::METAL;
    #[cfg(not(target_os = "ios"))]
    let backends = wgpu::Backends::METAL | wgpu::Backends::VULKAN;

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });

    let adapter =
        futures::executor::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: None,
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU adapter: {e}"))?;

    let info = adapter.get_info();
    let adapter_name = format!("{} ({:?})", info.name, info.backend);

    #[cfg(target_os = "ios")]
    let required_limits =
        wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits());
    #[cfg(not(target_os = "ios"))]
    let required_limits = wgpu::Limits::default();

    let (device, queue) =
        futures::executor::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("theuth-3d-offscreen"),
            required_features: wgpu::Features::empty(),
            required_limits,
            ..Default::default()
        }))
        .map_err(|e| format!("GPU device creation failed: {e}"))?;

    let lost = Arc::new(AtomicBool::new(false));
    let lost_cb = Arc::clone(&lost);
    device.set_device_lost_callback(move |reason, msg| {
        lost_cb.store(true, Ordering::Release);
        tracing::warn!(
            target: "theuth_3d",
            ?reason,
            message = %msg,
            "offscreen wgpu device lost; falling back to CPU renderer"
        );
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

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("theuth-3d-pipeline-layout"),
        bind_group_layouts: &[Some(&uniform_layout)],
        immediate_size: 0,
    });

    let mesh_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("theuth-3d-mesh-shader"),
        source: wgpu::ShaderSource::Wgsl(MESH_WGSL.into()),
    });
    let point_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("theuth-3d-point-shader"),
        source: wgpu::ShaderSource::Wgsl(POINT_WGSL.into()),
    });

    let make_mesh_pipeline =
        |label: &'static str, blend: Option<wgpu::BlendState>, depth_write: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &mesh_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(MeshVertex::LAYOUT)],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(depth_write),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: MSAA_SAMPLES,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &mesh_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

    let opaque_mesh_pipeline = make_mesh_pipeline("theuth-3d-opaque-mesh", None, true);
    let alpha_mesh_pipeline = make_mesh_pipeline(
        "theuth-3d-alpha-mesh",
        Some(wgpu::BlendState::ALPHA_BLENDING),
        false,
    );

    let point_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("theuth-3d-point-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &point_shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(QuadCorner::LAYOUT), Some(PointInstance::LAYOUT)],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            polygon_mode: wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: MSAA_SAMPLES,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        fragment: Some(wgpu::FragmentState {
            module: &point_shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });

    let quad_vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("theuth-3d-unit-quad"),
        contents: bytemuck::cast_slice(&UNIT_QUAD),
        usage: wgpu::BufferUsages::VERTEX,
    });

    Ok(GpuContext {
        device,
        queue,
        adapter_name,
        lost,
        uniform_layout,
        opaque_mesh_pipeline,
        alpha_mesh_pipeline,
        point_pipeline,
        quad_vb,
    })
}

/// Render a [`Scene3d`] via wgpu offscreen + SVG overlay, falling back to forma CPU if no
/// GPU adapter is available or the device is lost.
pub fn render_scene_png(scene: &Scene3d, opts: RenderOpts) -> Result<Png, KernelError> {
    render_scene_internal(scene, opts, RenderBackendMode::Auto)
}

/// Render a [`Scene3d`] explicitly via the no-adapter forma CPU fallback path (design §7.3).
///
/// Used when `agent.three_d.renderer = cpu` or in tests verifying the no-adapter contract.
pub fn render_scene_png_no_adapter(scene: &Scene3d, opts: RenderOpts) -> Result<Png, KernelError> {
    render_scene_internal(scene, opts, RenderBackendMode::NoAdapter)
}

/// Render a [`Scene3d`] simulating a wgpu device loss to prove graceful fallback without panic.
pub fn render_scene_png_simulated_device_loss(
    scene: &Scene3d,
    opts: RenderOpts,
) -> Result<Png, KernelError> {
    render_scene_internal(scene, opts, RenderBackendMode::SimulatedDeviceLoss)
}

/// Render a [`Model`] via wgpu perspective hero shot, falling back to forma CPU ortho on no adapter.
pub fn render_model_png(model: &Model, opts: RenderOpts) -> Result<Png, KernelError> {
    if model.parts.is_empty() {
        return Err(KernelError::Failed(
            "cannot render a model with no parts".into(),
        ));
    }
    let size = opts.size.clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE);
    let cam = opts
        .camera
        .clone()
        .unwrap_or_else(|| default_camera_for_bounds(&model.bbox));
    let is_light = matches!(opts.appearance, Appearance::Light);
    let palette = if is_light {
        Palette::LIGHT
    } else {
        Palette::DARK
    };

    let mut geom = SceneGeometry::default();
    for part in &model.parts {
        let nrms = part
            .normals
            .as_deref()
            .filter(|n| n.len() == part.verts.len());
        for (tri_idx, tri) in part.indices.as_chunks::<3>().0.iter().enumerate() {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= part.verts.len() || i1 >= part.verts.len() || i2 >= part.verts.len() {
                continue;
            }
            let base = part.triangle_material(tri_idx).base_color;
            let is_alpha = base[3] < 0.99;
            let p0 = part.verts[i0];
            let p1 = part.verts[i1];
            let p2 = part.verts[i2];
            let flat_n = face_normal(p0, p1, p2);
            let (n0, n1, n2) = match nrms {
                Some(ns) => (ns[i0], ns[i1], ns[i2]),
                None => (flat_n, flat_n, flat_n),
            };
            let target = if is_alpha {
                &mut geom.alpha_verts
            } else {
                &mut geom.opaque_verts
            };
            target.push(MeshVertex {
                pos: p0,
                normal: n0,
                color: base,
                shaded: 1.0,
            });
            target.push(MeshVertex {
                pos: p1,
                normal: n1,
                color: base,
                shaded: 1.0,
            });
            target.push(MeshVertex {
                pos: p2,
                normal: n2,
                color: base,
                shaded: 1.0,
            });
        }
    }

    let (near, far) = clip_planes(&cam, &model.bbox);
    let uniforms = SceneUniforms {
        view_proj: view_proj_f32(&cam, 1.0, near, far),
        viewport: [size as f32, size as f32],
        is_light: if is_light { 1.0 } else { 0.0 },
        _pad: 0.0,
    };

    let gpu_res = catch_unwind(AssertUnwindSafe(|| {
        render_geometry_gpu(&geom, uniforms, palette.background, size, size)
    }));

    match gpu_res {
        Ok(Ok(rgba)) => {
            let bytes = encode_rgba_png(&rgba, size, size)?;
            Ok(Png {
                bytes,
                width: size,
                height: size,
                notes: Vec::new(),
            })
        }
        Ok(Err(reason)) => {
            tracing::warn!(
                target: "theuth_3d",
                reason = %reason,
                "wgpu model render unavailable; using CPU fallback"
            );
            let mut fallback = cpu::render_model_png(
                model,
                RenderOpts {
                    size,
                    view: CpuView::Iso,
                    ..opts
                },
            )?;
            let note = if reason.contains("lost") {
                "GPU device lost: fell back to CPU renderer; labels omitted"
            } else {
                "no GPU adapter: labels omitted"
            };
            fallback.notes.push(note.to_owned());
            Ok(fallback)
        }
        Err(_panic) => {
            tracing::warn!(
                target: "theuth_3d",
                "wgpu model render panicked; using CPU fallback"
            );
            let mut fallback = cpu::render_model_png(
                model,
                RenderOpts {
                    size,
                    view: CpuView::Iso,
                    ..opts
                },
            )?;
            fallback
                .notes
                .push("GPU device lost: fell back to CPU renderer; labels omitted".to_owned());
            Ok(fallback)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenderBackendMode {
    Auto,
    NoAdapter,
    SimulatedDeviceLoss,
}

fn render_scene_internal(
    scene: &Scene3d,
    opts: RenderOpts,
    mode: RenderBackendMode,
) -> Result<Png, KernelError> {
    validate(scene).map_err(|e| KernelError::Refused(format!("invalid .scene3d spec: {e}")))?;

    let (resolved, _laid_out) = resolve_graph_layouts(scene);
    let size = opts.size.clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE);
    let cam = opts
        .camera
        .clone()
        .unwrap_or_else(|| resolved.camera.clone());

    match mode {
        RenderBackendMode::NoAdapter => {
            return render_scene_cpu_fallback(&resolved, opts, "no GPU adapter: labels omitted");
        }
        RenderBackendMode::SimulatedDeviceLoss => {
            return render_scene_cpu_fallback(
                &resolved,
                opts,
                "GPU device lost: fell back to CPU renderer; labels omitted",
            );
        }
        RenderBackendMode::Auto => {}
    }

    let is_light = matches!(opts.appearance, Appearance::Light);
    let palette = if is_light {
        Palette::LIGHT
    } else {
        Palette::DARK
    };
    let bounds = scene_bounds(&resolved);
    let (near, far) = clip_planes(&cam, &bounds);
    let geom = build_scene_geometry(&resolved, &cam, &bounds, palette, size);
    let uniforms = SceneUniforms {
        view_proj: view_proj_f32(&cam, 1.0, near, far),
        viewport: [size as f32, size as f32],
        is_light: if is_light { 1.0 } else { 0.0 },
        _pad: 0.0,
    };

    let gpu_res = catch_unwind(AssertUnwindSafe(|| {
        render_geometry_gpu(&geom, uniforms, palette.background, size, size)
    }));

    match gpu_res {
        Ok(Ok(mut rgba)) => {
            let mut notes = Vec::new();
            let svg =
                labels::build_overlay_svg_styled(&resolved, &cam, size, size, opts.appearance);
            if !svg.is_empty()
                && let Err(err) = labels::composite_overlay(&mut rgba, size, size, &svg)
            {
                tracing::warn!(target: "theuth_3d", error = %err, "SVG overlay composite failed");
                notes.push(format!("label overlay omitted: {err}"));
            }
            let bytes = encode_rgba_png(&rgba, size, size)?;
            Ok(Png {
                bytes,
                width: size,
                height: size,
                notes,
            })
        }
        Ok(Err(reason)) => {
            let note = if reason.contains("lost") {
                "GPU device lost: fell back to CPU renderer; labels omitted"
            } else {
                "no GPU adapter: labels omitted"
            };
            tracing::warn!(target: "theuth_3d", reason = %reason, "wgpu scene render unavailable; using CPU fallback");
            render_scene_cpu_fallback(&resolved, opts, note)
        }
        Err(_panic) => {
            tracing::warn!(target: "theuth_3d", "wgpu scene render panicked; using CPU fallback");
            render_scene_cpu_fallback(
                &resolved,
                opts,
                "GPU device lost: fell back to CPU renderer; labels omitted",
            )
        }
    }
}

fn render_geometry_gpu(
    geom: &SceneGeometry,
    uniforms: SceneUniforms,
    bg: [f32; 4],
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    if let Some(failure) = FORCED_GPU_FAILURE.with(std::cell::Cell::get) {
        match failure {
            ForcedGpuFailure::NoAdapter => {
                return Err("no GPU adapter (forced in test)".to_owned());
            }
            ForcedGpuFailure::DeviceError => {
                return Err("GPU device creation failed (forced in test)".to_owned());
            }
            ForcedGpuFailure::Panic => panic!("simulated wgpu panic in test"),
        }
    }
    if force_no_adapter_env() {
        return Err("no GPU adapter (THEUTH_3D_FORCE_NO_ADAPTER)".to_owned());
    }

    let mutex = GPU_SLOT.get_or_init(|| Mutex::new(GpuSlot::Uninitialized));
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    ensure_gpu_locked(&mut guard)?;
    let GpuSlot::Ready(ctx) = &*guard else {
        return Err("no GPU adapter".to_owned());
    };
    if ctx.lost.load(Ordering::Acquire) {
        return Err("GPU device lost".to_owned());
    }

    let device = &ctx.device;
    let queue = &ctx.queue;

    let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("theuth-3d-uniforms"),
        contents: bytemuck::bytes_of(&uniforms),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("theuth-3d-bind-group"),
        layout: &ctx.uniform_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buf.as_entire_binding(),
        }],
    });

    let opaque_vb = if geom.opaque_verts.is_empty() {
        None
    } else {
        Some(
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("theuth-3d-opaque-vb"),
                contents: bytemuck::cast_slice(&geom.opaque_verts),
                usage: wgpu::BufferUsages::VERTEX,
            }),
        )
    };

    let alpha_vb = if geom.alpha_verts.is_empty() {
        None
    } else {
        Some(
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("theuth-3d-alpha-vb"),
                contents: bytemuck::cast_slice(&geom.alpha_verts),
                usage: wgpu::BufferUsages::VERTEX,
            }),
        )
    };

    let points_vb = if geom.point_instances.is_empty() {
        None
    } else {
        Some(
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("theuth-3d-points-vb"),
                contents: bytemuck::cast_slice(&geom.point_instances),
                usage: wgpu::BufferUsages::VERTEX,
            }),
        )
    };

    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };

    let msaa_tex = device.create_texture(&wgpu::TextureDescriptor {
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

    let resolve_tex = device.create_texture(&wgpu::TextureDescriptor {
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

    let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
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
    let readback_size = u64::from(padded_row) * u64::from(height);
    let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("theuth-3d-readback"),
        size: readback_size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("theuth-3d-encoder"),
    });

    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("theuth-3d-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&resolve_view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(bg[0]),
                        g: f64::from(bg[1]),
                        b: f64::from(bg[2]),
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        if let Some(vb) = &opaque_vb {
            pass.set_pipeline(&ctx.opaque_mesh_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.draw(0..geom.opaque_verts.len() as u32, 0..1);
        }

        if let Some(vb) = &points_vb {
            pass.set_pipeline(&ctx.point_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_vertex_buffer(0, ctx.quad_vb.slice(..));
            pass.set_vertex_buffer(1, vb.slice(..));
            pass.draw(0..6, 0..geom.point_instances.len() as u32);
        }

        if let Some(vb) = &alpha_vb {
            pass.set_pipeline(&ctx.alpha_mesh_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.draw(0..geom.alpha_verts.len() as u32, 0..1);
        }
    }

    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &resolve_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback_buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row),
                rows_per_image: Some(height),
            },
        },
        extent,
    );

    queue.submit(Some(encoder.finish()));

    let slice = readback_buf.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("GPU device poll failed: {e:?}"))?;
    rx.recv()
        .map_err(|_| "GPU readback channel closed".to_owned())?
        .map_err(|e| format!("GPU buffer map failed: {e}"))?;

    if ctx.lost.load(Ordering::Acquire) {
        readback_buf.unmap();
        return Err("GPU device lost during readback".to_owned());
    }

    let mapped = slice
        .get_mapped_range()
        .map_err(|e| format!("get_mapped_range failed: {e}"))?;
    let mut out = vec![0u8; (unpadded_row * height) as usize];
    for row in 0..height as usize {
        let src_start = row * padded_row as usize;
        let dst_start = row * unpadded_row as usize;
        out[dst_start..dst_start + unpadded_row as usize]
            .copy_from_slice(&mapped[src_start..src_start + unpadded_row as usize]);
    }
    drop(mapped);
    readback_buf.unmap();
    Ok(out)
}

fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, KernelError> {
    let mut bytes = Vec::with_capacity((width * height / 2) as usize);
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| KernelError::Failed(format!("png header write failed: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| KernelError::Failed(format!("png data write failed: {e}")))?;
    }
    Ok(bytes)
}

#[derive(Default)]
struct SceneGeometry {
    opaque_verts: Vec<MeshVertex>,
    alpha_verts: Vec<MeshVertex>,
    point_instances: Vec<PointInstance>,
}

fn build_scene_geometry(
    scene: &Scene3d,
    cam: &Camera,
    bounds: &BBox,
    palette: Palette,
    viewport_px: u32,
) -> SceneGeometry {
    let mut g = SceneGeometry::default();
    let (eye, right, _up, forward) = camera_basis(cam);
    let viewport = f64::from(viewport_px.max(1));

    // 1. Axes and ground grid.
    if let Some(axes) = &scene.axes {
        let min = [
            f64::from(bounds.min[0]),
            f64::from(bounds.min[1]),
            f64::from(bounds.min[2]),
        ];
        let max = [
            f64::from(bounds.max[0]),
            f64::from(bounds.max[1]),
            f64::from(bounds.max[2]),
        ];
        if axes.grid.unwrap_or(true) {
            let ticks = axes.ticks.unwrap_or(5).clamp(2, 20) as usize;
            let y = min[1];
            for i in 0..ticks {
                let t = i as f64 / (ticks - 1) as f64;
                let gx = min[0] + (max[0] - min[0]) * t;
                let gz = min[2] + (max[2] - min[2]) * t;
                push_ribbon(
                    &mut g.opaque_verts,
                    [gx, y, min[2]],
                    [gx, y, max[2]],
                    1.0,
                    palette.grid,
                    cam,
                    eye,
                    right,
                    forward,
                    viewport,
                );
                push_ribbon(
                    &mut g.opaque_verts,
                    [min[0], y, gz],
                    [max[0], y, gz],
                    1.0,
                    palette.grid,
                    cam,
                    eye,
                    right,
                    forward,
                    viewport,
                );
            }
        }
        // X (warm red), Y (green), Z (blue) axis lines along the min-corner triad.
        push_ribbon(
            &mut g.opaque_verts,
            min,
            [max[0], min[1], min[2]],
            2.0,
            [0.88, 0.42, 0.46, 1.0],
            cam,
            eye,
            right,
            forward,
            viewport,
        );
        push_ribbon(
            &mut g.opaque_verts,
            min,
            [min[0], max[1], min[2]],
            2.0,
            [0.60, 0.76, 0.47, 1.0],
            cam,
            eye,
            right,
            forward,
            viewport,
        );
        push_ribbon(
            &mut g.opaque_verts,
            min,
            [min[0], min[1], max[2]],
            2.0,
            [0.38, 0.69, 0.94, 1.0],
            cam,
            eye,
            right,
            forward,
            viewport,
        );
    }

    // 2. Seven data layers.
    for layer in &scene.layers {
        match layer {
            Layer::Points(l) => build_points_layer(&mut g, l),
            Layer::Lines(l) => build_lines_layer(&mut g, l, cam, eye, right, forward, viewport),
            Layer::Mesh(l) => build_mesh_layer(&mut g, l, cam, eye, right, forward, viewport),
            Layer::Surface(l) => build_surface_layer(&mut g, l),
            Layer::Graph(l) => build_graph_layer(&mut g, l, palette),
            Layer::Bars(l) => build_bars_layer(&mut g, l, palette),
            Layer::Labels(_) => {
                // Rendered crisply in the SVG overlay pass (`render::labels`).
            }
        }
    }

    g
}

fn build_points_layer(g: &mut SceneGeometry, l: &PointsLayer) {
    let opacity = l.opacity.unwrap_or(1.0) as f32;
    let size_px = l.size.unwrap_or(3.0).clamp(1.0, 24.0) as f32 * 1.4;
    let colors = resolve_point_colors(&l.points, &l.color, opacity);
    g.point_instances.reserve(l.points.len());
    for (p, color) in l.points.iter().zip(colors) {
        g.point_instances.push(PointInstance {
            pos: [p[0] as f32, p[1] as f32, p[2] as f32],
            size_px,
            color,
        });
    }
}

fn build_lines_layer(
    g: &mut SceneGeometry,
    l: &LinesLayer,
    cam: &Camera,
    eye: [f64; 3],
    right: [f64; 3],
    forward: [f64; 3],
    viewport: f64,
) {
    let opacity = l.opacity.unwrap_or(1.0) as f32;
    let width = l.width.unwrap_or(2.0).clamp(1.0, 8.0);
    let target = if opacity < 0.99 {
        &mut g.alpha_verts
    } else {
        &mut g.opaque_verts
    };

    let midpoints: Vec<[f64; 3]> = l
        .segments
        .iter()
        .map(|s| {
            [
                0.5 * (s[0][0] + s[1][0]),
                0.5 * (s[0][1] + s[1][1]),
                0.5 * (s[0][2] + s[1][2]),
            ]
        })
        .collect();
    let colors = resolve_point_colors(&midpoints, &l.color, opacity);

    for (seg, color) in l.segments.iter().zip(colors) {
        push_ribbon(
            target, seg[0], seg[1], width, color, cam, eye, right, forward, viewport,
        );
    }
}

fn build_mesh_layer(
    g: &mut SceneGeometry,
    l: &MeshLayer,
    cam: &Camera,
    eye: [f64; 3],
    right: [f64; 3],
    forward: [f64; 3],
    viewport: f64,
) {
    let opacity = l.opacity.unwrap_or(1.0) as f32;
    let colors = resolve_point_colors(&l.vertices, &l.color, opacity);
    let target = if opacity < 0.99 {
        &mut g.alpha_verts
    } else {
        &mut g.opaque_verts
    };

    if l.wireframe.unwrap_or(false) {
        for tri in l.indices.as_chunks::<3>().0 {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let c = colors[i0];
            for (a, b) in [(i0, i1), (i1, i2), (i2, i0)] {
                push_ribbon(
                    target,
                    l.vertices[a],
                    l.vertices[b],
                    1.5,
                    c,
                    cam,
                    eye,
                    right,
                    forward,
                    viewport,
                );
            }
        }
        return;
    }

    for tri in l.indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        let p0 = [
            l.vertices[i0][0] as f32,
            l.vertices[i0][1] as f32,
            l.vertices[i0][2] as f32,
        ];
        let p1 = [
            l.vertices[i1][0] as f32,
            l.vertices[i1][1] as f32,
            l.vertices[i1][2] as f32,
        ];
        let p2 = [
            l.vertices[i2][0] as f32,
            l.vertices[i2][1] as f32,
            l.vertices[i2][2] as f32,
        ];
        let n = face_normal(p0, p1, p2);
        target.push(MeshVertex {
            pos: p0,
            normal: n,
            color: colors[i0],
            shaded: 1.0,
        });
        target.push(MeshVertex {
            pos: p1,
            normal: n,
            color: colors[i1],
            shaded: 1.0,
        });
        target.push(MeshVertex {
            pos: p2,
            normal: n,
            color: colors[i2],
            shaded: 1.0,
        });
    }
}

fn build_surface_layer(g: &mut SceneGeometry, l: &SurfaceLayer) {
    let nx = l.grid.nx as usize;
    let ny = l.grid.ny as usize;
    if nx < 2 || ny < 2 {
        return;
    }
    let opacity = l.opacity.unwrap_or(1.0) as f32;
    let mut positions = Vec::with_capacity(nx * ny);
    for (ix, row) in l.heights.iter().enumerate() {
        for (iz, &h) in row.iter().enumerate() {
            let (x, z) = surface_grid_xz(ix, iz, nx, ny);
            positions.push([x, h, z]);
        }
    }

    let colors: Vec<[f32; 4]> = if let Some(ramp) = l.ramp {
        let vals: Vec<f64> = positions.iter().map(|p| p[1]).collect();
        let (lo, hi) = min_max(&vals);
        let span = hi - lo;
        vals.into_iter()
            .map(|h| {
                let t = if span.abs() > 1e-12 {
                    (h - lo) / span
                } else {
                    0.5
                };
                sample_ramp_rgba(ramp, t, opacity)
            })
            .collect()
    } else {
        match &l.color {
            Color::Hex(h) => vec![parse_hex_rgba(h, opacity); positions.len()],
            Color::ByValue { by, ramp } => {
                let vals: Vec<f64> = positions
                    .iter()
                    .map(|&p| scalar_for_point(p, *by))
                    .collect();
                let (lo, hi) = min_max(&vals);
                let span = hi - lo;
                vals.into_iter()
                    .map(|v| {
                        let t = if span.abs() > 1e-12 {
                            (v - lo) / span
                        } else {
                            0.5
                        };
                        sample_ramp_rgba(*ramp, t, opacity)
                    })
                    .collect()
            }
        }
    };

    let target = if opacity < 0.99 {
        &mut g.alpha_verts
    } else {
        &mut g.opaque_verts
    };

    let idx = |ix: usize, iz: usize| ix * ny + iz;
    for ix in 0..(nx - 1) {
        for iz in 0..(ny - 1) {
            let i00 = idx(ix, iz);
            let i10 = idx(ix + 1, iz);
            let i01 = idx(ix, iz + 1);
            let i11 = idx(ix + 1, iz + 1);
            for (a, b, c) in [(i00, i01, i11), (i00, i11, i10)] {
                let pa = [
                    positions[a][0] as f32,
                    positions[a][1] as f32,
                    positions[a][2] as f32,
                ];
                let pb = [
                    positions[b][0] as f32,
                    positions[b][1] as f32,
                    positions[b][2] as f32,
                ];
                let pc = [
                    positions[c][0] as f32,
                    positions[c][1] as f32,
                    positions[c][2] as f32,
                ];
                let n = face_normal(pa, pb, pc);
                target.push(MeshVertex {
                    pos: pa,
                    normal: n,
                    color: colors[a],
                    shaded: 1.0,
                });
                target.push(MeshVertex {
                    pos: pb,
                    normal: n,
                    color: colors[b],
                    shaded: 1.0,
                });
                target.push(MeshVertex {
                    pos: pc,
                    normal: n,
                    color: colors[c],
                    shaded: 1.0,
                });
            }
        }
    }
}

fn build_graph_layer(g: &mut SceneGeometry, l: &GraphLayer, palette: Palette) {
    let mut node_pos = std::collections::HashMap::with_capacity(l.nodes.len());
    let mut node_rad = std::collections::HashMap::with_capacity(l.nodes.len());

    for node in &l.nodes {
        let Some(p) = node.pos else { continue };
        let center = [p[0] as f32, p[1] as f32, p[2] as f32];
        let radius = graph_node_radius(node.size) as f32;
        let color = node
            .color
            .as_deref()
            .map(|h| parse_hex_rgba(h, 1.0))
            .unwrap_or(palette.accent);
        push_sphere(&mut g.opaque_verts, center, radius, color, 10, 6);
        node_pos.insert(node.id.as_str(), center);
        node_rad.insert(node.id.as_str(), radius);
    }

    for edge in &l.edges {
        let (Some(&a), Some(&b)) = (
            node_pos.get(edge.from.as_str()),
            node_pos.get(edge.to.as_str()),
        ) else {
            continue;
        };
        let color = edge
            .color
            .as_deref()
            .map(|h| parse_hex_rgba(h, 1.0))
            .unwrap_or(palette.axis);
        let radius = (0.012 * edge.width.unwrap_or(1.5).clamp(1.0, 8.0)) as f32;
        if edge.arrow.unwrap_or(false) {
            let dir = sub3_f32(b, a);
            let len = len3_f32(dir);
            let target_r = node_rad.get(edge.to.as_str()).copied().unwrap_or(0.08);
            let cone_len = (radius * 4.5).min(len * 0.35);
            if len > target_r + cone_len + 1e-4 {
                let d = scale3_f32(dir, 1.0 / len);
                let tip = sub3_f32(b, scale3_f32(d, target_r));
                let base = sub3_f32(tip, scale3_f32(d, cone_len));
                push_cylinder(&mut g.opaque_verts, a, base, radius, color, 6);
                push_cone(&mut g.opaque_verts, base, tip, radius * 2.4, color, 8);
                continue;
            }
        }
        push_cylinder(&mut g.opaque_verts, a, b, radius, color, 6);
    }
}

fn build_bars_layer(g: &mut SceneGeometry, l: &crate::scene::BarsLayer, palette: Palette) {
    let w = bar_footprint_width(&l.items) as f32;
    let half = w * 0.5;
    for item in &l.items {
        let x = item.x as f32;
        let z = item.z as f32;
        let y0 = (item.height as f32).min(0.0);
        let y1 = (item.height as f32).max(0.0);
        let y1 = if (y1 - y0).abs() < 1e-4 {
            y0 + 0.01
        } else {
            y1
        };
        let color = item
            .color
            .as_deref()
            .map(|h| parse_hex_rgba(h, 1.0))
            .unwrap_or(palette.accent);
        push_box(
            &mut g.opaque_verts,
            [x - half, y0, z - half],
            [x + half, y1, z + half],
            color,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn push_ribbon(
    out: &mut Vec<MeshVertex>,
    p0: [f64; 3],
    p1: [f64; 3],
    width_px: f64,
    color: [f32; 4],
    cam: &Camera,
    eye: [f64; 3],
    right: [f64; 3],
    forward: [f64; 3],
    viewport: f64,
) {
    let dir = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let dlen = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if dlen < 1e-9 {
        return;
    }
    let pm = [
        0.5 * (p0[0] + p1[0]),
        0.5 * (p0[1] + p1[1]),
        0.5 * (p0[2] + p1[2]),
    ];
    let world_per_px = match cam.mode {
        CameraMode::Perspective => {
            let fov = cam.fov.unwrap_or(42.0).clamp(10.0, 100.0).to_radians();
            let depth = ((pm[0] - eye[0]) * forward[0]
                + (pm[1] - eye[1]) * forward[1]
                + (pm[2] - eye[2]) * forward[2])
                .abs()
                .max(0.05);
            (2.0 * depth * (fov * 0.5).tan()) / viewport
        }
        CameraMode::Ortho => (2.0 * ortho_half_height(cam)) / viewport,
    };

    let to_cam = [eye[0] - pm[0], eye[1] - pm[1], eye[2] - pm[2]];
    let mut side = [
        dir[1] * to_cam[2] - dir[2] * to_cam[1],
        dir[2] * to_cam[0] - dir[0] * to_cam[2],
        dir[0] * to_cam[1] - dir[1] * to_cam[0],
    ];
    let slen = (side[0] * side[0] + side[1] * side[1] + side[2] * side[2]).sqrt();
    if slen > 1e-9 {
        side = [side[0] / slen, side[1] / slen, side[2] / slen];
    } else {
        side = right;
    }
    let half_w = 0.5 * width_px * world_per_px;
    let off = [side[0] * half_w, side[1] * half_w, side[2] * half_w];

    let a = [
        (p0[0] - off[0]) as f32,
        (p0[1] - off[1]) as f32,
        (p0[2] - off[2]) as f32,
    ];
    let b = [
        (p0[0] + off[0]) as f32,
        (p0[1] + off[1]) as f32,
        (p0[2] + off[2]) as f32,
    ];
    let c = [
        (p1[0] + off[0]) as f32,
        (p1[1] + off[1]) as f32,
        (p1[2] + off[2]) as f32,
    ];
    let d = [
        (p1[0] - off[0]) as f32,
        (p1[1] - off[1]) as f32,
        (p1[2] - off[2]) as f32,
    ];
    let n = [0.0, 1.0, 0.0];
    for pos in [a, b, c, a, c, d] {
        out.push(MeshVertex {
            pos,
            normal: n,
            color,
            shaded: 0.0,
        });
    }
}

fn push_box(out: &mut Vec<MeshVertex>, min: [f32; 3], max: [f32; 3], color: [f32; 4]) {
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, 1.0],
            [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
        ),
        (
            [0.0, 0.0, -1.0],
            [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
        ),
        (
            [1.0, 0.0, 0.0],
            [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
        ),
        (
            [-1.0, 0.0, 0.0],
            [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
        ),
        (
            [0.0, 1.0, 0.0],
            [[x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]],
        ),
        (
            [0.0, -1.0, 0.0],
            [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
        ),
    ];
    for (n, q) in faces {
        for pos in [q[0], q[1], q[2], q[0], q[2], q[3]] {
            out.push(MeshVertex {
                pos,
                normal: n,
                color,
                shaded: 1.0,
            });
        }
    }
}

fn push_sphere(
    out: &mut Vec<MeshVertex>,
    center: [f32; 3],
    radius: f32,
    color: [f32; 4],
    seg_u: usize,
    seg_v: usize,
) {
    let pt = |iu: usize, iv: usize| -> ([f32; 3], [f32; 3]) {
        let u = (iu as f32 / seg_u as f32) * TAU;
        let v = (iv as f32 / seg_v as f32) * std::f32::consts::PI;
        let nx = v.sin() * u.cos();
        let ny = v.cos();
        let nz = v.sin() * u.sin();
        (
            [
                center[0] + radius * nx,
                center[1] + radius * ny,
                center[2] + radius * nz,
            ],
            [nx, ny, nz],
        )
    };
    for iv in 0..seg_v {
        for iu in 0..seg_u {
            let (p00, n00) = pt(iu, iv);
            let (p10, n10) = pt(iu + 1, iv);
            let (p01, n01) = pt(iu, iv + 1);
            let (p11, n11) = pt(iu + 1, iv + 1);
            for (pos, normal) in [
                (p00, n00),
                (p01, n01),
                (p11, n11),
                (p00, n00),
                (p11, n11),
                (p10, n10),
            ] {
                out.push(MeshVertex {
                    pos,
                    normal,
                    color,
                    shaded: 1.0,
                });
            }
        }
    }
}

fn push_cylinder(
    out: &mut Vec<MeshVertex>,
    a: [f32; 3],
    b: [f32; 3],
    radius: f32,
    color: [f32; 4],
    sides: usize,
) {
    let dir = sub3_f32(b, a);
    let len = len3_f32(dir);
    if len < 1e-6 {
        return;
    }
    let axis = scale3_f32(dir, 1.0 / len);
    let (u, v) = ortho_basis(axis);
    for i in 0..sides {
        let t0 = (i as f32 / sides as f32) * TAU;
        let t1 = ((i + 1) as f32 / sides as f32) * TAU;
        let n0 = add3_f32(scale3_f32(u, t0.cos()), scale3_f32(v, t0.sin()));
        let n1 = add3_f32(scale3_f32(u, t1.cos()), scale3_f32(v, t1.sin()));
        let a0 = add3_f32(a, scale3_f32(n0, radius));
        let a1 = add3_f32(a, scale3_f32(n1, radius));
        let b0 = add3_f32(b, scale3_f32(n0, radius));
        let b1 = add3_f32(b, scale3_f32(n1, radius));
        for (pos, normal) in [(a0, n0), (b0, n0), (b1, n1), (a0, n0), (b1, n1), (a1, n1)] {
            out.push(MeshVertex {
                pos,
                normal,
                color,
                shaded: 1.0,
            });
        }
    }
}

fn push_cone(
    out: &mut Vec<MeshVertex>,
    base: [f32; 3],
    tip: [f32; 3],
    radius: f32,
    color: [f32; 4],
    sides: usize,
) {
    let dir = sub3_f32(tip, base);
    let len = len3_f32(dir);
    if len < 1e-6 {
        return;
    }
    let axis = scale3_f32(dir, 1.0 / len);
    let (u, v) = ortho_basis(axis);
    for i in 0..sides {
        let t0 = (i as f32 / sides as f32) * TAU;
        let t1 = ((i + 1) as f32 / sides as f32) * TAU;
        let r0 = add3_f32(scale3_f32(u, t0.cos()), scale3_f32(v, t0.sin()));
        let r1 = add3_f32(scale3_f32(u, t1.cos()), scale3_f32(v, t1.sin()));
        let p0 = add3_f32(base, scale3_f32(r0, radius));
        let p1 = add3_f32(base, scale3_f32(r1, radius));
        let n = face_normal(p0, tip, p1);
        for pos in [p0, tip, p1] {
            out.push(MeshVertex {
                pos,
                normal: n,
                color,
                shaded: 1.0,
            });
        }
    }
}

/// Convert a [`Scene3d`] into a bounded forma-compatible [`Model`] (≤ 5,000 primitives,
/// design §7.3) and render it via the pure-Rust CPU rasterizer with an honest note that
/// labels were omitted.
pub fn render_scene_cpu_fallback(
    scene: &Scene3d,
    opts: RenderOpts,
    note: impl Into<String>,
) -> Result<Png, KernelError> {
    let model = scene_to_fallback_model(scene);
    let mut png = cpu::render_model_png(
        &model,
        RenderOpts {
            size: opts.size.clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE),
            view: CpuView::Iso,
            ..opts
        },
    )?;
    png.notes.push(note.into());
    Ok(png)
}

fn scene_to_fallback_model(scene: &Scene3d) -> Model {
    let mut parts: Vec<Part> = Vec::new();
    let mut remaining = CPU_FALLBACK_MAX_PRIMITIVES;
    let bb = scene_bounds(scene);
    let sz = bb.size();
    let diag = (sz[0] * sz[0] + sz[1] * sz[1] + sz[2] * sz[2])
        .sqrt()
        .max(1.0);

    for (layer_idx, layer) in scene.layers.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        let mut verts: Vec<[f32; 3]> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut base_color = [0.55, 0.72, 0.94, 1.0];

        match layer {
            Layer::Points(l) => {
                base_color = match &l.color {
                    Color::Hex(h) => parse_hex_rgba(h, 1.0),
                    Color::ByValue { ramp, .. } => sample_ramp_rgba(*ramp, 0.65, 1.0),
                };
                let r = (diag * 0.015).clamp(0.01, 0.5);
                let step = (l.points.len() / remaining.max(1)).max(1);
                for p in l.points.iter().step_by(step).take(remaining) {
                    append_octahedron(
                        &mut verts,
                        &mut indices,
                        [p[0] as f32, p[1] as f32, p[2] as f32],
                        r,
                    );
                    remaining = remaining.saturating_sub(1);
                }
            }
            Layer::Lines(l) => {
                base_color = match &l.color {
                    Color::Hex(h) => parse_hex_rgba(h, 1.0),
                    Color::ByValue { ramp, .. } => sample_ramp_rgba(*ramp, 0.65, 1.0),
                };
                let thick = (diag * 0.008).clamp(0.005, 0.2);
                let step = (l.segments.len() / remaining.max(1)).max(1);
                for seg in l.segments.iter().step_by(step).take(remaining) {
                    append_thin_box(
                        &mut verts,
                        &mut indices,
                        [seg[0][0] as f32, seg[0][1] as f32, seg[0][2] as f32],
                        [seg[1][0] as f32, seg[1][1] as f32, seg[1][2] as f32],
                        thick,
                    );
                    remaining = remaining.saturating_sub(1);
                }
            }
            Layer::Mesh(l) => {
                base_color = match &l.color {
                    Color::Hex(h) => parse_hex_rgba(h, 1.0),
                    Color::ByValue { ramp, .. } => sample_ramp_rgba(*ramp, 0.65, 1.0),
                };
                for v in &l.vertices {
                    verts.push([v[0] as f32, v[1] as f32, v[2] as f32]);
                }
                let max_tris = remaining.min(l.indices.len() / 3);
                indices.extend_from_slice(&l.indices[..max_tris * 3]);
                remaining = remaining.saturating_sub(max_tris);
            }
            Layer::Surface(l) => {
                base_color = if let Some(ramp) = l.ramp {
                    sample_ramp_rgba(ramp, 0.6, 1.0)
                } else {
                    match &l.color {
                        Color::Hex(h) => parse_hex_rgba(h, 1.0),
                        Color::ByValue { ramp, .. } => sample_ramp_rgba(*ramp, 0.6, 1.0),
                    }
                };
                let nx = l.grid.nx as usize;
                let ny = l.grid.ny as usize;
                if nx >= 2 && ny >= 2 {
                    // Subsample if surface cells exceed remaining primitive budget.
                    let cells = (nx - 1) * (ny - 1);
                    let stride = if cells * 2 > remaining {
                        (((cells * 2) as f64 / remaining.max(1) as f64).sqrt().ceil() as usize)
                            .max(1)
                    } else {
                        1
                    };
                    let xs: Vec<usize> = (0..nx).step_by(stride).collect();
                    let zs: Vec<usize> = (0..ny).step_by(stride).collect();
                    for &ix in &xs {
                        for &iz in &zs {
                            let (x, z) = surface_grid_xz(ix, iz, nx, ny);
                            verts.push([x as f32, l.heights[ix][iz] as f32, z as f32]);
                        }
                    }
                    let cols = zs.len();
                    for r in 0..xs.len().saturating_sub(1) {
                        for c in 0..cols.saturating_sub(1) {
                            if remaining < 2 {
                                break;
                            }
                            let i00 = (r * cols + c) as u32;
                            let i10 = ((r + 1) * cols + c) as u32;
                            let i01 = (r * cols + c + 1) as u32;
                            let i11 = ((r + 1) * cols + c + 1) as u32;
                            indices.extend_from_slice(&[i00, i01, i11, i00, i11, i10]);
                            remaining = remaining.saturating_sub(2);
                        }
                    }
                }
            }
            Layer::Graph(l) => {
                let mut pos_map = std::collections::HashMap::new();
                for n in &l.nodes {
                    if remaining == 0 {
                        break;
                    }
                    if let Some(p) = n.pos {
                        let c = [p[0] as f32, p[1] as f32, p[2] as f32];
                        append_octahedron(
                            &mut verts,
                            &mut indices,
                            c,
                            graph_node_radius(n.size) as f32,
                        );
                        pos_map.insert(n.id.as_str(), c);
                        remaining = remaining.saturating_sub(1);
                    }
                }
                let thick = (diag * 0.008).clamp(0.008, 0.12);
                for e in &l.edges {
                    if remaining == 0 {
                        break;
                    }
                    if let (Some(&a), Some(&b)) =
                        (pos_map.get(e.from.as_str()), pos_map.get(e.to.as_str()))
                    {
                        append_thin_box(&mut verts, &mut indices, a, b, thick);
                        remaining = remaining.saturating_sub(1);
                    }
                }
            }
            Layer::Bars(l) => {
                let half = (bar_footprint_width(&l.items) * 0.5) as f32;
                for item in l.items.iter().take(remaining) {
                    let x = item.x as f32;
                    let z = item.z as f32;
                    let y0 = (item.height as f32).min(0.0);
                    let y1 = (item.height as f32).max(0.0).max(y0 + 0.02);
                    append_box_mesh(
                        &mut verts,
                        &mut indices,
                        [x - half, y0, z - half],
                        [x + half, y1, z + half],
                    );
                    remaining = remaining.saturating_sub(1);
                }
            }
            Layer::Labels(l) => {
                let r = (diag * 0.02).clamp(0.02, 0.3);
                for item in l.items.iter().take(remaining) {
                    append_octahedron(
                        &mut verts,
                        &mut indices,
                        [item.at[0] as f32, item.at[1] as f32, item.at[2] as f32],
                        r,
                    );
                    remaining = remaining.saturating_sub(1);
                }
            }
        }

        if !indices.is_empty() {
            parts.push(Part {
                name: format!("layer_{layer_idx}"),
                verts,
                indices,
                uvs: None,
                normals: None,
                material: Material {
                    name: format!("layer_{layer_idx}_mat"),
                    base_color,
                    metallic: 0.05,
                    roughness: 0.7,
                    ..Material::default()
                },
                materials: Vec::new(),
                face_materials: None,
                brep: None,
            });
        }
    }

    if parts.is_empty() {
        let mut verts = Vec::new();
        let mut indices = Vec::new();
        append_octahedron(&mut verts, &mut indices, [0.0, 0.0, 0.0], 0.5);
        parts.push(Part {
            name: "placeholder".to_owned(),
            verts,
            indices,
            uvs: None,
            normals: None,
            material: Material::default(),
            materials: Vec::new(),
            face_materials: None,
            brep: None,
        });
    }

    let bbox = BBox::from_points(parts.iter().flat_map(|p| p.verts.iter().copied()));
    Model {
        parts,
        unit: Unit::Metre,
        bbox,
        source: None,
    }
}

fn append_octahedron(verts: &mut Vec<[f32; 3]>, indices: &mut Vec<u32>, c: [f32; 3], r: f32) {
    let base = verts.len() as u32;
    verts.extend_from_slice(&[
        [c[0] + r, c[1], c[2]],
        [c[0] - r, c[1], c[2]],
        [c[0], c[1] + r, c[2]],
        [c[0], c[1] - r, c[2]],
        [c[0], c[1], c[2] + r],
        [c[0], c[1], c[2] - r],
    ]);
    let tris: [[u32; 3]; 8] = [
        [2, 4, 0],
        [2, 0, 5],
        [2, 5, 1],
        [2, 1, 4],
        [3, 0, 4],
        [3, 5, 0],
        [3, 1, 5],
        [3, 4, 1],
    ];
    for t in tris {
        indices.extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
    }
}

fn append_box_mesh(
    verts: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u32>,
    min: [f32; 3],
    max: [f32; 3],
) {
    let base = verts.len() as u32;
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    verts.extend_from_slice(&[
        [x0, y0, z0],
        [x1, y0, z0],
        [x1, y1, z0],
        [x0, y1, z0],
        [x0, y0, z1],
        [x1, y0, z1],
        [x1, y1, z1],
        [x0, y1, z1],
    ]);
    let tris: [[u32; 3]; 12] = [
        [4, 5, 6],
        [4, 6, 7],
        [1, 0, 3],
        [1, 3, 2],
        [5, 1, 2],
        [5, 2, 6],
        [0, 4, 7],
        [0, 7, 3],
        [7, 6, 2],
        [7, 2, 3],
        [0, 1, 5],
        [0, 5, 4],
    ];
    for t in tris {
        indices.extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
    }
}

fn append_thin_box(
    verts: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u32>,
    a: [f32; 3],
    b: [f32; 3],
    half_thick: f32,
) {
    let dir = sub3_f32(b, a);
    let len = len3_f32(dir);
    if len < 1e-6 {
        return;
    }
    let axis = scale3_f32(dir, 1.0 / len);
    let (u, v) = ortho_basis(axis);
    let u = scale3_f32(u, half_thick);
    let v = scale3_f32(v, half_thick);
    let base = verts.len() as u32;
    let corners = [
        add3_f32(sub3_f32(a, u), scale3_f32(v, -1.0)),
        add3_f32(add3_f32(a, u), scale3_f32(v, -1.0)),
        add3_f32(add3_f32(a, u), v),
        add3_f32(sub3_f32(a, u), v),
        add3_f32(sub3_f32(b, u), scale3_f32(v, -1.0)),
        add3_f32(add3_f32(b, u), scale3_f32(v, -1.0)),
        add3_f32(add3_f32(b, u), v),
        add3_f32(sub3_f32(b, u), v),
    ];
    verts.extend_from_slice(&corners);
    let tris: [[u32; 3]; 12] = [
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
        [3, 2, 1],
        [3, 1, 0],
        [4, 5, 6],
        [4, 6, 7],
    ];
    for t in tris {
        indices.extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
    }
}

fn face_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let ab = sub3_f32(b, a);
    let ac = sub3_f32(c, a);
    let n = cross3_f32(ab, ac);
    let l = len3_f32(n);
    if l > 1e-8 {
        scale3_f32(n, 1.0 / l)
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn ortho_basis(axis: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let ref_v = if axis[1].abs() < 0.9 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let u = normalize3_f32(cross3_f32(axis, ref_v));
    let v = cross3_f32(axis, u);
    (u, v)
}

fn add3_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale3_f32(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn cross3_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len3_f32(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn normalize3_f32(v: [f32; 3]) -> [f32; 3] {
    let l = len3_f32(v);
    if l > 1e-8 {
        scale3_f32(v, 1.0 / l)
    } else {
        [1.0, 0.0, 0.0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Dialect, EvalOpts, FormaKernel, Kernel};

    struct ForceFailureGuard;

    impl ForceFailureGuard {
        fn set(mode: ForcedGpuFailure) -> Self {
            FORCED_GPU_FAILURE.with(|cell| cell.set(Some(mode)));
            Self
        }
    }

    impl Drop for ForceFailureGuard {
        fn drop(&mut self) {
            FORCED_GPU_FAILURE.with(|cell| cell.set(None));
        }
    }

    fn bracket_model() -> Model {
        let kernel = FormaKernel::new();
        kernel
            .eval(
                "units(\"mm\")\nbracket = box(80, 40, 8, z0=0) | cut(cyl(5, 20, at=(0, 0, 4)))",
                Dialect::Pipe,
                &EvalOpts::default(),
            )
            .expect("evaluate bracket")
    }

    fn assert_valid_png(png: &Png, expected_size: u32) {
        assert_eq!((png.width, png.height), (expected_size, expected_size));
        assert!(png.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoder = png::Decoder::new(std::io::Cursor::new(&png.bytes));
        let mut reader = decoder.read_info().expect("valid PNG header");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("buffer size")];
        let info = reader.next_frame(&mut buf).expect("decode PNG frame");
        assert_eq!((info.width, info.height), (expected_size, expected_size));
        assert!(info.buffer_size() > 0);
    }

    #[test]
    fn hero_model_render_falls_back_to_cpu_on_no_adapter() {
        let model = bracket_model();
        let _guard = ForceFailureGuard::set(ForcedGpuFailure::NoAdapter);
        let png = render_model_png(
            &model,
            RenderOpts {
                size: 256,
                view: CpuView::Iso,
                ..RenderOpts::default()
            },
        )
        .expect("no-adapter hero render must fall back to CPU");
        assert_valid_png(&png, 256);
        assert!(
            png.notes.iter().any(|n| n.contains("no GPU adapter")),
            "expected no-adapter fallback note, got {:?}",
            png.notes
        );
    }

    #[test]
    fn hero_model_render_falls_back_to_cpu_on_device_error() {
        let model = bracket_model();
        let _guard = ForceFailureGuard::set(ForcedGpuFailure::DeviceError);
        let png = render_model_png(
            &model,
            RenderOpts {
                size: 256,
                view: CpuView::Iso,
                ..RenderOpts::default()
            },
        )
        .expect("device-error hero render must fall back to CPU");
        assert_valid_png(&png, 256);
        assert!(
            png.notes.iter().any(|n| n.contains("no GPU adapter")),
            "expected fallback note, got {:?}",
            png.notes
        );
    }

    #[test]
    fn hero_model_render_falls_back_to_cpu_on_wgpu_panic() {
        let model = bracket_model();
        let _guard = ForceFailureGuard::set(ForcedGpuFailure::Panic);
        let png = render_model_png(
            &model,
            RenderOpts {
                size: 256,
                view: CpuView::Iso,
                ..RenderOpts::default()
            },
        )
        .expect("wgpu panic during hero render must fall back to CPU without crashing");
        assert_valid_png(&png, 256);
        assert!(
            png.notes.iter().any(|n| n.contains("CPU renderer")),
            "expected CPU fallback note, got {:?}",
            png.notes
        );
    }

    #[test]
    fn ensure_gpu_locked_marks_slot_unavailable_on_init_panic() {
        let mut slot = GpuSlot::Uninitialized;
        let err = ensure_gpu_locked_with(&mut slot, || panic!("simulated adapter init panic"))
            .expect_err("panicking init must return Err");
        assert!(err.contains("simulated adapter init panic"), "got: {err}");
        assert!(
            matches!(slot, GpuSlot::Unavailable(_)),
            "slot must transition to Unavailable after init panic"
        );
    }
}
