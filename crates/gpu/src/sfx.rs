//! Hardware-accelerated Manga SFX GPU renderer (`wgpu` fragment + Stencil-then-Cover).
//!
//! Works identically on WebGPU, WebGL2, DX12, Vulkan, and Metal (no compute shaders or storage
//! buffers, and every `Rgba32Float` texture is sampled strictly via `textureLoad`).
//!
//! Two entry points share one GPU pipeline:
//! - [`SfxGpuRenderer::render_region`]: renders any document-space rect into a GPU texture with
//!   **zero readback** — powers 60 FPS live viewport previews on 12K×17K canvases (Web + Native).
//! - [`SfxGpuRenderer::render_tiled_to_surface`] (native): renders arbitrarily large SFX bounds
//!   (including >8192 px lettering on 12 000 × 17 000 px pages) in overlapping padded GPU tiles
//!   and writes the finished straight-alpha pixels straight into a sparse [`Surface`].

use bytemuck::{Pod, Zeroable};
use photocraft_algo::comic_screentone::{DotShape, PatternType};
use photocraft_color::Color;
#[cfg(not(target_arch = "wasm32"))]
use photocraft_color::PixelFormat;
use photocraft_doc::sfx::{
    SfxBlendEffect, SfxChannelBlend, SfxData, SfxDryBrushEngine, SfxDryBrushSpec, SfxFillSource, SfxHeavyStackMode, SfxKakeamiV4Mode, SfxKasureZone,
    SfxLineEffect, SfxLineStyle, SfxShibufudeProfile, SfxShtackFillMode, SfxShtackFillSpec, SfxShtackVariant, SfxStrokePosition, SfxV3EdgeMode,
};
use photocraft_geom::Rect;
#[cfg(not(target_arch = "wasm32"))]
use photocraft_raster::{Surface, from_rgba_into};

use crate::paging::first_error;
use crate::{DeviceHealth, Unsupported};

/// WGSL source for all Manga SFX GPU passes.
pub const SFX_SHADER: &str = include_str!("sfx.wgsl");

const MASK_FMT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const JFA_FMT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const RGBA_FMT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const STENCIL_FMT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24PlusStencil8;

/// Maximum single-pass tile dimension for tiled full-res renders on native (keeps VRAM bounded even on 12K×17K).
pub const MAX_SFX_TILE_DIM: u32 = 2048;
/// Maximum single-pass tile dimension on `wasm32` (4× smaller VRAM + staging readback footprint).
pub const MAX_SFX_TILE_DIM_WASM: u32 = 1024;
/// Capacity bucket step for [`WorkTargets`] reuse so sub-viewport drags perform 0 texture reallocations.
const WORK_TARGET_BUCKET_PX: u32 = 256;

/// Smoothed closed glyph contour with cumulative arc-length `pts: [x, y, s_arc]` for GPU JFA `Б1: Seg`.
#[derive(Clone, Copy, Debug)]
pub struct SfxGpuSegContour<'a> {
    pub pts: &'a [[f32; 3]],
    pub total_len: f32,
    pub phase: f32,
}

/// Document-space closed polygon ring `(x, y)`.
pub type SfxGpuPolyRing = Vec<(f64, f64)>;

/// Paired `(left, right)` boundary chains of an open or closed ribbon strip for direct quad-strip
/// GPU triangulation (`BlendOperation::Max`, zero centroid-fan chord artifacts on arcs/loops).
#[derive(Clone, Copy, Debug)]
pub struct SfxGpuRibbonStrip<'a> {
    pub left: &'a [[f32; 2]],
    pub right: &'a [[f32; 2]],
}

/// Pure vector scene description handed to [`SfxGpuRenderer`] (zero pixel buffers, O(vertices)).
pub struct SfxGpuScene<'a> {
    pub data: &'a SfxData,
    pub full_bounds: Rect,
    /// Reference glyph height in document pixels (scales Dry Brush bristles & grain cleanly at 2400 DPI).
    pub glyph_em_px: f32,
    /// Glyph contours in document space (font winding preserved for NonZero Stencil-then-Cover).
    pub face_contours: &'a [SfxGpuPolyRing],
    /// Stylized outline / Shtack / Spikes / G-Pen / BrushStroke ink polygons (positive winding).
    pub line_polygons: &'a [SfxGpuPolyRing],
    /// Primary `ShtackHatch` ink polygons (positive winding).
    pub primary_shtack_polygons: &'a [SfxGpuPolyRing],
    /// Legacy secondary `ShtackHatch` ink polygons (positive winding).
    pub secondary_shtack_polygons: &'a [SfxGpuPolyRing],
    /// Per-effect `ShtackHatch` polygons keyed by `data.blending.effects` index.
    pub effect_shtack_polygons: &'a [(usize, Vec<SfxGpuPolyRing>)],
    /// Smoothed closed contours with arc-length `s` for GPU `Б1: Seg`.
    pub seg_contours: Vec<SfxGpuSegContour<'a>>,
    /// Primary `DryBrushEngine::Vector` cut polygons.
    pub primary_dry_vector_cuts: &'a [SfxGpuPolyRing],
    /// Per-effect `DryBrushEngine::Vector` cut polygons keyed by `data.blending.effects` index.
    pub effect_dry_vector_cuts: &'a [(usize, Vec<SfxGpuPolyRing>)],
    /// Style 1 (`Shibufude v3`) clustered しぶき splatter polygons (direct `BlendOperation::Max`).
    pub shibufude_splatter_polygons: &'a [SfxGpuPolyRing],
    /// Style 2 (`Sugomi v3`) jagged interior counter-hole cutout polygons.
    pub sugomi_hole_polygons: &'a [SfxGpuPolyRing],
    /// Style 2 (`Sugomi v3`) inward hollow mini-teeth polygons (direct `BlendOperation::Max`).
    pub sugomi_inner_teeth_polygons: &'a [SfxGpuPolyRing],
    /// Style 2 (`Sugomi v3`) guarded hollow `band_w` in document pixels (`<= 0.55 * stroke_w`).
    pub sugomi_band_w_px: f32,
    /// Style 2 (`Sugomi v3`) inner cutout inset `hw_in` in document pixels (`band_w * 0.36`).
    pub sugomi_hw_in_px: f32,
    /// Quad-strip ribbons for Style 3 (`HeavyStackV3` body) and Style 4 (`KakeamiV4` hatch lanes).
    pub v3_body_ribbons: Vec<SfxGpuRibbonStrip<'a>>,
    /// Style 3 (`HeavyStackV3`) focal dry-ink edge bite pentagons (subtracted BEFORE `heavy_tail_ribbons`).
    pub heavy_bite_polygons: &'a [SfxGpuPolyRing],
    /// Style 3 (`HeavyStackV3`) tangential tails / outer curve flicks (quad-strip ribbons).
    pub heavy_tail_ribbons: Vec<SfxGpuRibbonStrip<'a>>,
    /// Style 3 (`HeavyStackV3`) interior dry slits (quad-strip ribbons).
    pub heavy_slit_ribbons: Vec<SfxGpuRibbonStrip<'a>>,
    /// Estimated glyph stroke width in document pixels for `HeavyStackV3` / `KakeamiV4` shaders.
    pub v3_stroke_w_px: f32,
    /// Style 4 (`KakeamiV4`) uncapped DPI-safe width scale `max(0.75, stroke_w / 28.0)`.
    pub kakeami_w_scale: f32,
    /// Style 4 (`KakeamiV4::KakeEdge`) directional gradient unit axis `(cos, sin)`.
    pub kakeami_grad_axis: [f32; 2],
    /// Style 4 (`KakeamiV4::KakeEdge`) `[g_min, g_span]` along `kakeami_grad_axis`.
    pub kakeami_grad_range: [f32; 2],
    /// Style 4 (`KakeamiV4::KakeEdge`) `[p_min, p_span]` along perpendicular axis.
    pub kakeami_perp_range: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct FxParams {
    p0: [f32; 4],
    p1: [f32; 4],
    p2: [f32; 4],
    p3: [f32; 4],
    c0: [f32; 4],
    c1: [f32; 4],
    u0: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PolyVert {
    pos: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SegVert {
    pos: [f32; 2],
    arc_phase: [f32; 2],
}

struct Tex2d {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
}

impl Tex2d {
    fn new(device: &wgpu::Device, label: &str, w: u32, h: u32, format: wgpu::TextureFormat, sample_count: u32, extra: wgpu::TextureUsages) -> Self {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | extra,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        Self { tex, view }
    }
}

#[derive(Clone, Copy, Default)]
struct AuxUsage {
    scratch_c: bool,
    ab: bool,
    ext: bool,
    int: bool,
    seg: bool,
}

impl AuxUsage {
    fn mark_slot(&mut self, slot: TexSlot) {
        match slot {
            TexSlot::ScratchC => self.scratch_c = true,
            TexSlot::JfaA | TexSlot::JfaB => self.ab = true,
            TexSlot::JfaExt => self.ext = true,
            TexSlot::JfaInt => self.int = true,
            TexSlot::JfaSeg => self.seg = true,
            _ => {}
        }
    }

    fn from_cmds(cmds: &[GpuCmd]) -> Self {
        let mut u = Self::default();
        for cmd in cmds {
            match *cmd {
                GpuCmd::RasterSegSeed { .. } => u.ab = true,
                GpuCmd::Quad { a, b, c, dst, .. } => {
                    u.mark_slot(a);
                    u.mark_slot(b);
                    u.mark_slot(c);
                    u.mark_slot(dst);
                }
                GpuCmd::CopyTex { src, dst } => {
                    u.mark_slot(src);
                    u.mark_slot(dst);
                }
                GpuCmd::ClearMask(MaskSlot::ScratchC)
                | GpuCmd::RasterPolys { target: MaskSlot::ScratchC, .. }
                | GpuCmd::RasterTrianglesMax { target: MaskSlot::ScratchC, .. } => u.scratch_c = true,
                GpuCmd::ClearMask(_) | GpuCmd::RasterPolys { .. } | GpuCmd::RasterTrianglesMax { .. } => {}
            }
        }
        u
    }
}

fn round_cap_dim(dim: u32, max_dim: u32) -> u32 {
    let max_d = max_dim.max(1);
    let clamped = dim.clamp(1, max_d);
    clamped.div_ceil(WORK_TARGET_BUCKET_PX).saturating_mul(WORK_TARGET_BUCKET_PX).min(max_d)
}

struct WorkTargets {
    cap: [u32; 2],
    stencil: Tex2d,
    msaa_mask: Option<Tex2d>,
    face_mask: Tex2d,
    line_mask: Tex2d,
    union_mask: Tex2d,
    scratch_mask_a: Tex2d,
    scratch_mask_b: Tex2d,
    scratch_mask_c: Option<Tex2d>,
    shtack_mask: Tex2d,
    jfa_a: Option<Tex2d>,
    jfa_b: Option<Tex2d>,
    jfa_ext: Option<Tex2d>,
    jfa_int: Option<Tex2d>,
    jfa_seg: Option<Tex2d>,
    accum_a: Tex2d,
    accum_b: Tex2d,
}

impl WorkTargets {
    fn new(device: &wgpu::Device, w: u32, h: u32, msaa_samples: u32, need_aux: AuxUsage) -> Self {
        let bindable = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
        let stencil = Tex2d::new(device, "sfx-stencil", w, h, STENCIL_FMT, msaa_samples, wgpu::TextureUsages::empty());
        let msaa_mask = (msaa_samples > 1).then(|| Tex2d::new(device, "sfx-msaa-mask", w, h, MASK_FMT, msaa_samples, wgpu::TextureUsages::empty()));
        let mut wt = Self {
            cap: [w, h],
            stencil,
            msaa_mask,
            face_mask: Tex2d::new(device, "sfx-face", w, h, MASK_FMT, 1, bindable),
            line_mask: Tex2d::new(device, "sfx-line", w, h, MASK_FMT, 1, bindable),
            union_mask: Tex2d::new(device, "sfx-union", w, h, MASK_FMT, 1, bindable),
            scratch_mask_a: Tex2d::new(device, "sfx-scratch-a", w, h, MASK_FMT, 1, bindable),
            scratch_mask_b: Tex2d::new(device, "sfx-scratch-b", w, h, MASK_FMT, 1, bindable),
            scratch_mask_c: None,
            shtack_mask: Tex2d::new(device, "sfx-shtack", w, h, MASK_FMT, 1, bindable),
            jfa_a: None,
            jfa_b: None,
            jfa_ext: None,
            jfa_int: None,
            jfa_seg: None,
            accum_a: Tex2d::new(device, "sfx-accum-a", w, h, RGBA_FMT, 1, bindable),
            accum_b: Tex2d::new(device, "sfx-accum-b", w, h, RGBA_FMT, 1, bindable),
        };
        wt.ensure_aux(device, need_aux);
        wt
    }

    fn ensure_aux(&mut self, device: &wgpu::Device, need: AuxUsage) {
        let [w, h] = self.cap;
        let bindable = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
        if need.scratch_c && self.scratch_mask_c.is_none() {
            self.scratch_mask_c = Some(Tex2d::new(device, "sfx-scratch-c", w, h, MASK_FMT, 1, bindable));
        }
        if need.ab {
            if self.jfa_a.is_none() {
                self.jfa_a = Some(Tex2d::new(device, "sfx-jfa-a", w, h, JFA_FMT, 1, bindable));
            }
            if self.jfa_b.is_none() {
                self.jfa_b = Some(Tex2d::new(device, "sfx-jfa-b", w, h, JFA_FMT, 1, bindable));
            }
        }
        if need.ext && self.jfa_ext.is_none() {
            self.jfa_ext = Some(Tex2d::new(device, "sfx-jfa-ext", w, h, JFA_FMT, 1, bindable));
        }
        if need.int && self.jfa_int.is_none() {
            self.jfa_int = Some(Tex2d::new(device, "sfx-jfa-int", w, h, JFA_FMT, 1, bindable));
        }
        if need.seg && self.jfa_seg.is_none() {
            self.jfa_seg = Some(Tex2d::new(device, "sfx-jfa-seg", w, h, JFA_FMT, 1, bindable));
        }
    }
}

/// Dynamic uniform ring buffer so every pass in one `CommandEncoder` reads its own `FxParams`.
struct UniformRing {
    align: u32,
    buf: wgpu::Buffer,
    cap: usize,
}

impl UniformRing {
    fn new(device: &wgpu::Device) -> Self {
        let align = device.limits().min_uniform_buffer_offset_alignment.max(256);
        let cap = (align as usize) * 128;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sfx-fx-ring"),
            size: cap as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { align, buf, cap }
    }

    fn upload_bytes(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if bytes.len() > self.cap {
            self.cap = bytes.len().next_power_of_two();
            self.buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sfx-fx-ring"),
                size: self.cap as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.buf, 0, bytes);
    }
}

struct VertexArena {
    buf: wgpu::Buffer,
    cap: usize,
}

impl VertexArena {
    fn new(device: &wgpu::Device, label: &str) -> Self {
        let cap = 64 * 1024;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: cap as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { buf, cap }
    }

    fn upload_bytes(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if data.len() > self.cap {
            self.cap = data.len().next_power_of_two();
            self.buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sfx-vbuf"),
                size: self.cap as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.buf, 0, data);
    }
}

/// Hardware-accelerated Manga SFX GPU renderer (`wgpu`).
pub struct SfxGpuRenderer {
    max_dim: u32,
    msaa_samples: u32,
    health: Option<DeviceHealth>,
    shader: wgpu::ShaderModule,
    fx_bgl: wgpu::BindGroupLayout,
    raster_bgl: wgpu::BindGroupLayout,
    stencil_pipe: wgpu::RenderPipeline,
    cover_pipe: wgpu::RenderPipeline,
    tri_max_pipe: wgpu::RenderPipeline,
    seg_seed_pipe: wgpu::RenderPipeline,
    union_pipe: wgpu::RenderPipeline,
    mul_pipe: wgpu::RenderPipeline,
    one_bit_face_pipe: wgpu::RenderPipeline,
    one_bit_line_pipe: wgpu::RenderPipeline,
    jfa_init_pipe: wgpu::RenderPipeline,
    jfa_step_pipe: wgpu::RenderPipeline,
    blur_mask_pipe: wgpu::RenderPipeline,
    blur_jfa_pipe: wgpu::RenderPipeline,
    halo_pipe: wgpu::RenderPipeline,
    stroke_ring_pipe: wgpu::RenderPipeline,
    shadow_extrude_pipe: wgpu::RenderPipeline,
    dry_physics_pipe: wgpu::RenderPipeline,
    dry_seg_pipe: wgpu::RenderPipeline,
    etf_seed_pipe: wgpu::RenderPipeline,
    dry_etf_lic_pipe: wgpu::RenderPipeline,
    dry_grain_pipe: wgpu::RenderPipeline,
    shibufude_perturb_pipe: wgpu::RenderPipeline,
    sugomi_hollow_cut_pipe: wgpu::RenderPipeline,
    heavy_stack_perturb_pipe: wgpu::RenderPipeline,
    kakeami_beta_mask_pipe: wgpu::RenderPipeline,
    composite_pipe: wgpu::RenderPipeline,
    blit_pipes: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    blit_uni: wgpu::Buffer,
    blit_bg: Option<wgpu::BindGroup>,
    dummy_tex: Tex2d,
    rec_bufs: CpuRecordBuffers,
    ring: UniformRing,
    vbuf: VertexArena,
    targets: Option<WorkTargets>,
    targets_alloc_count: u32,
    last_accum_is_a: bool,
    last_size: [u32; 2],
    #[cfg(not(target_arch = "wasm32"))]
    readback: Option<(wgpu::Buffer, u64)>,
}

/// Runs `f` inside `wgpu` error scopes so an isolated SFX GPU error returns `Err(Unsupported)`
/// instead of escaping to wgpu's default panic handler or poisoning the shared `GpuCanvas`.
fn run_scoped<T>(device: &wgpu::Device, health: Option<&DeviceHealth>, label: &str, f: impl FnOnce() -> Result<T, Unsupported>) -> Result<T, Unsupported> {
    if let Some(h) = health
        && let Some(fault) = h.fault()
    {
        return Err(Unsupported(format!("SFX GPU skipped ({label}): {fault}")));
    }
    if cfg!(target_arch = "wasm32") {
        return f();
    }
    let (result, error) = first_error(device, f);
    match error {
        Some(err) => {
            log::error!("SFX GPU error in {label}: {err}");
            if let Some(h) = health {
                // Probe only for true device loss; keep GpuCanvas healthy on isolated SFX errors.
                h.probe(device);
            }
            Err(Unsupported(format!("SFX GPU {label} failed: {err}")))
        }
        None => result,
    }
}

fn color_rgba(c: Color) -> [f32; 4] {
    let rgb = c.to_rgb();
    [rgb[0], rgb[1], rgb[2], c.alpha]
}

fn blend_mode_code(m: SfxChannelBlend) -> u32 {
    match m {
        SfxChannelBlend::Normal => 0,
        SfxChannelBlend::Multiply => 1,
        SfxChannelBlend::ColorBurn => 2,
        SfxChannelBlend::Darken => 3,
        SfxChannelBlend::Screen => 4,
        SfxChannelBlend::ColorDodge => 5,
        SfxChannelBlend::Lighten => 6,
        SfxChannelBlend::Overlay => 7,
        SfxChannelBlend::SoftLight => 8,
        SfxChannelBlend::HardLight => 9,
        SfxChannelBlend::Difference => 10,
        SfxChannelBlend::Exclusion => 11,
        SfxChannelBlend::Knockout => 12,
    }
}

fn screentone_pattern_code(p: PatternType) -> u32 {
    match p {
        PatternType::Dots => 0,
        PatternType::Lines => 1,
        PatternType::Crosshatch => 2,
        PatternType::Noise => 3,
        _ => 0,
    }
}

fn screentone_shape_code(s: DotShape) -> u32 {
    match s {
        DotShape::Circle => 0,
        DotShape::Square => 1,
        DotShape::Diamond => 2,
        DotShape::Hexagon => 3,
        DotShape::Euclidean => 0,
    }
}

fn make_quad_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    fs_entry: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vs_quad"), buffers: &[], compilation_options: Default::default() },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs_entry),
            targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn build_stencil_pipelines(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    raster_layout: &wgpu::PipelineLayout,
    empty_layout: &wgpu::PipelineLayout,
    msaa_samples: u32,
) -> (wgpu::RenderPipeline, wgpu::RenderPipeline) {
    let stencil_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sfx-stencil-wind"),
        layout: Some(raster_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_poly"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<PolyVert>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &[wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 }],
            })],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_stencil_noop"),
            targets: &[Some(wgpu::ColorTargetState { format: MASK_FMT, blend: None, write_mask: wgpu::ColorWrites::empty() })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: STENCIL_FMT,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState {
                front: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Always,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::IncrementWrap,
                },
                back: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Always,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::DecrementWrap,
                },
                read_mask: 0xFF,
                write_mask: 0xFF,
            },
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState { count: msaa_samples, ..Default::default() },
        multiview_mask: None,
        cache: None,
    });

    let cover_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sfx-stencil-cover"),
        layout: Some(empty_layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vs_quad"), buffers: &[], compilation_options: Default::default() },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_cover_solid"),
            targets: &[Some(wgpu::ColorTargetState { format: MASK_FMT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: STENCIL_FMT,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState {
                front: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::NotEqual,
                    fail_op: wgpu::StencilOperation::Zero,
                    depth_fail_op: wgpu::StencilOperation::Zero,
                    pass_op: wgpu::StencilOperation::Zero,
                },
                back: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::NotEqual,
                    fail_op: wgpu::StencilOperation::Zero,
                    depth_fail_op: wgpu::StencilOperation::Zero,
                    pass_op: wgpu::StencilOperation::Zero,
                },
                read_mask: 0xFF,
                write_mask: 0xFF,
            },
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState { count: msaa_samples, ..Default::default() },
        multiview_mask: None,
        cache: None,
    });

    (stencil_pipe, cover_pipe)
}

/// Direct triangle rasterizer with `BlendOperation::Max` and NO stencil buffer.
/// Used for overlapping convex/star shapes (`Shibufude` kado quads/joins & splatter, `Sugomi`
/// inward hollow mini-teeth) so overlaps never self-cancel regardless of winding.
fn build_tri_max_pipeline(device: &wgpu::Device, shader: &wgpu::ShaderModule, raster_layout: &wgpu::PipelineLayout, msaa_samples: u32) -> wgpu::RenderPipeline {
    let max_blend = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Max };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sfx-tri-max"),
        layout: Some(raster_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_poly"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<PolyVert>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &[wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 }],
            })],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_cover_solid"),
            targets: &[Some(wgpu::ColorTargetState {
                format: MASK_FMT,
                blend: Some(wgpu::BlendState { color: max_blend, alpha: max_blend }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
        depth_stencil: None,
        multisample: wgpu::MultisampleState { count: msaa_samples, ..Default::default() },
        multiview_mask: None,
        cache: None,
    })
}

/// Triangulates convex or star-shaped closed rings from their centroid for `BlendOperation::Max`
/// direct rasterization (handles both CW and CCW rings without self-cancellation).
fn polygons_to_centroid_fan_verts(polys: &[Vec<(f64, f64)>]) -> Vec<PolyVert> {
    let total_tris: usize = polys.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total_tris * 3);
    for poly in polys {
        let n = poly.len();
        if n < 3 {
            continue;
        }
        let mut cx = 0.0_f64;
        let mut cy = 0.0_f64;
        let mut finite = true;
        for &(x, y) in poly {
            if !x.is_finite() || !y.is_finite() {
                finite = false;
                break;
            }
            cx += x;
            cy += y;
        }
        if !finite {
            continue;
        }
        let c = [(cx / n as f64) as f32, (cy / n as f64) as f32];
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            out.push(PolyVert { pos: c });
            out.push(PolyVert { pos: [a.0 as f32, a.1 as f32] });
            out.push(PolyVert { pos: [b.0 as f32, b.1 as f32] });
        }
    }
    out
}

/// Triangulates paired `(left, right)` ribbon strips into a direct quad strip (`2` triangles per
/// segment: `(L[i], R[i], L[i+1])`, `(R[i], R[i+1], L[i+1])`) for `BlendOperation::Max`.
/// Eliminates concave centroid-fan chord artifacts on curved arcs and closed rings.
fn ribbons_to_quad_strip_verts(ribbons: &[SfxGpuRibbonStrip<'_>]) -> Vec<PolyVert> {
    let total_segs: usize = ribbons.iter().map(|r| r.left.len().min(r.right.len()).saturating_sub(1)).sum();
    let mut out = Vec::with_capacity(total_segs * 6);
    for r in ribbons {
        let n = r.left.len().min(r.right.len());
        if n < 2 {
            continue;
        }
        for i in 0..(n - 1) {
            let l0 = r.left[i];
            let r0 = r.right[i];
            let l1 = r.left[i + 1];
            let r1 = r.right[i + 1];
            if l0[0].is_finite()
                && l0[1].is_finite()
                && r0[0].is_finite()
                && r0[1].is_finite()
                && l1[0].is_finite()
                && l1[1].is_finite()
                && r1[0].is_finite()
                && r1[1].is_finite()
            {
                out.push(PolyVert { pos: l0 });
                out.push(PolyVert { pos: r0 });
                out.push(PolyVert { pos: l1 });
                out.push(PolyVert { pos: r0 });
                out.push(PolyVert { pos: r1 });
                out.push(PolyVert { pos: l1 });
            }
        }
    }
    out
}

fn polygons_to_fan_verts(polys: &[Vec<(f64, f64)>]) -> Vec<PolyVert> {
    let total_tris: usize = polys.iter().map(|p| p.len().saturating_sub(2)).sum();
    let mut out = Vec::with_capacity(total_tris * 3);
    for poly in polys {
        if poly.len() < 3 {
            continue;
        }
        let p0 = [poly[0].0 as f32, poly[0].1 as f32];
        for i in 1..(poly.len() - 1) {
            let p1 = [poly[i].0 as f32, poly[i].1 as f32];
            let p2 = [poly[i + 1].0 as f32, poly[i + 1].1 as f32];
            if p0[0].is_finite() && p0[1].is_finite() && p1[0].is_finite() && p1[1].is_finite() && p2[0].is_finite() && p2[1].is_finite() {
                out.push(PolyVert { pos: p0 });
                out.push(PolyVert { pos: p1 });
                out.push(PolyVert { pos: p2 });
            }
        }
    }
    out
}

fn seg_contours_to_line_verts(contours: &[SfxGpuSegContour<'_>]) -> Vec<SegVert> {
    let total_segs: usize = contours.iter().map(|c| c.pts.len().saturating_sub(1)).sum();
    let mut out = Vec::with_capacity(total_segs * 2);
    for c in contours {
        if c.pts.len() < 2 {
            continue;
        }
        for w in c.pts.windows(2) {
            let dx = w[1][0] - w[0][0];
            let dy = w[1][1] - w[0][1];
            if dx.hypot(dy) < 1e-4 {
                continue;
            }
            // Exact per-wall tangent angle (never averaged across sharp corners).
            let tangent_ang = dy.atan2(dx);
            out.push(SegVert { pos: [w[0][0], w[0][1]], arc_phase: [tangent_ang, w[0][2] + c.phase] });
            out.push(SegVert { pos: [w[1][0], w[1][1]], arc_phase: [tangent_ang, w[1][2] + c.phase] });
        }
    }
    out
}

#[derive(Clone, Copy)]
struct RegionInfo {
    doc_x0: f32,
    doc_y0: f32,
    doc_w: f32,
    doc_h: f32,
    px_w: u32,
    px_h: u32,
}

impl RegionInfo {
    fn doc_per_px_x(self) -> f32 {
        self.doc_w / (self.px_w.max(1) as f32)
    }

    fn doc_per_px_y(self) -> f32 {
        self.doc_h / (self.px_h.max(1) as f32)
    }

    fn px_per_doc(self) -> f32 {
        (self.px_w.max(1) as f32) / self.doc_w.max(1e-4)
    }

    fn base_params(self) -> FxParams {
        FxParams {
            p0: [self.doc_x0, self.doc_y0, self.doc_per_px_x(), self.doc_per_px_y()],
            p1: [self.px_w as f32, self.px_h as f32, 0.0, 0.0],
            ..Default::default()
        }
    }

    fn raster_params(self) -> FxParams {
        FxParams {
            p0: [self.doc_x0, self.doc_y0, 1.0 / self.doc_w.max(1e-4), 1.0 / self.doc_h.max(1e-4)],
            p1: [self.px_w as f32, self.px_h as f32, 0.0, 0.0],
            ..Default::default()
        }
    }
}

/// Deferred pass recorded against `WorkTargets` so all vertex/uniform uploads happen once before submit.
enum GpuCmd {
    ClearMask(MaskSlot),
    RasterPolys { target: MaskSlot, v_off: u64, v_count: u32, uni_off: u32 },
    RasterTrianglesMax { target: MaskSlot, v_off: u64, v_count: u32, uni_off: u32 },
    RasterSegSeed { v_off: u64, v_count: u32, uni_off: u32 },
    Quad { pipe: QuadPipe, a: TexSlot, b: TexSlot, c: TexSlot, dst: TexSlot, uni_off: u32 },
    CopyTex { src: TexSlot, dst: TexSlot },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MaskSlot {
    Face,
    Line,
    Union,
    Shtack,
    ScratchA,
    ScratchB,
    ScratchC,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TexSlot {
    Dummy,
    Face,
    Line,
    Union,
    Shtack,
    ScratchA,
    ScratchB,
    ScratchC,
    JfaA,
    JfaB,
    JfaExt,
    JfaInt,
    JfaSeg,
    AccumA,
    AccumB,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuadPipe {
    Union,
    Mul,
    OneBitFace,
    OneBitLine,
    JfaInit,
    JfaStep,
    BlurMask,
    BlurJfa,
    Halo,
    StrokeRing,
    ShadowExtrude,
    DryPhysics,
    DrySeg,
    EtfSeed,
    DryEtfLic,
    DryGrain,
    ShibufudePerturb,
    SugomiHollowCut,
    HeavyStackPerturb,
    KakeamiBetaMask,
    Composite,
}

/// Returns `true` when a quad pass would bind the same non-dummy texture for both reading and writing,
/// or attempt to write into `TexSlot::Dummy`.
fn has_slot_alias(a: TexSlot, b: TexSlot, c: TexSlot, dst: TexSlot) -> bool {
    dst == TexSlot::Dummy || (a != TexSlot::Dummy && a == dst) || (b != TexSlot::Dummy && b == dst) || (c != TexSlot::Dummy && c == dst)
}

/// CPU-only sink used by [`CmdRecorder`] so recording can be unit-tested without a `wgpu::Device`.
struct CpuRecordBuffers {
    align: u32,
    uniforms: Vec<u8>,
    verts: Vec<u8>,
}

impl CpuRecordBuffers {
    fn new(align: u32) -> Self {
        Self { align: align.max(256), uniforms: Vec::with_capacity(4096), verts: Vec::with_capacity(4096) }
    }

    fn reset(&mut self) {
        self.uniforms.clear();
        self.verts.clear();
    }

    fn push_uniform(&mut self, params: FxParams) -> u32 {
        let off = self.uniforms.len();
        let stride = self.align as usize;
        self.uniforms.resize(off + stride, 0);
        let raw = bytemuck::bytes_of(&params);
        self.uniforms[off..off + raw.len()].copy_from_slice(raw);
        off as u32
    }

    fn push_verts<T: Pod>(&mut self, items: &[T]) -> (u64, u32) {
        let align = 4usize;
        let pad = (align - (self.verts.len() % align)) % align;
        self.verts.resize(self.verts.len() + pad, 0);
        let off = self.verts.len() as u64;
        self.verts.extend_from_slice(bytemuck::cast_slice(items));
        (off, items.len() as u32)
    }
}

struct CmdRecorder<'a> {
    bufs: &'a mut CpuRecordBuffers,
    cmds: Vec<GpuCmd>,
    accum_is_a: bool,
    region: RegionInfo,
    full_bounds: Rect,
    auto_scale: f32,
}

impl<'a> CmdRecorder<'a> {
    fn cur_accum(&self) -> TexSlot {
        if self.accum_is_a { TexSlot::AccumA } else { TexSlot::AccumB }
    }

    fn next_accum(&mut self) -> (TexSlot, TexSlot) {
        let src = self.cur_accum();
        self.accum_is_a = !self.accum_is_a;
        let dst = self.cur_accum();
        (src, dst)
    }

    fn push_quad(&mut self, pipe: QuadPipe, a: TexSlot, b: TexSlot, c: TexSlot, dst: TexSlot, params: FxParams) {
        if has_slot_alias(a, b, c, dst) {
            debug_assert!(false, "SFX GPU texture aliasing in {pipe:?}: inputs=({a:?}, {b:?}, {c:?}) dst={dst:?}");
            log::error!("SFX GPU texture aliasing skipped in {pipe:?}: inputs=({a:?}, {b:?}, {c:?}) dst={dst:?}");
            return;
        }
        let uni_off = self.bufs.push_uniform(params);
        self.cmds.push(GpuCmd::Quad { pipe, a, b, c, dst, uni_off });
    }

    fn push_copy(&mut self, src: TexSlot, dst: TexSlot) {
        if src == dst || src == TexSlot::Dummy || dst == TexSlot::Dummy {
            debug_assert!(false, "SFX GPU invalid CopyTex: src={src:?} dst={dst:?}");
            log::error!("SFX GPU invalid CopyTex skipped: src={src:?} dst={dst:?}");
            return;
        }
        self.cmds.push(GpuCmd::CopyTex { src, dst });
    }

    fn raster_polys(&mut self, target: MaskSlot, polys: &[Vec<(f64, f64)>]) {
        let verts = polygons_to_fan_verts(polys);
        if verts.is_empty() {
            self.cmds.push(GpuCmd::ClearMask(target));
            return;
        }
        let (v_off, v_count) = self.bufs.push_verts(&verts);
        let uni_off = self.bufs.push_uniform(self.region.raster_params());
        self.cmds.push(GpuCmd::RasterPolys { target, v_off, v_count, uni_off });
    }

    fn raster_tris_max(&mut self, target: MaskSlot, polys: &[Vec<(f64, f64)>]) {
        let verts = polygons_to_centroid_fan_verts(polys);
        if verts.is_empty() {
            self.cmds.push(GpuCmd::ClearMask(target));
            return;
        }
        let (v_off, v_count) = self.bufs.push_verts(&verts);
        let uni_off = self.bufs.push_uniform(self.region.raster_params());
        self.cmds.push(GpuCmd::RasterTrianglesMax { target, v_off, v_count, uni_off });
    }

    fn raster_ribbons_max(&mut self, target: MaskSlot, ribbons: &[SfxGpuRibbonStrip<'_>]) {
        let verts = ribbons_to_quad_strip_verts(ribbons);
        if verts.is_empty() {
            self.cmds.push(GpuCmd::ClearMask(target));
            return;
        }
        let (v_off, v_count) = self.bufs.push_verts(&verts);
        let uni_off = self.bufs.push_uniform(self.region.raster_params());
        self.cmds.push(GpuCmd::RasterTrianglesMax { target, v_off, v_count, uni_off });
    }

    /// Runs Jump Flooding from `src_mask` (`invert_mode`: `0` exterior, `1` interior + border, `2` interior only).
    fn run_jfa_from_mask_mode(&mut self, src_mask: TexSlot, invert_mode: u32, max_radius_px: f32, dst_jfa: Option<TexSlot>) -> TexSlot {
        let mut init_p = self.region.base_params();
        init_p.u0[0] = invert_mode;
        self.push_quad(QuadPipe::JfaInit, src_mask, TexSlot::Dummy, TexSlot::Dummy, TexSlot::JfaA, init_p);
        self.run_jfa_steps(max_radius_px, dst_jfa)
    }

    /// Runs Jump Flooding from `src_mask` and returns the exact `TexSlot` containing the final JFA.
    /// Pass `dst_jfa = None` to keep the result in whichever of `JfaA`/`JfaB` does not alias the
    /// final step's input (used by `UkiyoBrush` to avoid `JfaB -> JfaB` on odd step counts).
    fn run_jfa_from_mask(&mut self, src_mask: TexSlot, invert: bool, max_radius_px: f32, dst_jfa: Option<TexSlot>) -> TexSlot {
        self.run_jfa_from_mask_mode(src_mask, u32::from(invert), max_radius_px, dst_jfa)
    }

    fn run_jfa_steps(&mut self, max_radius_px: f32, dst_jfa: Option<TexSlot>) -> TexSlot {
        let max_side = self.region.px_w.max(self.region.px_h).max(1);
        let reach = (max_radius_px.ceil() as u32).clamp(2, max_side);
        let mut step = reach.next_power_of_two() >> 1;
        step = step.max(1);
        let mut src_is_a = true;
        while step >= 1 {
            let mut p = self.region.base_params();
            p.u0[3] = step;
            let (s, d) = if src_is_a { (TexSlot::JfaA, TexSlot::JfaB) } else { (TexSlot::JfaB, TexSlot::JfaA) };
            self.push_quad(QuadPipe::JfaStep, s, TexSlot::Dummy, TexSlot::Dummy, d, p);
            src_is_a = !src_is_a;
            if step == 1 {
                break;
            }
            step >>= 1;
        }
        // Final 1+JFA refinement step for exact 1px Voronoi edges.
        let mut p = self.region.base_params();
        p.u0[3] = 1;
        let final_src = if src_is_a { TexSlot::JfaA } else { TexSlot::JfaB };
        let ping_pong_dst = if src_is_a { TexSlot::JfaB } else { TexSlot::JfaA };
        let final_dst = match dst_jfa {
            Some(dst) if dst != TexSlot::JfaA && dst != TexSlot::JfaB && dst != TexSlot::Dummy => dst,
            _ => ping_pong_dst,
        };
        self.push_quad(QuadPipe::JfaStep, final_src, TexSlot::Dummy, TexSlot::Dummy, final_dst, p);
        final_dst
    }

    fn blur_mask_in_place(&mut self, slot_a: TexSlot, slot_b: TexSlot, sigma_doc_px: f32) {
        let rad = ((sigma_doc_px * self.region.px_per_doc()).clamp(0.0, 96.0) * 0.75).round() as u32;
        if rad == 0 {
            return;
        }
        for _ in 0..2 {
            let mut ph = self.region.base_params();
            ph.u0 = [0, 0, 0, rad];
            self.push_quad(QuadPipe::BlurMask, slot_a, TexSlot::Dummy, TexSlot::Dummy, slot_b, ph);
            let mut pv = self.region.base_params();
            pv.u0 = [1, 0, 0, rad];
            self.push_quad(QuadPipe::BlurMask, slot_b, TexSlot::Dummy, TexSlot::Dummy, slot_a, pv);
        }
    }

    fn composite_solid(&mut self, cov: TexSlot, color: Color, opacity: f32, blend: SfxChannelBlend) {
        if opacity <= 1e-4 {
            return;
        }
        let (src_acc, dst_acc) = self.next_accum();
        let mut p = self.region.base_params();
        p.p1[2] = opacity.clamp(0.0, 1.0);
        p.c0 = color_rgba(color);
        p.u0 = [blend_mode_code(blend), 0, 0, 0];
        self.push_quad(QuadPipe::Composite, src_acc, cov, TexSlot::Dummy, dst_acc, p);
    }

    fn composite_fill_paint(&mut self, fill: &SfxFillSource, cov: TexSlot, opacity: f32, blend: SfxChannelBlend) {
        if opacity <= 1e-4 || matches!(fill, SfxFillSource::None) {
            return;
        }
        let (src_acc, dst_acc) = self.next_accum();
        let mut p = self.region.base_params();
        p.p1[2] = opacity.clamp(0.0, 1.0);
        match fill {
            SfxFillSource::None => return,
            SfxFillSource::Solid { color } | SfxFillSource::DryBrush { color, .. } => {
                p.c0 = color_rgba(*color);
                p.u0 = [blend_mode_code(blend), 0, 0, 0];
            }
            SfxFillSource::ShtackHatch { spec } => {
                p.c0 = color_rgba(spec.color);
                p.u0 = [blend_mode_code(blend), 0, 0, 0];
            }
            SfxFillSource::Gradient { start, end, angle_deg } => {
                let w = f64::from(self.full_bounds.width()).max(1.0);
                let h = f64::from(self.full_bounds.height()).max(1.0);
                let cx = f64::from(self.full_bounds.x0) + w * 0.5;
                let cy = f64::from(self.full_bounds.y0) + h * 0.5;
                let (sin_a, cos_a) = f64::from(*angle_deg).to_radians().sin_cos();
                let span = (w * cos_a.abs() + h * sin_a.abs()).max(1.0);
                p.p2 = [cx as f32, cy as f32, cos_a as f32, sin_a as f32];
                p.p3[0] = (1.0 / span) as f32;
                p.c0 = color_rgba(*start);
                p.c1 = color_rgba(*end);
                p.u0 = [blend_mode_code(blend), 0, 0, 1];
            }
            SfxFillSource::Screentone { spec, opacity: tone_op } => {
                let (sin_a, cos_a) = spec.angle.to_radians().sin_cos();
                p.p2 = [spec.dot_size, spec.spacing_x, spec.spacing_y, spec.density];
                p.p3 = [cos_a, sin_a, spec.line_width, tone_op.clamp(0.0, 1.0)];
                p.c0 = [0.0, 0.0, 0.0, 1.0];
                p.u0 = [blend_mode_code(blend), screentone_pattern_code(spec.pattern_type), screentone_shape_code(spec.dot_shape), 2];
            }
        }
        self.push_quad(QuadPipe::Composite, src_acc, cov, TexSlot::Dummy, dst_acc, p);
    }

    fn apply_dry_brush(&mut self, src_cov: TexSlot, dst_cov: TexSlot, db: &SfxDryBrushSpec, is_binary: bool, vec_cuts: &[Vec<(f64, f64)>], has_seg_jfa: bool) {
        let bristle_scale = (self.auto_scale * (db.bristle_size_pct / 100.0).clamp(0.1, 5.0)).max(0.1);
        let inv_bs = 1.0 / bristle_scale;
        let mut p = self.region.base_params();
        p.p1[2] = db.dryness_pct / 100.0;
        p.p2[0] = (db.warp_pct / 100.0) * 12.0;
        p.p2[1] = db.paper_grain_pct / 100.0;
        p.p2[2] = db.edge_wear_pct / 100.0;
        p.p2[3] = (db.grain_sharpness_pct / 100.0).clamp(0.0, 1.0);
        p.u0[2] = u32::from(is_binary);

        match db.engine {
            SfxDryBrushEngine::SdfPhysics => {
                let (sin_a, cos_a) = db.angle_deg.to_radians().sin_cos();
                p.p1[3] = 0.08 + (db.freq_pct / 100.0) * 0.42;
                p.p3 = [cos_a, sin_a, inv_bs, 0.0];
                p.u0[1] = db.seed.wrapping_mul(7_919);
                self.push_quad(QuadPipe::DryPhysics, src_cov, TexSlot::JfaInt, TexSlot::Dummy, dst_cov, p);
            }
            SfxDryBrushEngine::SdfSeg if has_seg_jfa => {
                p.p1[3] = 0.09 + (db.freq_pct / 100.0) * 0.42;
                p.p3 = [0.0, 0.0, inv_bs, 0.0];
                p.u0[1] = db.seed.wrapping_mul(13_109);
                self.push_quad(QuadPipe::DrySeg, src_cov, TexSlot::JfaSeg, TexSlot::JfaInt, dst_cov, p);
            }
            SfxDryBrushEngine::SdfSeg => {
                let (sin_a, cos_a) = db.angle_deg.to_radians().sin_cos();
                p.p1[3] = 0.08 + (db.freq_pct / 100.0) * 0.42;
                p.p3 = [cos_a, sin_a, inv_bs, 0.0];
                p.u0[1] = db.seed.wrapping_mul(7_919);
                self.push_quad(QuadPipe::DryPhysics, src_cov, TexSlot::JfaInt, TexSlot::Dummy, dst_cov, p);
            }
            SfxDryBrushEngine::SdfEtf => {
                // Seed tangent field from interior JFA -> 2-pass harmonic box blur -> LIC integration.
                let sp = self.region.base_params();
                self.push_quad(QuadPipe::EtfSeed, TexSlot::JfaInt, TexSlot::Dummy, TexSlot::Dummy, TexSlot::JfaA, sp);
                for _ in 0..2 {
                    let mut ph = self.region.base_params();
                    ph.u0 = [0, 0, 0, 5];
                    self.push_quad(QuadPipe::BlurJfa, TexSlot::JfaA, TexSlot::Dummy, TexSlot::Dummy, TexSlot::JfaB, ph);
                    let mut pv = self.region.base_params();
                    pv.u0 = [1, 0, 0, 5];
                    self.push_quad(QuadPipe::BlurJfa, TexSlot::JfaB, TexSlot::Dummy, TexSlot::Dummy, TexSlot::JfaA, pv);
                }
                p.p1[3] = 0.12 + (db.freq_pct / 100.0) * 0.45;
                p.u0[1] = db.seed.wrapping_mul(19_417);
                let lic_target_px = (db.lic_length_px * self.region.px_per_doc()).max(4.0);
                let steps = (lic_target_px * 0.5).round().clamp(2.0, 13.0) as u32;
                let stride_px = (lic_target_px / (2.0 * steps as f32)).max(1.15);
                p.p3 = [0.0, 0.0, inv_bs, stride_px];
                p.u0[3] = steps;
                self.push_quad(QuadPipe::DryEtfLic, src_cov, TexSlot::JfaA, TexSlot::JfaInt, dst_cov, p);
            }
            SfxDryBrushEngine::Vector => {
                // Pick a temporary cut mask slot that never overwrites `src_cov` or aliases `dst_cov`.
                let (cut_mask, cut_tex) = if src_cov == TexSlot::ScratchB || dst_cov == TexSlot::ScratchB {
                    (MaskSlot::ScratchC, TexSlot::ScratchC)
                } else {
                    (MaskSlot::ScratchB, TexSlot::ScratchB)
                };
                self.raster_polys(cut_mask, vec_cuts);
                let mut mp = self.region.base_params();
                mp.u0 = [1, 0, u32::from(is_binary), 0];
                self.push_quad(QuadPipe::Mul, src_cov, cut_tex, TexSlot::Dummy, dst_cov, mp);
            }
        }
    }

    fn raster_shtack_fill_mask(&mut self, polys: &[Vec<(f64, f64)>], spec: &SfxShtackFillSpec, face_slot: TexSlot, dst: MaskSlot) {
        self.raster_polys(dst, polys);
        let dst_tex = match dst {
            MaskSlot::Face => TexSlot::Face,
            MaskSlot::Line => TexSlot::Line,
            MaskSlot::Union => TexSlot::Union,
            MaskSlot::Shtack => TexSlot::Shtack,
            MaskSlot::ScratchA => TexSlot::ScratchA,
            MaskSlot::ScratchB => TexSlot::ScratchB,
            MaskSlot::ScratchC => TexSlot::ScratchC,
        };
        let tmp_tex = if face_slot == TexSlot::ScratchB || dst_tex == TexSlot::ScratchB { TexSlot::ScratchC } else { TexSlot::ScratchB };
        if spec.overshoot_pct <= 0.1 {
            let mp = self.region.base_params();
            self.push_quad(QuadPipe::Mul, dst_tex, face_slot, TexSlot::Dummy, tmp_tex, mp);
            self.push_copy(tmp_tex, dst_tex);
        }
        let inv_gs = 1.0 / self.auto_scale.max(0.75);
        if spec.mode == SfxShtackFillMode::UkiyoBrush {
            let eff_dry = spec.dryness_pct.max(18.0);
            let jfa_slot = self.run_jfa_from_mask(dst_tex, true, (16.0 * self.auto_scale * self.region.px_per_doc()).clamp(16.0, 128.0), None);
            let mut gp = self.region.base_params();
            gp.p1[2] = (eff_dry / 100.0).clamp(0.0, 1.0);
            gp.p1[3] = (spec.grain_sharpness_pct / 100.0).clamp(0.0, 1.0);
            gp.p3[2] = inv_gs;
            gp.u0 = [1, spec.seed.wrapping_mul(11_173), 0, 0];
            self.push_quad(QuadPipe::DryGrain, dst_tex, jfa_slot, TexSlot::Dummy, tmp_tex, gp);
            self.push_copy(tmp_tex, dst_tex);
        } else if spec.dryness_pct > 0.5 {
            let mut gp = self.region.base_params();
            gp.p1[2] = (spec.dryness_pct / 100.0).clamp(0.0, 1.0);
            gp.p1[3] = (spec.grain_sharpness_pct / 100.0).clamp(0.0, 1.0);
            gp.p3[2] = inv_gs;
            gp.u0 = [0, spec.seed.wrapping_mul(7_919), 0, 0];
            self.push_quad(QuadPipe::DryGrain, dst_tex, TexSlot::Dummy, TexSlot::Dummy, tmp_tex, gp);
            self.push_copy(tmp_tex, dst_tex);
        }
    }
}

struct FillPassArgs<'a> {
    fill: &'a SfxFillSource,
    base_cov: TexSlot,
    dry_override: Option<&'a SfxDryBrushSpec>,
    shtack_polys: &'a [Vec<(f64, f64)>],
    vec_cuts: &'a [Vec<(f64, f64)>],
    opacity: f32,
    blend: SfxChannelBlend,
    is_binary: bool,
    has_seg_jfa: bool,
    /// Independent v3 kasure pass on the FILL coverage (never mixed with the Line pass).
    kasure_fill: bool,
    kasure_zone: SfxKasureZone,
    kasure_half_w_doc: f32,
    kasure_core_frac: f32,
    kasure_seed: u32,
}

struct ShadowPassArgs {
    union_slot: TexSlot,
    angle_deg: f32,
    dist: f32,
    extrude: f32,
    blur: f32,
    color: Color,
    opacity: f32,
    blend: SfxChannelBlend,
}

impl<'a> CmdRecorder<'a> {
    fn render_fill_pass(&mut self, args: FillPassArgs<'_>) {
        if args.opacity <= 1e-4 {
            return;
        }
        match args.fill {
            SfxFillSource::None => {}
            SfxFillSource::ShtackHatch { spec } => {
                self.raster_shtack_fill_mask(args.shtack_polys, spec, args.base_cov, MaskSlot::ScratchA);
                self.composite_solid(TexSlot::ScratchA, spec.color, args.opacity, args.blend);
            }
            SfxFillSource::DryBrush { color, spec } => {
                let mut db = *spec;
                db.enabled = true;
                self.apply_dry_brush(args.base_cov, TexSlot::ScratchA, &db, args.is_binary, args.vec_cuts, args.has_seg_jfa);
                self.composite_solid(TexSlot::ScratchA, *color, args.opacity, args.blend);
            }
            SfxFillSource::Solid { .. } | SfxFillSource::Gradient { .. } | SfxFillSource::Screentone { .. } => {
                let cov_slot = if let Some(db) = args.dry_override.filter(|d| d.enabled) {
                    self.apply_dry_brush(args.base_cov, TexSlot::ScratchA, db, args.is_binary, args.vec_cuts, args.has_seg_jfa);
                    TexSlot::ScratchA
                } else {
                    args.base_cov
                };
                let cov_slot = if args.kasure_fill {
                    let reach_doc = (args.kasure_half_w_doc.max(0.0) + 2.0).max(6.0);
                    let jfa_slot = self.run_jfa_from_mask_mode(cov_slot, 1, (reach_doc * self.region.px_per_doc()).clamp(8.0, 4096.0), None);
                    let mut gp = self.region.base_params();
                    gp.p1[2] = 0.6;
                    gp.p1[3] = 1.0;
                    gp.p2[1] = args.kasure_half_w_doc.max(0.0);
                    gp.p2[2] = args.kasure_core_frac.clamp(0.0, 2.0);
                    gp.p3[2] = 1.0;
                    gp.u0 = [1, args.kasure_seed, u32::from(args.is_binary), zone_code(args.kasure_zone)];
                    self.push_quad(QuadPipe::DryGrain, cov_slot, jfa_slot, TexSlot::Dummy, TexSlot::ScratchB, gp);
                    TexSlot::ScratchB
                } else {
                    cov_slot
                };
                self.composite_fill_paint(args.fill, cov_slot, args.opacity, args.blend);
            }
        }
    }
}

impl SfxGpuRenderer {
    /// True when `adapter` supports rendering `Rgba32Float`, `Rgba8Unorm`, and `Depth24PlusStencil8`.
    pub fn supported(adapter: &wgpu::Adapter) -> bool {
        let ok = |fmt: wgpu::TextureFormat| adapter.get_texture_format_features(fmt).allowed_usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT);
        ok(MASK_FMT) && ok(JFA_FMT) && ok(STENCIL_FMT)
    }

    /// Returns 4 when `adapter` supports 4× MSAA on both mask and stencil formats, otherwise 1.
    pub fn preferred_msaa(adapter: &wgpu::Adapter) -> u32 {
        let has_x4 = |fmt: wgpu::TextureFormat| adapter.get_texture_format_features(fmt).flags.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
        if has_x4(MASK_FMT) && has_x4(STENCIL_FMT) { 4 } else { 1 }
    }

    /// Compiles all SFX fragment + Stencil-then-Cover pipelines using `adapter`'s optimal MSAA.
    pub fn new_for_adapter(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Result<Self, Unsupported> {
        if !Self::supported(adapter) {
            return Err(Unsupported("adapter cannot render SFX formats (Rgba32Float/Rgba8Unorm/Depth24PlusStencil8)".into()));
        }
        Self::new_with_msaa(device, Self::preferred_msaa(adapter))
    }

    /// Compiles all SFX fragment + Stencil-then-Cover pipelines on `device` (4× MSAA).
    pub fn new(device: &wgpu::Device) -> Result<Self, Unsupported> {
        Self::new_with_msaa(device, 4)
    }

    fn new_with_msaa(device: &wgpu::Device, msaa_samples: u32) -> Result<Self, Unsupported> {
        run_scoped(device, None, "init", || {
            let msaa_samples = if msaa_samples >= 4 { 4 } else { 1 };
            let shader = device
                .create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("photocraft-sfx-wgsl"), source: wgpu::ShaderSource::Wgsl(SFX_SHADER.into()) });
            let fx_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("sfx-fx-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: true,
                            min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<FxParams>() as u64),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                ],
            });
            let raster_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("sfx-raster-bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<FxParams>() as u64),
                    },
                    count: None,
                }],
            });
            let fx_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("sfx-fx-layout"),
                bind_group_layouts: &[Some(&fx_bgl)],
                immediate_size: 0,
            });
            let raster_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("sfx-raster-layout"),
                bind_group_layouts: &[Some(&raster_bgl)],
                immediate_size: 0,
            });
            let empty_layout =
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("sfx-empty-layout"), bind_group_layouts: &[], immediate_size: 0 });

            let (stencil_pipe, cover_pipe) = build_stencil_pipelines(device, &shader, &raster_layout, &empty_layout, msaa_samples);
            let tri_max_pipe = build_tri_max_pipeline(device, &shader, &raster_layout, msaa_samples);

            let seg_seed_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("sfx-seg-seed"),
                layout: Some(&raster_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_seg_line"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<SegVert>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 8, shader_location: 1 },
                        ],
                    })],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_jfa_init_seg"),
                    targets: &[Some(wgpu::ColorTargetState { format: JFA_FMT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::LineList, ..Default::default() },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });

            let qp = |lbl: &str, fs: &str, fmt: wgpu::TextureFormat| make_quad_pipeline(device, lbl, &fx_layout, &shader, fs, fmt);
            let dummy_tex = Tex2d::new(device, "sfx-dummy", 1, 1, MASK_FMT, 1, wgpu::TextureUsages::TEXTURE_BINDING);
            let blit_uni = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sfx-blit-uni"),
                size: std::mem::size_of::<FxParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let max_dim = device.limits().max_texture_dimension_2d.min(8192);
            let ring = UniformRing::new(device);
            let rec_bufs = CpuRecordBuffers::new(ring.align);

            Ok(Self {
                max_dim,
                msaa_samples,
                health: None,
                union_pipe: qp("sfx-union", "fs_union_mask", MASK_FMT),
                mul_pipe: qp("sfx-mul", "fs_mul_mask", MASK_FMT),
                one_bit_face_pipe: qp("sfx-1bit-face", "fs_one_bit_face", MASK_FMT),
                one_bit_line_pipe: qp("sfx-1bit-line", "fs_one_bit_line_mask", MASK_FMT),
                jfa_init_pipe: qp("sfx-jfa-init", "fs_jfa_init_mask", JFA_FMT),
                jfa_step_pipe: qp("sfx-jfa-step", "fs_jfa_step", JFA_FMT),
                blur_mask_pipe: qp("sfx-blur-mask", "fs_box_blur_1d", MASK_FMT),
                blur_jfa_pipe: qp("sfx-blur-jfa", "fs_box_blur_1d", JFA_FMT),
                halo_pipe: qp("sfx-halo", "fs_halo_mask", MASK_FMT),
                stroke_ring_pipe: qp("sfx-stroke-ring", "fs_stroke_ring_mask", MASK_FMT),
                shadow_extrude_pipe: qp("sfx-shadow-ext", "fs_shadow_extrude_mask", MASK_FMT),
                dry_physics_pipe: qp("sfx-dry-phys", "fs_dry_physics", MASK_FMT),
                dry_seg_pipe: qp("sfx-dry-seg", "fs_dry_seg", MASK_FMT),
                etf_seed_pipe: qp("sfx-etf-seed", "fs_etf_seed", JFA_FMT),
                dry_etf_lic_pipe: qp("sfx-dry-lic", "fs_dry_etf_lic", MASK_FMT),
                dry_grain_pipe: qp("sfx-dry-grain", "fs_dry_grain_breakup", MASK_FMT),
                shibufude_perturb_pipe: qp("sfx-shibufude-perturb", "fs_shibufude_perturb", MASK_FMT),
                sugomi_hollow_cut_pipe: qp("sfx-sugomi-hollow-cut", "fs_sugomi_hollow_cut", MASK_FMT),
                heavy_stack_perturb_pipe: qp("sfx-heavy-stack-perturb", "fs_heavy_stack_perturb", MASK_FMT),
                kakeami_beta_mask_pipe: qp("sfx-kakeami-beta-mask", "fs_kakeami_beta_mask", MASK_FMT),
                composite_pipe: qp("sfx-composite", "fs_composite_fill", RGBA_FMT),
                blit_pipes: Vec::new(),
                blit_uni,
                blit_bg: None,
                shader,
                fx_bgl,
                raster_bgl,
                stencil_pipe,
                cover_pipe,
                tri_max_pipe,
                seg_seed_pipe,
                dummy_tex,
                rec_bufs,
                ring,
                vbuf: VertexArena::new(device, "sfx-vbuf"),
                targets: None,
                targets_alloc_count: 0,
                last_accum_is_a: true,
                last_size: [0, 0],
                #[cfg(not(target_arch = "wasm32"))]
                readback: None,
            })
        })
    }

    /// Attaches a shared [`DeviceHealth`] tracker so SFX skips work on a lost device and uses
    /// panic-safe polling during readback.
    pub fn set_health(&mut self, health: DeviceHealth) {
        self.health = Some(health);
    }

    /// Returns the attached [`DeviceHealth`] tracker, if any.
    pub fn health(&self) -> Option<&DeviceHealth> {
        self.health.as_ref()
    }

    pub fn max_texture_dim(&self) -> u32 {
        self.max_dim
    }

    /// Caps the maximum texture capacity allowed for this renderer (e.g. `1280` for interactive
    /// previews or `1024` for `wasm32` tiled bakes). Releases existing targets if they exceed it.
    pub fn set_max_dim(&mut self, max_dim: u32) {
        let clamped = max_dim.max(WORK_TARGET_BUCKET_PX);
        self.max_dim = self.max_dim.min(clamped);
        if self.targets.as_ref().is_some_and(|t| t.cap[0] > self.max_dim || t.cap[1] > self.max_dim) {
            self.release_targets();
        }
    }

    /// Releases references to all pooled working textures (reclaimed by `wgpu` once any in-flight
    /// frame or snapshot `BindGroup` finishes using them).
    pub fn release_targets(&mut self) {
        self.blit_bg = None;
        self.targets = None;
        self.last_size = [0, 0];
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.readback = None;
        }
    }

    /// Number of times [`WorkTargets`] has been freshly allocated (monotonic; used to verify reuse).
    pub fn targets_alloc_count(&self) -> u32 {
        self.targets_alloc_count
    }

    /// Current allocated capacity `[cap_w, cap_h]` of the working target pool, if any.
    pub fn targets_capacity(&self) -> Option<[u32; 2]> {
        self.targets.as_ref().map(|t| t.cap)
    }

    /// Returns the view of the most recently rendered straight-alpha RGBA texture.
    pub fn last_output_view(&self) -> Option<&wgpu::TextureView> {
        let t = self.targets.as_ref()?;
        if self.last_size[0] == 0 || self.last_size[1] == 0 {
            return None;
        }
        Some(if self.last_accum_is_a { &t.accum_a.view } else { &t.accum_b.view })
    }

    fn ensure_blit_pipeline(&mut self, device: &wgpu::Device, target_format: wgpu::TextureFormat) {
        if self.blit_pipes.iter().any(|(f, _)| *f == target_format) {
            return;
        }
        let fx_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sfx-blit-layout"),
            bind_group_layouts: &[Some(&self.fx_bgl)],
            immediate_size: 0,
        });
        let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sfx-blit-premul"),
            layout: Some(&fx_layout),
            vertex: wgpu::VertexState { module: &self.shader, entry_point: Some("vs_quad"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_blit_premul"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        self.blit_pipes.push((target_format, pipe));
    }

    fn build_blit_params(&self, target_format: wgpu::TextureFormat, screen_to_uv: Option<([f32; 3], [f32; 3], f32)>) -> FxParams {
        let mut params = FxParams::default();
        params.u0[1] = u32::from(target_format.is_srgb());
        params.p2[1] = self.last_size[0] as f32;
        params.p2[2] = self.last_size[1] as f32;
        if let Some((ru, rv, opacity)) = screen_to_uv {
            params.u0[0] = 1;
            params.p0 = [ru[0], ru[1], ru[2], 0.0];
            params.p1 = [rv[0], rv[1], rv[2], 0.0];
            params.p2[0] = opacity.clamp(0.0, 1.0);
        }
        params
    }

    /// Prepares the premultiplied blit pipeline, uniform transform, and bind group for
    /// [`Self::draw_last_output_into_pass`]. Call inside `egui_wgpu::CallbackTrait::prepare`.
    ///
    /// When `screen_to_uv` is `Some((row_u, row_v, opacity))`, the blit shader maps each screen
    /// pixel `(sx, sy)` via `u = row_u[0]*sx + row_u[1]*sy + row_u[2]`,
    /// `v = row_v[0]*sx + row_v[1]*sy + row_v[2]`, handling pan, zoom, rotation, flip, and opacity.
    pub fn prepare_blit(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        screen_to_uv: Option<([f32; 3], [f32; 3], f32)>,
    ) {
        if self.targets.is_none() || self.last_size[0] == 0 || self.last_size[1] == 0 {
            self.blit_bg = None;
            return;
        }
        let health = self.health.clone();
        let res = run_scoped(device, health.as_ref(), "prepare_blit", || {
            self.ensure_blit_pipeline(device, target_format);
            let params = self.build_blit_params(target_format, screen_to_uv);
            queue.write_buffer(&self.blit_uni, 0, bytemuck::bytes_of(&params));
            let Some(t) = self.targets.as_ref() else {
                self.blit_bg = None;
                return Ok(());
            };
            let out_view = if self.last_accum_is_a { &t.accum_a.view } else { &t.accum_b.view };
            self.blit_bg = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sfx-blit-bg"),
                layout: &self.fx_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &self.blit_uni,
                            offset: 0,
                            size: wgpu::BufferSize::new(std::mem::size_of::<FxParams>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(out_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.dummy_tex.view) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.dummy_tex.view) },
                ],
            }));
            Ok(())
        });
        if res.is_err() {
            self.blit_bg = None;
        }
    }

    /// Prepares a self-contained blit [`wgpu::BindGroup`] (owning its own uniform buffer and
    /// refcounted output texture view) for [`Self::draw_blit_bind_group`].
    ///
    /// Safe when multiple `egui_wgpu` callbacks run `prepare()` before any `paint()` in the same
    /// frame (multi-window or split-pane overlays).
    pub fn prepare_blit_snapshot(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        screen_to_uv: Option<([f32; 3], [f32; 3], f32)>,
    ) -> Option<wgpu::BindGroup> {
        if self.targets.is_none() || self.last_size[0] == 0 || self.last_size[1] == 0 {
            return None;
        }
        let health = self.health.clone();
        run_scoped(device, health.as_ref(), "prepare_blit_snapshot", || {
            self.ensure_blit_pipeline(device, target_format);
            let params = self.build_blit_params(target_format, screen_to_uv);
            let uni = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sfx-blit-snap-uni"),
                size: std::mem::size_of::<FxParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&uni, 0, bytemuck::bytes_of(&params));
            let Some(t) = self.targets.as_ref() else {
                return Ok(None);
            };
            let out_view = if self.last_accum_is_a { &t.accum_a.view } else { &t.accum_b.view };
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sfx-blit-snap-bg"),
                layout: &self.fx_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &uni,
                            offset: 0,
                            size: wgpu::BufferSize::new(std::mem::size_of::<FxParams>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(out_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.dummy_tex.view) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.dummy_tex.view) },
                ],
            });
            Ok(Some(bg))
        })
        .ok()
        .flatten()
    }

    /// Draws a snapshot [`wgpu::BindGroup`] returned by [`Self::prepare_blit_snapshot`] onto a
    /// render pass with premultiplied alpha. Safe to call with `&self` in `paint`.
    pub fn draw_blit_bind_group(&self, rpass: &mut wgpu::RenderPass<'static>, target_format: wgpu::TextureFormat, bg: &wgpu::BindGroup) {
        let Some((_, pipe)) = self.blit_pipes.iter().find(|(f, _)| *f == target_format) else { return };
        rpass.set_pipeline(pipe);
        rpass.set_bind_group(0, bg, &[0]);
        rpass.draw(0..3, 0..1);
    }

    /// Draws the last rendered GPU SFX output prepared by [`Self::prepare_blit`] onto an
    /// egui/canvas render pass with premultiplied alpha. Safe to call with `&self` in `paint`.
    pub fn draw_last_output_into_pass(&self, rpass: &mut wgpu::RenderPass<'static>, target_format: wgpu::TextureFormat) {
        let Some(bg) = self.blit_bg.as_ref() else { return };
        self.draw_blit_bind_group(rpass, target_format, bg);
    }

    /// Renders `region_doc = [x0, y0, x1, y1]` into an internal `target_px = [w, h]` GPU texture
    /// with **zero readback** (works on both WebGPU/WebGL2 and Native).
    pub fn render_region(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &SfxGpuScene<'_>,
        region_doc: [f64; 4],
        target_px: [u32; 2],
    ) -> Result<&wgpu::TextureView, Unsupported> {
        let w = target_px[0].clamp(1, self.max_dim);
        let h = target_px[1].clamp(1, self.max_dim);
        let doc_w = (region_doc[2] - region_doc[0]).abs().max(1e-3);
        let doc_h = (region_doc[3] - region_doc[1]).abs().max(1e-3);
        let region = RegionInfo { doc_x0: region_doc[0] as f32, doc_y0: region_doc[1] as f32, doc_w: doc_w as f32, doc_h: doc_h as f32, px_w: w, px_h: h };
        let auto_scale = (scene.glyph_em_px / 120.0).clamp(0.75, 64.0);
        self.rec_bufs.reset();
        let (cmds, accum_is_a) = {
            let mut rec =
                CmdRecorder { bufs: &mut self.rec_bufs, cmds: Vec::with_capacity(64), accum_is_a: true, region, full_bounds: scene.full_bounds, auto_scale };
            record_scene_passes(&mut rec, scene);
            (rec.cmds, rec.accum_is_a)
        };
        let aux_need = AuxUsage::from_cmds(&cmds);

        let health = self.health.clone();
        let run_res = run_scoped(device, health.as_ref(), "render_region", || {
            // Reuse pooled WorkTargets whenever the requested active `[w, h]` fits inside current
            // capacity. Any resize drops the old `WorkTargets` without explicit `.destroy()`, so
            // any snapshot `BindGroup` or in-flight pass from earlier in the frame stays valid.
            let fits = self.targets.as_ref().is_some_and(|t| t.cap[0] >= w && t.cap[1] >= h);
            if fits {
                if let Some(t) = self.targets.as_mut() {
                    t.ensure_aux(device, aux_need);
                }
            } else {
                let prev_cap = self.targets.as_ref().map_or([0, 0], |t| t.cap);
                self.blit_bg = None;
                self.targets = None;
                let cap_w = round_cap_dim(w.max(prev_cap[0]), self.max_dim);
                let cap_h = round_cap_dim(h.max(prev_cap[1]), self.max_dim);
                self.targets = Some(WorkTargets::new(device, cap_w, cap_h, self.msaa_samples, aux_need));
                self.targets_alloc_count = self.targets_alloc_count.saturating_add(1);
            }

            self.ring.upload_bytes(device, queue, &self.rec_bufs.uniforms);
            self.vbuf.upload_bytes(device, queue, &self.rec_bufs.verts);

            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("sfx-gpu-encoder") });
            self.execute_commands(device, &mut encoder, &cmds, [w, h]);
            queue.submit(Some(encoder.finish()));
            Ok(())
        });
        if let Err(err) = run_res {
            self.release_targets();
            return Err(err);
        }

        self.last_accum_is_a = accum_is_a;
        self.last_size = [w, h];
        self.last_output_view().ok_or_else(|| Unsupported("SFX GPU target missing".into()))
    }

    fn execute_commands(&self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder, cmds: &[GpuCmd], active_size: [u32; 2]) {
        let Some(t) = self.targets.as_ref() else { return };
        let [w, h] = active_size;
        // Clear initial RGBA accumulator A to transparent black.
        {
            let _ = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sfx-clear-accum"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.accum_a.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }

        let raster_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sfx-raster-bg"),
            layout: &self.raster_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &self.ring.buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<FxParams>() as u64),
                }),
            }],
        });

        let mask_tex = |m: MaskSlot| -> &Tex2d {
            match m {
                MaskSlot::Face => &t.face_mask,
                MaskSlot::Line => &t.line_mask,
                MaskSlot::Union => &t.union_mask,
                MaskSlot::Shtack => &t.shtack_mask,
                MaskSlot::ScratchA => &t.scratch_mask_a,
                MaskSlot::ScratchB => &t.scratch_mask_b,
                MaskSlot::ScratchC => t.scratch_mask_c.as_ref().unwrap_or(&t.scratch_mask_b),
            }
        };
        let slot_tex = |s: TexSlot| -> &Tex2d {
            match s {
                TexSlot::Dummy => &self.dummy_tex,
                TexSlot::Face => &t.face_mask,
                TexSlot::Line => &t.line_mask,
                TexSlot::Union => &t.union_mask,
                TexSlot::Shtack => &t.shtack_mask,
                TexSlot::ScratchA => &t.scratch_mask_a,
                TexSlot::ScratchB => &t.scratch_mask_b,
                TexSlot::ScratchC => t.scratch_mask_c.as_ref().unwrap_or(&self.dummy_tex),
                TexSlot::JfaA => t.jfa_a.as_ref().unwrap_or(&self.dummy_tex),
                TexSlot::JfaB => t.jfa_b.as_ref().unwrap_or(&self.dummy_tex),
                TexSlot::JfaExt => t.jfa_ext.as_ref().unwrap_or(&self.dummy_tex),
                TexSlot::JfaInt => t.jfa_int.as_ref().unwrap_or(&self.dummy_tex),
                TexSlot::JfaSeg => t.jfa_seg.as_ref().unwrap_or(&self.dummy_tex),
                TexSlot::AccumA => &t.accum_a,
                TexSlot::AccumB => &t.accum_b,
            }
        };

        for cmd in cmds {
            match *cmd {
                GpuCmd::ClearMask(target) => {
                    let dst = mask_tex(target);
                    let _ = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("sfx-clear-mask"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &dst.view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                }
                GpuCmd::RasterPolys { target, v_off, v_count, uni_off } => {
                    let dst = mask_tex(target);
                    let (color_view, resolve_target) = match &t.msaa_mask {
                        Some(ms) => (&ms.view, Some(&dst.view)),
                        None => (&dst.view, None),
                    };
                    let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("sfx-stencil-cover"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: color_view,
                            depth_slice: None,
                            resolve_target,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &t.stencil.view,
                            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                            stencil_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Discard }),
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rp.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                    rp.set_scissor_rect(0, 0, w, h);
                    rp.set_stencil_reference(0);
                    rp.set_pipeline(&self.stencil_pipe);
                    rp.set_bind_group(0, &raster_bg, &[uni_off]);
                    rp.set_vertex_buffer(0, self.vbuf.buf.slice(v_off..));
                    rp.draw(0..v_count, 0..1);

                    rp.set_pipeline(&self.cover_pipe);
                    rp.draw(0..3, 0..1);
                }
                GpuCmd::RasterTrianglesMax { target, v_off, v_count, uni_off } => {
                    let dst = mask_tex(target);
                    let (color_view, resolve_target) = match &t.msaa_mask {
                        Some(ms) => (&ms.view, Some(&dst.view)),
                        None => (&dst.view, None),
                    };
                    let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("sfx-tri-max"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: color_view,
                            depth_slice: None,
                            resolve_target,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rp.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                    rp.set_scissor_rect(0, 0, w, h);
                    rp.set_pipeline(&self.tri_max_pipe);
                    rp.set_bind_group(0, &raster_bg, &[uni_off]);
                    rp.set_vertex_buffer(0, self.vbuf.buf.slice(v_off..));
                    rp.draw(0..v_count, 0..1);
                }
                GpuCmd::RasterSegSeed { v_off, v_count, uni_off } => {
                    let Some(jfa_a) = t.jfa_a.as_ref() else { continue };
                    let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("sfx-seg-seed"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &jfa_a.view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: -1e9, g: -1e9, b: 0.0, a: 0.0 }), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rp.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                    rp.set_scissor_rect(0, 0, w, h);
                    rp.set_pipeline(&self.seg_seed_pipe);
                    rp.set_bind_group(0, &raster_bg, &[uni_off]);
                    rp.set_vertex_buffer(0, self.vbuf.buf.slice(v_off..));
                    rp.draw(0..v_count, 0..1);
                }
                GpuCmd::CopyTex { src, dst } => {
                    if src == dst {
                        continue;
                    }
                    enc.copy_texture_to_texture(
                        slot_tex(src).tex.as_image_copy(),
                        slot_tex(dst).tex.as_image_copy(),
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                }
                GpuCmd::Quad { pipe, a, b, c, dst, uni_off } => {
                    let rp_pipe = match pipe {
                        QuadPipe::Union => &self.union_pipe,
                        QuadPipe::Mul => &self.mul_pipe,
                        QuadPipe::OneBitFace => &self.one_bit_face_pipe,
                        QuadPipe::OneBitLine => &self.one_bit_line_pipe,
                        QuadPipe::JfaInit => &self.jfa_init_pipe,
                        QuadPipe::JfaStep => &self.jfa_step_pipe,
                        QuadPipe::BlurMask => &self.blur_mask_pipe,
                        QuadPipe::BlurJfa => &self.blur_jfa_pipe,
                        QuadPipe::Halo => &self.halo_pipe,
                        QuadPipe::StrokeRing => &self.stroke_ring_pipe,
                        QuadPipe::ShadowExtrude => &self.shadow_extrude_pipe,
                        QuadPipe::DryPhysics => &self.dry_physics_pipe,
                        QuadPipe::DrySeg => &self.dry_seg_pipe,
                        QuadPipe::EtfSeed => &self.etf_seed_pipe,
                        QuadPipe::DryEtfLic => &self.dry_etf_lic_pipe,
                        QuadPipe::DryGrain => &self.dry_grain_pipe,
                        QuadPipe::ShibufudePerturb => &self.shibufude_perturb_pipe,
                        QuadPipe::SugomiHollowCut => &self.sugomi_hollow_cut_pipe,
                        QuadPipe::HeavyStackPerturb => &self.heavy_stack_perturb_pipe,
                        QuadPipe::KakeamiBetaMask => &self.kakeami_beta_mask_pipe,
                        QuadPipe::Composite => &self.composite_pipe,
                    };
                    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("sfx-fx-bg"),
                        layout: &self.fx_bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                    buffer: &self.ring.buf,
                                    offset: 0,
                                    size: wgpu::BufferSize::new(std::mem::size_of::<FxParams>() as u64),
                                }),
                            },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&slot_tex(a).view) },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&slot_tex(b).view) },
                            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&slot_tex(c).view) },
                        ],
                    });
                    let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("sfx-quad"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &slot_tex(dst).view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rp.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                    rp.set_scissor_rect(0, 0, w, h);
                    rp.set_pipeline(rp_pipe);
                    rp.set_bind_group(0, &bg, &[uni_off]);
                    rp.draw(0..3, 0..1);
                }
            }
        }
    }

    /// Recommended seamless tile overlap apron (in document pixels) for `data` given `tile_dim`.
    /// Always leaves at least `max(256, tile_dim / 2)` useful inner pixels per tile.
    pub fn tile_apron_px_for_tile(data: &SfxData, tile_dim: u32) -> u32 {
        let max_apron = (tile_dim / 4).min(512);
        max_tile_apron_px(data).min(max_apron)
    }

    /// Recommended seamless tile overlap apron (in document pixels) for `data`.
    pub fn tile_apron_px(data: &SfxData) -> u32 {
        Self::tile_apron_px_for_tile(data, MAX_SFX_TILE_DIM)
    }

    /// Copies the most recently rendered straight-alpha RGBA8 output into a caller-owned
    /// `MAP_READ | COPY_DST` staging buffer and returns `(padded_bytes_per_row, width, height)`.
    /// Works on BOTH WebGPU/WebGL2 (`wasm32`) and Native so async non-blocking tiled commits can
    /// drive `buffer.slice(..).map_async(Read, ...)` without blocking the UI thread.
    pub fn copy_last_output_to_buffer(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<(wgpu::Buffer, u32, u32, u32), Unsupported> {
        run_scoped(device, self.health.as_ref(), "copy_last_output_to_buffer", || {
            let Some(t) = self.targets.as_ref() else {
                return Err(Unsupported("missing GPU target".into()));
            };
            let [w, h] = self.last_size;
            if w == 0 || h == 0 {
                return Err(Unsupported("empty GPU target".into()));
            }
            let unpadded_row = w * 4;
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let padded_row = unpadded_row.div_ceil(align) * align;
            let total_bytes = u64::from(padded_row) * u64::from(h);
            let rb_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sfx-async-readback"),
                size: total_bytes,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let src_tex = if self.last_accum_is_a { &t.accum_a.tex } else { &t.accum_b.tex };
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("sfx-async-rb") });
            enc.copy_texture_to_buffer(
                src_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &rb_buf,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(h) },
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            queue.submit(Some(enc.finish()));
            Ok((rb_buf, padded_row, w, h))
        })
    }

    /// Native full-resolution tiled GPU render straight into a sparse [`Surface`].
    /// Handles arbitrarily large lettering (even 8000×5000 px on 12 000 × 17 000 px pages)
    /// with seamless padded aprons for Halo / DropShadow / 3D Extrude / Blur / Stroke.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_tiled_to_surface(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &SfxGpuScene<'_>,
        format: PixelFormat,
    ) -> Result<Surface, Unsupported> {
        if let Some(fault) = self.health.as_ref().and_then(DeviceHealth::fault) {
            return Err(Unsupported(format!("SFX GPU tiled render skipped: {fault}")));
        }
        let full = scene.full_bounds;
        if full.is_empty() {
            return Ok(Surface::new(format));
        }
        let apron = Self::tile_apron_px(scene.data) as i32;
        let max_inner = self.max_dim.min(MAX_SFX_TILE_DIM).saturating_sub((apron as u32) * 2).max(256) as i32;

        let mut surface = Surface::new(format);
        let ch = format.channels();

        let mut ty = full.y0;
        while ty < full.y1 {
            let inner_h = (full.y1 - ty).min(max_inner);
            let mut tx = full.x0;
            while tx < full.x1 {
                let inner_w = (full.x1 - tx).min(max_inner);
                let pad_x0 = tx - apron;
                let pad_y0 = ty - apron;
                let pad_w = (inner_w + apron * 2) as u32;
                let pad_h = (inner_h + apron * 2) as u32;
                let reg_doc = [f64::from(pad_x0), f64::from(pad_y0), f64::from(pad_x0) + f64::from(pad_w), f64::from(pad_y0) + f64::from(pad_h)];
                let _ = self.render_region(device, queue, scene, reg_doc, [pad_w, pad_h])?;

                let rgba = self.readback_last_rgba8(device, queue)?;
                let tile_rect = Rect::from_xywh(tx, ty, inner_w as u32, inner_h as u32);
                let mut any = false;
                let iw = inner_w as usize;
                let ih = inner_h as usize;
                let ap = apron as usize;
                let pw = pad_w as usize;
                'scan: for row in 0..ih {
                    let row_start = ((row + ap) * pw + ap) * 4;
                    let slice = &rgba[row_start..row_start + iw * 4];
                    for px in slice.chunks_exact(4) {
                        if px[3] != 0 {
                            any = true;
                            break 'scan;
                        }
                    }
                }
                if any {
                    if format == PixelFormat::RGBA8 {
                        let _ = surface.try_write_rows_with(tile_rect, |y, x0, dst| {
                            let row = (y - ty) as usize;
                            let col = (x0 - tx) as usize;
                            let src_start = ((row + ap) * pw + (col + ap)) * 4;
                            let len = dst.len();
                            if let Some(src) = rgba.get(src_start..src_start + len) {
                                dst.copy_from_slice(src);
                            }
                        });
                    } else {
                        let mut vals = vec![0.0_f32; iw * ih * ch];
                        for row in 0..ih {
                            let src_y = row + ap;
                            for col in 0..iw {
                                let si = (src_y * pw + col + ap) * 4;
                                let a = f32::from(rgba[si + 3]) / 255.0;
                                if a > 1e-6 {
                                    let px = [f32::from(rgba[si]) / 255.0, f32::from(rgba[si + 1]) / 255.0, f32::from(rgba[si + 2]) / 255.0, a];
                                    let di = (row * iw + col) * ch;
                                    from_rgba_into(&format, px, &mut vals[di..di + ch]);
                                }
                            }
                        }
                        surface.write_region(tile_rect, &vals);
                    }
                }
                tx += inner_w;
            }
            ty += inner_h;
        }
        surface.prune();
        Ok(surface)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn readback_last_rgba8(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Vec<u8>, Unsupported> {
        let [w, h] = self.last_size;
        if w == 0 || h == 0 || self.targets.is_none() {
            return Err(Unsupported("missing GPU target".into()));
        }
        let unpadded_row = w * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_row = unpadded_row.div_ceil(align) * align;
        let total_bytes = u64::from(padded_row) * u64::from(h);
        let health = self.health.clone();
        let sub_idx = run_scoped(device, health.as_ref(), "readback_submit", || {
            let need_new = self.readback.as_ref().is_none_or(|(_, sz)| *sz < total_bytes);
            if need_new {
                let buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("sfx-readback"),
                    size: total_bytes,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                self.readback = Some((buf, total_bytes));
            }
            let Some(t) = self.targets.as_ref() else {
                return Err(Unsupported("missing GPU target".into()));
            };
            let Some((rb_buf, _)) = self.readback.as_ref() else {
                return Err(Unsupported("missing readback buffer".into()));
            };
            let src_tex = if self.last_accum_is_a { &t.accum_a.tex } else { &t.accum_b.tex };
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("sfx-rb") });
            enc.copy_texture_to_buffer(
                src_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: rb_buf,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(h) },
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            Ok(queue.submit(Some(enc.finish())))
        })?;

        let Some((rb_buf, _)) = self.readback.as_ref() else {
            return Err(Unsupported("missing readback buffer".into()));
        };
        let slice = rb_buf.slice(0..total_bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let poll_ok = match health.as_ref() {
            Some(h) => h.wait(device, Some(sub_idx)),
            None => matches!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    device.poll(wgpu::PollType::Wait { submission_index: Some(sub_idx), timeout: None })
                })),
                Ok(Ok(_))
            ),
        };
        if !poll_ok {
            self.readback = None;
            return Err(Unsupported("SFX GPU readback poll failed or device lost".into()));
        }
        match rx.recv() {
            Ok(Ok(())) => {}
            _ => {
                self.readback = None;
                return Err(Unsupported("SFX GPU readback failed".into()));
            }
        }
        let Ok(mapped) = slice.get_mapped_range() else {
            rb_buf.unmap();
            self.readback = None;
            return Err(Unsupported("SFX GPU readback map range failed".into()));
        };
        let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
        for row in 0..(h as usize) {
            let src_start = row * (padded_row as usize);
            let dst_start = row * (unpadded_row as usize);
            out[dst_start..dst_start + (unpadded_row as usize)].copy_from_slice(&mapped[src_start..src_start + (unpadded_row as usize)]);
        }
        drop(mapped);
        rb_buf.unmap();
        Ok(out)
    }
}

fn effective_shibufude_line_w_gpu(le: &SfxLineEffect) -> f32 {
    let base = if le.line_width_px > 0.5 { le.line_width_px } else { 13.5 };
    let scaled = if le.shibufude_knockout { base * 0.84 } else { base };
    scaled.max(2.0)
}

fn max_tile_apron_px(data: &SfxData) -> u32 {
    let mut pad = data.line_effect.halo_width_px.max(0.0);
    match data.line_effect.style {
        SfxLineStyle::ShibufudeV3 => {
            let le = &data.line_effect;
            let lw = effective_shibufude_line_w_gpu(le);
            let miter = le.shibufude_miter_limit.clamp(1.2, 5.0);
            pad = pad.max(lw * miter + le.shibufude_spread_px.max(0.0) + 16.0);
        }
        SfxLineStyle::SugomiV3 => {
            let band_scale = (data.line_effect.sugomi_band_scale_pct / 100.0).clamp(0.3, 2.5);
            pad = pad.max(48.0 * band_scale);
        }
        SfxLineStyle::HeavyStackV3 => {
            let le = &data.line_effect;
            let tail_scale = (le.heavy_stack_tail_pct / 100.0).clamp(0.0, 2.2);
            let angle_pad = if le.heavy_stack_mode == SfxHeavyStackMode::FgsfdsFence {
                (le.heavy_stack_fence_angle_deg.clamp(-45.0, 45.0).abs() / 45.0) * 28.0
            } else {
                0.0
            };
            let kin_pad = if le.heavy_stack_mode == SfxHeavyStackMode::Kin { 24.0 * (le.heavy_stack_kin_band_pct / 100.0).clamp(0.4, 2.2) } else { 0.0 };
            pad = pad.max((36.0 * tail_scale.max(1.0) + angle_pad).max(kin_pad));
        }
        SfxLineStyle::KakeamiV4 => {
            pad = pad.max(40.0);
        }
        _ => {}
    }
    if data.vector_shadow.enabled {
        pad = pad.max(data.vector_shadow.distance_px.max(data.vector_shadow.extrude_depth_px));
    }
    for fx in &data.blending.effects {
        if !fx.enabled() {
            continue;
        }
        match fx {
            SfxBlendEffect::Stroke { width_px, .. } => pad = pad.max(*width_px),
            SfxBlendEffect::DropShadow { distance_px, extrude_depth_px, blur_px, .. } => {
                pad = pad.max(distance_px.max(*extrude_depth_px) + blur_px * 2.5);
            }
            SfxBlendEffect::OuterGlow { spread_px, blur_px, .. } => pad = pad.max(*spread_px + blur_px * 2.5),
            SfxBlendEffect::InnerShadow { distance_px, blur_px, .. } => pad = pad.max(*distance_px + blur_px * 2.5),
            SfxBlendEffect::InnerGlow { width_px, .. } => pad = pad.max(*width_px * 2.5),
            SfxBlendEffect::Bevel { depth_px, .. } => pad = pad.max(*depth_px),
            SfxBlendEffect::FillOverlay { .. } => {}
        }
    }
    (pad.ceil() as u32).saturating_add(8)
}

fn sfx_has_hollow_interior(data: &SfxData) -> bool {
    matches!(data.fill, SfxFillSource::None)
        && !data.dry_brush.enabled
        && data.blending.secondary_fill.is_none()
        && !data.blending.effects.iter().any(|fx| {
            fx.enabled()
                && matches!(
                    fx,
                    SfxBlendEffect::FillOverlay { .. }
                        | SfxBlendEffect::InnerShadow { .. }
                        | SfxBlendEffect::InnerGlow { .. }
                        | SfxBlendEffect::Bevel { .. }
                        | SfxBlendEffect::Stroke { position: SfxStrokePosition::Inside | SfxStrokePosition::Center, .. }
                )
        })
}

fn scene_needs_interior_sdf(data: &SfxData) -> bool {
    let fill_needs = |f: &SfxFillSource| {
        matches!(
            f,
            SfxFillSource::DryBrush {
                spec: SfxDryBrushSpec { engine: SfxDryBrushEngine::SdfPhysics | SfxDryBrushEngine::SdfSeg | SfxDryBrushEngine::SdfEtf, .. },
                ..
            }
        )
    };
    let prim_db =
        data.dry_brush.enabled && matches!(data.dry_brush.engine, SfxDryBrushEngine::SdfPhysics | SfxDryBrushEngine::SdfSeg | SfxDryBrushEngine::SdfEtf);
    prim_db
        || fill_needs(&data.fill)
        || data.blending.secondary_fill.as_ref().is_some_and(fill_needs)
        || data.blending.effects.iter().any(|fx| {
            fx.enabled()
                && match fx {
                    SfxBlendEffect::Stroke { position: SfxStrokePosition::Inside | SfxStrokePosition::Center, .. } => true,
                    SfxBlendEffect::Stroke { fill, .. } | SfxBlendEffect::FillOverlay { fill, .. } => fill_needs(fill),
                    _ => false,
                }
        })
}

fn max_exterior_jfa_radius_px(data: &SfxData, px_per_doc: f32) -> f32 {
    let mut r = data.line_effect.halo_width_px.max(0.0);
    if data.line_effect.style == SfxLineStyle::OneBit {
        r = r.max(data.line_effect.line_width_px * 0.5);
    }
    for fx in &data.blending.effects {
        if !fx.enabled() {
            continue;
        }
        match fx {
            SfxBlendEffect::Stroke { width_px, position: SfxStrokePosition::Outside, .. } => r = r.max(*width_px),
            SfxBlendEffect::Stroke { width_px, position: SfxStrokePosition::Center, .. } => r = r.max(*width_px * 0.5),
            SfxBlendEffect::OuterGlow { spread_px, .. } => r = r.max(*spread_px),
            _ => {}
        }
    }
    r * px_per_doc
}

fn record_shadow_and_extrude(rec: &mut CmdRecorder<'_>, a: ShadowPassArgs) {
    if a.opacity <= 1e-4 {
        return;
    }
    let scale = rec.region.px_per_doc();
    let (sin_a, cos_a) = a.angle_deg.to_radians().sin_cos();
    if a.extrude > 0.2 {
        let mut p = rec.region.base_params();
        p.p1[2] = cos_a;
        p.p1[3] = sin_a;
        p.p2[0] = (a.extrude * scale).max(1.0);
        p.u0[0] = 0;
        rec.push_quad(QuadPipe::ShadowExtrude, a.union_slot, TexSlot::Dummy, TexSlot::Dummy, TexSlot::ScratchA, p);
        rec.composite_solid(TexSlot::ScratchA, a.color, a.opacity, a.blend);
    }
    if a.dist > 0.2 || a.blur > 0.1 {
        let mut p = rec.region.base_params();
        p.p1[2] = cos_a;
        p.p1[3] = sin_a;
        p.p2[1] = a.dist * scale;
        p.u0[0] = 1;
        rec.push_quad(QuadPipe::ShadowExtrude, a.union_slot, TexSlot::Dummy, TexSlot::Dummy, TexSlot::ScratchA, p);
        if a.blur > 0.1 {
            rec.blur_mask_in_place(TexSlot::ScratchA, TexSlot::ScratchB, a.blur);
        }
        rec.composite_solid(TexSlot::ScratchA, a.color, a.opacity, a.blend);
    }
}

fn record_fill_and_blending_passes(rec: &mut CmdRecorder<'_>, scene: &SfxGpuScene<'_>, has_line: bool, is_binary: bool, has_seg_jfa: bool) {
    let data = scene.data;
    let le = &data.line_effect;
    let bl = &data.blending;
    let px_per_doc = rec.region.px_per_doc();

    if bl.line_behind_fill && has_line {
        rec.composite_solid(TexSlot::Line, le.line_color, bl.line_opacity, bl.line_blend);
    }
    if let SfxFillSource::ShtackHatch { spec } = &data.fill {
        rec.composite_solid(TexSlot::Shtack, spec.color, bl.fill_opacity, bl.fill_blend);
    } else {
        rec.render_fill_pass(FillPassArgs {
            fill: &data.fill,
            base_cov: TexSlot::Face,
            dry_override: Some(&data.dry_brush),
            shtack_polys: scene.primary_shtack_polygons,
            vec_cuts: scene.primary_dry_vector_cuts,
            opacity: bl.fill_opacity,
            blend: bl.fill_blend,
            is_binary,
            has_seg_jfa,
            kasure_fill: le.v3_kasure_on_fill,
            kasure_zone: le.v3_kasure_zone,
            kasure_half_w_doc: fill_kasure_half_w_doc(le),
            kasure_core_frac: fill_kasure_core_frac(le),
            kasure_seed: fill_kasure_seed(le),
        });
    }
    if let Some(sec) = &bl.secondary_fill {
        rec.render_fill_pass(FillPassArgs {
            fill: sec,
            base_cov: TexSlot::Face,
            dry_override: None,
            shtack_polys: scene.secondary_shtack_polygons,
            vec_cuts: &[],
            opacity: bl.secondary_opacity,
            blend: bl.secondary_blend,
            is_binary,
            has_seg_jfa,
            kasure_fill: false,
            kasure_zone: SfxKasureZone::WholeStroke,
            kasure_half_w_doc: 0.0,
            kasure_core_frac: 0.0,
            kasure_seed: 1,
        });
    }
    for (idx, fx) in bl.effects.iter().enumerate().rev() {
        if !fx.enabled() {
            continue;
        }
        let s_polys = scene.effect_shtack_polygons.iter().find(|(i, _)| *i == idx).map_or(&[][..], |(_, v)| v.as_slice());
        let v_cuts = scene.effect_dry_vector_cuts.iter().find(|(i, _)| *i == idx).map_or(&[][..], |(_, v)| v.as_slice());
        match fx {
            SfxBlendEffect::FillOverlay { fill, blend, opacity, .. } => {
                rec.render_fill_pass(FillPassArgs {
                    fill,
                    base_cov: TexSlot::Face,
                    dry_override: None,
                    shtack_polys: s_polys,
                    vec_cuts: v_cuts,
                    opacity: *opacity,
                    blend: *blend,
                    is_binary,
                    has_seg_jfa,
                    kasure_fill: false,
                    kasure_zone: SfxKasureZone::WholeStroke,
                    kasure_half_w_doc: 0.0,
                    kasure_core_frac: 0.0,
                    kasure_seed: 1,
                });
            }
            SfxBlendEffect::Stroke { width_px, position: pos @ (SfxStrokePosition::Inside | SfxStrokePosition::Center), fill, blend, opacity, .. }
                if *width_px > 0.05 && *opacity > 1e-4 =>
            {
                let mut sp = rec.region.base_params();
                sp.p1[2] = *width_px * px_per_doc;
                sp.u0[0] = if *pos == SfxStrokePosition::Inside { 2 } else { 1 };
                let base = if *pos == SfxStrokePosition::Inside { TexSlot::Face } else { TexSlot::Union };
                rec.push_quad(QuadPipe::StrokeRing, base, TexSlot::JfaExt, TexSlot::JfaInt, TexSlot::ScratchC, sp);
                rec.render_fill_pass(FillPassArgs {
                    fill,
                    base_cov: TexSlot::ScratchC,
                    dry_override: None,
                    shtack_polys: s_polys,
                    vec_cuts: v_cuts,
                    opacity: *opacity,
                    blend: *blend,
                    is_binary,
                    has_seg_jfa,
                    kasure_fill: false,
                    kasure_zone: SfxKasureZone::WholeStroke,
                    kasure_half_w_doc: 0.0,
                    kasure_core_frac: 0.0,
                    kasure_seed: 1,
                });
            }
            _ => {}
        }
    }
    if !bl.line_behind_fill && has_line {
        rec.composite_solid(TexSlot::Line, le.line_color, bl.line_opacity, bl.line_blend);
    }
}

fn record_outer_passes(rec: &mut CmdRecorder<'_>, scene: &SfxGpuScene<'_>, is_binary: bool, has_seg_jfa: bool) {
    let data = scene.data;
    let le = &data.line_effect;
    let bl = &data.blending;
    let px_per_doc = rec.region.px_per_doc();

    if data.vector_shadow.enabled {
        let sh = &data.vector_shadow;
        record_shadow_and_extrude(
            rec,
            ShadowPassArgs {
                union_slot: TexSlot::Face,
                angle_deg: sh.angle_deg,
                dist: sh.distance_px,
                extrude: sh.extrude_depth_px,
                blur: 0.0,
                color: sh.color,
                opacity: 0.96,
                blend: SfxChannelBlend::Normal,
            },
        );
    }
    for fx in bl.effects.iter().rev() {
        if let SfxBlendEffect::DropShadow { enabled: true, angle_deg, distance_px, extrude_depth_px, blur_px, color, blend, opacity } = fx {
            record_shadow_and_extrude(
                rec,
                ShadowPassArgs {
                    union_slot: TexSlot::Union,
                    angle_deg: *angle_deg,
                    dist: *distance_px,
                    extrude: *extrude_depth_px,
                    blur: *blur_px,
                    color: *color,
                    opacity: *opacity,
                    blend: *blend,
                },
            );
        }
    }
    if le.halo_width_px > 0.05 && bl.halo_opacity > 1e-4 {
        let mut hp = rec.region.base_params();
        hp.p1[2] = le.halo_width_px * px_per_doc;
        hp.p1[3] = le.one_bit_intensity / 100.0;
        hp.u0[2] = u32::from(is_binary);
        rec.push_quad(QuadPipe::Halo, TexSlot::Union, TexSlot::JfaExt, TexSlot::Dummy, TexSlot::ScratchA, hp);
        rec.composite_solid(TexSlot::ScratchA, le.halo_color, bl.halo_opacity, bl.halo_blend);
    }
    for (idx, fx) in bl.effects.iter().enumerate().rev() {
        if let SfxBlendEffect::Stroke { enabled: true, width_px, position: SfxStrokePosition::Outside, fill, blend, opacity, .. } = fx
            && *width_px > 0.05
            && *opacity > 1e-4
        {
            let mut sp = rec.region.base_params();
            sp.p1[2] = *width_px * px_per_doc;
            sp.u0[0] = 0;
            rec.push_quad(QuadPipe::StrokeRing, TexSlot::Union, TexSlot::JfaExt, TexSlot::JfaInt, TexSlot::ScratchC, sp);
            let s_polys = scene.effect_shtack_polygons.iter().find(|(i, _)| *i == idx).map_or(&[][..], |(_, v)| v.as_slice());
            let v_cuts = scene.effect_dry_vector_cuts.iter().find(|(i, _)| *i == idx).map_or(&[][..], |(_, v)| v.as_slice());
            rec.render_fill_pass(FillPassArgs {
                fill,
                base_cov: TexSlot::ScratchC,
                dry_override: None,
                shtack_polys: s_polys,
                vec_cuts: v_cuts,
                opacity: *opacity,
                blend: *blend,
                is_binary,
                has_seg_jfa,
                kasure_fill: false,
                kasure_zone: SfxKasureZone::WholeStroke,
                kasure_half_w_doc: 0.0,
                kasure_core_frac: 0.0,
                kasure_seed: 1,
            });
        }
    }
}

fn apply_v3_edge_kasure_pass(
    rec: &mut CmdRecorder<'_>,
    dry_pct: f32,
    sharp_pct: f32,
    seed: u32,
    zone: SfxKasureZone,
    half_width_doc: f32,
    core_protect_frac: f32,
    one_bit: bool,
) {
    let px_per_doc = rec.region.px_per_doc();
    if dry_pct > 0.5 {
        // JFA must reach at least half the band width (+2px) so the relative `t = d_in / hw`
        // profile ramps to 1.0 at the stroke core; an under-reached JFA yields a full ~12px rim.
        let reach_doc = (half_width_doc.max(0.0) + 2.0).max(6.0);
        let jfa_slot = rec.run_jfa_from_mask_mode(TexSlot::Line, 1, (reach_doc * px_per_doc).clamp(8.0, 4096.0), None);
        let mut gp = rec.region.base_params();
        gp.p1[2] = (dry_pct / 100.0).clamp(0.0, 1.0);
        gp.p1[3] = (sharp_pct / 100.0).clamp(0.0, 1.0);
        gp.p2[1] = half_width_doc.max(0.0);
        gp.p2[2] = core_protect_frac.clamp(0.0, 2.0);
        gp.p3[2] = 1.0;
        gp.u0 = [1, seed, u32::from(one_bit), zone_code(zone)];
        rec.push_quad(QuadPipe::DryGrain, TexSlot::Line, jfa_slot, TexSlot::Dummy, TexSlot::ScratchA, gp);
        rec.push_copy(TexSlot::ScratchA, TexSlot::Line);
    } else if one_bit {
        let mut gp = rec.region.base_params();
        gp.p1[2] = 0.0;
        gp.p3[2] = 1.0;
        gp.u0 = [1, seed, 1, zone_code(zone)];
        rec.push_quad(QuadPipe::DryGrain, TexSlot::Line, TexSlot::Dummy, TexSlot::Dummy, TexSlot::ScratchA, gp);
        rec.push_copy(TexSlot::ScratchA, TexSlot::Line);
    }
}

/// Packs the relative kasure zone into `fx.u0.w` (`0` = legacy Ukiyo profile, `1..=3` zones).
fn zone_code(zone: SfxKasureZone) -> u32 {
    match zone {
        SfxKasureZone::WholeStroke => 1,
        SfxKasureZone::EdgeOnly => 2,
        SfxKasureZone::KeepRim => 3,
    }
}

/// Band half-width (doc px) used by the independent v3 kasure fill pass.
fn fill_kasure_half_w_doc(le: &SfxLineEffect) -> f32 {
    match le.style {
        SfxLineStyle::ShibufudeV3 => effective_shibufude_line_w_gpu(le) * 0.5,
        SfxLineStyle::SugomiV3 | SfxLineStyle::HeavyStackV3 => le.line_width_px.max(14.0) * 0.5,
        SfxLineStyle::KakeamiV4 => le.line_width_px.max(2.0) * 0.5,
        _ => le.line_width_px.max(2.0) * 0.5,
    }
}

/// Core-protection FRACTION for the independent v3 kasure fill pass.
fn fill_kasure_core_frac(le: &SfxLineEffect) -> f32 {
    let hw = fill_kasure_half_w_doc(le).max(1.0);
    match le.style {
        SfxLineStyle::ShibufudeV3 => le.shibufude_core_protect_pct.clamp(0.0, 200.0) / 100.0,
        SfxLineStyle::SugomiV3 => 2.0 / hw,
        SfxLineStyle::HeavyStackV3 => 2.0 / hw,
        SfxLineStyle::KakeamiV4 => 0.9 / hw,
        _ => 1.0,
    }
}

/// Seed for the independent v3 kasure fill pass.
fn fill_kasure_seed(le: &SfxLineEffect) -> u32 {
    let s = le.shibufude_seed.min(le.sugomi_seed).min(le.heavy_stack_seed).min(le.kakeami_seed);
    s.max(1)
}

/// Style 1 (`Shibufude v3`): Kado/Maru band SDF perturbation + direct `Max` splatter + edge kasure.
fn record_shibufude_v3_passes(rec: &mut CmdRecorder<'_>, scene: &SfxGpuScene<'_>) -> bool {
    let le = &scene.data.line_effect;
    let px_per_doc = rec.region.px_per_doc();
    let line_w = effective_shibufude_line_w_gpu(le);
    let bias = (le.shibufude_inner_bias_pct / 100.0).clamp(0.0, 1.0);
    let hw_out = line_w * (1.0 - bias);
    let hw_in = line_w * bias;
    let c_off = (hw_out - hw_in) * 0.5;
    let hw = (hw_out + hw_in) * 0.5;

    let base_slot = match le.shibufude_profile {
        SfxShibufudeProfile::Maru => {
            let reach_out = ((hw_out + line_w * 0.55 + 8.0) * px_per_doc).max(4.0);
            let reach_in = ((hw_in + line_w * 0.55 + 8.0) * px_per_doc).max(4.0);
            let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 0, reach_out, Some(TexSlot::JfaExt));
            let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 2, reach_in, Some(TexSlot::JfaInt));
            TexSlot::Face
        }
        SfxShibufudeProfile::Kado => {
            rec.raster_tris_max(MaskSlot::ScratchA, scene.line_polygons);
            let reach_out = ((hw_out + 8.0) * px_per_doc).max(4.0);
            let reach_in = ((hw_in + 8.0) * px_per_doc).max(4.0);
            let _ = rec.run_jfa_from_mask_mode(TexSlot::ScratchA, 0, reach_out, Some(TexSlot::JfaExt));
            let _ = rec.run_jfa_from_mask_mode(TexSlot::ScratchA, 2, reach_in, Some(TexSlot::JfaInt));
            TexSlot::ScratchA
        }
    };

    let mut pp = rec.region.base_params();
    pp.p1[2] = line_w;
    pp.p1[3] = (le.shibufude_roughness_pct / 100.0).clamp(0.0, 1.0);
    pp.p2[0] = c_off;
    pp.p2[1] = hw;
    pp.u0 = [u32::from(le.shibufude_profile == SfxShibufudeProfile::Maru), le.shibufude_seed, 0, 0];
    rec.push_quad(QuadPipe::ShibufudePerturb, base_slot, TexSlot::JfaExt, TexSlot::JfaInt, TexSlot::Line, pp);

    if !scene.shibufude_splatter_polygons.is_empty() {
        rec.raster_tris_max(MaskSlot::ScratchA, scene.shibufude_splatter_polygons);
        rec.push_quad(QuadPipe::Union, TexSlot::Line, TexSlot::ScratchA, TexSlot::Dummy, TexSlot::ScratchB, rec.region.base_params());
        rec.push_copy(TexSlot::ScratchB, TexSlot::Line);
    }

    match le.shibufude_edge_mode {
        SfxV3EdgeMode::OneBit => {
            let grain_pct = if le.line_grain_pct > 0.5 { le.line_grain_pct } else { 28.0 };
            let core = le.shibufude_core_protect_pct.clamp(0.0, 200.0) / 100.0;
            apply_v3_edge_kasure_pass(rec, grain_pct, 100.0, le.shibufude_seed, le.v3_kasure_zone, line_w * 0.5, core, true);
        }
        SfxV3EdgeMode::Rough => {
            let dry = le.shibufude_dryness_pct.max(le.line_grain_pct);
            let core = le.shibufude_core_protect_pct.clamp(0.0, 200.0) / 100.0;
            apply_v3_edge_kasure_pass(rec, dry, le.shibufude_sharpness_pct, le.shibufude_seed, le.v3_kasure_zone, line_w * 0.5, core, false);
        }
    }
    true
}

/// Style 2 (`Sugomi v3`): jagged outer rings - (hollow torn cutout ∪ counter holes) ∪ `Max` inner teeth + unified kasure.
fn record_sugomi_v3_passes(rec: &mut CmdRecorder<'_>, scene: &SfxGpuScene<'_>) -> bool {
    let le = &scene.data.line_effect;
    let px_per_doc = rec.region.px_per_doc();
    if scene.line_polygons.is_empty() {
        return false;
    }
    rec.raster_polys(MaskSlot::Line, scene.line_polygons);

    // ALWAYS carve the torn spiky band out of the glyph silhouette (the outline stays a spiky
    // strip even when FILL is hollow); `sugomi_hollow` only deepens teeth/dip cosmetics.
    {
        let band_w = scene.sugomi_band_w_px.max(3.0);
        let hw_in = if scene.sugomi_hw_in_px > 0.1 { scene.sugomi_hw_in_px } else { band_w * 0.36 };
        let reach_out = ((band_w * 0.25 + 6.0) * px_per_doc).max(4.0);
        let reach_in = ((hw_in + band_w * 0.25 + 8.0) * px_per_doc).max(4.0);
        let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 0, reach_out, Some(TexSlot::JfaExt));
        let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 2, reach_in, Some(TexSlot::JfaInt));
        let mut hp = rec.region.base_params();
        hp.p1[2] = band_w;
        hp.p1[3] = hw_in;
        hp.p2[0] = 0.82;
        hp.u0 = [1, le.sugomi_seed.wrapping_add(53), 0, 0];
        rec.push_quad(QuadPipe::SugomiHollowCut, TexSlot::Face, TexSlot::JfaExt, TexSlot::JfaInt, TexSlot::ScratchA, hp);
    }

    if !scene.sugomi_hole_polygons.is_empty() {
        rec.raster_polys(MaskSlot::ScratchB, scene.sugomi_hole_polygons);
        rec.push_quad(QuadPipe::Union, TexSlot::ScratchA, TexSlot::ScratchB, TexSlot::Dummy, TexSlot::ScratchC, rec.region.base_params());
        rec.push_copy(TexSlot::ScratchC, TexSlot::ScratchA);
    }

    {
        let mut mp = rec.region.base_params();
        mp.u0[0] = 2; // linear subtract: clamp(cov - cut_cov, 0, 1)
        rec.push_quad(QuadPipe::Mul, TexSlot::Line, TexSlot::ScratchA, TexSlot::Dummy, TexSlot::ScratchB, mp);
        rec.push_copy(TexSlot::ScratchB, TexSlot::Line);
    }

    if !scene.sugomi_inner_teeth_polygons.is_empty() {
        rec.raster_tris_max(MaskSlot::ScratchA, scene.sugomi_inner_teeth_polygons);
        rec.push_quad(QuadPipe::Union, TexSlot::Line, TexSlot::ScratchA, TexSlot::Dummy, TexSlot::ScratchB, rec.region.base_params());
        rec.push_copy(TexSlot::ScratchB, TexSlot::Line);
    }

    let grain_seed = le.sugomi_seed.wrapping_add(37);
    let band_w = scene.sugomi_band_w_px.max(3.0);
    match le.sugomi_edge_mode {
        SfxV3EdgeMode::OneBit => {
            let grain_pct = if le.line_grain_pct > 0.5 { le.line_grain_pct } else { 18.0 };
            apply_v3_edge_kasure_pass(rec, grain_pct, 100.0, grain_seed, le.v3_kasure_zone, band_w * 0.5, 1.6 / band_w, true);
        }
        SfxV3EdgeMode::Rough => {
            let dry = le.sugomi_dryness_pct.max(le.line_grain_pct);
            apply_v3_edge_kasure_pass(rec, dry, le.sugomi_sharpness_pct, grain_seed, le.v3_kasure_zone, band_w * 0.5, 2.2 / band_w, false);
        }
    }
    true
}

/// Style 3 (`Heavy Stack v3`): body (Fude SDF / quad-strip stack/Kin/Fence) - `edge_bite`
/// -> union `tails`/`flicks` -> subtract `slits` -> unified edge kasure.
fn record_heavy_stack_v3_passes(rec: &mut CmdRecorder<'_>, scene: &SfxGpuScene<'_>) -> bool {
    let le = &scene.data.line_effect;
    let px_per_doc = rec.region.px_per_doc();

    match le.heavy_stack_mode {
        SfxHeavyStackMode::Fude => {
            let sc = (scene.v3_stroke_w_px.max(14.0) * 0.68).max(8.0);
            let reach = ((sc * 0.25 + 8.0) * px_per_doc).max(4.0);
            let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 0, reach, Some(TexSlot::JfaExt));
            let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 2, reach, Some(TexSlot::JfaInt));
            let mut hp = rec.region.base_params();
            hp.p1[2] = sc;
            hp.p1[3] = 0.85;
            hp.u0 = [0, le.heavy_stack_seed, 0, 0];
            rec.push_quad(QuadPipe::HeavyStackPerturb, TexSlot::Face, TexSlot::JfaExt, TexSlot::JfaInt, TexSlot::Line, hp);
        }
        SfxHeavyStackMode::FgsfdsStack | SfxHeavyStackMode::Kin | SfxHeavyStackMode::FgsfdsFence => {
            rec.raster_ribbons_max(MaskSlot::Line, &scene.v3_body_ribbons);
        }
    }

    // 1. Subtract focal edge bites STRICTLY BEFORE unioning tails/flicks!
    if !scene.heavy_bite_polygons.is_empty() {
        rec.raster_tris_max(MaskSlot::ScratchA, scene.heavy_bite_polygons);
        let mut mp = rec.region.base_params();
        mp.u0[0] = 2; // linear subtract: clamp(cov - bite, 0, 1)
        rec.push_quad(QuadPipe::Mul, TexSlot::Line, TexSlot::ScratchA, TexSlot::Dummy, TexSlot::ScratchB, mp);
        rec.push_copy(TexSlot::ScratchB, TexSlot::Line);
    }

    // 2. Union tangential tails / outer curve flicks (immune to edge_bite!)
    if !scene.heavy_tail_ribbons.is_empty() {
        rec.raster_ribbons_max(MaskSlot::ScratchA, &scene.heavy_tail_ribbons);
        rec.push_quad(QuadPipe::Union, TexSlot::Line, TexSlot::ScratchA, TexSlot::Dummy, TexSlot::ScratchB, rec.region.base_params());
        rec.push_copy(TexSlot::ScratchB, TexSlot::Line);
    }

    // 3. Subtract interior dry slits
    if !scene.heavy_slit_ribbons.is_empty() {
        rec.raster_ribbons_max(MaskSlot::ScratchA, &scene.heavy_slit_ribbons);
        let mut mp = rec.region.base_params();
        mp.u0[0] = 2;
        rec.push_quad(QuadPipe::Mul, TexSlot::Line, TexSlot::ScratchA, TexSlot::Dummy, TexSlot::ScratchB, mp);
        rec.push_copy(TexSlot::ScratchB, TexSlot::Line);
    }

    let grain_seed = le.heavy_stack_seed.wrapping_add(41);
    let stroke_w = scene.v3_stroke_w_px.max(14.0);
    match le.heavy_stack_edge_mode {
        SfxV3EdgeMode::OneBit => {
            let grain_pct = if le.line_grain_pct > 0.5 { le.line_grain_pct } else { 14.0 };
            apply_v3_edge_kasure_pass(rec, grain_pct, 100.0, grain_seed, le.v3_kasure_zone, stroke_w * 0.5, 1.4 / stroke_w, true);
        }
        SfxV3EdgeMode::Rough => {
            let dry = le.heavy_stack_dryness_pct.max(le.line_grain_pct);
            apply_v3_edge_kasure_pass(rec, dry, le.heavy_stack_sharpness_pct, grain_seed, le.v3_kasure_zone, stroke_w * 0.5, 2.0 / stroke_w, false);
        }
    }
    true
}

/// Style 4 (`Kakeami v4`): direct quad-strip unsegmented hatch lanes + optional `KakeEdge` beta
/// ink core + unified edge kasure.
fn record_kakeami_v4_passes(rec: &mut CmdRecorder<'_>, scene: &SfxGpuScene<'_>) -> bool {
    let le = &scene.data.line_effect;
    let px_per_doc = rec.region.px_per_doc();
    rec.raster_ribbons_max(MaskSlot::Line, &scene.v3_body_ribbons);

    if le.kakeami_mode == SfxKakeamiV4Mode::KakeEdge {
        let stroke_w = scene.v3_stroke_w_px.max(12.0);
        let w_scale = scene.kakeami_w_scale.max(0.75);
        let reach_out = (4.0 * px_per_doc).max(4.0);
        let reach_in = ((stroke_w * 0.55 + 2.5 * w_scale + 8.0) * px_per_doc).max(4.0);
        let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 0, reach_out, Some(TexSlot::JfaExt));
        let _ = rec.run_jfa_from_mask_mode(TexSlot::Face, 2, reach_in, Some(TexSlot::JfaInt));
        let mut bp = rec.region.base_params();
        bp.p1[2] = stroke_w;
        bp.p1[3] = w_scale;
        bp.p2 = [scene.kakeami_grad_axis[0], scene.kakeami_grad_axis[1], scene.kakeami_grad_range[0], scene.kakeami_grad_range[1].max(32.0)];
        bp.p3[0] = scene.kakeami_perp_range[0];
        bp.p3[1] = scene.kakeami_perp_range[1].max(32.0);
        bp.p3[2] = (le.kakeami_edge_balance_pct.clamp(0.0, 100.0) - 50.0) / 50.0 * 0.35;
        bp.u0 = [0, le.kakeami_seed, 0, 0];
        rec.push_quad(QuadPipe::KakeamiBetaMask, TexSlot::Face, TexSlot::JfaExt, TexSlot::JfaInt, TexSlot::ScratchA, bp);
        rec.push_quad(QuadPipe::Union, TexSlot::Line, TexSlot::ScratchA, TexSlot::Dummy, TexSlot::ScratchB, rec.region.base_params());
        rec.push_copy(TexSlot::ScratchB, TexSlot::Line);
    }

    let grain_seed = le.kakeami_seed.wrapping_add(53);
    let hw_doc = le.line_width_px.max(2.0) * 0.5;
    match le.kakeami_edge_mode {
        SfxV3EdgeMode::OneBit => {
            let grain_pct = if le.line_grain_pct > 0.5 { le.line_grain_pct } else { 10.0 };
            apply_v3_edge_kasure_pass(rec, grain_pct, 100.0, grain_seed, le.v3_kasure_zone, hw_doc, 0.9 / hw_doc.max(1.0), true);
        }
        SfxV3EdgeMode::Rough => {
            let dry = le.kakeami_dryness_pct.max(le.line_grain_pct);
            apply_v3_edge_kasure_pass(rec, dry, le.kakeami_sharpness_pct, grain_seed, le.v3_kasure_zone, hw_doc, 0.85 / hw_doc.max(1.0), false);
        }
    }
    true
}

fn record_scene_passes(rec: &mut CmdRecorder<'_>, scene: &SfxGpuScene<'_>) {
    let data = scene.data;
    let le = &data.line_effect;
    let is_binary = le.style == SfxLineStyle::OneBit;
    let hollow = sfx_has_hollow_interior(data);
    let px_per_doc = rec.region.px_per_doc();

    // 1. Hardware Stencil-then-Cover vector rasterization directly in VRAM (0 CPU pixel upload!)
    rec.raster_polys(MaskSlot::Face, scene.face_contours);
    if is_binary {
        let mut op = rec.region.base_params();
        op.p1[2] = le.one_bit_intensity / 100.0;
        rec.push_quad(QuadPipe::OneBitFace, TexSlot::Face, TexSlot::Dummy, TexSlot::Dummy, TexSlot::ScratchA, op);
        rec.push_copy(TexSlot::ScratchA, TexSlot::Face);
    }

    let has_line = if le.style == SfxLineStyle::ShibufudeV3 {
        record_shibufude_v3_passes(rec, scene)
    } else if le.style == SfxLineStyle::SugomiV3 {
        record_sugomi_v3_passes(rec, scene)
    } else if le.style == SfxLineStyle::HeavyStackV3 {
        record_heavy_stack_v3_passes(rec, scene)
    } else if le.style == SfxLineStyle::KakeamiV4 {
        record_kakeami_v4_passes(rec, scene)
    } else if is_binary {
        if le.line_width_px > 0.05 {
            let _ = rec.run_jfa_from_mask(TexSlot::Face, false, (le.line_width_px * 0.5 * px_per_doc).max(2.0), Some(TexSlot::JfaExt));
            let mut lp = rec.region.base_params();
            lp.p1[2] = le.line_width_px * 0.5 * px_per_doc;
            lp.p1[3] = le.one_bit_intensity / 100.0;
            rec.push_quad(QuadPipe::OneBitLine, TexSlot::Face, TexSlot::JfaExt, TexSlot::Dummy, TexSlot::Line, lp);
            if le.line_grain_pct > 0.5 {
                let mut gp = rec.region.base_params();
                gp.p1[2] = (le.line_grain_pct / 100.0).clamp(0.0, 1.0);
                gp.p1[3] = 1.0;
                gp.p3[2] = 1.0 / rec.auto_scale.max(0.75);
                gp.u0 = [0, le.shtack_seed.wrapping_mul(7_919), 1, 0];
                rec.push_quad(QuadPipe::DryGrain, TexSlot::Line, TexSlot::Dummy, TexSlot::Dummy, TexSlot::ScratchA, gp);
                rec.push_copy(TexSlot::ScratchA, TexSlot::Line);
            }
            true
        } else {
            false
        }
    } else if !scene.line_polygons.is_empty() {
        rec.raster_polys(MaskSlot::Line, scene.line_polygons);
        let (eff_dry, eff_sharp) = if le.style == SfxLineStyle::Shtack {
            let dry = le.shtack_dryness_pct.max(le.line_grain_pct);
            let sharp = if le.shtack_variant == SfxShtackVariant::DryPencil && le.line_grain_pct <= le.shtack_dryness_pct {
                le.shtack_grain_sharpness_pct
            } else {
                100.0
            };
            (dry, sharp)
        } else {
            (le.line_grain_pct, 100.0)
        };
        if eff_dry > 0.5 {
            let mut gp = rec.region.base_params();
            gp.p1[2] = (eff_dry / 100.0).clamp(0.0, 1.0);
            gp.p1[3] = (eff_sharp / 100.0).clamp(0.0, 1.0);
            gp.p3[2] = 1.0 / rec.auto_scale.max(0.75);
            gp.u0 = [0, le.shtack_seed.wrapping_mul(7_919), 0, 0];
            rec.push_quad(QuadPipe::DryGrain, TexSlot::Line, TexSlot::Dummy, TexSlot::Dummy, TexSlot::ScratchA, gp);
            rec.push_copy(TexSlot::ScratchA, TexSlot::Line);
        }
        true
    } else {
        false
    };

    let primary_is_shtack = matches!(data.fill, SfxFillSource::ShtackHatch { .. });
    if let SfxFillSource::ShtackHatch { spec } = &data.fill {
        rec.raster_shtack_fill_mask(scene.primary_shtack_polygons, spec, TexSlot::Face, MaskSlot::Shtack);
    }

    let face_for_union = if primary_is_shtack { Some(TexSlot::Shtack) } else { (!hollow).then_some(TexSlot::Face) };
    match (face_for_union, has_line) {
        (Some(f), true) => {
            let up = rec.region.base_params();
            rec.push_quad(QuadPipe::Union, f, TexSlot::Line, TexSlot::Dummy, TexSlot::Union, up);
        }
        (Some(f), false) => rec.push_copy(f, TexSlot::Union),
        (None, true) => rec.push_copy(TexSlot::Line, TexSlot::Union),
        (None, false) => rec.cmds.push(GpuCmd::ClearMask(MaskSlot::Union)),
    }

    // 2. GPU Jump Flooding (Exterior SDF, Interior SDF, and `Б1: Seg` curvilinear `(s, d)`).
    let ext_r = max_exterior_jfa_radius_px(data, px_per_doc);
    if ext_r > 0.2 {
        let _ = rec.run_jfa_from_mask(TexSlot::Union, false, ext_r + 2.0, Some(TexSlot::JfaExt));
    }
    if scene_needs_interior_sdf(data) {
        let _ = rec.run_jfa_from_mask(TexSlot::Face, true, (rec.region.px_w.max(rec.region.px_h) as f32).min(512.0), Some(TexSlot::JfaInt));
    }
    let has_seg_jfa = if !scene.seg_contours.is_empty() {
        let seg_verts = seg_contours_to_line_verts(&scene.seg_contours);
        if !seg_verts.is_empty() {
            let (v_off, v_count) = rec.bufs.push_verts(&seg_verts);
            let uni_off = rec.bufs.push_uniform(rec.region.raster_params());
            rec.cmds.push(GpuCmd::RasterSegSeed { v_off, v_count, uni_off });
            let _ = rec.run_jfa_steps((rec.region.px_w.max(rec.region.px_h) as f32).min(512.0), Some(TexSlot::JfaSeg));
            true
        } else {
            false
        }
    } else {
        false
    };

    // 3. Outer passes (Vector Shadow, DropShadow/3D, Halo, Outside Strokes) + Fill/Blending/Line
    record_outer_passes(rec, scene, is_binary, has_seg_jfa);
    record_fill_and_blending_passes(rec, scene, has_line, is_binary, has_seg_jfa);
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_doc::sfx::SfxLineJoin;

    fn test_region(w: u32, h: u32) -> RegionInfo {
        RegionInfo { doc_x0: 0.0, doc_y0: 0.0, doc_w: 256.0, doc_h: 256.0, px_w: w, px_h: h }
    }

    fn assert_no_cmd_aliasing(cmds: &[GpuCmd]) {
        for cmd in cmds {
            match *cmd {
                GpuCmd::Quad { pipe, a, b, c, dst, .. } => {
                    assert!(!has_slot_alias(a, b, c, dst), "aliased Quad {pipe:?}: ({a:?}, {b:?}, {c:?}) -> {dst:?}");
                }
                GpuCmd::CopyTex { src, dst } => {
                    assert!(src != dst && src != TexSlot::Dummy && dst != TexSlot::Dummy, "invalid CopyTex: {src:?} -> {dst:?}");
                }
                _ => {}
            }
        }
    }

    fn unit_square() -> Vec<SfxGpuPolyRing> {
        vec![vec![(32.0, 32.0), (224.0, 32.0), (224.0, 224.0), (32.0, 224.0)]]
    }

    #[test]
    fn has_slot_alias_catches_all_read_write_hazards() {
        assert!(has_slot_alias(TexSlot::JfaB, TexSlot::Dummy, TexSlot::Dummy, TexSlot::JfaB));
        assert!(has_slot_alias(TexSlot::ScratchA, TexSlot::ScratchB, TexSlot::Dummy, TexSlot::ScratchB));
        assert!(has_slot_alias(TexSlot::Face, TexSlot::JfaExt, TexSlot::JfaInt, TexSlot::JfaInt));
        assert!(has_slot_alias(TexSlot::Face, TexSlot::Dummy, TexSlot::Dummy, TexSlot::Dummy));
        assert!(!has_slot_alias(TexSlot::ScratchA, TexSlot::ScratchC, TexSlot::Dummy, TexSlot::ScratchB));
        assert!(!has_slot_alias(TexSlot::JfaA, TexSlot::Dummy, TexSlot::Dummy, TexSlot::JfaB));
    }

    #[test]
    fn ukiyo_brush_jfa_never_aliases_across_reach_values() {
        let mut bufs = CpuRecordBuffers::new(256);
        // Directly test `run_jfa_from_mask` across even and odd step counts (reach 2..128).
        for reach in [2.0_f32, 4.0, 8.0, 16.0, 17.0, 24.0, 32.0, 33.0, 64.0, 65.0, 96.0, 128.0] {
            bufs.reset();
            let mut rec = CmdRecorder {
                bufs: &mut bufs,
                cmds: Vec::new(),
                accum_is_a: true,
                region: test_region(512, 512),
                full_bounds: Rect::from_xywh(0, 0, 256, 256),
                auto_scale: 1.0,
            };
            let out = rec.run_jfa_from_mask(TexSlot::Shtack, true, reach, None);
            assert!(out == TexSlot::JfaA || out == TexSlot::JfaB, "reach={reach} returned unexpected {out:?}");
            assert_no_cmd_aliasing(&rec.cmds);
            // The final JfaStep must write exactly into `out`.
            let last_dst = rec.cmds.last().and_then(|c| match *c {
                GpuCmd::Quad { pipe: QuadPipe::JfaStep, dst, .. } => Some(dst),
                _ => None,
            });
            assert_eq!(last_dst, Some(out), "reach={reach} final JFA dst mismatch");
        }

        // End-to-end `record_scene_passes` with primary UkiyoBrush across zooms hitting even & odd JFA steps.
        let poly = unit_square();
        let data = SfxData {
            fill: SfxFillSource::ShtackHatch {
                spec: SfxShtackFillSpec { mode: SfxShtackFillMode::UkiyoBrush, overshoot_pct: 0.0, dryness_pct: 40.0, ..SfxShtackFillSpec::default() },
            },
            ..SfxData::default()
        };
        let scene = SfxGpuScene {
            data: &data,
            full_bounds: Rect::from_xywh(0, 0, 256, 256),
            glyph_em_px: 240.0,
            face_contours: &poly,
            line_polygons: &[],
            primary_shtack_polygons: &poly,
            secondary_shtack_polygons: &[],
            effect_shtack_polygons: &[],
            seg_contours: Vec::new(),
            primary_dry_vector_cuts: &[],
            effect_dry_vector_cuts: &[],
            shibufude_splatter_polygons: &[],
            sugomi_hole_polygons: &[],
            sugomi_inner_teeth_polygons: &[],
            sugomi_band_w_px: 0.0,
            sugomi_hw_in_px: 0.0,
            v3_body_ribbons: Vec::new(),
            heavy_bite_polygons: &[],
            heavy_tail_ribbons: Vec::new(),
            heavy_slit_ribbons: Vec::new(),
            v3_stroke_w_px: 0.0,
            kakeami_w_scale: 1.0,
            kakeami_grad_axis: [0.0, 1.0],
            kakeami_grad_range: [0.0, 32.0],
            kakeami_perp_range: [0.0, 32.0],
        };
        for (px_dim, auto_scale) in [(128, 1.0_f32), (256, 1.0), (512, 1.0), (512, 2.0), (1024, 2.0)] {
            bufs.reset();
            let mut rec = CmdRecorder {
                bufs: &mut bufs,
                cmds: Vec::new(),
                accum_is_a: true,
                region: test_region(px_dim, px_dim),
                full_bounds: scene.full_bounds,
                auto_scale,
            };
            record_scene_passes(&mut rec, &scene);
            assert_no_cmd_aliasing(&rec.cmds);
            // Verify DryGrain actually consumes the same JFA slot written by the preceding JfaStep.
            let mut last_jfa_dst = None;
            let mut saw_ukiyo_grain = false;
            for cmd in &rec.cmds {
                if let GpuCmd::Quad { pipe: QuadPipe::JfaStep, dst, .. } = *cmd {
                    last_jfa_dst = Some(dst);
                }
                if let GpuCmd::Quad { pipe: QuadPipe::DryGrain, b, .. } = *cmd
                    && b != TexSlot::Dummy
                {
                    assert_eq!(Some(b), last_jfa_dst, "UkiyoBrush DryGrain read stale JFA slot");
                    saw_ukiyo_grain = true;
                }
            }
            assert!(saw_ukiyo_grain, "expected UkiyoBrush DryGrain pass for px_dim={px_dim}, auto_scale={auto_scale}");
        }
    }

    #[test]
    fn stroke_with_shtack_hatch_and_dry_vector_has_no_aliasing_and_preserves_ring() {
        let mut bufs = CpuRecordBuffers::new(256);
        let poly = unit_square();
        let cuts = vec![vec![(40.0, 100.0), (210.0, 100.0), (210.0, 110.0), (40.0, 110.0)]];

        for pos in [SfxStrokePosition::Outside, SfxStrokePosition::Center, SfxStrokePosition::Inside] {
            for overshoot in [0.0_f32, 50.0] {
                for mode in [SfxShtackFillMode::Hatch, SfxShtackFillMode::UkiyoBrush] {
                    let mut data = SfxData::default();
                    data.blending.effects = vec![
                        SfxBlendEffect::Stroke {
                            enabled: true,
                            width_px: 12.0,
                            position: pos,
                            join: SfxLineJoin::Round,
                            fill: SfxFillSource::ShtackHatch {
                                spec: SfxShtackFillSpec { mode, overshoot_pct: overshoot, dryness_pct: 35.0, ..SfxShtackFillSpec::default() },
                            },
                            blend: SfxChannelBlend::Normal,
                            opacity: 1.0,
                        },
                        SfxBlendEffect::Stroke {
                            enabled: true,
                            width_px: 8.0,
                            position: pos,
                            join: SfxLineJoin::Round,
                            fill: SfxFillSource::DryBrush {
                                color: Color::BLACK,
                                spec: SfxDryBrushSpec { enabled: true, engine: SfxDryBrushEngine::Vector, ..SfxDryBrushSpec::default() },
                            },
                            blend: SfxChannelBlend::Normal,
                            opacity: 1.0,
                        },
                    ];
                    let eff_shtack = [(0usize, poly.clone())];
                    let eff_cuts = [(1usize, cuts.clone())];
                    let scene = SfxGpuScene {
                        data: &data,
                        full_bounds: Rect::from_xywh(0, 0, 256, 256),
                        glyph_em_px: 240.0,
                        face_contours: &poly,
                        line_polygons: &[],
                        primary_shtack_polygons: &[],
                        secondary_shtack_polygons: &[],
                        effect_shtack_polygons: &eff_shtack,
                        seg_contours: Vec::new(),
                        primary_dry_vector_cuts: &[],
                        effect_dry_vector_cuts: &eff_cuts,
                        shibufude_splatter_polygons: &[],
                        sugomi_hole_polygons: &[],
                        sugomi_inner_teeth_polygons: &[],
                        sugomi_band_w_px: 0.0,
                        sugomi_hw_in_px: 0.0,
                        v3_body_ribbons: Vec::new(),
                        heavy_bite_polygons: &[],
                        heavy_tail_ribbons: Vec::new(),
                        heavy_slit_ribbons: Vec::new(),
                        v3_stroke_w_px: 0.0,
                        kakeami_w_scale: 1.0,
                        kakeami_grad_axis: [0.0, 1.0],
                        kakeami_grad_range: [0.0, 32.0],
                        kakeami_perp_range: [0.0, 32.0],
                    };
                    bufs.reset();
                    let mut rec = CmdRecorder {
                        bufs: &mut bufs,
                        cmds: Vec::new(),
                        accum_is_a: true,
                        region: test_region(512, 512),
                        full_bounds: scene.full_bounds,
                        auto_scale: 2.0,
                    };
                    record_scene_passes(&mut rec, &scene);
                    assert_no_cmd_aliasing(&rec.cmds);
                    let usage = AuxUsage::from_cmds(&rec.cmds);
                    assert!(usage.scratch_c, "Stroke must allocate lazy ScratchC for {pos:?}");

                    // Confirm StrokeRing writes ScratchC and subsequent Vector DryBrush rasterizes cuts into ScratchB (never clobbering ScratchC).
                    let mut last_stroke_ring_dst = None;
                    let mut verified_vector_cut = false;
                    for cmd in &rec.cmds {
                        match *cmd {
                            GpuCmd::Quad { pipe: QuadPipe::StrokeRing, dst, .. } => {
                                assert_eq!(dst, TexSlot::ScratchC);
                                last_stroke_ring_dst = Some(dst);
                            }
                            GpuCmd::RasterPolys { target, .. } if last_stroke_ring_dst == Some(TexSlot::ScratchC) => {
                                assert_ne!(target, MaskSlot::ScratchC, "cut/hatch rasterization clobbered StrokeRing ScratchC");
                            }
                            GpuCmd::Quad { pipe: QuadPipe::Mul, a: TexSlot::ScratchC, b: TexSlot::ScratchB, dst: TexSlot::ScratchA, .. } => {
                                verified_vector_cut = true;
                            }
                            _ => {}
                        }
                    }
                    assert!(verified_vector_cut, "expected Vector DryBrush Mul(ScratchC, ScratchB -> ScratchA) for {pos:?}");
                }
            }
        }
    }

    #[test]
    fn fill_source_none_preserves_accum_parity() {
        let mut bufs = CpuRecordBuffers::new(256);
        let mut rec = CmdRecorder {
            bufs: &mut bufs,
            cmds: Vec::new(),
            accum_is_a: true,
            region: test_region(128, 128),
            full_bounds: Rect::from_xywh(0, 0, 128, 128),
            auto_scale: 1.0,
        };
        rec.composite_solid(TexSlot::Face, Color::BLACK, 1.0, SfxChannelBlend::Normal);
        let after_solid = rec.accum_is_a;
        let cmd_count = rec.cmds.len();

        rec.composite_fill_paint(&SfxFillSource::None, TexSlot::Face, 1.0, SfxChannelBlend::Normal);
        assert_eq!(rec.accum_is_a, after_solid, "SfxFillSource::None must not flip accum_is_a");
        assert_eq!(rec.cmds.len(), cmd_count, "SfxFillSource::None must emit zero commands");
    }

    #[test]
    fn sfx_v3_shibufude_and_sugomi_never_alias_slots_across_all_modes() {
        let mut bufs = CpuRecordBuffers::new(256);
        let poly = unit_square();
        let splat = vec![vec![(12.0, 12.0), (18.0, 12.0), (18.0, 18.0), (12.0, 18.0)]];
        let hole = vec![vec![(96.0, 96.0), (160.0, 96.0), (160.0, 160.0), (96.0, 160.0)]];

        // Style 1: Shibufude v3 (Kado/Maru × OneBit/Rough × knockout)
        for profile in [SfxShibufudeProfile::Kado, SfxShibufudeProfile::Maru] {
            for edge_mode in [SfxV3EdgeMode::OneBit, SfxV3EdgeMode::Rough] {
                let mut data = SfxData { fill: SfxFillSource::None, ..SfxData::default() };
                data.line_effect.style = SfxLineStyle::ShibufudeV3;
                data.line_effect.line_width_px = 14.0;
                data.line_effect.shibufude_profile = profile;
                data.line_effect.shibufude_edge_mode = edge_mode;
                data.line_effect.halo_width_px = 6.0;
                let scene = SfxGpuScene {
                    data: &data,
                    full_bounds: Rect::from_xywh(0, 0, 256, 256),
                    glyph_em_px: 180.0,
                    face_contours: &poly,
                    line_polygons: &poly,
                    primary_shtack_polygons: &[],
                    secondary_shtack_polygons: &[],
                    effect_shtack_polygons: &[],
                    seg_contours: Vec::new(),
                    primary_dry_vector_cuts: &[],
                    effect_dry_vector_cuts: &[],
                    shibufude_splatter_polygons: &splat,
                    sugomi_hole_polygons: &[],
                    sugomi_inner_teeth_polygons: &[],
                    sugomi_band_w_px: 0.0,
                    sugomi_hw_in_px: 0.0,
                    v3_body_ribbons: Vec::new(),
                    heavy_bite_polygons: &[],
                    heavy_tail_ribbons: Vec::new(),
                    heavy_slit_ribbons: Vec::new(),
                    v3_stroke_w_px: 0.0,
                    kakeami_w_scale: 1.0,
                    kakeami_grad_axis: [0.0, 1.0],
                    kakeami_grad_range: [0.0, 32.0],
                    kakeami_perp_range: [0.0, 32.0],
                };
                bufs.reset();
                let mut rec = CmdRecorder {
                    bufs: &mut bufs,
                    cmds: Vec::new(),
                    accum_is_a: true,
                    region: test_region(512, 512),
                    full_bounds: scene.full_bounds,
                    auto_scale: 1.5,
                };
                record_scene_passes(&mut rec, &scene);
                assert_no_cmd_aliasing(&rec.cmds);
                assert!(
                    rec.cmds.iter().any(|c| matches!(c, GpuCmd::Quad { pipe: QuadPipe::ShibufudePerturb, .. })),
                    "expected ShibufudePerturb for {profile:?}/{edge_mode:?}"
                );
                assert!(
                    rec.cmds.iter().any(|c| matches!(c, GpuCmd::RasterTrianglesMax { .. })),
                    "expected direct BlendOperation::Max triangle pass for splatter/kado"
                );
            }
        }

        // Style 2: Sugomi v3 (Solid/Hollow × OneBit/Rough with holes & inner teeth)
        for hollow in [false, true] {
            for edge_mode in [SfxV3EdgeMode::OneBit, SfxV3EdgeMode::Rough] {
                let mut data = SfxData { fill: SfxFillSource::None, ..SfxData::default() };
                data.line_effect.style = SfxLineStyle::SugomiV3;
                data.line_effect.sugomi_hollow = hollow;
                data.line_effect.sugomi_edge_mode = edge_mode;
                data.line_effect.halo_width_px = 6.0;
                let scene = SfxGpuScene {
                    data: &data,
                    full_bounds: Rect::from_xywh(0, 0, 256, 256),
                    glyph_em_px: 180.0,
                    face_contours: &poly,
                    line_polygons: &poly,
                    primary_shtack_polygons: &[],
                    secondary_shtack_polygons: &[],
                    effect_shtack_polygons: &[],
                    seg_contours: Vec::new(),
                    primary_dry_vector_cuts: &[],
                    effect_dry_vector_cuts: &[],
                    shibufude_splatter_polygons: &[],
                    sugomi_hole_polygons: &hole,
                    sugomi_inner_teeth_polygons: if hollow { &splat } else { &[] },
                    sugomi_band_w_px: 14.0,
                    sugomi_hw_in_px: 5.0,
                    v3_body_ribbons: Vec::new(),
                    heavy_bite_polygons: &[],
                    heavy_tail_ribbons: Vec::new(),
                    heavy_slit_ribbons: Vec::new(),
                    v3_stroke_w_px: 0.0,
                    kakeami_w_scale: 1.0,
                    kakeami_grad_axis: [0.0, 1.0],
                    kakeami_grad_range: [0.0, 32.0],
                    kakeami_perp_range: [0.0, 32.0],
                };
                bufs.reset();
                let mut rec = CmdRecorder {
                    bufs: &mut bufs,
                    cmds: Vec::new(),
                    accum_is_a: true,
                    region: test_region(512, 512),
                    full_bounds: scene.full_bounds,
                    auto_scale: 1.5,
                };
                record_scene_passes(&mut rec, &scene);
                assert_no_cmd_aliasing(&rec.cmds);
                if hollow {
                    assert!(
                        rec.cmds.iter().any(|c| matches!(c, GpuCmd::Quad { pipe: QuadPipe::SugomiHollowCut, .. })),
                        "expected SugomiHollowCut for hollow/{edge_mode:?}"
                    );
                    assert!(AuxUsage::from_cmds(&rec.cmds).scratch_c, "hollow + holes must mark lazy ScratchC");
                }
            }
        }
    }

    #[test]
    fn sfx_v3_heavy_stack_and_kakeami_never_alias_slots_across_all_modes() {
        let mut bufs = CpuRecordBuffers::new(256);
        let poly = unit_square();
        let bite = vec![vec![(30.0, 100.0), (42.0, 100.0), (44.0, 110.0), (36.0, 118.0), (28.0, 110.0)]];
        let strip_l = [[40.0_f32, 40.0], [120.0, 40.0], [180.0, 80.0]];
        let strip_r = [[40.0_f32, 52.0], [120.0, 52.0], [180.0, 92.0]];
        let rib = [SfxGpuRibbonStrip { left: &strip_l, right: &strip_r }];

        // Style 3: HeavyStackV3 (all 4 modes × edge_bite 0/65 × OneBit/Rough)
        for mode in [SfxHeavyStackMode::Fude, SfxHeavyStackMode::FgsfdsStack, SfxHeavyStackMode::Kin, SfxHeavyStackMode::FgsfdsFence] {
            for edge_bite_pct in [0.0_f32, 65.0] {
                for edge_mode in [SfxV3EdgeMode::OneBit, SfxV3EdgeMode::Rough] {
                    let mut data = SfxData { fill: SfxFillSource::None, ..SfxData::default() };
                    data.line_effect.style = SfxLineStyle::HeavyStackV3;
                    data.line_effect.heavy_stack_mode = mode;
                    data.line_effect.heavy_stack_edge_bite_pct = edge_bite_pct;
                    data.line_effect.heavy_stack_edge_mode = edge_mode;
                    data.line_effect.halo_width_px = 6.0;
                    let scene = SfxGpuScene {
                        data: &data,
                        full_bounds: Rect::from_xywh(0, 0, 256, 256),
                        glyph_em_px: 180.0,
                        face_contours: &poly,
                        line_polygons: &[],
                        primary_shtack_polygons: &[],
                        secondary_shtack_polygons: &[],
                        effect_shtack_polygons: &[],
                        seg_contours: Vec::new(),
                        primary_dry_vector_cuts: &[],
                        effect_dry_vector_cuts: &[],
                        shibufude_splatter_polygons: &[],
                        sugomi_hole_polygons: &[],
                        sugomi_inner_teeth_polygons: &[],
                        sugomi_band_w_px: 0.0,
                        sugomi_hw_in_px: 0.0,
                        v3_body_ribbons: if mode == SfxHeavyStackMode::Fude { Vec::new() } else { rib.to_vec() },
                        heavy_bite_polygons: if edge_bite_pct > 0.0 && mode != SfxHeavyStackMode::FgsfdsFence { &bite } else { &[] },
                        heavy_tail_ribbons: if matches!(mode, SfxHeavyStackMode::Fude | SfxHeavyStackMode::FgsfdsStack) { rib.to_vec() } else { Vec::new() },
                        heavy_slit_ribbons: if mode != SfxHeavyStackMode::FgsfdsFence { rib.to_vec() } else { Vec::new() },
                        v3_stroke_w_px: 28.0,
                        kakeami_w_scale: 1.0,
                        kakeami_grad_axis: [0.0, 1.0],
                        kakeami_grad_range: [0.0, 200.0],
                        kakeami_perp_range: [0.0, 200.0],
                    };
                    bufs.reset();
                    let mut rec = CmdRecorder {
                        bufs: &mut bufs,
                        cmds: Vec::new(),
                        accum_is_a: true,
                        region: test_region(512, 512),
                        full_bounds: scene.full_bounds,
                        auto_scale: 1.5,
                    };
                    record_scene_passes(&mut rec, &scene);
                    assert_no_cmd_aliasing(&rec.cmds);
                }
            }
        }

        // Style 4: KakeamiV4 (Kake2 / Kake4 / KakeEdge × OneBit / Rough)
        for mode in [SfxKakeamiV4Mode::Kake2, SfxKakeamiV4Mode::Kake4, SfxKakeamiV4Mode::KakeEdge] {
            for edge_mode in [SfxV3EdgeMode::OneBit, SfxV3EdgeMode::Rough] {
                let mut data = SfxData { fill: SfxFillSource::None, ..SfxData::default() };
                data.line_effect.style = SfxLineStyle::KakeamiV4;
                data.line_effect.kakeami_mode = mode;
                data.line_effect.kakeami_edge_mode = edge_mode;
                data.line_effect.halo_width_px = 6.0;
                let scene = SfxGpuScene {
                    data: &data,
                    full_bounds: Rect::from_xywh(0, 0, 256, 256),
                    glyph_em_px: 180.0,
                    face_contours: &poly,
                    line_polygons: &[],
                    primary_shtack_polygons: &[],
                    secondary_shtack_polygons: &[],
                    effect_shtack_polygons: &[],
                    seg_contours: Vec::new(),
                    primary_dry_vector_cuts: &[],
                    effect_dry_vector_cuts: &[],
                    shibufude_splatter_polygons: &[],
                    sugomi_hole_polygons: &[],
                    sugomi_inner_teeth_polygons: &[],
                    sugomi_band_w_px: 0.0,
                    sugomi_hw_in_px: 0.0,
                    v3_body_ribbons: rib.to_vec(),
                    heavy_bite_polygons: &[],
                    heavy_tail_ribbons: Vec::new(),
                    heavy_slit_ribbons: Vec::new(),
                    v3_stroke_w_px: 30.0,
                    kakeami_w_scale: 1.07,
                    kakeami_grad_axis: [0.0, 1.0],
                    kakeami_grad_range: [32.0, 192.0],
                    kakeami_perp_range: [-224.0, 192.0],
                };
                bufs.reset();
                let mut rec = CmdRecorder {
                    bufs: &mut bufs,
                    cmds: Vec::new(),
                    accum_is_a: true,
                    region: test_region(512, 512),
                    full_bounds: scene.full_bounds,
                    auto_scale: 1.5,
                };
                record_scene_passes(&mut rec, &scene);
                assert_no_cmd_aliasing(&rec.cmds);
                if mode == SfxKakeamiV4Mode::KakeEdge {
                    assert!(
                        rec.cmds.iter().any(|c| matches!(c, GpuCmd::Quad { pipe: QuadPipe::KakeamiBetaMask, .. })),
                        "expected KakeamiBetaMask pass for KakeEdge"
                    );
                }
            }
        }
    }

    #[test]
    fn v3_edge_kasure_jfa_reach_covers_half_width_plus_2() {
        // The GPU JFA for v3 kasure must reach at least `half_width_doc + 2.0`; an under-reached
        // JFA leaves an un-dried full-width rim on hollow bands. `apply_v3_edge_kasure_pass`
        // derives the reach from `half_width_doc` directly (not a fixed ~10-15 px).
        let mut bufs = CpuRecordBuffers::new(256);
        let mut rec = CmdRecorder {
            bufs: &mut bufs,
            cmds: Vec::new(),
            accum_is_a: true,
            region: test_region(512, 512),
            full_bounds: Rect::from_xywh(0, 0, 256, 256),
            auto_scale: 1.0,
        };
        let before = rec.cmds.len();
        apply_v3_edge_kasure_pass(&mut rec, 60.0, 100.0, 7, SfxKasureZone::WholeStroke, 38.5, 0.0, true);
        // JFA steps run with a reach of ceil((38.5+2)*px_per_doc) = ceil(40.5 * 2) = 81 px.
        let expanded = rec.cmds.len() > before;
        assert!(expanded, "kasure pass must record JFA + DryGrain commands");
        let dry_uni_off: Vec<u32> = rec
            .cmds
            .iter()
            .filter_map(|c| match *c {
                GpuCmd::Quad { pipe: QuadPipe::DryGrain, uni_off, .. } => Some(uni_off),
                _ => None,
            })
            .collect();
        let jfa_steps = rec.cmds.iter().filter(|c| matches!(c, GpuCmd::Quad { pipe: QuadPipe::JfaStep, .. })).count();
        // Read uniform payloads only after `rec` (and its borrow of `bufs`) is done.
        let mut params: Vec<FxParams> = Vec::new();
        for uni_off in dry_uni_off {
            let start = uni_off as usize;
            let raw = &bufs.uniforms[start..start + size_of::<FxParams>()];
            params.push(*bytemuck::from_bytes(raw));
        }
        assert!(!params.is_empty(), "expected a DryGrain quad for v3 kasure");
        let gp = &params[0];
        assert_eq!(gp.u0[0], 1, "u0.x must select the edge-kasure branch");
        assert_eq!(gp.u0[3], 1, "u0.w = zone_code(WholeStroke)");
        assert_eq!(gp.p2[1], 38.5, "p2.y must carry half_width_doc");
        assert_eq!(gp.p2[2], 0.0, "p2.z carries core_protect_frac");
        // The recorded JFA passes must climb to reach >= 81 px (next power of two steps from 128).
        assert!(jfa_steps >= 6, "81px reach needs at least 6 JFA steps, got {jfa_steps}");
    }

    #[test]
    fn v3_kasure_zone_codes_packed_into_u0w() {
        assert_eq!(zone_code(SfxKasureZone::WholeStroke), 1);
        assert_eq!(zone_code(SfxKasureZone::EdgeOnly), 2);
        assert_eq!(zone_code(SfxKasureZone::KeepRim), 3);
    }

    #[test]
    fn fill_kasure_params_follow_line_style() {
        let mut le = SfxLineEffect { style: SfxLineStyle::ShibufudeV3, line_width_px: 20.0, shibufude_core_protect_pct: 150.0, ..SfxLineEffect::default() };
        assert!((fill_kasure_half_w_doc(&le) - 10.0).abs() < 1e-4);
        assert!((fill_kasure_core_frac(&le) - 1.5).abs() < 1e-4);

        le.style = SfxLineStyle::HeavyStackV3;
        le.line_width_px = 0.0; // defaults to 14 min
        assert!((fill_kasure_half_w_doc(&le) - 7.0).abs() < 1e-4);
    }

    #[test]
    fn jfa_step_reach_matches_requested_max_radius() {
        // Verify `run_jfa_steps` begins with `next_power_of_two(reach) >> 1`, so a requested
        // reach of 81 px produces steps 64,32,16,8,4,2,1 = 7 steps.
        let mut bufs = CpuRecordBuffers::new(256);
        let mut rec = CmdRecorder {
            bufs: &mut bufs,
            cmds: Vec::new(),
            accum_is_a: true,
            region: test_region(512, 512),
            full_bounds: Rect::from_xywh(0, 0, 256, 256),
            auto_scale: 1.0,
        };
        let out = rec.run_jfa_from_mask_mode(TexSlot::Face, 1, 81.0, None);
        assert!(out == TexSlot::JfaA || out == TexSlot::JfaB);
        let offs: Vec<u32> = rec
            .cmds
            .iter()
            .filter_map(|c| match *c {
                GpuCmd::Quad { pipe: QuadPipe::JfaStep, uni_off, .. } => Some(uni_off),
                _ => None,
            })
            .collect();
        let mut steps: Vec<u32> = Vec::new();
        for uni_off in offs {
            let start = uni_off as usize;
            let raw = &bufs.uniforms[start..start + size_of::<FxParams>()];
            let p: FxParams = *bytemuck::from_bytes(raw);
            steps.push(p.u0[3]);
        }
        assert!(steps.contains(&64) && steps.contains(&32) && steps.contains(&1), "steps: {steps:?}");
    }
}
