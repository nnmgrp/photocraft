// Adapted from wilwal2020/photocraft@2cd950798 (MIT OR Apache-2.0)
// PhotoCraft GPU compositor kernels.
//
// Every pass renders one chunk of the canvas into a straight-alpha RGBA32F accumulator, reading
// its inputs with `textureLoad` at the same pixel. Effect-map kernels (`fs_m*`) render
// single-channel maps over a layer's effect region instead (`chunk` = the region). The functions mirror `photocraft-compose`
// (the CPU reference) operation for operation; keep them in sync.

struct Chunk {
    origin: vec2<i32>,
    size: vec2<i32>,
};

struct Op {
    mode: i32,
    kind: i32,
    flags: u32,
    _pad0: u32,
    opacity: f32,
    mask_density: f32,
    mask_default: f32,
    fill: f32,       // layer Fill for fs_blend (psblend::composite_fill); 1 elsewhere
    tex_origin: vec2<i32>,
    tex_size: vec2<i32>,
    mask_origin: vec2<i32>,
    mask_size: vec2<i32>,
    color: vec4<f32>,
    p0: vec4<f32>,
    p1: vec4<f32>,
    p2: vec4<f32>,
    p3: vec4<f32>,
    map_origin: vec2<i32>,
    map_size: vec2<i32>,
    p4: vec4<f32>,
    // fs_layerbatch's third extra layer and the rest of its second (see `batch_layer`); zero
    // elsewhere. With them the record fills its 256-byte stride.
    q0: vec4<f32>,
    q1: vec4<f32>,
    q2: vec4<f32>,
    q3: vec4<f32>,
    q4: vec4<f32>,
};

const F_MASK: u32 = 1u;          // layer has an enabled mask
const F_MASK_TEX: u32 = 2u;      // mask pixels live in `mask_tex`
const F_TEX: u32 = 4u;           // layer pixels live in `layer_tex`
const F_GRADIENT: u32 = 8u;      // gradient fill (stops in `lut_tex`)
const F_KNOCKOUT: u32 = 16u;     // effect paint: the layer knocks out the coverage (drop shadow)
const F_NO_LAYER: u32 = 32u;    // effect merge: A already holds the layer (only the opacity mix)
const F_OUTLINE: u32 = 131072u;      // outside strokes: filled shape outline (effects::outline_share)
const F_VECTOR: u32 = 64u;       // effect paint: shape layer (outside stroke never inside)
const F_ATOP: u32 = 128u;        // effect merge: clipped layer over an opaque base
const F_GATE: u32 = 256u;        // effect paint: coverage only inside the layer's shape
const F_REL: u32 = 512u;         // effect paint: coverage relative to the layer's alpha
const F_STROKE_OUT: u32 = 1024u; // effect paint: outside stroke band
const F_FIRST: u32 = 2048u;      // outside strokes: nothing accumulated yet
const F_CHANNELS: u32 = 4096u;   // lerp: per-channel weights in p0 (channel restrictions)
const F_LAB: u32 = 65536u;      // Lab document: Normal mixes in CIELAB
const F_HDR: u32 = 262144u;     // 32-bit float document: HDR blends and Exposure retain values above 1
const F_QUANT: u32 = 32768u;    // lerp: A rounded to p0.x steps (adjustment results, integer docs)
const F_ADD_DIFF: u32 = 16384u;  // lerp: A + (B - C) premultiplied (clips on pass-through groups)
const F_BLEND_IF: u32 = 524288u; // lerp: B back towards A by the Blend If ranges in p0..p3
const F_REPLACE: u32 = 2097152u; // effect paint: Normal inside/center stroke replaces A by its coverage
const F_TEXT_GAMMA: u32 = 8192u; // blend / atop / fx merge: type layer, mix coverage at gamma p4.w
const F_LAYER_SHAPE: u32 = 1048576u; // fx merge: B is the shape; layer = its colour at fill p0.x inside it × its alpha
const F_ALPHA_ONLY: u32 = 4194304u;  // layer_texel: layer_tex is R8Unorm alpha, tinted by straight-alpha op.color

@group(0) @binding(0) var<uniform> chunk: Chunk;
@group(0) @binding(1) var<uniform> op: Op;
@group(1) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(1) var tex_b: texture_2d<f32>;
@group(1) @binding(2) var layer_tex: texture_2d<f32>;
@group(1) @binding(3) var mask_tex: texture_2d<f32>;
@group(1) @binding(4) var lut_tex: texture_2d<f32>;
@group(1) @binding(5) var tex_c: texture_2d<f32>;
@group(1) @binding(6) var map_tex: texture_2d<f32>;
@group(1) @binding(7) var pat_tex: texture_2d<f32>;

// The full-chunk triangle's vertex stage lives in `vertex_shader` (kit.rs): one entry point per
// pipeline build job, so no two threads share a compiled vertex shader.
struct VOut { @builtin(position) pos: vec4<f32> };

fn local(pos: vec4<f32>) -> vec2<i32> { return vec2<i32>(floor(pos.xy)); }
fn doc_px(p: vec2<i32>) -> vec2<i32> { return chunk.origin + p; }

fn inside(p: vec2<i32>, size: vec2<i32>) -> bool {
    return p.x >= 0 && p.y >= 0 && p.x < size.x && p.y < size.y;
}

// Rust's f32::round (half away from zero) for non-negative inputs.
fn round_half_up(x: f32) -> f32 { return floor(x + 0.5); }
fn rem_euclid(x: f32, m: f32) -> f32 { return x - floor(x / m) * m; }

fn mask_value(d: vec2<i32>) -> f32 {
    if ((op.flags & F_MASK) == 0u) {
        return 1.0;
    }
    var v = op.mask_default;
    if ((op.flags & F_MASK_TEX) != 0u) {
        let m = d - op.mask_origin;
        if (inside(m, op.mask_size)) {
            v = textureLoad(mask_tex, m, 0).r;
        }
    }
    return 1.0 - op.mask_density * (1.0 - v);
}

fn lut(row: i32, v: f32) -> f32 {
    let x = clamp(v, 0.0, 1.0) * 4095.0;
    let i = i32(floor(x));
    let j = min(i + 1, 4095);
    let f = x - f32(i);
    return textureLoad(lut_tex, vec2(i, row), 0).r * (1.0 - f) + textureLoad(lut_tex, vec2(j, row), 0).r * f;
}

// A gradient's LUT: as `lut`, keeping its hard edges when it has the 13-row layout
// (plan::lower::add_edges): row 4 is where in each step an edge falls (-1: none), rows 5-8 and
// 9-12 the colour just before and just after it.
fn glut(row: i32, v: f32) -> f32 {
    if (textureDimensions(lut_tex).y < 13u) { return lut(row, v); }
    let x = clamp(v, 0.0, 1.0) * 4095.0;
    let i = i32(floor(x));
    let e = textureLoad(lut_tex, vec2(i, 4), 0).r;
    if (e < 0.0) { return lut(row, v); }
    let f = x - f32(i);
    // On the edge itself, the colour before it (as the CPU's stop search).
    if (f <= e) {
        let before = textureLoad(lut_tex, vec2(i, 5 + row), 0).r;
        if (e <= 0.0) { return before; }
        return mix(textureLoad(lut_tex, vec2(i, row), 0).r, before, f / e);
    }
    let after = textureLoad(lut_tex, vec2(i, 9 + row), 0).r;
    if (e >= 1.0) { return after; }
    return mix(after, textureLoad(lut_tex, vec2(min(i + 1, 4095), row), 0).r, (f - e) / (1.0 - e));
}

fn gray(c: vec3<f32>) -> f32 { return 0.299 * c.r + 0.587 * c.g + 0.114 * c.b; }

// ---- blend modes (photocraft_color::blend + compose::psblend) ------------------------------

const M_NORMAL: i32 = 1;
const M_DISSOLVE: i32 = 2;

// Backdrop extremes within EDGE of 0 / 1 count as exact (psblend::EDGE): composited values that
// should be 1 come out a rounding step below it, which would flip Color Burn's corner case.
const EDGE: f32 = 1e-4;
fn color_burn(cb: f32, cs: f32) -> f32 {
    if (cb >= 1.0 - EDGE) { return 1.0; }
    if (cs <= 0.0) { return 0.0; }
    return 1.0 - min((1.0 - cb) / cs, 1.0);
}
fn color_dodge(cb: f32, cs: f32) -> f32 {
    if (cb <= EDGE) { return 0.0; }
    if (cs >= 1.0) { return 1.0; }
    return min(cb / (1.0 - cs), 1.0);
}
fn hard_light(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) { return cb * 2.0 * cs; }
    let s = 2.0 * cs - 1.0;
    return cb + s - cb * s;
}
// The W3C curve, as Photoshop: D(cb) is the cubic below a quarter, sqrt above it (#8804).
fn soft_light_ps(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) { return 2.0 * cb * cs + cb * cb * (1.0 - 2.0 * cs); }
    let b = max(cb, 0.0);
    var d = sqrt(b);
    if (b <= 0.25) { d = ((16.0 * b - 12.0) * b + 4.0) * b; }
    return 2.0 * cb * (1.0 - cs) + d * (2.0 * cs - 1.0);
}
fn vivid_light_ps(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) {
        if (cs <= 0.0) { return 0.0; }
        return 1.0 - min((1.0 - cb) / (2.0 * cs), 1.0);
    }
    if (cs >= 1.0) { return 1.0; }
    return min(cb / (2.0 * (1.0 - cs)), 1.0);
}
fn vivid_light_generic(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) {
        if (cb >= 1.0 - EDGE) { return 1.0; }
        if (cs <= 0.0) { return 0.0; }
        return 1.0 - min((1.0 - cb) / (2.0 * cs), 1.0);
    }
    if (cb <= EDGE) { return 0.0; }
    if (cs >= 1.0) { return 1.0; }
    return min(cb / (2.0 * (1.0 - cs)), 1.0);
}

// f32::MAX exactly. The decimal 3.40282347e38 is just above it: naga rounds it down, but browsers'
// WebGPU compiler rejects it, which left the web app without a GPU compositor.
const F32_MAX: f32 = 0x1.fffffep+127f;

// FXC (the DX12 compiler between naga's HLSL and the driver) stops following a switch this size
// once every case returns: "error X3507: 'blend_channel': Not all control paths return a value",
// and then no compositor pipeline builds — the whole session composites on the CPU. Each case
// assigns instead; the one return at the end is what FXC's flow analysis can follow.
fn blend_channel(mode: i32, cb: f32, cs: f32) -> f32 {
    // Linear Dodge / Divide clip at 1 at integer depths, at f32::MAX in 32-bit documents.
    let hi = select(1.0, F32_MAX, (op.flags & F_HDR) != 0u);
    var r = cs;                                                 // Normal, Dissolve, PassThrough
    switch mode {
        case 3: { r = min(cb, cs); }                            // Darken
        case 4: { r = cb * cs; }                                // Multiply
        case 5: { r = color_burn(cb, cs); }                     // ColorBurn
        case 6: { r = max(cb + cs - 1.0, 0.0); }                // LinearBurn
        case 8: { r = max(cb, cs); }                            // Lighten
        case 9: { r = cb + cs - cb * cs; }                      // Screen
        case 10: { r = color_dodge(cb, cs); }                   // ColorDodge
        case 11: { r = min(cb + cs, hi); }                      // LinearDodge
        case 13: { r = hard_light(cs, cb); }                    // Overlay
        case 14: { r = soft_light_ps(cb, cs); }                 // SoftLight
        case 15: { r = hard_light(cb, cs); }                    // HardLight
        case 16: { r = vivid_light_ps(cb, cs); }                // VividLight (Photoshop)
        case 17: { r = clamp(cb + 2.0 * cs - 1.0, 0.0, 1.0); }  // LinearLight
        case 18: {                                              // PinLight
            if (cs <= 0.5) { r = min(cb, 2.0 * cs); } else { r = max(cb, 2.0 * cs - 1.0); }
        }
        case 19: {                                              // HardMix (Photoshop)
            r = select(0.0, 1.0, vivid_light_generic(cb, cs) >= 0.5 - 1e-6);
        }
        case 20: { r = abs(cb - cs); }                          // Difference
        case 21: { r = cb + cs - 2.0 * cb * cs; }               // Exclusion
        case 22: { r = max(cb - cs, 0.0); }                     // Subtract
        case 23: {                                              // Divide
            if (cs <= 0.0) { r = select(1.0, 0.0, cb <= 0.0); } else { r = min(cb / cs, hi); }
        }
        case 28: {                                              // Reflect
            if (cs >= 1.0) { r = 1.0; } else { r = min(cb * cb / (1.0 - cs), 1.0); }
        }
        case 29: {                                              // Glow
            if (cb >= 1.0) { r = 1.0; } else { r = min(cs * cs / (1.0 - cb), 1.0); }
        }
        case 30: { r = 1.0 - abs(1.0 - cb - cs); }               // Negation
        case 31: {                                              // XOR (8-bit channel operation)
            let b = u32(floor(clamp(cb, 0.0, 1.0) * 255.0 + 0.5));
            let s = u32(floor(clamp(cs, 0.0, 1.0) * 255.0 + 0.5));
            r = f32(b ^ s) / 255.0;
        }
        case 32: {                                              // Paint.NET Color Burn
            if (cs <= 0.0) { r = 0.0; } else { r = max(1.0 - (1.0 - cb) / cs, 0.0); }
        }
        case 33: {                                              // Paint.NET Color Dodge
            if (cs >= 1.0) { r = 1.0; } else { r = min(cb / (1.0 - cs), 1.0); }
        }
        default: { r = cs; }
    }
    return r;
}

fn lum(c: vec3<f32>) -> f32 { return 0.3 * c.r + 0.59 * c.g + 0.11 * c.b; }

// photocraft_color::blend::clip_color: towards grey until within 0..top; a luminosity outside
// that range has no in-gamut colour (and max − lum is rounding noise), so it gives its grey.
fn clip_color(c: vec3<f32>, top: f32) -> vec3<f32> {
    let l = lum(c);
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    var out = c;
    if (n < 0.0) {
        let d = l - n;
        if (l > 0.0 && d > 0.0) { out = l + (out - l) * l / d; } else { out = vec3(l); }
    }
    if (x > top) {
        let d = x - l;
        if (l < top && d > 0.0) { out = l + (out - l) * (top - l) / d; } else { out = vec3(l); }
    }
    return out;
}
fn set_lum(c: vec3<f32>, l: f32, top: f32) -> vec3<f32> { return clip_color(c + (l - lum(c)), top); }
fn sat(c: vec3<f32>) -> f32 { return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b); }
fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    if (mx > mn) { return (c - mn) * s / (mx - mn); }
    return vec3(0.0);
}

fn blend_rgb(mode: i32, cb: vec3<f32>, cs: vec3<f32>) -> vec3<f32> {
    // blend_rgb_within: 32-bit documents keep values above 1 (f32::MAX).
    let top = select(1.0, F32_MAX, (op.flags & F_HDR) != 0u);
    switch mode {
        case 24: { return set_lum(set_sat(cs, sat(cb)), lum(cb), top); } // Hue
        case 25: { return set_lum(set_sat(cb, sat(cs)), lum(cb), top); } // Saturation
        case 26: { return set_lum(cs, lum(cb), top); }                  // Color
        case 27: { return set_lum(cb, lum(cs), top); }                  // Luminosity
        case 7: { return select(cb, cs, lum(cs) < lum(cb)); }      // DarkerColor
        case 12: { return select(cb, cs, lum(cs) > lum(cb)); }     // LighterColor
        default: {
            return vec3(blend_channel(mode, cb.r, cs.r), blend_channel(mode, cb.g, cs.g), blend_channel(mode, cb.b, cs.b));
        }
    }
}

fn composite(mode: i32, b: vec4<f32>, s: vec4<f32>, opacity: f32) -> vec4<f32> {
    let ab = b.a;
    let as_ = s.a * opacity;
    if (as_ <= 0.0) { return b; }
    if ((op.flags & F_LAB) != 0u && mode == M_NORMAL && ab > 0.0) {
        // psblend::composite on Lab documents: Normal mixes in CIELAB.
        let ao = as_ + ab * (1.0 - as_);
        let m = srgb_to_lab(b.rgb) * (ab * (1.0 - as_) / ao) + srgb_to_lab(s.rgb) * (as_ / ao);
        return vec4(lab_to_srgb(m), ao);
    }
    let bl = blend_rgb(mode, b.rgb, s.rgb);
    let ao = as_ + ab * (1.0 - as_);
    if (ao <= 0.0) { return vec4(0.0); }
    let rgb = ((1.0 - as_) * ab * b.rgb + (1.0 - ab) * as_ * s.rgb + as_ * ab * bl) / ao;
    return vec4(rgb, ao);
}

// `psblend::text_encode` / `text_decode`: linear light raised to 1 / gamma.
fn text_enc(c: vec3<f32>, g: f32) -> vec3<f32> {
    let l = vec3(srgb_to_linear(max(c.r, 0.0)), srgb_to_linear(max(c.g, 0.0)), srgb_to_linear(max(c.b, 0.0)));
    return pow(l, vec3(1.0 / g));
}
fn text_dec(v: vec3<f32>, g: f32) -> vec3<f32> {
    let l = pow(max(v, vec3(0.0)), vec3(g));
    return vec3(linear_to_srgb(l.r), linear_to_srgb(l.g), linear_to_srgb(l.b));
}

// `psblend::composite_gamma`: coverage mixed in the text blending space (type layers, 1.45).
fn composite_g(mode: i32, b: vec4<f32>, s: vec4<f32>, opacity: f32, gamma_on: bool) -> vec4<f32> {
    if (!gamma_on) { return composite(mode, b, s, opacity); }
    let ab = b.a;
    let as_ = s.a * opacity;
    if (as_ <= 0.0) { return b; }
    let bl = blend_rgb(mode, b.rgb, s.rgb);
    let ao = as_ + ab * (1.0 - as_);
    if (ao <= 0.0) { return vec4(0.0); }
    let g = op.p4.w; // psblend::text_gamma
    let pw = (1.0 - as_) * ab * text_enc(b.rgb, g) + (1.0 - ab) * as_ * text_enc(s.rgb, g) + as_ * ab * text_enc(bl, g);
    return vec4(text_dec(pw / ao, g), ao);
}

// psblend::fill_is_special: Color Burn, Linear Burn, Color Dodge, Linear Dodge, Vivid Light,
// Linear Light, Hard Mix, Difference (mode_index 5, 6, 10, 11, 16, 17, 19, 20).
fn fill_is_special(mode: i32) -> bool {
    return mode == 5 || mode == 6 || mode == 10 || mode == 11 || mode == 16 || mode == 17 || mode == 19 || mode == 20;
}

// psblend::composite_fill, with a single blend_rgb call (fs_blend's only composite: every
// inlined blend_rgb copy grows the shader, and WARP compiles it slowly). Normal modes take Fill
// as coverage; below 100% Fill the special eight blend a source pulled toward the mode's neutral
// colour (Hard Mix: (cb - f(1 - cs)) / (1 - f)) at `opacity`, Fill staying coverage over
// transparency. Lab documents mix Normal in CIELAB; type layers mix in the text gamma space.
fn composite_fill(mode: i32, b: vec4<f32>, s: vec4<f32>, opacity: f32, fill: f32, gamma_on: bool) -> vec4<f32> {
    // The same code as fs_layerbatch_normal, so a layer gives the same bits whichever pass
    // draws it (a render resumed from the prefix cache splits runs differently).
    if (mode == M_NORMAL && !gamma_on && (op.flags & F_LAB) == 0u) { return composite_normal_fill(b, s, opacity, fill); }
    let f = clamp(fill, 0.0, 1.0);
    let special = f < 1.0 && fill_is_special(mode);
    let ab = b.a;
    var over = s.a * opacity;
    var alone = over * f;
    if (!special) { over = alone; }
    if (over <= 0.0) { return b; }
    let ao = ab + (1.0 - ab) * alone;
    if (ao <= 0.0) { return vec4(0.0); }
    if (!special && !gamma_on && (op.flags & F_LAB) != 0u && mode == M_NORMAL && ab > 0.0) {
        let m = srgb_to_lab(b.rgb) * (ab * (1.0 - over) / ao) + srgb_to_lab(s.rgb) * (over / ao);
        return vec4(lab_to_srgb(m), ao);
    }
    var neutral = 0.0;
    if (mode == 5 || mode == 6) { neutral = 1.0; }
    if (mode == 16 || mode == 17) { neutral = 0.5; }
    var cs = s.rgb;
    if (special) { cs = vec3(neutral) + (s.rgb - vec3(neutral)) * f; }
    var bl = blend_rgb(mode, b.rgb, cs);
    if (special && mode == 19) { bl = clamp((b.rgb - f * (vec3(1.0) - s.rgb)) / (1.0 - f), vec3(0.0), vec3(1.0)); }
    let wb = ab * (1.0 - over) / ao;
    let wbs = ab * over / ao;
    let ws = (1.0 - ab) * alone / ao;
    if (!gamma_on) { return vec4(wb * b.rgb + wbs * bl + ws * s.rgb, ao); }
    let g = op.p4.w;
    return vec4(text_dec(wb * text_enc(b.rgb, g) + wbs * text_enc(bl, g) + ws * text_enc(s.rgb, g), g), ao);
}

// composite_fill for Normal outside Lab documents and without text gamma: Fill is plain coverage
// and the blend is the source. Kept apart so fs_layerbatch_normal doesn't carry every other
// mode's code, which costs registers and so pixels in flight.
fn composite_normal_fill(b: vec4<f32>, s: vec4<f32>, opacity: f32, fill: f32) -> vec4<f32> {
    let ab = b.a;
    let over = s.a * opacity * clamp(fill, 0.0, 1.0);
    if (over <= 0.0) { return b; }
    let ao = ab + (1.0 - ab) * over;
    if (ao <= 0.0) { return vec4(0.0); }
    let wb = ab * (1.0 - over) / ao;
    let wbs = ab * over / ao;
    let ws = (1.0 - ab) * over / ao;
    return vec4(wb * b.rgb + wbs * s.rgb + ws * s.rgb, ao);
}

// photocraft_color::convert::{srgb_to_lab, lab_to_srgb} (D50, Bradford to sRGB).
const D50: vec3<f32> = vec3(0.96422, 1.0, 0.82521);
fn lab_f(t: f32) -> f32 {
    if (t > 0.008856452) { return pow(t, 1.0 / 3.0); }   // (6/29)^3
    return t / 0.12841855 + 0.13793103;                    // 3 (6/29)^2, 4/29
}
fn lab_finv(t: f32) -> f32 {
    if (t > 0.20689656) { return t * t * t; }             // 6/29
    return 0.12841855 * (t - 0.13793103);
}
fn srgb_to_lab(c: vec3<f32>) -> vec3<f32> {
    let lin = vec3(srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b));
    let x = (0.436074 * lin.r + 0.385064 * lin.g + 0.143080 * lin.b) / D50.x;
    let y = (0.222504 * lin.r + 0.716878 * lin.g + 0.060618 * lin.b) / D50.y;
    let z = (0.013932 * lin.r + 0.097104 * lin.g + 0.714173 * lin.b) / D50.z;
    let fx = lab_f(x);
    let fy = lab_f(y);
    let fz = lab_f(z);
    return vec3(116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz));
}
fn lab_to_srgb(lab: vec3<f32>) -> vec3<f32> {
    let fy = (lab.x + 16.0) / 116.0;
    let fx = fy + lab.y / 500.0;
    let fz = fy - lab.z / 200.0;
    let xyz = vec3(lab_finv(fx) * D50.x, lab_finv(fy) * D50.y, lab_finv(fz) * D50.z);
    let r = 3.133856 * xyz.x - 1.616867 * xyz.y - 0.490615 * xyz.z;
    let g = -0.978768 * xyz.x + 1.916142 * xyz.y + 0.033454 * xyz.z;
    let b = 0.071945 * xyz.x - 0.228991 * xyz.y + 1.405243 * xyz.z;
    return vec3(linear_to_srgb(clamp(r, 0.0, 1.0)), linear_to_srgb(clamp(g, 0.0, 1.0)), linear_to_srgb(clamp(b, 0.0, 1.0)));
}

fn dissolve_noise(d: vec2<i32>) -> f32 {
    var h = (bitcast<u32>(d.x) * 0x8da6b343u) ^ (bitcast<u32>(d.y) * 0xd8163841u) ^ 0x9e3779b9u;
    h = h ^ (h >> 15u);
    h = h * 0x2c1b3c6du;
    h = h ^ (h >> 12u);
    return f32(h & 0xffffu) / 65536.0;
}

// ---- adjustments (compose::adjust) ----------------------------------------------------------

fn srgb_to_linear(v: f32) -> f32 {
    if (v <= 0.04045) { return v / 12.92; }
    return pow((v + 0.055) / 1.055, 2.4);
}
fn linear_to_srgb(v: f32) -> f32 {
    if (v <= 0.0031308) { return v * 12.92; }
    return 1.055 * pow(v, 1.0 / 2.4) - 0.055;
}
fn t_decode(v: f32, g: f32) -> f32 {
    if (g <= 0.0) { return srgb_to_linear(max(v, 0.0)); }
    return pow(max(v, 0.0), g);
}
fn t_encode(v: f32, g: f32) -> f32 {
    if (g <= 0.0) { return linear_to_srgb(max(v, 0.0)); }
    return pow(max(v, 0.0), 1.0 / g);
}

// compose::adjust::vibrance_lin: Photoshop's Vibrance slider (v in [-1, 1]) as an HSV change in
// linear light that keeps the hue; b0 = boost fit (c0, c1, p, q), b1 = (r0, ra, rt).
fn vibrance_lin(c: vec3<f32>, v: f32, b0: vec4<f32>, b1: vec3<f32>) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    if (mx <= 0.0 || mx - mn <= 1e-9) { return c; }
    let t = 1.0 - mn / mx;
    let shape = t * (1.0 - t) * (2.0 - t + t * t) * mx * max(1.0 - mx, 0.0);
    var t2: f32;
    var v2: f32;
    if (v < 0.0) {
        let a = -v;
        t2 = t * (1.0 - a / 4.0) * (1.0 - a + a * t * (1.0 + t) / 2.0);
        v2 = mx - a * shape;
    } else {
        let d = mx - mn;
        var h: f32;
        if (mx == c.r) { h = rem_euclid((c.g - c.b) / d, 6.0); }
        else if (mx == c.g) { h = (c.b - c.r) / d + 2.0; }
        else { h = (c.r - c.g) / d + 4.0; }
        h = h * 60.0;
        var w = 0.0;
        if (h <= 30.0) { w = 1.0; }
        else if (h < 45.0) { w = (45.0 - h) / 15.0; }
        else if (h >= 300.0) { w = (h - 300.0) / 60.0; }
        let a = v * (1.0 - w) + 0.64 * pow(v, 1.6) * w;
        let boost = (b0.x * a + b0.y * a * a) * pow(t, b0.z) * pow(1.0 - t, b0.w)
            * exp((b1.x + b1.y * a + b1.z * (1.0 - t)) * max(1.0 - mx, 0.0));
        t2 = min(t * (1.0 + boost), 1.0);
        v2 = mx + v / 4.0 * shape;
    }
    let m2 = v2 * (1.0 - t2);
    let k = (v2 - m2) / (mx - mn);
    return vec3(m2) + (c - vec3(mn)) * k;
}

fn rgb_to_hsl(c: vec3<f32>) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    let l = (mx + mn) / 2.0;
    if (abs(mx - mn) < 1e-7) { return vec3(0.0, 0.0, l); }
    let d = mx - mn;
    var s: f32;
    if (l > 0.5) { s = d / (2.0 - mx - mn); } else { s = d / (mx + mn); }
    var h: f32;
    if (mx == c.r) {
        h = rem_euclid((c.g - c.b) / d, 6.0);
    } else if (mx == c.g) {
        h = (c.b - c.r) / d + 2.0;
    } else {
        h = (c.r - c.g) / d + 4.0;
    }
    return vec3(h / 6.0, s, l);
}
fn hue_ch(p: f32, q: f32, t0: f32) -> f32 {
    let t = rem_euclid(t0, 1.0);
    if (t < 1.0 / 6.0) { return p + (q - p) * 6.0 * t; }
    if (t < 0.5) { return q; }
    if (t < 2.0 / 3.0) { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
    return p;
}
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> vec3<f32> {
    if (s <= 0.0) { return vec3(l); }
    var q: f32;
    if (l < 0.5) { q = l * (1.0 + s); } else { q = l + s - l * s; }
    let p = 2.0 * l - q;
    return vec3(hue_ch(p, q, h + 1.0 / 3.0), hue_ch(p, q, h), hue_ch(p, q, h - 1.0 / 3.0));
}

fn posterize(v: f32, n: f32) -> f32 {
    let x = round_half_up(clamp(v, 0.0, 1.0) * 255.0);
    let bin = min(floor(x * n / 256.0), n - 1.0);
    return floor(bin * 255.0 / (n - 1.0)) / 255.0;
}

// compose::adjust::posterize_in at 16 bits: bins of the 16-bit sample, landing on 8-bit levels
// through a 16-bit step. Every product and sum here is a whole number below 2^24, exact in f32;
// 16-bit layers reach the GPU as half floats, though, so a sample within their precision of a
// bin's edge can land in the neighbouring bin (the CPU, which exports, is exact).
fn posterize16(v: f32, n: f32) -> f32 {
    let x = floor(clamp(v, 0.0, 1.0) * 32768.0 + 0.5);
    let bin = min(floor(x * n / 32768.0), n - 1.0);
    let step = floor(bin * 32768.0 / (n - 1.0));
    return floor((step * 255.0 + 16384.0) / 32768.0) / 255.0;
}

// Document pixel being adjusted (for ordered dither).
var<private> adj_px: vec2<i32>;

fn lut_at(i: i32) -> f32 {
    return textureLoad(lut_tex, vec2(i % 4096, i / 4096), 0).r;
}

fn lut3(n: i32, r: i32, g: i32, b: i32) -> vec3<f32> {
    let i = ((b * n + g) * n + r) * 3;
    return vec3(lut_at(i), lut_at(i + 1), lut_at(i + 2));
}

// Grain: compose::adjust::{grain_hash, grain_lattice, grain_value, grain_noise}, integer-exact.
fn grain_hash(x: i32, y: i32, seed: u32) -> u32 {
    var h = (bitcast<u32>(x) * 0x8da6b343u) ^ (bitcast<u32>(y) * 0xd8163841u) ^ (seed * 0xcb1ab31fu);
    h = h ^ (h >> 16u);
    h = h * 0x7feb352du;
    h = h ^ (h >> 15u);
    h = h * 0x846ca68bu;
    return h ^ (h >> 16u);
}

fn grain_lattice(x: i32, y: i32, octave: u32) -> f32 {
    let a = f32(grain_hash(x, y, 2u * octave) >> 8u) / 16777216.0;
    let b = f32(grain_hash(x, y, 2u * octave + 1u) >> 8u) / 16777216.0;
    return a + b - 1.0;
}

fn grain_value(p: vec2<i32>, inv: f32, octave: u32) -> f32 {
    let f = vec2(f32(p.x) * inv, f32(p.y) * inv);
    let i = floor(f);
    let t = f - i;
    let s = t * t * (3.0 - 2.0 * t);
    let ix = i32(i.x);
    let iy = i32(i.y);
    let a = grain_lattice(ix, iy, octave);
    let b = grain_lattice(ix + 1, iy, octave);
    let c = grain_lattice(ix, iy + 1, octave);
    let d = grain_lattice(ix + 1, iy + 1, octave);
    let top = a + (b - a) * s.x;
    let bottom = c + (d - c) * s.x;
    return top + (bottom - top) * s.y;
}

fn grain_noise(p: vec2<i32>, inv_cell: f32, inv_clump: f32, rough: f32) -> f32 {
    let fine = grain_value(p, inv_cell, 0u);
    if (rough <= 0.0) { return fine; }
    let clump = grain_value(p, inv_clump, 1u);
    return (fine + rough * clump) / (1.0 + 0.5 * rough);
}

fn bayer4(p: vec2<i32>) -> f32 {
    var m = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    return (m[(p.y & 3) * 4 + (p.x & 3)] + 0.5) / 16.0 - 0.5;
}

// compose::adjust::lut3d_sample
fn color_lookup(c: vec3<f32>, n: i32, tetra: bool) -> vec3<f32> {
    let m = f32(n - 1);
    let pos = clamp(c, vec3(0.0), vec3(1.0)) * m;
    let i0 = min(vec3<i32>(floor(pos)), vec3(n - 2));
    let f = pos - vec3<f32>(i0);
    let r = i0.x;
    let g = i0.y;
    let b = i0.z;
    if (tetra) {
        let c000 = lut3(n, r, g, b);
        let c111 = lut3(n, r + 1, g + 1, b + 1);
        if (f.x > f.y) {
            if (f.y > f.z) {
                return (1.0 - f.x) * c000 + (f.x - f.y) * lut3(n, r + 1, g, b) + (f.y - f.z) * lut3(n, r + 1, g + 1, b) + f.z * c111;
            } else if (f.x > f.z) {
                return (1.0 - f.x) * c000 + (f.x - f.z) * lut3(n, r + 1, g, b) + (f.z - f.y) * lut3(n, r + 1, g, b + 1) + f.y * c111;
            }
            return (1.0 - f.z) * c000 + (f.z - f.x) * lut3(n, r, g, b + 1) + (f.x - f.y) * lut3(n, r + 1, g, b + 1) + f.y * c111;
        }
        if (f.z > f.y) {
            return (1.0 - f.z) * c000 + (f.z - f.y) * lut3(n, r, g, b + 1) + (f.y - f.x) * lut3(n, r, g + 1, b + 1) + f.x * c111;
        } else if (f.z > f.x) {
            return (1.0 - f.y) * c000 + (f.y - f.z) * lut3(n, r, g + 1, b) + (f.z - f.x) * lut3(n, r, g + 1, b + 1) + f.x * c111;
        }
        return (1.0 - f.y) * c000 + (f.y - f.x) * lut3(n, r, g + 1, b) + (f.x - f.z) * lut3(n, r + 1, g + 1, b) + f.z * c111;
    }
    let c00 = mix(lut3(n, r, g, b), lut3(n, r + 1, g, b), f.x);
    let c10 = mix(lut3(n, r, g + 1, b), lut3(n, r + 1, g + 1, b), f.x);
    let c01 = mix(lut3(n, r, g, b + 1), lut3(n, r + 1, g, b + 1), f.x);
    let c11 = mix(lut3(n, r, g + 1, b + 1), lut3(n, r + 1, g + 1, b + 1), f.x);
    return mix(mix(c00, c10, f.y), mix(c01, c11, f.y), f.z);
}

// One Selective Color range: its CMYK percentages (LUT row 0, 4 per range) weighted by `w`.
fn selective_row(r: i32, w: f32, c: vec3<f32>, relative: bool) -> vec3<f32> {
    let k = lut_at(r * 4 + 3) / 100.0;
    var d = vec3(lut_at(r * 4), lut_at(r * 4 + 1), lut_at(r * 4 + 2)) / 100.0 + k;
    if (relative) {
        d = d * (1.0 - c);
    } else {
        // Absolute: scaled by the room the ink has (adding: 2 × (1 − ink), removing: 2 × ink, capped at 1).
        d = d * select(min(2.0 * (1.0 - c), vec3(1.0)), min(2.0 * c, vec3(1.0)), d > vec3(0.0));
    }
    return select(vec3(0.0), d * w, w > 0.0);
}

// compose::adjust::selective_color (ranges × CMYK percentages in LUT row 0). Written without
// loops: FXC (D3D12) aborts compiling loops with dynamic indexing inside `adjust`'s switch.
fn selective_color(c: vec3<f32>, relative: bool) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    let md = c.r + c.g + c.b - mx - mn;
    var delta = selective_row(0, select(0.0, mx - md, c.r >= mx), c, relative);
    delta += selective_row(1, select(0.0, md - mn, c.b <= mn), c, relative);
    delta += selective_row(2, select(0.0, mx - md, c.g >= mx), c, relative);
    delta += selective_row(3, select(0.0, md - mn, c.r <= mn), c, relative);
    delta += selective_row(4, select(0.0, mx - md, c.b >= mx), c, relative);
    delta += selective_row(5, select(0.0, md - mn, c.g <= mn), c, relative);
    delta += selective_row(6, max((mn - 0.5) * 2.0, 0.0), c, relative);
    delta += selective_row(7, clamp(1.0 - abs(mx - 0.5) - abs(mn - 0.5), 0.0, 1.0), c, relative);
    delta += selective_row(8, max((0.5 - mx) * 2.0, 0.0), c, relative);
    return clamp(c - delta, vec3(0.0), vec3(1.0));
}

// Exposure on one channel (p = exposure scale, offset, gamma, transfer gamma). Per channel, not a
// loop over `c[i]`: FXC aborts on that inside `adjust`'s switch.
fn exposure(v: f32, p: vec4<f32>) -> f32 {
    if ((op.flags & F_HDR) != 0u) {
        let lin = v * p.x + p.y;
        if (p.z == 1.0) { return lin; }
        return sign(lin) * pow(abs(lin), 1.0 / p.z);
    }
    let lin = pow(max(t_decode(v, p.w) * p.x + p.y, 0.0), 1.0 / p.z);
    return clamp(t_encode(lin, p.w), 0.0, 1.0);
}

// Mirrors compose::adjust::levels_float; coefficients are master, R, G, B in LUT row 0.
fn levels_float(record: i32, v: f32) -> f32 {
    let base = record * 5;
    let t = (v - lut_at(base)) / max(lut_at(base + 1) - lut_at(base), 0.000001);
    let mapped = sign(t) * pow(abs(t), 1.0 / lut_at(base + 2));
    return lut_at(base + 3) + mapped * (lut_at(base + 4) - lut_at(base + 3));
}

fn tone_channel(row: i32, v: f32, identity: f32, extrapolate: f32) -> f32 {
    if (identity > 0.5) { return v; }
    // Mirrors compose::adjust::lut_extended: past 0..1 along the end segments' slopes, measured
    // over TONE_SLOPE_SPAN (16) table steps.
    if (extrapolate > 0.5 && abs(v) <= 3.0e38) {
        if (v < 0.0) {
            let a = textureLoad(lut_tex, vec2(0, row), 0).r;
            let b = textureLoad(lut_tex, vec2(16, row), 0).r;
            return a + v * (b - a) * (4095.0 / 16.0);
        }
        if (v > 1.0) {
            let a = textureLoad(lut_tex, vec2(4079, row), 0).r;
            let b = textureLoad(lut_tex, vec2(4095, row), 0).r;
            return b + (v - 1.0) * (b - a) * (4095.0 / 16.0);
        }
    }
    return lut(row, v);
}

fn adjust(c: vec3<f32>) -> vec3<f32> {
    let hdr = (op.flags & F_HDR) != 0u;
    let p0 = op.p0;
    let p1 = op.p1;
    let p2 = op.p2;
    let p3 = op.p3;
    switch op.kind {
        case 1: { return 1.0 - c; }                                            // Invert
        case 2: {                                                              // Threshold (compose::adjust::threshold_white)
            // p0.x = 8-bit level; p0.y = 1: 8-bit levels, 2: 16-bit samples against p0.z, 0: float.
            // Sums of 30 R + 59 G + 11 B over whole samples are exact in f32.
            var white = lum(c) * 255.0 >= p0.x;
            if p0.y > 0.5 {
                let q = select(32768.0, 255.0, p0.y < 1.5);
                let v = floor(clamp(c, vec3(0.0), vec3(1.0)) * q + 0.5);
                let s = 30.0 * v.r + 59.0 * v.g + 11.0 * v.b;
                white = select(s >= 100.0 * p0.z, s > 100.0 * p0.x - 50.0, p0.y < 1.5);
            }
            return vec3(select(0.0, 1.0, white));
        }
        case 3: {                                                              // Posterize (p0.x levels; p0.y = 1: 16-bit)
            if p0.y > 0.5 { return vec3(posterize16(c.r, p0.x), posterize16(c.g, p0.x), posterize16(c.b, p0.x)); }
            return vec3(posterize(c.r, p0.x), posterize(c.g, p0.x), posterize(c.b, p0.x));
        }
        case 4: {                                                              // B/C legacy: brightness before (p0.x) or after (p0.w) contrast around the pivot (p0.z); 32-bit unclipped
            let v = (c + p0.x - p0.z) * p0.y + p0.z + p0.w;
            if (hdr) { return v; }
            return clamp(v, vec3(0.0), vec3(1.0));
        }
        case 6: { return vec3(exposure(c.r, p0), exposure(c.g, p0), exposure(c.b, p0)); }  // Exposure
        case 7: { return vec3(tone_channel(0, c.r, p0.x, p0.w), tone_channel(1, c.g, p0.y, p0.w), tone_channel(2, c.b, p0.z, p0.w)); } // Levels / Curves / modern Brightness/Contrast (compose::adjust::modern_lut)
        case 17: { return vec3(levels_float(0, levels_float(1, c.r)), levels_float(0, levels_float(2, c.g)), levels_float(0, levels_float(3, c.b))); }
        case 8: {                                                              // Hue/Saturation
            let hsl = rgb_to_hsl(c);
            var hh: f32;
            var ss: f32;
            // Range edits (LUT rows indexed by the original hue), in full however dull the colour.
            var dh = 0.0;
            var ds = 0.0;
            var dl = 0.0;
            if (p1.x > 0.5) {
                dh = lut(0, hsl.x);
                ds = lut(1, hsl.x);
                dl = lut(2, hsl.x);
            }
            let sat = clamp(p0.y + ds, -1.0, 1.0);
            let light = clamp(p0.z, -1.0, 1.0);
            if (p0.w > 0.5) {
                // compose::adjust::hue_saturation: Colorize at the lightened / darkened lightness.
                var ll = hsl.z * (1.0 + light);
                if (light > 0.0) { ll = hsl.z + (1.0 - hsl.z) * light; }
                return hsl_to_rgb(rem_euclid(p0.x, 360.0) / 360.0, min(abs(sat), 1.0), ll);
            }
            // Lightness first, then hue and saturation of the result.
            var lc = c * (1.0 + light);
            if (light > 0.0) { lc = c + (1.0 - c) * light; }
            let lh = rgb_to_hsl(lc);
            hh = rem_euclid(lh.x + (p0.x + dh) / 360.0, 1.0);
            var rgb: vec3<f32>;
            if (hdr) {
                // 32-bit: the chroma scaled around the lightness, unclipped, by Photoshop's factor
                // in whole numbers (compose::adjust::hue_saturation_in, hdr_saturation_factor).
                var k: f32;
                if (sat <= 0.0) {
                    k = 1.0 - floor(-sat * 256.0 + 1e-4) / 256.0;
                } else {
                    let steps = min(u32(floor(sat * 254.0 + 1e-4)), 254u);
                    k = f32(min(65280u / (255u - steps), 32767u)) / 256.0;
                }
                let d = (max(max(lc.r, lc.g), lc.b) - min(min(lc.r, lc.g), lc.b)) * k;
                let lo = lh.z - d / 2.0;
                let hi = lh.z + d / 2.0;
                rgb = vec3(hue_ch(lo, hi, hh + 1.0 / 3.0), hue_ch(lo, hi, hh), hue_ch(lo, hi, hh - 1.0 / 3.0));
            } else {
                // Raising saturation divides by 1 - s; lowering it multiplies by 1 + s.
                if (sat > 0.0) {
                    ss = clamp(lh.y / max(1.0 - sat, 1.0 / 512.0), 0.0, 1.0);
                } else {
                    ss = clamp(lh.y * (1.0 + sat), 0.0, 1.0);
                }
                rgb = hsl_to_rgb(hh, ss, lh.z);
            }
            // compose::adjust::range_lightness: towards the brightest channel when raised, the darkest when lowered.
            let rl = clamp(dl, -1.0, 1.0);
            if (rl > 0.0) {
                rgb = rgb + (vec3(max(rgb.r, max(rgb.g, rgb.b))) - rgb) * rl;
            } else if (rl < 0.0) {
                rgb = rgb + (vec3(min(rgb.r, min(rgb.g, rgb.b))) - rgb) * -rl;
            }
            return rgb;
        }
        case 9: {                                                              // Vibrance
            // compose::adjust::vibrance_px: linear light (transfer p0.z), Vibrance (p0.x, boost
            // fit p1, p2.xyz) then Saturation (p0.y) towards 0.288 R + 0.712 G; p0.w the ceiling.
            var l = vec3(t_decode(c.r, p0.z), t_decode(c.g, p0.z), t_decode(c.b, p0.z));
            if (p0.x != 0.0) { l = vibrance_lin(l, p0.x, p1, p2.xyz); }
            if (p0.y != 0.0) {
                let g = 0.288 * l.r + 0.712 * l.g;
                l = clamp(vec3(g) + (1.0 + p0.y) * (l - vec3(g)), vec3(0.0), vec3(p0.w));
            }
            l = clamp(l, vec3(0.0), vec3(p0.w));
            return vec3(t_encode(l.r, p0.z), t_encode(l.g, p0.z), t_encode(l.b, p0.z));
        }
        case 10: {                                                             // Channel mixer (32-bit unclipped)
            let lo = select(0.0, -F32_MAX, hdr);
            let hi = select(1.0, F32_MAX, hdr);
            let r = clamp(dot(p0.xyz, c) + p0.w, lo, hi);
            if (p3.x > 0.5) { return vec3(r); }
            return vec3(r, clamp(dot(p1.xyz, c) + p1.w, lo, hi), clamp(dot(p2.xyz, c) + p2.w, lo, hi));
        }
        case 11: {                                                             // Photo filter
            // compose::adjust::photo_filter_matrix (rows p0..p2) in linear light, then SetLum.
            // 32-bit samples are linear already and stay unclipped.
            if (hdr) { return vec3(dot(p0.xyz, c), dot(p1.xyz, c), dot(p2.xyz, c)); }
            let g = p3.y;
            let lin = vec3(t_decode(c.r, g), t_decode(c.g, g), t_decode(c.b, g));
            var f = vec3(t_encode(dot(p0.xyz, lin), g), t_encode(dot(p1.xyz, lin), g), t_encode(dot(p2.xyz, lin), g));
            if (p3.x > 0.5) { f = set_lum(f, lum(c), 1.0); }
            return clamp(f, vec3(0.0), vec3(1.0));
        }
        case 12: {                                                             // Black & White
            // compose::adjust::black_white_gray: grey + secondary + primary parts, weighted.
            var w = array<f32, 6>(p0.x, p0.y, p0.z, p0.w, p1.x, p1.y);
            let mx = max(c.r, max(c.g, c.b));
            let mn = min(c.r, min(c.g, c.b));
            let mid = c.r + c.g + c.b - mx - mn;
            var primary = 4;
            if (c.r >= c.g && c.r >= c.b) { primary = 0; } else if (c.g >= c.b) { primary = 2; }
            var secondary = 5;
            if (c.b <= c.r && c.b <= c.g) { secondary = 1; } else if (c.r <= c.g) { secondary = 3; }
            // 32-bit: superwhites stay, up to Photoshop's 16
            let g = clamp(mn + (mid - mn) * w[secondary] / 100.0 + (mx - mid) * w[primary] / 100.0, 0.0, select(1.0, 16.0, hdr));
            if (p1.z > 0.5) {
                if (hdr) { return set_lum(p2.rgb, g, F32_MAX); }                // 32-bit: nothing clips at 1
                return clamp(set_lum(p2.rgb, g, 1.0), vec3(0.0), vec3(1.0));   // Color blend of the tint
            }
            return vec3(g);
        }
        case 13: {                                                             // Gradient map (driven by the W3C luminosity)
            var t = lum(c);
            if (p0.x > 0.5) { t = 1.0 - t; }
            var o = vec3(glut(0, t), glut(1, t), glut(2, t));
            if (p0.y > 0.5) { o = clamp(o + bayer4(adj_px) / 255.0, vec3(0.0), vec3(1.0)); }
            return o;
        }
        case 15: { return selective_color(c, p0.x > 0.5); }                       // Selective color
        case 16: {                                                             // Color lookup (3D LUT)
            var o = color_lookup(c, i32(p0.x), p0.y > 0.5);
            if (p0.z > 0.5) { o = clamp(o + bayer4(adj_px) / 255.0, vec3(0.0), vec3(1.0)); }
            return o;
        }
        case 18: {                                                             // Grain (compose::adjust::grain_px)
            let l = clamp(0.3 * c.r + 0.59 * c.g + 0.11 * c.b, 0.0, 1.0);
            let weight = 1.0 / 3.0 + 2.0 / 3.0 * 4.0 * l * (1.0 - l);
            let d = p0.x * weight * grain_noise(adj_px, p0.y, p0.z, p0.w);
            if (hdr) { return max(c + d, vec3(0.0)); }
            return clamp(c + d, vec3(0.0), vec3(1.0));
        }
        default: { return c; }
    }
}

// ---- fills ----------------------------------------------------------------------------------

fn gradient_t(d: vec2<i32>) -> f32 {
    // p0 = (angle°, scale, reverse, style), p1 = frame (x0, y0, w, h)
    let w = max(op.p1.z, 1.0);
    let h = max(op.p1.w, 1.0);
    // p2.xy: centre offset as a fraction of the bounds (gradient overlays; 0 for fills).
    let cx = op.p1.x + w / 2.0 + op.p2.x * w;
    let cy = op.p1.y + h / 2.0 + op.p2.y * h;
    let a = radians(op.p0.x);
    let s = sin(a);
    let c = cos(a);
    let dx = f32(d.x) + 0.5 - cx;
    let dy = f32(d.y) + 0.5 - cy;
    let along = dx * c - dy * s;
    let across = dx * s + dy * c;
    let len = max(sqrt((c * w) * (c * w) + (s * h) * (s * h)), 1.0) * max(op.p0.y, 1e-3);
    // effects::gradient_t: Linear / Reflected span the bounds' chord along the angle.
    let chord = max(min(w / max(abs(c), 1e-6), h / max(abs(s), 1e-6)), 1.0) * max(op.p0.y, 1e-3);
    // Linear / Reflected sample the pixel's top-left corner (effects::gradient_t).
    let corner = 0.5 * (c - s);
    var t: f32;
    switch i32(op.p0.w) {
        case 1: { t = sqrt(dx * dx + dy * dy) / (len / 2.0); }                  // Radial
        case 2: { t = rem_euclid((a - atan2(-dy, dx)) / 6.28318530718, 1.0); }   // Angle
        case 3: { t = abs((along - corner) / (chord / 2.0)); }                  // Reflected
        case 4: { t = (abs(along) + abs(across)) / (len / 2.0); }               // Diamond
        default: { t = (along - corner) / chord + 0.5; }                        // Linear
    }
    t = clamp(t, 0.0, 1.0);
    if (op.p0.z > 0.5) { t = 1.0 - t; }
    return t;
}

// photocraft_color::dither_noise: the gradient dither's position hash, in [0, 1).
fn dither_noise(d: vec2<i32>) -> f32 {
    var h = (bitcast<u32>(d.x) * 0x9E3779B1u) ^ (bitcast<u32>(d.y) * 0x85EBCA77u);
    h = h ^ (h >> 15u);
    h = h * 0x2C1B3C6Du;
    h = h ^ (h >> 12u);
    return f32(h & 0xFFFFu) / 65535.0;
}

fn layer_texel(d: vec2<i32>) -> vec4<f32> {
    if ((op.flags & F_GRADIENT) != 0u) {
        let t = gradient_t(d);
        var c = vec4(glut(0, t), glut(1, t), glut(2, t), glut(3, t));
        // p2.w: dither (gradient fills), rounded to p2.z levels on integer documents.
        if (op.p2.w > 0.5) {
            var rgb = clamp(c.rgb + (dither_noise(d) - 0.5) / 255.0, vec3(0.0), vec3(1.0));
            if (op.p2.z > 0.0) { rgb = floor(rgb * op.p2.z + 0.5) / op.p2.z; }
            c = vec4(rgb, c.a);
        }
        return c;
    }
    if ((op.flags & F_TEX) != 0u) {
        let q = d - op.tex_origin;
        if (inside(q, op.tex_size)) {
            let t = textureLoad(layer_tex, q, 0);
            if ((op.flags & F_ALPHA_ONLY) != 0u) {
                return vec4<f32>(op.color.rgb, op.color.a * t.r);
            }
            return t;
        }
    }
    if ((op.flags & F_ALPHA_ONLY) != 0u) {
        return vec4<f32>(op.color.rgb, 0.0);
    }
    return op.color;
}

// ---- passes ---------------------------------------------------------------------------------

// A layer's own pixels (raster / fill), times its mask.
@fragment
fn fs_content(in: VOut) -> @location(0) vec4<f32> {
    let d = doc_px(local(in.pos));
    var c = layer_texel(d);
    c.a = c.a * mask_value(d);
    return c;
}

// Multiply alpha of A by the mask (isolated group content).
@fragment
fn fs_mask(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    var c = textureLoad(tex_a, p, 0);
    let m = mask_value(doc_px(p));
    c.a = c.a * m;
    return c;
}

// blend_into(backdrop = b, src = s, mode, opacity) at chunk pixel p, including Dissolve.
fn blend_px(p: vec2<i32>, b: vec4<f32>, src: vec4<f32>) -> vec4<f32> {
    var s = src;
    if (s.a <= 0.0) { return b; }
    if (op.mode == M_DISSOLVE) {
        s.a = select(0.0, 1.0, dissolve_noise(doc_px(p)) < s.a * op.opacity * op.fill);
        return composite(M_NORMAL, b, s, 1.0);
    }
    return composite_fill(op.mode, b, s, op.opacity, op.fill, (op.flags & F_TEXT_GAMMA) != 0u);
}

// blend_into(backdrop = A, src = B, mode, opacity), including Dissolve.
@fragment
fn fs_blend(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    return blend_px(p, textureLoad(tex_a, p, 0), textureLoad(tex_b, p, 0));
}

// fs_content then fs_blend in one pass: the layer's own pixels (times its mask) blended straight
// onto A, without writing them to a chunk texture and reading them back.
@fragment
fn fs_layerblend(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    var s = layer_texel(d);
    s.a = s.a * mask_value(d);
    return blend_px(p, textureLoad(tex_a, p, 0), s);
}

// The pixel at document pixel d of an extra layer of fs_layerbatch: an unmasked plain layer whose
// pixels are in texture `t` (0: tex_b, 1: tex_c, 2: map_tex). Three vec4 of the record describe
// it: geo = (texture origin x, y, size w, h), color = its colour outside the texture,
// prm = (opacity, fill, mode, 1 when it has a texture), all whole numbers stored as floats.
fn batch_texel(t: i32, d: vec2<i32>, geo: vec4<f32>, color: vec4<f32>, prm: vec4<f32>) -> vec4<f32> {
    let q = d - vec2<i32>(geo.xy);
    if (prm.w > 0.5 && inside(q, vec2<i32>(geo.zw))) {
        if (t == 0) {
            return textureLoad(tex_b, q, 0);
        } else if (t == 1) {
            return textureLoad(tex_c, q, 0);
        }
        return textureLoad(map_tex, q, 0);
    }
    return color;
}

// One extra layer of fs_layerbatch (see batch_texel) blended onto b at document pixel d.
fn batch_layer(t: i32, d: vec2<i32>, b: vec4<f32>, geo: vec4<f32>, color: vec4<f32>, prm: vec4<f32>) -> vec4<f32> {
    let s = batch_texel(t, d, geo, color, prm);
    if (s.a <= 0.0) { return b; }
    return composite_fill(i32(prm.z), b, s, prm.x, prm.y, false);
}

// batch_layer of a Normal layer outside Lab documents.
fn batch_layer_normal(t: i32, d: vec2<i32>, b: vec4<f32>, geo: vec4<f32>, color: vec4<f32>, prm: vec4<f32>) -> vec4<f32> {
    let s = batch_texel(t, d, geo, color, prm);
    if (s.a <= 0.0) { return b; }
    return composite_normal_fill(b, s, prm.x, prm.y);
}

// fs_layerblend of this pass's layer, then `op.kind` (at most 3) more plain layers: consecutive
// LayerBlend passes the executor draws as one, reading and writing the chunk once for all of them.
@fragment
fn fs_layerbatch(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    var s = layer_texel(d);
    s.a = s.a * mask_value(d);
    var b = blend_px(p, textureLoad(tex_a, p, 0), s);
    if (op.kind >= 1) { b = batch_layer(0, d, b, op.p0, op.p1, op.p2); }
    if (op.kind >= 2) { b = batch_layer(1, d, b, op.p3, op.q0, op.q1); }
    if (op.kind >= 3) { b = batch_layer(2, d, b, op.q2, op.q3, op.q4); }
    return b;
}

// fs_layerbatch for a run of Normal layers without text gamma, outside Lab documents.
@fragment
fn fs_layerbatch_normal(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    var s = layer_texel(d);
    s.a = s.a * mask_value(d);
    var b = textureLoad(tex_a, p, 0);
    if (s.a > 0.0) { b = composite_normal_fill(b, s, op.opacity, op.fill); }
    if (op.kind >= 1) { b = batch_layer_normal(0, d, b, op.p0, op.p1, op.p2); }
    if (op.kind >= 2) { b = batch_layer_normal(1, d, b, op.p3, op.q0, op.q1); }
    if (op.kind >= 3) { b = batch_layer_normal(2, d, b, op.q2, op.q3, op.q4); }
    return b;
}

// composite_atop(base = A, src = B): blend as if the base were opaque, keep its alpha.
@fragment
fn fs_atop(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let base = textureLoad(tex_a, p, 0);
    if (base.a <= 0.0) { return base; }
    let s = textureLoad(tex_b, p, 0);
    if (op.mode == M_DISSOLVE) {
        return select(base, vec4(s.rgb, base.a), dissolve_noise(doc_px(p)) < s.a * op.opacity);
    }
    let r = composite_g(op.mode, vec4(base.rgb, 1.0), s, op.opacity, (op.flags & F_TEXT_GAMMA) != 0u);
    return vec4(r.rgb, base.a);
}

// Adjustment applied to A (transparent pixels untouched).
@fragment
fn fs_adjust(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let c = textureLoad(tex_a, p, 0);
    if (c.a <= 0.0) { return c; }
    adj_px = doc_px(p);
    return vec4(adjust(c.rgb), c.a);
}

// Mix an adjusted result B back over the original A with blend mode, opacity and mask.
// Both ordinary and clipped adjustments use this pass, retaining the original alpha.
@fragment
fn fs_adjmix(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let b = textureLoad(tex_a, p, 0);
    let k = op.opacity * mask_value(doc_px(p));
    if (k <= 0.0) { return b; }
    let a = textureLoad(tex_b, p, 0);
    if (op.mode == M_DISSOLVE) {
        return select(b, vec4(a.rgb, b.a), dissolve_noise(doc_px(p)) < k);
    }
    // Fill below 100% in one of the special eight (compose::blend_back, psblend::blend_rgb_fill):
    // the result pulled toward the mode's neutral colour; Hard Mix (cb - f(1 - cs)) / (1 - f).
    let f = clamp(op.fill, 0.0, 1.0);
    let special = f < 1.0 && fill_is_special(op.mode);
    var cs = a.rgb;
    if (special) {
        var neutral = 0.0;
        if (op.mode == 5 || op.mode == 6) { neutral = 1.0; }
        if (op.mode == 16 || op.mode == 17) { neutral = 0.5; }
        cs = vec3(neutral) + (a.rgb - vec3(neutral)) * f;
    }
    var bl = blend_rgb(op.mode, b.rgb, cs);
    if (special && op.mode == 19) { bl = clamp((b.rgb - f * (vec3(1.0) - a.rgb)) / (1.0 - f), vec3(0.0), vec3(1.0)); }
    // Keep bounded adjustment results exact at full coverage over HDR backdrops.
    return vec4(b.rgb * (1.0 - k) + bl * k, b.a);
}

// Pass-through group coverage mixes premultiplied colour, then returns straight alpha.
@fragment
fn fs_lerp(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let a = textureLoad(tex_a, p, 0);
    let b = textureLoad(tex_b, p, 0);
    if ((op.flags & F_QUANT) != 0u) {
        return floor(a * op.p0.x + 0.5) / op.p0.x;
    }
    if ((op.flags & F_CHANNELS) != 0u) {
        return a + (b - a) * op.p0;
    }
    if ((op.flags & F_ADD_DIFF) != 0u) {
        // compose: pass-through group + (with clipped − without), premultiplied.
        let c = textureLoad(tex_c, p, 0);
        var pm = vec4(a.rgb * a.a, a.a) + vec4(b.rgb * b.a, b.a) - vec4(c.rgb * c.a, c.a);
        let al = clamp(pm.a, 0.0, 1.0);
        if (al <= 0.0) { return vec4(0.0); }
        return vec4(clamp(pm.rgb / al, vec3(0.0), vec3(1.0)), al);
    }
    if ((op.flags & F_BLEND_IF) != 0u) {
        // compose::apply_blend_if: "This Layer" is C (the layer's own content with its masks, or an
        // adjustment's result before Opacity, #9542), B when p4.y is set; "Underlying Layer" is A.
        var this_px = b;
        if (op.p4.y < 0.5) {
            this_px = textureLoad(tex_c, p, 0);
        }
        let k = blend_if_weight(this_px, a);
        if (k >= 1.0) {
            return b;
        }
        let alpha = a.a + (b.a - a.a) * k;
        if (alpha <= 0.0) { return vec4(0.0); }
        return vec4(clamp((a.rgb * a.a + (b.rgb * b.a - a.rgb * a.a) * k) / alpha, vec3(0.0), vec3(1.0)), alpha);
    }
    let k = op.opacity * mask_value(doc_px(p));
    let wa = a.a * (1.0 - k);
    let wb = b.a * k;
    let alpha = wa + wb;
    if (alpha <= 0.0) { return vec4(0.0); }
    return vec4((a.rgb * wa + b.rgb * wb) / alpha, alpha);
}

// ---- Blend If (photocraft_doc::BlendRange, compose::blend_if_weight) ---------------------------

// 0 at or below `lo`, 1 at or above `hi`; a hard step at `lo` when unsplit.
fn bi_ramp(lo: f32, hi: f32, x: f32) -> f32 {
    if (hi <= lo) {
        return select(0.0, 1.0, x >= lo);
    }
    return clamp((x - lo) / (hi - lo), 0.0, 1.0);
}

// How much of value `v` (0..255) shows through range `e` (0 = Gray, then the channels) on side
// `s` (0 = this layer, 1 = underlying). The ranges are packed by `plan::blend_if_params`.
fn bi_weight(e: u32, s: u32, v: f32) -> f32 {
    var f = array<vec4<f32>, 4>(op.p0, op.p1, op.p2, op.p3);
    let i = (e * 2u + s) * 2u;
    let black = f[i / 4u][i % 4u];
    let white = f[(i + 1u) / 4u][(i + 1u) % 4u];
    let b_lo = floor(black / 256.0);
    let b_hi = black - b_lo * 256.0;
    let w_lo = floor(white / 256.0);
    let w_hi = white - w_lo * 256.0;
    return bi_ramp(b_lo, b_hi, v) * bi_ramp(255.0 - w_hi, 255.0 - w_lo, 255.0 - v);
}

// The product of every range over the layer's own colour and the colour beneath it (a side
// without content, alpha 0, doesn't count). `p4.x` marks a one-channel document.
fn blend_if_weight(this_px: vec4<f32>, under: vec4<f32>) -> f32 {
    var k = 1.0;
    for (var s = 0u; s < 2u; s = s + 1u) {
        let px = select(this_px, under, s == 1u);
        if (px.a <= 0.0) {
            continue;
        }
        // compose::blend_if_level: a value on a level's 16-bit step (Photoshop's 0..32768,
        // round(c × 32768 / 255)) is that level, as Photoshop compares Blend If (#9521); every
        // 8-bit level is on its own step, a few millionths of GPU drift included.
        let x = clamp(px.rgb, vec3(0.0), vec3(1.0));
        let raw = x * 255.0;
        let level = round(raw);
        let v = select(raw, level, round(x * 32768.0) == round(level * 32768.0 / 255.0));
        if (op.p4.x > 0.5) {
            k = k * bi_weight(0u, s, v.r) * bi_weight(1u, s, v.r);
        } else {
            // compose::blend_if_gray: (30 R + 59 G + 11 B) / 100, rounded half down on whole levels.
            let sum = 30.0 * v.r + 59.0 * v.g + 11.0 * v.b;
            let gray = select(sum / 100.0, floor((sum + 49.0) / 100.0), all(v == round(v)));
            k = k * bi_weight(0u, s, gray) * bi_weight(1u, s, v.r) * bi_weight(2u, s, v.g) * bi_weight(3u, s, v.b);
        }
        if (k <= 0.0) {
            return 0.0;
        }
    }
    return k;
}

// ---- layer effects (compose::effects::composite_with_effects) -------------------------------

const INSIDE_EPS: f32 = 0.5 / 255.0;

// Effect map value at document pixel `d` (`outside` beyond the map's region, like
// `FxMaps::crop`).
fn map_value(d: vec2<i32>, outside: f32) -> f32 {
    let q = d - op.map_origin;
    if (inside(q, op.map_size)) {
        return textureLoad(map_tex, q, 0).r;
    }
    return outside;
}

fn wrap(i: i32, n: i32) -> i32 {
    return ((i % n) + n) % n;
}

// One bilinear, wrapping, premultiplied tap at tile coordinates (u, v) (Tile::sample_premul).
fn pattern_tap(u0: f32, v0: f32) -> vec4<f32> {
    let u = u0 - 0.5;
    let v = v0 - 0.5;
    let x0 = floor(u);
    let y0 = floor(v);
    let fx = u - x0;
    let fy = v - y0;
    let tw = i32(op.p4.y);
    let th = i32(op.p4.z);
    let ix = i32(x0);
    let iy = i32(y0);
    var acc = vec4(0.0);
    let wy = array<f32, 2>(1.0 - fy, fy);
    let wx = array<f32, 2>(1.0 - fx, fx);
    for (var j = 0; j < 2; j++) {
        if (wy[j] == 0.0) { continue; }
        for (var i = 0; i < 2; i++) {
            if (wx[i] == 0.0) { continue; }
            acc += textureLoad(pat_tex, vec2(wrap(ix + i, tw), wrap(iy + j, th)), 0) * (wx[i] * wy[j]);
        }
    }
    return acc;
}

// compose::pattern::Tile::sample_area through Placement::map. p3 = (origin, cos, sin),
// p4 = (1 / scale, tile w, tile h); `pat_tex` holds premultiplied RGBA. Below 100 % a pixel
// averages n x n taps over its footprint (n = ceil(1 / scale), at most 8), like the CPU.
fn pattern_sample(d: vec2<i32>) -> vec4<f32> {
    var n = 1;
    if (op.p4.x > 1.0) { n = i32(min(ceil(op.p4.x), 8.0)); }
    let c = op.p3.z;
    let s = op.p3.w;
    var acc = vec4(0.0);
    for (var j = 0; j < n; j++) {
        for (var i = 0; i < n; i++) {
            let ox = (f32(i) + 0.5) / f32(n) - 0.5;
            let oy = (f32(j) + 0.5) / f32(n) - 0.5;
            let dx = f32(d.x) + 0.5 + ox - op.p3.x;
            let dy = f32(d.y) + 0.5 + oy - op.p3.y;
            acc += pattern_tap((dx * c - dy * s) * op.p4.x, (dx * s + dy * c) * op.p4.x);
        }
    }
    acc = acc / f32(n * n);
    if (acc.a <= 0.0) { return vec4(0.0); }
    return vec4(acc.rgb / acc.a, min(acc.a, 1.0));
}

// Effect paint colour at `d`: p2.z = 0 solid (`color`), 1 gradient (stops in `lut_tex`),
// 2 pattern (4, a glow's gradient, is resolved in `fs_fxpaint`).
fn fx_color(d: vec2<i32>) -> vec4<f32> {
    let kind = i32(op.p2.z);
    if (kind == 1) {
        let t = gradient_t(d);
        return vec4(glut(0, t), glut(1, t), glut(2, t), glut(3, t));
    }
    if (kind == 2) {
        return pattern_sample(d);
    }
    return op.color;
}

// effects::paint: blend an effect's colour `s` (alpha = colour alpha × coverage × opacity) into
// `dst` at document pixel `d`. Dissolve takes the effect fully or not at all (effects::dissolves_in).
fn fx_composite(d: vec2<i32>, dst: vec4<f32>, s: vec4<f32>) -> vec4<f32> {
    if (op.mode == M_DISSOLVE) {
        if (dissolve_noise(d) < s.a) { return composite(M_NORMAL, dst, vec4(s.rgb, 1.0), 1.0); }
        return dst;
    }
    return composite(op.mode, dst, s, 1.0);
}

// Effect chain steps (`kind`): 0 A at `opacity` × alpha; 1 an opaque copy of A (a clipping base
// for clipped layers' effects); 2 A's colour with alpha `opacity` inside B's shape (the layer
// before its interior effects); 3 A with its alpha × B's alpha (the shape's own alpha); 4 the
// vector stroke C over A, relative to the shape B, at `opacity`; 5 A's colour with alpha
// `opacity` × A's alpha relative to B's (the layer within a filled shape's outline); 6 the
// outside-stroke coverage seed (0, A's alpha); 7 A with alpha joined with the effect shape (map).
@fragment
fn fs_fxinit(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let c = textureLoad(tex_a, p, 0);
    switch op.kind {
        case 1: { return vec4(c.rgb, 1.0); }
        case 2: { return vec4(c.rgb, select(0.0, op.opacity, c.a > INSIDE_EPS)); }
        case 3: { return vec4(c.rgb, c.a * min(textureLoad(tex_b, p, 0).a, 1.0)); }
        case 4: {
            let a = textureLoad(tex_b, p, 0).a;
            let s = textureLoad(tex_c, p, 0);
            if (s.a <= 0.0 || a <= INSIDE_EPS) { return c; }
            return fx_composite(doc_px(p), c, vec4(s.rgb, op.opacity * min(s.a / a, 1.0)));
        }
        case 5: {
            let a = textureLoad(tex_b, p, 0).a;
            if (a <= INSIDE_EPS) { return vec4(c.rgb, 0.0); }
            return vec4(c.rgb, op.opacity * min(c.a / a, 1.0));
        }
        case 6: { return vec4(0.0, c.a, 0.0, 0.0); }
        case 7: { return vec4(c.rgb, max(c.a, map_value(doc_px(p), 0.0))); }
        default: { return vec4(c.rgb, c.a * op.opacity); }
    }
}

// effects::outline_share: an outside stroke's share of an edge pixel the outline covers `cov` of,
// beneath a layer of alpha `l` (disjoint areas).
fn outline_share(cov: f32, l: f32) -> f32 {
    let outside = max(1.0 - clamp(cov, 0.0, 1.0), 0.0);
    if (outside <= 1e-6) { return 0.0; }
    let rest = 1.0 - clamp(l, 0.0, 1.0);
    if (rest <= 1e-6) { return 1.0; }
    return min(outside / rest, 1.0);
}

// effects::paint: composite `colour × coverage × opacity` into A. B is the layer (its alpha `a`
// is the effect shape). Coverage `kind`: 0 the effect map, 1 full; then F_KNOCKOUT m × (1 − a k)
// (k = `p4.w`),
// F_GATE inside ? m : 0, F_REL inside ? min(m / a, 1) : 0, F_STROKE_OUT inside ? (vector ? 0 : 1)
// : m. F_REPLACE: the paint replaces A by the coverage instead of blending over it.
@fragment
fn fs_fxpaint(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    let dst = textureLoad(tex_a, p, 0);
    let a = textureLoad(tex_b, p, 0).a;
    let inside_shape = a > INSIDE_EPS;
    var m = 1.0;
    if (op.kind == 0) { m = map_value(d, op.p2.w); }
    if ((op.flags & F_KNOCKOUT) != 0u) { m = m * (1.0 - a * op.p4.w); }
    if ((op.flags & F_GATE) != 0u && !inside_shape) { m = 0.0; }
    if ((op.flags & F_REL) != 0u) {
        if (inside_shape) { m = min(m / a, 1.0); } else { m = 0.0; }
    }
    if ((op.flags & F_STROKE_OUT) != 0u && inside_shape) {
        m = select(1.0, 0.0, (op.flags & F_VECTOR) != 0u);
    }
    if (i32(op.p2.z) == 4) {
        // effects::paint_glow: the gradient at 1 - strength, opaque from strength 1 / gain (p0.x).
        let k = min(m * op.p0.x, 1.0) * op.opacity;
        if (k <= 0.0) { return dst; }
        let t = 1.0 - clamp(m, 0.0, 1.0);
        return fx_composite(d, dst, vec4(glut(0, t), glut(1, t), glut(2, t), glut(3, t) * k));
    }
    let k = m * op.opacity;
    if (k <= 0.0) { return dst; }
    let c = fx_color(d);
    if ((op.flags & F_REPLACE) != 0u) {
        // effects.rs: a Normal inside stroke knocks the layer out by its coverage and adds the
        // stroke (`layer × (1 − coverage) + stroke × opacity × coverage`, premultiplied), also on
        // Lab documents (no CIELAB mix).
        let sa = c.a * k;
        if (sa <= 0.0) { return dst; }
        let kept = dst.a * (1.0 - clamp(m, 0.0, 1.0));
        let ao = kept + sa;
        return vec4((dst.rgb * kept + c.rgb * sa) / ao, min(ao, 1.0));
    }
    return fx_composite(d, dst, vec4(c.rgb, c.a * k));
}

// Outside strokes (A = the exterior result before them, B = the layer, C = coverage so far in
// `.r` and, along a filled shape's outline (F_OUTLINE), the layer's alpha in `.g`, D
// (`layer_tex`) = accumulated premultiplied colour). Each stroke takes its band × opacity not yet
// covered above it; `kind` 0 accumulates that share of the stroke blended over A at full
// coverage, `kind` 1 the coverage.
@fragment
fn fs_fxstroke(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    let a = textureLoad(tex_b, p, 0).a;
    let outline = (op.flags & F_OUTLINE) != 0u;
    let first = (op.flags & F_FIRST) != 0u;
    var cover = 0.0;
    var lay_a = 0.0;
    let vector = (op.flags & F_VECTOR) != 0u;
    if (!first || outline || !vector) {
        let cv = textureLoad(tex_c, p, 0);
        cover = cv.r;
        lay_a = cv.g;
    }
    var k = map_value(d, 0.0);
    if (outline) {
        k = k * outline_share(a, lay_a);
    } else if (a > INSIDE_EPS) {
        // Pixel layers: the stroke shows beneath only through the part the shape leaves
        // (`effects.rs`): (1 - a) / (1 - layer alpha), none beneath a fully covered pixel.
        if (vector) {
            k = 0.0;
        } else {
            k = k * outline_share(a, lay_a);
        }
    }
    var cov = k * op.opacity;
    if (op.mode == M_DISSOLVE) {
        // effects.rs: a Dissolve stroke covers each pixel fully or not at all.
        cov = select(0.0, 1.0, cov > 0.0 && dissolve_noise(d) < cov);
    }
    let share = cov * (1.0 - cover);
    if (op.kind == 1) { return vec4(cover + share, lay_a, 0.0, 0.0); }
    var acc = vec4(0.0);
    if (!first) { acc = textureLoad(layer_tex, p, 0); }
    if (share > 0.0) {
        let base = textureLoad(tex_a, p, 0);
        var bl = base;
        if (i32(op.p2.z) != 3) {
            let c = fx_color(d);
            bl = composite(op.mode, base, vec4(c.rgb, c.a), 1.0);
        }
        acc += share * vec4(bl.rgb * bl.a, bl.a);
    }
    return acc;
}

// Resolve outside strokes: A = exterior result, B = accumulated colour, C = coverage.
@fragment
fn fs_fxstrokeend(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let w = textureLoad(tex_a, p, 0);
    let cover = textureLoad(tex_c, p, 0).r;
    if (cover <= 0.0) { return w; }
    let acc = textureLoad(tex_b, p, 0);
    let k = 1.0 - min(cover, 1.0);
    let alpha = w.a * k + acc.a;
    if (alpha <= 0.0) { return w; }
    return vec4((w.rgb * w.a * k + acc.rgb) / alpha, min(alpha, 1.0));
}

fn mix_premul(a: vec4<f32>, b: vec4<f32>, k: f32) -> vec4<f32> {
    let alpha = a.a + (b.a - a.a) * k;
    if (alpha <= 0.0) { return vec4(0.0); }
    return vec4((a.rgb * a.a + (b.rgb * b.a - a.rgb * a.a) * k) / alpha, alpha);
}

// The layer with its interior effects (B) over the exterior result (A) in the layer's mode, then
// layer opacity against the backdrop C. F_ATOP: C is a clipping base: effects were painted over
// it as if opaque and the base keeps its alpha.
@fragment
fn fs_fxmerge(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    var w = textureLoad(tex_a, p, 0);
    var l = textureLoad(tex_b, p, 0);
    let c = textureLoad(tex_c, p, 0);
    if ((op.flags & F_LAYER_SHAPE) != 0u) {
        // fs_fxinit INIT_INSIDE then INIT_ALPHA, on the shape in B.
        l = vec4(l.rgb, select(0.0, op.p0.x, l.a > INSIDE_EPS) * min(l.a, 1.0));
    }
    if (l.a > 0.0 && (op.flags & F_NO_LAYER) == 0u) { w = composite_g(op.mode, w, l, 1.0, (op.flags & F_TEXT_GAMMA) != 0u); }
    let atop = (op.flags & F_ATOP) != 0u;
    var before = c;
    if (atop) { before = vec4(c.rgb, 1.0); }
    var o: vec4<f32>;
    if (op.mode == M_DISSOLVE) {
        // Match the CPU effects compositor: opacity gates the completed stack, not
        // its individual colours or alpha. Use document coordinates across chunks.
        o = select(before, w, dissolve_noise(doc_px(p)) < op.opacity);
    } else {
        o = mix_premul(before, w, op.opacity);
    }
    if (atop) {
        if (c.a > 0.0) { return vec4(o.rgb, c.a); }
        return c;
    }
    return o;
}

// ---- effect maps (compose::effects::build_maps) ----------------------------------------------
//
// Targets cover the effect region (`chunk` = region origin and size); reads outside it return 0,
// like `Map::get`. Each kernel mirrors one step of the CPU map builders. The shape and its
// distance fields come from the CPU (`compose::layer_shape`, `compose::effects::distance_field`).

fn ra(p: vec2<i32>) -> f32 {
    if (inside(p, chunk.size)) { return textureLoad(tex_a, p, 0).r; }
    return 0.0;
}
fn mout(v: f32) -> vec4<f32> { return vec4(v, 0.0, 0.0, 1.0); }

// Map::shifted by whole pixels: p0 = (dx, dy, outside, invert (1 - a before shifting)).
@fragment
fn fs_mshift(in: VOut) -> @location(0) vec4<f32> {
    let s = local(in.pos) - vec2<i32>(i32(op.p0.x), i32(op.p0.y));
    if (!inside(s, chunk.size)) { return mout(op.p0.z); }
    var v = textureLoad(tex_a, s, 0).r;
    if (op.p0.w > 0.5) { v = 1.0 - v; }
    return mout(v);
}

// effects::dilate: inside (distance < 0) min(A + r, 1), else max(A, clamp(r + 0.5 - dist_outside));
// B = distances, p0.x = r.
@fragment
fn fs_mdilate(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let a = textureLoad(tex_a, p, 0).r;
    let d = textureLoad(tex_b, p, 0).r;
    if (d < 0.0) { return mout(min(a + op.p0.x, 1.0)); }
    return mout(max(a, clamp(op.p0.x + 0.5 - d, 0.0, 1.0)));
}

// effects::blur, one separable pass: p0 = (vertical, radius); weights in LUT row 0; zero outside
// the region.
@fragment
fn fs_mblur(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let r = i32(op.p0.y);
    var step = vec2(1, 0);
    var n = chunk.size.x;
    var c = p.x;
    if (op.p0.x > 0.5) {
        step = vec2(0, 1);
        n = chunk.size.y;
        c = p.y;
    }
    var acc = 0.0;
    for (var k = 0; k <= 2 * r; k++) {
        let i = c + k - r;
        if (i >= 0 && i < n) {
            acc += textureLoad(tex_a, p + step * (k - r), 0).r * textureLoad(lut_tex, vec2(k, 0), 0).r;
        }
    }
    return mout(acc);
}

// Precise glow from a distance map (`effects::glow_map`): p0 = (solid, soft). Coverage is 0.5 at
// the edge falling to 0 at `size + 1` px centre to centre (the field is 0.5 px short of that),
// solid within the spread / choke.
@fragment
fn fs_mglow(in: VOut) -> @location(0) vec4<f32> {
    let d = textureLoad(tex_a, local(in.pos), 0).r + 0.5;
    var m = 0.5 * clamp(1.0 - (d - op.p0.x) / op.p0.y, 0.0, 1.0);
    if (d <= op.p0.x) { m = 1.0; }
    return mout(m);
}

// Last step of a coverage map: p0 = (|A - B| (satin), 1 - v (1: before the contour, 2: after it,
// as a centre-source inner glow), contour (LUT row 0), × shape (`layer_tex`)).
@fragment
fn fs_mfinish(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    var v = textureLoad(tex_a, p, 0).r;
    if (op.p0.x > 0.5) { v = abs(v - textureLoad(tex_b, p, 0).r); }
    if (op.p0.y > 0.5 && op.p0.y < 1.5) { v = 1.0 - v; }
    if (op.p0.z > 0.5) { v = lut(0, v); }
    if (op.p0.y > 1.5) { v = 1.0 - v; }
    if (op.p0.w > 0.5) { v = v * textureLoad(layer_tex, p, 0).r; }
    return mout(v);
}

// Chiselled bevel height from A = dist_inside, B = dist_outside (`effects::bevel_chisel_h`):
// p0 = (paint (0 outer, 1 both / emboss, 2 inner), size, Chisel Soft).
@fragment
fn fs_mbevelh(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let din = textureLoad(tex_a, p, 0).r;
    let dout = textureLoad(tex_b, p, 0).r;
    let size = op.p0.y;
    var h: f32;
    // The ramp spans size + 1 px, from half a pixel beyond the edge (`effects::bevel_chisel_h`).
    let ramp = size + 1.0;
    let soft = op.p0.z > 0.5;
    switch i32(op.p0.x) {
        case 0: {
            if (soft) {
                h = select((size + 2.0) / ramp, 1.0 - clamp((dout + 0.5) / ramp, 0.0, 1.0), dout > 0.0);
            } else {
                let top = (size + 2.0) / ramp;
                h = select(top, clamp((size + 1.5 - dout) / ramp, 0.0, top), dout > 0.0);
            }
        }
        case 1: {
            let half = size / 2.0 + 0.5;
            if (din > 0.0) {
                h = 0.5 + 0.5 * clamp(din / half, 0.0, 1.0);
            } else {
                h = 0.5 - 0.5 * clamp(dout / half, 0.0, 1.0);
            }
        }
        default: {
            if (soft) {
                h = select(0.0, clamp((din + 1.5) / ramp, 0.0, (size + 2.0) / ramp), din > 0.0);
            } else {
                h = select(0.0, clamp((din + 0.5) / ramp, 0.0, 1.0), din > 0.0);
            }
        }
    }
    return mout(h);
}

// Bevel shading of the blurred height map A over shape S (`layer_tex`): p0 = light vector,
// sin(altitude); p1 = (depth, outer, shadow (else highlight), contour (LUT row 0)).
@fragment
fn fs_mbevelshade(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let s = textureLoad(layer_tex, p, 0).r;
    // effects::bevel_maps' on_bevel: the height above BEVEL_H_EPS (emboss styles: or a
    // 4-neighbour's).
    var hmax = ra(p);
    // p3.x: an outer chisel bevel, which also reaches one pixel past its ramp.
    if (op.p1.y > 1.5 || op.p3.x > 0.5) {
        hmax = max(max(hmax, max(ra(p + vec2(1, 0)), ra(p - vec2(1, 0)))), max(ra(p + vec2(0, 1)), ra(p - vec2(0, 1))));
    }
    let outside = select(0.0, 1.0, s < 1.0 - INSIDE_EPS && hmax > 1e-5);
    // p1.y: 0 inside (× alpha), 1 under the edge and outside (outer bevel), 2 / 3 emboss / pillow
    // emboss (inside where the shape is, plus the outside half, flipped for pillow, × 1 − alpha).
    if (op.p1.y < 0.5) { return mout(bevel_part(p, op.p1.x, s)); }
    if (op.p1.y < 1.5) { return mout(bevel_part(p, op.p1.x, outside)); }
    var inner = 0.0;
    if (s > INSIDE_EPS) { inner = bevel_part(p, op.p1.x, s); }
    let od = select(op.p1.x, -op.p1.x, op.p1.y > 2.5);
    return mout(inner + bevel_part(p, od, outside) * (1.0 - min(s, 1.0)));
}

// One bevel shading value (`bevel_maps`' shade_into): highlight (p1.z = 0) or shadow amount for
// height-gradient scale `depth`, times `region`, with the shading through the gloss contour.
fn bevel_part(p: vec2<i32>, depth: f32, region: f32) -> f32 {
    let gx = (ra(p + vec2(1, 0)) - ra(p - vec2(1, 0))) * 0.5 * depth;
    let gy = (ra(p + vec2(0, 1)) - ra(p - vec2(0, 1))) * 0.5 * depth;
    let n = vec3(-gx, -gy, 1.0);
    let len = sqrt(n.x * n.x + n.y * n.y + 1.0);
    let shade = (n.x * op.p0.x + n.y * op.p0.y + n.z * op.p0.z) / len;
    let se = op.p0.w;
    var k = shade - se;
    // effects::bevel_maps: the gloss contour maps the shading, a flat face's as the neutral (#7360).
    if (op.p1.w > 0.5) { k = lut(0, shade) - lut(0, se); }
    var v = 0.0;
    if (op.p1.z > 0.5) {
        if (k <= 0.0) { v = clamp(-k / max(se, 1e-3), 0.0, 1.0) * region; }
    } else if (k > 0.0) {
        v = clamp(k / max(1.0 - se, 1e-3), 0.0, 1.0) * region;
    }
    return v;
}

// Bevel texture (`effects::bevel_height`): A + k × luminance of the pattern (× its alpha; 1 −
// that when inverted); p0 = (k, invert), placement in p3 / p4 as for pattern paints.
@fragment
fn fs_mbeveltex(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let c = pattern_sample(doc_px(p));
    var l = (0.299 * c.r + 0.587 * c.g + 0.114 * c.b) * c.a;
    if (op.p0.y > 0.5) { l = 1.0 - l; }
    return mout(textureLoad(tex_a, p, 0).r + op.p0.x * l);
}

// Stroke band from a distance map: clamp(width + 0.5 - d), p0.x = width.
@fragment
fn fs_mstroke(in: VOut) -> @location(0) vec4<f32> {
    let d = textureLoad(tex_a, local(in.pos), 0).r;
    return mout(clamp(op.p0.x + 0.5 - d, 0.0, 1.0));
}

// ---- comic_screentone procedural screentone -----------------------------------------------
//
// Evaluates all 12 procedural screentone patterns, 4 geometric dot shapes, corner
// roundness, orbital satellites, positional/size jitter, and gradient modulation on the GPU.
// Every Euclidean distance uses `length(vec2<f32>(a, b))` = `sqrt(a*a + b*b)`, matching
// `sdist2(a, b)` in `crates/algo/src/comic_screentone.rs`.

const ST_PI: f32 = 3.14159265358979323846;
const ST_FRAC_PI_2: f32 = 1.57079632679489661923;
const ST_FRAC_PI_6: f32 = 0.52359877559829887308;
const ST_FRAC_1_SQRT_2: f32 = 0.70710678118654752440;

// Bit-exact port of `hash_coord(x: i32, y: i32, seed: u32) -> f32` from `algo/screentone.rs`.
fn hash_coord(x: i32, y: i32, seed: u32) -> f32 {
    let ux = bitcast<u32>(x);
    let uy = bitcast<u32>(y);
    var h = ((ux * 374761393u) ^ (uy * 668265263u) ^ (seed * 1274126177u)) & 0x7fffffffu;
    h = ((h ^ (h >> 13u)) * 1274126177u) & 0x7fffffffu;
    h = (h ^ (h >> 16u)) & 0x7fffffffu;
    return f32(h) / 2147483647.0;
}

// Bit-exact port of `hash_gaussian(ix: i32, iy: i32, seed: u32) -> (f32, f32)` (Box-Muller).
fn hash_gaussian(ix: i32, iy: i32, seed: u32) -> vec2<f32> {
    let u1 = clamp(hash_coord(ix, iy, seed), 1e-6, 1.0);
    let u2 = hash_coord(ix + 1000, iy + 1000, seed);
    let r = sqrt(-2.0 * log(u1));
    let theta = 2.0 * ST_PI * u2;
    return vec2<f32>(r * cos(theta), r * sin(theta));
}

// Convert Signed Distance `dist` to coverage in `[0.0, 1.0]`.
// When `smoothness < 0.05`, switches to pure 1-bit binary threshold (manga print mode).
fn coverage_from_sdf(dist: f32, smoothness: f32) -> f32 {
    if (smoothness < 0.05) {
        return select(0.0, 1.0, dist <= 0.0);
    }
    return clamp((0.5 - dist) / smoothness, 0.0, 1.0);
}

// Midpoint bias curve for screentone gradient modulation (`mid_bias_curve` in `algo/screentone.rs`).
fn st_mid_bias_curve(t: f32, midpoint: f32) -> f32 {
    if (t <= 0.0) { return 0.0; }
    if (t >= 1.0) { return 1.0; }
    if (midpoint <= 0.001 || midpoint >= 0.999) { return t; }
    let denom = log(clamp(midpoint, 0.001, 0.999));
    if (abs(denom) <= 1e-7) { return t; }
    let exponent = log(0.5) / denom;
    return clamp(pow(t, exponent), 0.0, 1.0);
}

// Distance from point `p` to line segment `a -> b` (`dist_to_segment` in `algo/screentone.rs`).
fn dist_to_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let len_sq = dot(ba, ba);
    if (len_sq < 1e-8) {
        return length(pa);
    }
    let h = clamp(dot(pa, ba) / len_sq, 0.0, 1.0);
    return length(pa - ba * h);
}

// Signed distance field to a 2D box with rounded corners (`sdf_box_rounded`).
fn sdf_box_rounded(p: vec2<f32>, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let r = clamp(radius, 0.0, min(half_w, half_h));
    let q = abs(p) - vec2<f32>(half_w - r, half_h - r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// Signed distance field for Square dot shape (`sdf_square`).
fn sdf_square(p: vec2<f32>, size: f32, roundness: f32) -> f32 {
    if (roundness >= 0.95) {
        return length(p) - size;
    }
    let s = size * 0.8;
    let r = clamp(roundness, 0.0, 1.0) * s * 0.5;
    return sdf_box_rounded(p, s, s, r);
}

// Signed distance field for Diamond dot shape (`sdf_diamond`).
fn sdf_diamond(p: vec2<f32>, size: f32, roundness: f32) -> f32 {
    if (roundness >= 0.95) {
        return length(p) - size;
    }
    let u = (p.x + p.y) * ST_FRAC_1_SQRT_2;
    let v = (-p.x + p.y) * ST_FRAC_1_SQRT_2;
    let s = size * ST_FRAC_1_SQRT_2;
    let r = clamp(roundness, 0.0, 1.0) * s * 0.5;
    return sdf_box_rounded(vec2<f32>(u, v), s, s, r);
}

// WGSL `sign(0.0)` is 0 while Rust `f32::signum(0.0)` is 1: always use this helper for SDF signs.
fn st_sgn(x: f32) -> f32 {
    return select(-1.0, 1.0, x >= 0.0);
}

// Polynomial smooth minimum (Inigo Quilez), matching the CPU screentone kernel.
fn sdf_smooth_min(d1: f32, d2: f32, k: f32) -> f32 {
    if (k <= 1e-4) { return min(d1, d2); }
    let h = max(k - abs(d1 - d2), 0.0) / k;
    return min(d1, d2) - h * h * k * 0.25;
}

// Exact O(1) hexagon SDF (flat-top IQ form; the caller swaps axes for the pointy-top legacy shape).
fn sdf_hexagon_exact(p_in: vec2<f32>, size: f32, roundness: f32) -> f32 {
    let kx = -0.866025404;
    let ky = 0.5;
    let kz = 0.577350269;
    let r = size * 0.25 * clamp(roundness, 0.0, 1.0);
    let s = max(size - r, 0.05) * 0.866025404;
    var x = abs(p_in.x);
    var y = abs(p_in.y);
    let d_proj = 2.0 * min(kx * x + ky * y, 0.0);
    x = x - d_proj * kx;
    y = y - d_proj * ky;
    x = x - clamp(x, -kz * s, kz * s);
    y = y - s;
    return length(vec2<f32>(x, y)) * st_sgn(y) - r;
}

// Exact O(1) equilateral triangle SDF.
fn sdf_triangle_exact(px: f32, py_in: f32, size: f32, roundness: f32) -> f32 {
    let k = 1.732050808;
    let r = size * 0.25 * clamp(roundness, 0.0, 1.0);
    let s = max(size - r, 0.05) * 0.866025404;
    var x = abs(px) - s;
    var py = -py_in + s / k;
    if (x + k * py > 0.0) {
        let nx = (x - k * py) * 0.5;
        let ny = (-k * x - py) * 0.5;
        x = nx;
        py = ny;
    }
    x = x - clamp(x, -2.0 * s, 0.0);
    return -length(vec2<f32>(x, py)) * st_sgn(py) - r;
}

// Exact O(1) five-pointed star SDF (inner/outer ratio 0.4 matches the legacy polygon).
fn sdf_star5_exact(px: f32, py_in: f32, size: f32, roundness: f32) -> f32 {
    let k1x = 0.809016994;
    let k1y = -0.587785252;
    let k2x = -k1x;
    let k2y = k1y;
    let r = size * 0.2 * clamp(roundness, 0.0, 1.0);
    let s = max(size - r, 0.05);
    let rf = 0.40;
    var x = abs(px);
    var py = -py_in;
    let d1 = 2.0 * max(k1x * x + k1y * py, 0.0);
    x = x - d1 * k1x;
    py = py - d1 * k1y;
    let d2 = 2.0 * max(k2x * x + k2y * py, 0.0);
    x = x - d2 * k2x;
    py = py - d2 * k2y;
    x = abs(x);
    py = py - s;
    let bax = rf * (-k1y);
    let bay = rf * k1x - 1.0;
    let h = clamp((x * bax + py * bay) / (bax * bax + bay * bay), 0.0, s);
    let dx = x - bax * h;
    let dy = py - bay * h;
    return length(vec2<f32>(dx, dy)) * st_sgn(py * bax - x * bay) - r;
}

// Exact O(1) heart SDF (scale 1.46 matches the legacy 28-gon footprint).
fn sdf_heart_exact(p: vec2<f32>, size: f32, roundness: f32) -> f32 {
    let unused_r = roundness;
    let s = max(size, 0.05) * 1.46 + unused_r * 0.0;
    let x = abs(p.x) / s;
    let y = clamp(0.55 - p.y / s, -2.0, 2.0);
    var d = 0.0;
    if (y + x > 1.0) {
        d = length(vec2<f32>(x - 0.25, y - 0.75)) - ST_FRAC_1_SQRT_2 * 0.5;
    } else {
        let d1 = x * x + (y - 1.0) * (y - 1.0);
        let m = 0.5 * max(x + y, 0.0);
        let d2 = (x - m) * (x - m) + (y - m) * (y - m);
        d = sqrt(min(d1, d2)) * select(1.0, -1.0, x < y);
    }
    return d * s;
}

// Finalize polygon SDF with ray-casting sign and corner roundness (`sdf_polygon`).
fn finalize_polygon_sdf(min_d: f32, inside_poly: bool, roundness: f32) -> f32 {
    let signed_d = select(min_d, -min_d, inside_poly);
    let r = clamp(roundness, 0.0, 1.0);
    if (r > 0.01) {
        let corner_rad = min(min_d, 2.0) * 0.5 * r;
        return signed_d - corner_rad;
    }
    return signed_d;
}

// Signed distance field for Hexagon (`hexagon_vertices` + `sdf_polygon`).
fn sdf_hexagon(p: vec2<f32>, size: f32, roundness: f32) -> f32 {
    var min_d = F32_MAX;
    var inside_poly = false;
    let a_last = (ST_PI / 3.0) * 5.0 - ST_FRAC_PI_6;
    var vj = vec2<f32>(cos(a_last) * size, sin(a_last) * size);
    for (var i = 0; i < 6; i = i + 1) {
        let a = (ST_PI / 3.0) * f32(i) - ST_FRAC_PI_6;
        let vi = vec2<f32>(cos(a) * size, sin(a) * size);
        if (((vi.y > p.y) != (vj.y > p.y)) && (p.x < (vj.x - vi.x) * (p.y - vi.y) / max(abs(vj.y - vi.y), 1e-6) + vi.x)) {
            inside_poly = !inside_poly;
        }
        let seg_d = dist_to_segment(p, vj, vi);
        if (seg_d < min_d) { min_d = seg_d; }
        vj = vi;
    }
    return finalize_polygon_sdf(min_d, inside_poly, roundness);
}

// Signed distance field for 5-pointed Star (`star_vertices` + `sdf_polygon`).
fn sdf_star(p: vec2<f32>, size: f32, roundness: f32) -> f32 {
    var min_d = F32_MAX;
    var inside_poly = false;
    let a_last = (ST_PI / 5.0) * 9.0 - ST_FRAC_PI_2;
    let r_last = size * 0.4;
    var vj = vec2<f32>(cos(a_last) * r_last, sin(a_last) * r_last);
    for (var i = 0; i < 10; i = i + 1) {
        let r = select(size * 0.4, size, (i % 2) == 0);
        let a = (ST_PI / 5.0) * f32(i) - ST_FRAC_PI_2;
        let vi = vec2<f32>(cos(a) * r, sin(a) * r);
        if (((vi.y > p.y) != (vj.y > p.y)) && (p.x < (vj.x - vi.x) * (p.y - vi.y) / max(abs(vj.y - vi.y), 1e-6) + vi.x)) {
            inside_poly = !inside_poly;
        }
        let seg_d = dist_to_segment(p, vj, vi);
        if (seg_d < min_d) { min_d = seg_d; }
        vj = vi;
    }
    return finalize_polygon_sdf(min_d, inside_poly, roundness);
}

// Signed distance field for Equilateral Triangle (`triangle_vertices` + `sdf_polygon`).
fn sdf_triangle(p: vec2<f32>, size: f32, roundness: f32) -> f32 {
    let v0 = vec2<f32>(0.0, -size);
    let v1 = vec2<f32>(size * 0.8660254, size * 0.5);
    let v2 = vec2<f32>(-size * 0.8660254, size * 0.5);
    let verts = array<vec2<f32>, 3>(v0, v1, v2);
    var min_d = F32_MAX;
    var inside_poly = false;
    var vj = v2;
    for (var i = 0; i < 3; i = i + 1) {
        let vi = verts[i];
        if (((vi.y > p.y) != (vj.y > p.y)) && (p.x < (vj.x - vi.x) * (p.y - vi.y) / max(abs(vj.y - vi.y), 1e-6) + vi.x)) {
            inside_poly = !inside_poly;
        }
        let seg_d = dist_to_segment(p, vj, vi);
        if (seg_d < min_d) { min_d = seg_d; }
        vj = vi;
    }
    return finalize_polygon_sdf(min_d, inside_poly, roundness);
}

// Signed distance field for Heart curve (`heart_vertices` 28 sample points + `sdf_polygon`).
fn heart_vertex(i: i32, sc: f32) -> vec2<f32> {
    let t = (f32(i) / 28.0) * ST_PI * 2.0;
    let sin_t = sin(t);
    let x = sc * 16.0 * sin_t * sin_t * sin_t;
    let y = -sc * (13.0 * cos(t) - 5.0 * cos(2.0 * t) - 2.0 * cos(3.0 * t) - cos(4.0 * t));
    return vec2<f32>(x, y);
}

fn sdf_heart(p: vec2<f32>, size: f32, roundness: f32) -> f32 {
    let sc = size / 17.0;
    var min_d = F32_MAX;
    var inside_poly = false;
    var vj = heart_vertex(27, sc);
    for (var i = 0; i < 28; i = i + 1) {
        let vi = heart_vertex(i, sc);
        if (((vi.y > p.y) != (vj.y > p.y)) && (p.x < (vj.x - vi.x) * (p.y - vi.y) / max(abs(vj.y - vi.y), 1e-6) + vi.x)) {
            inside_poly = !inside_poly;
        }
        let seg_d = dist_to_segment(p, vj, vi);
        if (seg_d < min_d) { min_d = seg_d; }
        vj = vi;
    }
    return finalize_polygon_sdf(min_d, inside_poly, roundness);
}

// Evaluates Signed Distance to a dot shape (`0: Circle`, `1: Square`, `2: Diamond`, `3: Hexagon`)
// at `p = (px, py)` with stretch `(stretch_x, stretch_y)`, `roundness`, and `rot_pattern_rad`.
fn eval_shape_sdf(
    p: vec2<f32>,
    shape: u32,
    size: f32,
    stretch_x: f32,
    stretch_y: f32,
    roundness: f32,
    rot_pattern_rad: f32,
) -> f32 {
    if (size <= 0.05) {
        return 1e6;
    }
    if ((shape == 0u || roundness >= 0.95) && abs(stretch_x - 1.0) <= 1e-4 && abs(stretch_y - 1.0) <= 1e-4) {
        return length(p) - size;
    }
    let sin_p = sin(rot_pattern_rad);
    let cos_p = cos(rot_pattern_rad);
    let rx = p.x * cos_p + p.y * sin_p;
    let ry = -p.x * sin_p + p.y * cos_p;
    let s = vec2<f32>(rx / max(stretch_x, 0.01), ry / max(stretch_y, 0.01));

    if (shape == 0u || roundness >= 0.95) {
        return length(s) - size;
    }
    switch shape {
        case 1u: { return sdf_square(s, size, roundness); }
        case 2u: { return sdf_diamond(s, size, roundness); }
        case 3u: { return sdf_hexagon_exact(vec2<f32>(s.y, s.x), size, roundness); }
        default: { return length(s) - size; }
    }
}

// Evaluates special pattern shape SDF (`9: Stars`, `10: Hearts`, `11: Triangles`).
fn eval_special_shape_sdf(
    p: vec2<f32>,
    pattern: i32,
    size: f32,
    stretch_x: f32,
    stretch_y: f32,
    roundness: f32,
    rot_pattern_rad: f32,
) -> f32 {
    if (size <= 0.05) {
        return 1e6;
    }
    let sin_p = sin(rot_pattern_rad);
    let cos_p = cos(rot_pattern_rad);
    let rx = p.x * cos_p + p.y * sin_p;
    let ry = -p.x * sin_p + p.y * cos_p;
    let s = vec2<f32>(rx / max(stretch_x, 0.01), ry / max(stretch_y, 0.01));

    switch pattern {
        case 9: { return sdf_star5_exact(s.x, s.y, size, roundness); }
        case 10: { return sdf_heart_exact(s, size, roundness); }
        case 11: { return sdf_triangle_exact(s.x, s.y, size, roundness); }
        default: { return length(s) - size; }
    }
}

// Area calibration helpers matching crates/algo/src/comic_screentone.rs (Appendix A.13).
fn st_area_ink(ink: f32, equalize: f32, is_auto: f32) -> f32 {
    if (equalize > 0.5 && is_auto < 0.5 && ink > 0.0 && ink < 1.0) { return sqrt(ink); }
    return ink;
}

fn st_area_k(pattern: i32, shape: u32) -> f32 {
    if (pattern == 9) { return 1.175571; }
    if (pattern == 10) { return 1.902877; }
    if (pattern == 11) { return 1.299038; }
    if (pattern == 6) { return 2.598076; }
    if (shape == 1u) { return 2.56; }
    if (shape == 2u) { return 2.0; }
    if (shape == 3u) { return 2.598076; }
    return 3.14159265;
}

fn st_auto_size(cell_area: f32, coverage: f32, area_k: f32) -> f32 {
    return sqrt(cell_area * clamp(coverage, 0.0, 1.0) / max(area_k, 1e-3));
}

// Compute gradient factor in `[0.0, 1.0]` at relative position `(x, y)` from center.
// Supports `0: None`, `1: Linear`, `2: Radial` (from `ScreentoneGradientType`), as well as
// `3: Angle`, `4: Reflected`, `5: Diamond`.
fn compute_screentone_grad_factor(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    grad_type: u32,
    grad_angle_rad: f32,
    grad_reverse: bool,
    grad_midpoint: f32,
    has_grad_pts: bool,
    grad_start: vec2<f32>,
    grad_end: vec2<f32>,
) -> f32 {
    if (grad_type == 0u) {
        return 0.5;
    }
    var raw_grad = 0.5;
    let seg_v = grad_end - grad_start;
    let seg_len2 = dot(seg_v, seg_v);
    if (has_grad_pts && seg_len2 >= 1.0) {
        let seg_len = sqrt(seg_len2);
        let d = vec2<f32>(x, y) - grad_start;
        switch grad_type {
            case 1u: { // Linear
                raw_grad = dot(d, seg_v) / seg_len2;
            }
            case 2u: { // Radial
                raw_grad = length(d) / seg_len;
            }
            case 3u: { // Angle / Conic
                let ang = atan2(seg_v.y, seg_v.x);
                raw_grad = rem_euclid((ang - atan2(-d.y, d.x)) / (2.0 * ST_PI), 1.0);
            }
            case 4u: { // Reflected
                raw_grad = abs(dot(d, seg_v)) / seg_len2;
            }
            case 5u: { // Diamond
                let u = seg_v / seg_len;
                let along = d.x * u.x + d.y * u.y;
                let across = -d.x * u.y + d.y * u.x;
                raw_grad = (abs(along) + abs(across)) / seg_len;
            }
            default: {
                raw_grad = 0.5;
            }
        }
    } else {
        let dir_y = sin(grad_angle_rad);
        let dir_x = cos(grad_angle_rad);
        switch grad_type {
            case 1u: { // Linear
                let proj = x * dir_x + y * dir_y;
                raw_grad = proj / max(width * 0.8, 1.0) + 0.5;
            }
            case 2u: { // Radial
                let dist = length(vec2<f32>(x, y));
                raw_grad = dist / max(min(width, height) * 0.6, 1.0);
            }
            case 3u: { // Angle / Conic
                raw_grad = rem_euclid((grad_angle_rad - atan2(-y, x)) / (2.0 * ST_PI), 1.0);
            }
            case 4u: { // Reflected
                let proj = x * dir_x + y * dir_y;
                raw_grad = abs(proj) / max(width * 0.4, 1.0);
            }
            case 5u: { // Diamond
                let along = x * dir_x + y * dir_y;
                let across = -x * dir_y + y * dir_x;
                raw_grad = (abs(along) + abs(across)) / max(min(width, height) * 0.6, 1.0);
            }
            default: {
                raw_grad = 0.5;
            }
        }
    }
    var g = clamp(raw_grad, 0.0, 1.0);
    if (grad_reverse) {
        g = 1.0 - g;
    }
    return st_mid_bias_curve(g, grad_midpoint);
}

fn st_load_luma(p: vec2<i32>, dims: vec2<i32>) -> f32 {
    let c = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));
    let base_c = textureLoad(tex_a, c, 0);
    let a = clamp(base_c.a, 0.0, 1.0);
    if (a <= 1e-3) {
        return 1.0;
    }
    let raw_luma = clamp(0.299 * base_c.r + 0.587 * base_c.g + 0.114 * base_c.b, 0.0, 1.0);
    return clamp(raw_luma * a + (1.0 - a), 0.0, 1.0);
}

fn st_half_axis_peak(l_c: f32, v1: f32, v2: f32, p3: vec2<i32>, dims: vec2<i32>) -> f32 {
    var peak = l_c;
    if (v1 >= l_c - 0.08) {
        peak = max(peak, v1);
        if (v2 >= l_c - 0.08) {
            peak = max(peak, v2);
            let v3 = st_load_luma(p3, dims);
            if (v3 >= l_c - 0.08) {
                peak = max(peak, v3);
            }
        }
    }
    return peak;
}

fn st_is_line_edge(p: vec2<i32>, dims: vec2<i32>, line_thresh: f32) -> bool {
    let thresh = clamp(line_thresh, 0.02, 0.72);
    let l_c = st_load_luma(p, dims);
    if (l_c >= 0.72) {
        return false;
    }
    if (l_c <= thresh * 0.85) {
        return true;
    }
    let l_l = st_load_luma(p + vec2<i32>(-1, 0), dims);
    let l_r = st_load_luma(p + vec2<i32>(1, 0), dims);
    let l_u = st_load_luma(p + vec2<i32>(0, -1), dims);
    let l_d = st_load_luma(p + vec2<i32>(0, 1), dims);
    let l_ul = st_load_luma(p + vec2<i32>(-1, -1), dims);
    let l_ur = st_load_luma(p + vec2<i32>(1, -1), dims);
    let l_dl = st_load_luma(p + vec2<i32>(-1, 1), dims);
    let l_dr = st_load_luma(p + vec2<i32>(1, 1), dims);

    let l_l2 = st_load_luma(p + vec2<i32>(-2, 0), dims);
    let l_r2 = st_load_luma(p + vec2<i32>(2, 0), dims);
    let l_u2 = st_load_luma(p + vec2<i32>(0, -2), dims);
    let l_d2 = st_load_luma(p + vec2<i32>(0, 2), dims);
    let l_ul2 = st_load_luma(p + vec2<i32>(-2, -2), dims);
    let l_ur2 = st_load_luma(p + vec2<i32>(2, -2), dims);
    let l_dl2 = st_load_luma(p + vec2<i32>(-2, 2), dims);
    let l_dr2 = st_load_luma(p + vec2<i32>(2, 2), dims);

    var nb_max = max(max(max(l_l, l_r), max(l_u, l_d)), max(max(l_ul, l_ur), max(l_dl, l_dr)));
    nb_max = max(nb_max, max(max(l_l2, l_r2), max(l_u2, l_d2)));
    nb_max = max(nb_max, max(max(l_ul2, l_ur2), max(l_dl2, l_dr2)));

    let local_dip = max(nb_max - l_c, 0.0);
    let contrast_nb = max(max(max(l_l - l_c, l_r - l_c), max(l_u - l_c, l_d - l_c)), max(max(max(l_ul - l_c, l_ur - l_c), max(l_dl - l_c, l_dr - l_c)), 0.0));
    let e_ortho = length(vec2<f32>(l_r - l_l, l_d - l_u));
    let e_diag = length(vec2<f32>(l_dr - l_ul, l_ur - l_dl));
    let edge_mag = max(max(e_ortho, e_diag), contrast_nb);

    if (l_c <= thresh && (edge_mag > 0.04 || local_dip > 0.05)) {
        return true;
    }
    if (l_c >= 0.65) {
        return false;
    }
    // Reuse already-loaded +-1 and +-2 samples; only +-3 requires extra textureLoad calls (max 8).
    let v_h = max(min(st_half_axis_peak(l_c, l_l, l_l2, p + vec2<i32>(-3, 0), dims), st_half_axis_peak(l_c, l_r, l_r2, p + vec2<i32>(3, 0), dims)) - l_c, 0.0);
    let v_v = max(min(st_half_axis_peak(l_c, l_u, l_u2, p + vec2<i32>(0, -3), dims), st_half_axis_peak(l_c, l_d, l_d2, p + vec2<i32>(0, 3), dims)) - l_c, 0.0);
    let v_d1 = max(min(st_half_axis_peak(l_c, l_ul, l_ul2, p + vec2<i32>(-3, -3), dims), st_half_axis_peak(l_c, l_dr, l_dr2, p + vec2<i32>(3, 3), dims)) - l_c, 0.0);
    let v_d2 = max(min(st_half_axis_peak(l_c, l_ur, l_ur2, p + vec2<i32>(3, -3), dims), st_half_axis_peak(l_c, l_dl, l_dl2, p + vec2<i32>(-3, 3), dims)) - l_c, 0.0);
    let max_valley = max(max(v_h, v_v), max(v_d1, v_d2));
    if (max_valley > max(0.14 - thresh * 0.20, 0.06)) {
        return true;
    }
    return (l_c < 0.62 && edge_mag > max(0.22 - thresh * 0.35, 0.06) && local_dip > 0.08 && max_valley > 0.03);
}

// Bounded 8-ray line preservation + de-lining (`preserve_lines`), synced with CPU `comic_screentone.rs`.
// Returns `vec2(solid_line_flag, eff_luma)`.
// Worst-case textureLoad budget at `line_thickness == 5.0`:
// - 1 center check (<=25) + 48 ray luma loads + <=8 inner + <=8 outer edge checks (<=400) = <=473 loads max
// - Typical flat paper: 49 loads; flat 50% gray: 73 loads (down from ~5 400..17 000 loads -> no TDR).
fn st_delined_luma(loc: vec2<i32>, dims: vec2<i32>, center_luma: f32, line_thresh: f32, line_thick: f32) -> vec2<f32> {
    if (st_is_line_edge(loc, dims, line_thresh)) {
        return vec2<f32>(1.0, center_luma);
    }
    let thresh = clamp(line_thresh, 0.02, 0.72);
    let r_px = max(clamp(line_thick, 0.5, 5.0) - 0.5, 0.0);
    let r_sq = r_px * r_px + 0.25;
    let inner_card = select(0, i32(floor(sqrt(r_sq))), r_px > 0.0);
    let inner_diag = select(0, i32(floor(sqrt(r_sq * 0.5))), r_px > 0.0);

    // Paired opposite directions so opposite ray index is `i ^ 1`.
    let dirs = array<vec2<i32>, 8>(
        vec2<i32>(1, 0),
        vec2<i32>(-1, 0),
        vec2<i32>(0, 1),
        vec2<i32>(0, -1),
        vec2<i32>(1, 1),
        vec2<i32>(-1, -1),
        vec2<i32>(1, -1),
        vec2<i32>(-1, 1),
    );

    var ray_l1 = array<f32, 8>(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    var ray_l2 = array<f32, 8>(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    var outer_s = array<i32, 8>(0, 0, 0, 0, 0, 0, 0, 0);
    var outer_l = array<f32, 8>(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0);
    var outer_max_l = array<f32, 8>(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    var ray_near = array<bool, 8>(false, false, false, false, false, false, false, false);
    var ray_slit = array<bool, 8>(false, false, false, false, false, false, false, false);

    for (var i = 0; i < 8; i = i + 1) {
        let dir = dirs[i];
        let is_diag = i >= 4;
        let inner_max = select(inner_card, inner_diag, is_diag);
        let slit_steps = select(3, 2, is_diag);
        let outer_max = inner_max + slit_steps;

        var ray_max = center_luma;
        var in_best_s = 0;
        var in_best_l = 1.0;
        var out_best_s = 0;
        var out_best_l = 1.0;
        var l1 = center_luma;
        var l2 = center_luma;

        for (var s = 1; s <= outer_max; s = s + 1) {
            let q = loc + dir * s;
            let in_bounds = q.x >= 0 && q.x < dims.x && q.y >= 0 && q.y < dims.y;
            let l = st_load_luma(q, dims);
            if (s == 1) {
                l1 = l;
                l2 = l;
            } else if (s == 2) {
                l2 = l;
            }
            if (!in_bounds) {
                continue;
            }
            ray_max = max(ray_max, l);
            if (s <= inner_max) {
                if (l < in_best_l) {
                    in_best_l = l;
                    in_best_s = s;
                }
            } else if (l < out_best_l) {
                out_best_l = l;
                out_best_s = s;
            }
        }
        ray_l1[i] = l1;
        ray_l2[i] = l2;
        outer_s[i] = out_best_s;
        outer_l[i] = out_best_l;
        outer_max_l[i] = ray_max;

        if (in_best_s > 0 && in_best_l < 0.72 && (in_best_l <= thresh || ray_max - in_best_l > 0.03)) {
            if (st_is_line_edge(loc + dir * in_best_s, dims, line_thresh)) {
                return vec2<f32>(1.0, center_luma);
            }
        }
    }

    var any_near = false;
    for (var i = 0; i < 8; i = i + 1) {
        let s = outer_s[i];
        let ol = outer_l[i];
        if (s > 0 && ol < 0.72 && (ol <= thresh || outer_max_l[i] - ol > 0.03)) {
            if (st_is_line_edge(loc + dirs[i] * s, dims, line_thresh)) {
                let is_diag = i >= 4;
                let near_max = select(inner_card + 2, inner_diag + 1, is_diag);
                ray_slit[i] = true;
                if (s <= near_max) {
                    ray_near[i] = true;
                    any_near = true;
                }
            }
        }
    }
    if (!any_near) {
        return vec2<f32>(0.0, center_luma);
    }

    var best_luma = center_luma;
    for (var i = 0; i < 8; i = i + 1) {
        if (!ray_near[i]) {
            continue;
        }
        let opp = i ^ 1;
        if (!ray_near[opp]) {
            best_luma = max(best_luma, max(ray_l1[opp], ray_l2[opp]));
        }
    }
    let in_tight_slit = (ray_slit[0] && ray_slit[1])
        || (ray_slit[2] && ray_slit[3])
        || (ray_slit[4] && ray_slit[5])
        || (ray_slit[6] && ray_slit[7]);
    if (in_tight_slit && best_luma >= 0.50) {
        return vec2<f32>(0.0, min(best_luma + 0.28, 1.0));
    }
    return vec2<f32>(0.0, best_luma);
}

// Smooth deterministic 2D value noise in `[0.0, 1.0]` (`st_value_noise_2d` mirror).
fn st_value_noise_2d(x: f32, y: f32, seed: u32) -> f32 {
    let ix = i32(floor(x));
    let iy = i32(floor(y));
    let fx = x - f32(ix);
    let fy = y - f32(iy);
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let a = hash_coord(ix, iy, seed);
    let b = hash_coord(ix + 1, iy, seed);
    let c = hash_coord(ix, iy + 1, seed);
    let d = hash_coord(ix + 1, iy + 1, seed);
    return mix(mix(a, b, ux), mix(c, d, ux), uy);
}

// Area-calibrated Euclidean spot threshold (`st_euclidean_threshold` mirror, max err < 0.002).
fn st_euclidean_threshold(t: f32) -> f32 {
    let z = 1.0 - 2.0 * clamp(t, 0.0, 1.0);
    let az = abs(z);
    let mag = (((0.1719886 * az - 0.3788174) * az + 0.8266632) * az + 0.3801656) * az;
    return select(-mag, mag, z >= 0.0);
}

// Bilinear wrapping premultiplied tap on `pat_tex` with explicit dimensions `(tw, th)`
// (exact mirror of `sample_custom_tex` in `crates/algo/src/comic_screentone.rs`).
fn st_sample_custom_tex(u0: f32, v0: f32, tw: i32, th: i32) -> vec4<f32> {
    if (tw <= 0 || th <= 0) {
        return vec4<f32>(0.0);
    }
    let u = u0 - 0.5;
    let v = v0 - 0.5;
    let x0 = floor(u);
    let y0 = floor(v);
    let fx = u - x0;
    let fy = v - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    var acc = vec4<f32>(0.0);
    let wy = array<f32, 2>(1.0 - fy, fy);
    let wx = array<f32, 2>(1.0 - fx, fx);
    for (var j = 0; j < 2; j = j + 1) {
        if (wy[j] == 0.0) { continue; }
        for (var i = 0; i < 2; i = i + 1) {
            if (wx[i] == 0.0) { continue; }
            acc = acc + textureLoad(pat_tex, vec2<i32>(wrap(ix + i, tw), wrap(iy + j, th)), 0) * (wx[i] * wy[j]);
        }
    }
    return acc;
}

// 2-octave CSP sand/fiber noise (`eval_sand_noise` mirror).
fn st_eval_sand_noise(
    grid_x: f32,
    grid_y: f32,
    spacing_x: f32,
    spacing_y: f32,
    sand_aspect_x: f32,
    sand_aspect_y: f32,
    octaves_mix: f32,
    target_cov: f32,
    smoothness: f32,
    seed: u32,
) -> f32 {
    if (target_cov <= 1e-5) { return 0.0; }
    if (target_cov >= 1.0 - 1e-5) { return 1.0; }
    let gx = max(spacing_x * 0.25 * clamp(sand_aspect_x, 0.1, 10.0), 0.5);
    let gy = max(spacing_y * 0.25 * clamp(sand_aspect_y, 0.1, 10.0), 0.5);
    let n1 = st_value_noise_2d(grid_x / gx, grid_y / gy, seed + 1901u);
    let n2 = st_value_noise_2d(grid_x / (gx * 0.43), grid_y / (gy * 0.43), seed + 4723u);
    let mix_w = clamp(octaves_mix, 0.0, 1.0);
    let val = mix(n1, n2, mix_w);
    if (smoothness < 0.05) {
        return select(0.0, 1.0, val <= target_cov);
    }
    return clamp((target_cov - val) / (0.12 * smoothness) + 0.5, 0.0, 1.0);
}

// Tiled custom texture halftone via `pat_tex` (`eval_custom_texture` mirror).
fn st_eval_custom_texture(
    grid_x: f32,
    grid_y: f32,
    spacing_x: f32,
    custom_tex_scale: f32,
    mod_size: f32,
    mod_aspect_x: f32,
    mod_aspect_y: f32,
    target_cov: f32,
    smoothness: f32,
    pat_w: f32,
    pat_h: f32,
) -> f32 {
    if (pat_w < 1.0 || pat_h < 1.0 || target_cov <= 1e-5) {
        return 0.0;
    }
    let tex_scale = max((spacing_x / 16.0) * clamp(custom_tex_scale, 0.05, 20.0) * max(mod_size, 0.01), 0.05);
    let u = grid_x / (tex_scale * max(mod_aspect_x, 0.05));
    let v = grid_y / (tex_scale * max(mod_aspect_y, 0.05));
    let s = st_sample_custom_tex(u, v, i32(pat_w), i32(pat_h));
    let a = clamp(s.a, 0.0, 1.0);
    let r = clamp(s.r + (1.0 - a), 0.0, 1.0);
    let g = clamp(s.g + (1.0 - a), 0.0, 1.0);
    let b = clamp(s.b + (1.0 - a), 0.0, 1.0);
    let luma = clamp(0.299 * r + 0.587 * g + 0.114 * b, 0.0, 1.0);
    let dark = 1.0 - luma;
    let thresh = 1.0 - clamp(target_cov, 0.0, 1.0) * 0.99;
    if (smoothness < 0.05) {
        return select(0.0, 1.0, dark >= thresh);
    }
    let aa = max(0.15 * smoothness, 1e-4);
    return clamp((dark - thresh) / aa + 0.5, 0.0, 1.0) * clamp(dark / 0.01, 0.0, 1.0);
}

// Smooth deterministic 1D value noise in `[-1.0, 1.0]` anchored to document coordinates
// (exact mirror of `st_value_noise_1d` in `crates/algo/src/comic_screentone.rs`).
fn st_value_noise_1d(t: f32, line_idx: i32, seed: u32) -> f32 {
    let i0 = i32(floor(t));
    let f = t - f32(i0);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash_coord(i0, line_idx, seed);
    let b = hash_coord(i0 + 1, line_idx, seed);
    return mix(a, b, u) * 2.0 - 1.0;
}

// Tapered manga dash multiplier in `[0.0, 1.0]` along a stroke coordinate `along`
// (exact mirror of `st_dash_taper` in `crates/algo/src/comic_screentone.rs`).
fn st_dash_taper(along: f32, sp: f32, line_idx: i32, dash: f32, seed: u32) -> f32 {
    let period = max(sp * 5.0, 16.0);
    let dash_phase = hash_coord(line_idx, 89, seed) * period;
    let u_along = along + dash_phase;
    let seg_idx = i32(floor(u_along / period));
    let seg_t = (u_along - f32(seg_idx) * period) / period;
    let seg_h = hash_coord(seg_idx, line_idx, seed + 211u);
    let duty = clamp(1.0 - dash * 0.72 * (0.75 + 0.5 * seg_h), 0.14, 0.98);
    let half_duty = duty * 0.5;
    let d_center = abs(seg_t - 0.5);
    if (d_center >= half_duty) {
        return 0.0;
    }
    let edge_dist = (half_duty - d_center) / max(half_duty * 0.35, 1e-4);
    let taper = clamp(edge_dist, 0.0, 1.0);
    return taper * taper * (3.0 - 2.0 * taper);
}

// Live line set with optional wobble, tapered dashes, and jitter (`eval_line_set` mirror).
fn st_eval_line_set(
    along: f32,
    across: f32,
    sp: f32,
    base_width: f32,
    smoothness: f32,
    wobble: f32,
    wave_freq: f32,
    dash: f32,
    jitter_pos: f32,
    jitter_size: f32,
    seed: u32,
    layer_salt: u32,
) -> f32 {
    if (base_width <= 1e-4) {
        return 0.0;
    }
    if (wobble <= 1e-4 && dash <= 1e-4 && jitter_pos <= 1e-4 && jitter_size <= 1e-4) {
        let dist = abs(rem_euclid(across, sp) - sp * 0.5) - base_width * 0.5;
        return coverage_from_sdf(dist, smoothness);
    }
    let lseed = seed + layer_salt;
    let base_idx = i32(floor(across / sp));
    var cov = 0.0;
    for (var dk = -1; dk <= 1; dk = dk + 1) {
        let li = base_idx + dk;
        var center = (f32(li) + 0.5) * sp;
        if (jitter_pos > 1e-4) {
            center = center + (hash_coord(li, 17, lseed) - 0.5) * (jitter_pos * 0.005) * sp;
        }
        if (wobble > 1e-4) {
            let freq = clamp(wave_freq, 0.1, 10.0);
            let phase = hash_coord(li, 31, lseed) * (2.0 * ST_PI);
            let n1 = sin(along * (0.045 * freq) + phase);
            let n2 = st_value_noise_1d(along * (0.032 * freq), li, lseed + 101u);
            center = center + (n1 * 0.55 + n2 * 0.45) * (wobble * sp * 0.35);
        }
        var w = base_width;
        if (jitter_size > 1e-4) {
            w = w * max(1.0 + (hash_coord(li, 53, lseed) - 0.5) * jitter_size * 0.015, 0.0);
        }
        if (dash > 1e-4 && w > 1e-4) {
            w = w * st_dash_taper(along, sp, li, dash, lseed);
        }
        if (w > 1e-4) {
            cov = max(cov, coverage_from_sdf(abs(across - center) - w * 0.5, smoothness));
        }
    }
    return cov;
}

// Radial manga focus lines centered at `origin` (`eval_focus_lines` mirror).
fn st_eval_focus_lines(
    grid_x: f32,
    grid_y: f32,
    spacing_x: f32,
    spacing_y: f32,
    base_w: f32,
    smoothness: f32,
    focus_inner_radius: f32,
    wobble: f32,
    wave_freq: f32,
    dash: f32,
    jitter_pos: f32,
    jitter_size: f32,
    seed: u32,
) -> f32 {
    if (base_w <= 1e-4) {
        return 0.0;
    }
    let r = length(vec2<f32>(grid_x, grid_y));
    let base_r_in = clamp(focus_inner_radius, 0.0, 2000.0);
    if (r <= max(base_r_in, 1e-3)) {
        return 0.0;
    }
    let tau = 2.0 * ST_PI;
    let theta = atan2(grid_y, grid_x);
    let ang = select(theta, theta + tau, theta < 0.0);
    let n_rays = clamp(round(720.0 / clamp(spacing_x, 1.0, 2000.0)), 8.0, 360.0);
    let n_rays_i = i32(n_rays);
    let sector = tau / n_rays;
    let base_ray = i32(floor(ang / sector));
    let taper_len = max(spacing_y * 6.0, 24.0);
    let r_norm = max(base_r_in + taper_len, 1.0);
    let freq = clamp(wave_freq, 0.1, 10.0);
    var cov = 0.0;
    for (var dk = -1; dk <= 1; dk = dk + 1) {
        let ri = ((base_ray + dk) % n_rays_i + n_rays_i) % n_rays_i;
        var ray_a = (f32(ri) + 0.5) * sector;
        if (jitter_pos > 1e-4) {
            ray_a = ray_a + (hash_coord(ri, 11, seed) - 0.5) * (jitter_pos * 0.008) * sector;
        }
        if (wobble > 1e-4) {
            let phase = hash_coord(ri, 31, seed) * tau;
            ray_a = ray_a + sin(r * (0.045 * freq) + phase) * (wobble * sector * 0.25);
        }
        let h_len = hash_coord(ri, 23, seed);
        let r_start = base_r_in + h_len * (jitter_size * 0.01) * max(base_r_in, spacing_y * 4.0);
        if (r <= r_start) {
            continue;
        }
        var d_ang = ang - ray_a;
        if (d_ang > ST_PI) { d_ang = d_ang - tau; }
        if (d_ang < -ST_PI) { d_ang = d_ang + tau; }
        let arc_d = abs(d_ang) * r;
        let radial_t = clamp((r - r_start) / taper_len, 0.0, 1.0);
        let h_wid = hash_coord(ri, 37, seed);
        let width_jit = max(1.0 + (h_wid - 0.5) * jitter_size * 0.015, 0.0);
        let cone_scale = 0.65 + 0.35 * min(r / r_norm, 2.5);
        var w = min(base_w * width_jit * radial_t * cone_scale, sector * r * 0.85);
        if (dash > 1e-4 && w > 1e-4) {
            w = w * st_dash_taper(r, max(spacing_y, 1.0), ri, dash, seed + 409u);
        }
        if (w > 1e-4) {
            cov = max(cov, coverage_from_sdf(arc_d - w * 0.5, smoothness));
        }
    }
    return cov;
}

// Unified post-pattern blade scraping (Kezuri) in document coordinates (`apply_kezuri` mirror).
fn st_apply_kezuri(cov: f32, local_p: vec2<f32>, ink: f32, strength: f32, scrape_angle_rad: f32, seed: u32) -> f32 {
    if (strength <= 1e-4 || cov <= 1e-5) {
        return cov;
    }
    let sin_s = sin(scrape_angle_rad);
    let cos_s = cos(scrape_angle_rad);
    let sx = local_p.x * cos_s + local_p.y * sin_s;
    let sy = -local_p.x * sin_s + local_p.y * cos_s;
    let kseed = seed + 777u;
    let gy_f = sy * 0.9;
    let gy0 = i32(floor(gy_f));
    let fy = gy_f - f32(gy0);
    let wy = fy * fy * (3.0 - 2.0 * fy);
    let n0 = st_value_noise_1d(sx * 0.045, gy0, kseed) * 0.5 + 0.5;
    let n1 = st_value_noise_1d(sx * 0.045, gy0 + 1, kseed) * 0.5 + 0.5;
    let blade_long = mix(n0, n1, wy);
    let fine = st_value_noise_1d(sx * 0.16, gy0 * 3 + 11, kseed + 31u) * 0.5 + 0.5;
    let scratch = blade_long * 0.72 + fine * 0.28;
    let edge_boost = 1.0 + (1.0 - clamp(ink, 0.0, 1.0)) * 0.65;
    let cut_thresh = clamp(strength * 0.85 * edge_boost, 0.0, 0.98);
    let keep = clamp((scratch - cut_thresh) / 0.08 + 0.5, 0.0, 1.0);
    return cov * keep;
}

// Core procedural screentone evaluation at document pixel `d`, returning straight-alpha RGBA.
fn screentone_tone(d: vec2<i32>, loc: vec2<i32>) -> vec4<f32> {
    let doc_x = f32(d.x) + 0.5;
    let doc_y = f32(d.y) + 0.5;

    // Unpack primary uniform parameters from `op`:
    // op.p0 = (spacing_x, angle_rad, origin_x, origin_y)
    // op.p1 = (packed_bits, dot_size, smoothness, density)
    // op.p2 = (spacing_y, grad_angle_rad, center_x, center_y)
    // op.p3 = (bounds_w, bounds_h, line_width, cross_angle_rad)
    let spacing_x = clamp(op.p0.x, 1.0, 2000.0);
    let angle_rad = op.p0.y;
    let origin_x = op.p0.z;
    let origin_y = op.p0.w;

    let packed_bits = u32(max(op.p1.x, 0.0));
    let dot_shape = packed_bits & 3u;
    let sat_shape = (packed_bits >> 2u) & 3u;
    let sat_enabled = ((packed_bits >> 4u) & 1u) != 0u;
    var sat_count = clamp(i32((packed_bits >> 5u) & 7u), 1, 8);
    let grad_type = (packed_bits >> 8u) & 7u;
    let grad_reverse = ((packed_bits >> 11u) & 1u) != 0u;
    let grad_color_trans = ((packed_bits >> 12u) & 1u) != 0u;
    let sat_even = ((packed_bits >> 13u) & 1u) != 0u;

    let dot_size = max(op.p1.y, 0.0);
    let smoothness = clamp(op.p1.z, 0.0, 1.0);
    let density = clamp(op.p1.w, 0.0, 1.0);

    let spacing_y = clamp(select(spacing_x, op.p2.x, op.p2.x >= 1.0), 1.0, 2000.0);
    let grad_angle_rad = op.p2.y;
    let cx = op.p2.z;
    let cy = op.p2.w;

    let bw = max(op.p3.x, 1.0);
    let bh = max(op.p3.y, 1.0);
    let line_width = max(op.p3.z, 0.0);
    let cross_angle_rad = op.p3.w;

    let seed = bitcast<u32>(op.fill);
    let fg = op.color;
    let bg = op.p4;

    // Extended parameters from LUT row 0 when present (lut_at(18) > 0.5), else defaults.
    let has_ext = lut_at(18) > 0.5;
    let aspect_x = select(1.0, lut_at(0), has_ext);
    let aspect_y = select(1.0, lut_at(1), has_ext);
    let roundness = select(0.0, lut_at(2), has_ext);
    let row_offset = select(0.0, lut_at(3), has_ext);
    let rot_canvas_rad = select(0.0, lut_at(4), has_ext);
    let rot_pattern_rad = select(0.0, lut_at(5), has_ext);
    let jitter_pos = select(0.0, lut_at(6), has_ext);
    let jitter_size = select(0.0, lut_at(7), has_ext);
    let merge_factor = select(0.0, lut_at(8), has_ext);
    let sat_size = select(4.0, lut_at(9), has_ext);
    let sat_distance = select(18.0, lut_at(10), has_ext);
    let sat_angle_rad = select(0.0, lut_at(11), has_ext);
    let sat_stretch = select(0.0, lut_at(12), has_ext);
    let grad_midpoint = select(0.5, lut_at(13), has_ext);
    let grad_size_start = select(1.0, lut_at(14), has_ext);
    let grad_size_end = select(0.0, lut_at(15), has_ext);
    let grad_stretch_start = select(1.0, lut_at(16), has_ext);
    let grad_stretch_end = select(0.0, lut_at(17), has_ext);
    let use_shading = select(0.0, lut_at(19), has_ext) > 0.5;
    let brightness = select(0.0, lut_at(20), has_ext);
    let contrast = select(1.0, lut_at(21), has_ext);
    let white_thresh = select(0.85, lut_at(22), has_ext);
    let black_thresh = select(0.08, lut_at(23), has_ext);
    let gamma = select(1.0, lut_at(24), has_ext);
    let preserve_lines = select(0.0, lut_at(25), has_ext) > 0.5;
    let line_thresh = select(0.24, lut_at(26), has_ext);
    let line_thick = select(1.0, lut_at(27), has_ext);
    let equalize_area = select(0.0, lut_at(29), has_ext);
    let auto_dot_size = select(0.0, lut_at(30), has_ext);
    let posterize_steps = select(0.0, lut_at(31), has_ext);
    let scrape_strength = clamp(select(0.0, lut_at(32), has_ext), 0.0, 1.0);
    // Block B extended parameters strictly within `lut_at(33..=47)`.
    let line_wobble = clamp(select(0.0, lut_at(33), has_ext), 0.0, 1.0);
    let line_wave_freq = clamp(select(1.0, lut_at(34), has_ext), 0.1, 10.0);
    let line_dash = clamp(select(0.0, lut_at(35), has_ext), 0.0, 1.0);
    let line_progressive = select(0.0, lut_at(36), has_ext) > 0.5;
    let focus_inner_radius = clamp(select(0.0, lut_at(37), has_ext), 0.0, 2000.0);
    let scrape_angle_rad = select(0.0, lut_at(38), has_ext);
    // Block C extended parameters strictly within `lut_at(48..=63)` (`0..=47` untouched).
    let dot_shape_ext = select(dot_shape, u32(round(max(lut_at(48), 0.0))), has_ext);
    let sand_aspect_x = clamp(select(1.0, lut_at(49), has_ext), 0.1, 10.0);
    let sand_aspect_y = clamp(select(1.0, lut_at(50), has_ext), 0.1, 10.0);
    let sand_octaves_mix = clamp(select(0.35, lut_at(51), has_ext), 0.0, 1.0);
    let custom_tex_scale = clamp(select(1.0, lut_at(52), has_ext), 0.05, 20.0);
    let ink_opacity = clamp(select(1.0, lut_at(53), has_ext), 0.0, 1.0);
    let pat_w = select(0.0, lut_at(54), has_ext);
    let pat_h = select(0.0, lut_at(55), has_ext);
    let has_grad_pts = select(0.0, lut_at(56), has_ext) > 0.5;
    let grad_start = vec2<f32>(select(0.0, lut_at(57), has_ext), select(0.0, lut_at(58), has_ext));
    let grad_end = vec2<f32>(select(0.0, lut_at(59), has_ext), select(0.0, lut_at(60), has_ext));
    sat_count = select(sat_count, clamp(i32(lut_at(28)), 1, 8), has_ext);

    // 1. Relative coordinate from bounds center in canvas-rotated frame
    let rel_x = doc_x - cx;
    let rel_y = doc_y - cy;
    let sin_canvas = sin(rot_canvas_rad);
    let cos_canvas = cos(rot_canvas_rad);
    let unshifted_x = rel_x * cos_canvas + rel_y * sin_canvas;
    let unshifted_y = -rel_x * sin_canvas + rel_y * cos_canvas;

    // 2. Gradient factor at unshifted coordinate
    let gf = compute_screentone_grad_factor(
        unshifted_x,
        unshifted_y,
        bw,
        bh,
        grad_type,
        grad_angle_rad,
        grad_reverse,
        grad_midpoint,
        has_grad_pts,
        grad_start,
        grad_end,
    );
    var mod_size = 1.0;
    var mod_aspect_x = aspect_x;
    var mod_aspect_y = aspect_y;
    if (grad_type != 0u) {
        mod_size = mix(grad_size_start, grad_size_end, gf);
        let stretch_mod = mix(grad_stretch_start, grad_stretch_end, gf);
        mod_aspect_x = mod_aspect_x * stretch_mod;
        mod_aspect_y = mod_aspect_y * stretch_mod;
    }

    var cur_fg = fg;
    if (grad_color_trans && grad_type != 0u) {
        cur_fg = vec4<f32>(mix(fg.rgb, bg.rgb, gf), fg.a);
    }

    // 3. Apply lattice origin shift and 2D grid rotation (`angle_rad`)
    let local_x = unshifted_x - origin_x;
    let local_y = unshifted_y - origin_y;
    let sin_ang = sin(angle_rad);
    let cos_ang = cos(angle_rad);
    let grid_x = select(local_x * cos_ang + local_y * sin_ang, local_x, angle_rad == 0.0);
    let grid_y = select(-local_x * sin_ang + local_y * cos_ang, local_y, angle_rad == 0.0);
    let grid_p = vec2<f32>(grid_x, grid_y);

    // 4. Evaluate pattern coverage across all 12 patterns (`op.kind` = 0..11)
    var cov = 0.0;
    var ink = 1.0;
    var solid_line = false;

    if (use_shading) {
        let dims = max(vec2<i32>(chunk.size), vec2<i32>(1));
        let luma_eff = st_load_luma(loc, dims);
        var eff_luma = luma_eff;
        if (preserve_lines) {
            let pl = st_delined_luma(loc, dims, luma_eff, line_thresh, line_thick);
            solid_line = pl.x > 0.5;
            eff_luma = pl.y;
        }
        if (!solid_line) {
            let base_luma = clamp(eff_luma + brightness, 0.0, 1.0);
            let g = select(pow(base_luma, gamma), base_luma, abs(gamma - 1.0) < 1e-4);
            let luma_adj = clamp((g - 0.5) * contrast + 0.5, 0.0, 1.0);
            if (luma_adj >= white_thresh) {
                ink = 0.0;
            } else if (luma_adj <= black_thresh) {
                ink = 1.0;
            } else {
                ink = clamp((white_thresh - luma_adj) / max(white_thresh - black_thresh, 1e-5), 0.0, 1.0);
            }
            if (posterize_steps >= 2.0 && ink > 0.0 && ink < 1.0) {
                ink = ceil(ink * posterize_steps) / posterize_steps;
            }
        }
    }

    if (!solid_line) {
        ink = clamp(ink * ink_opacity, 0.0, 1.0);
    }

    if (!solid_line && ink > 1e-5) {
        switch op.kind {
            case 1: { // PatternType::Lines
                let width = max(line_width * mod_size * density * ink, 0.0);
                let sp = max(spacing_y, 1.0);
                cov = st_eval_line_set(
                    grid_x, grid_y, sp, width, smoothness,
                    line_wobble, line_wave_freq, line_dash, jitter_pos, jitter_size, seed, 0u,
                );
            }
            case 2: { // PatternType::Crosshatch
                let a2_rad = angle_rad + cross_angle_rad;
                let sin2 = sin(a2_rad);
                let cos2 = cos(a2_rad);
                let lx2 = local_x * cos2 + local_y * sin2;
                let ly2 = -local_x * sin2 + local_y * cos2;
                let sp = max(spacing_y, 1.0);
                if (!line_progressive) {
                    let width = max(line_width * mod_size * density * ink, 0.0);
                    let c1 = st_eval_line_set(
                        grid_x, grid_y, sp, width, smoothness,
                        line_wobble, line_wave_freq, line_dash, jitter_pos, jitter_size, seed, 0u,
                    );
                    let c2 = st_eval_line_set(
                        lx2, ly2, sp, width, smoothness,
                        line_wobble, line_wave_freq, line_dash, jitter_pos, jitter_size, seed, 31337u,
                    );
                    cov = max(c1, c2);
                } else {
                    let scale = max(line_width * mod_size * density, 0.0);
                    if (scale > 1e-4) {
                        if (ink > 0.08) {
                            let w1 = scale * (0.35 + 0.65 * clamp((ink - 0.08) / 0.30, 0.0, 1.0));
                            cov = max(cov, st_eval_line_set(
                                grid_x, grid_y, sp, w1, smoothness,
                                line_wobble, line_wave_freq, line_dash, jitter_pos, jitter_size, seed, 0u,
                            ));
                        }
                        if (ink > 0.38) {
                            let w2 = scale * (0.35 + 0.65 * clamp((ink - 0.38) / 0.30, 0.0, 1.0));
                            cov = max(cov, st_eval_line_set(
                                lx2, ly2, sp, w2, smoothness,
                                line_wobble, line_wave_freq, line_dash, jitter_pos, jitter_size, seed, 31337u,
                            ));
                        }
                        if (ink > 0.68) {
                            let a3_rad = angle_rad + ST_PI * 0.25;
                            let sin3 = sin(a3_rad);
                            let cos3 = cos(a3_rad);
                            let lx3 = local_x * cos3 + local_y * sin3;
                            let ly3 = -local_x * sin3 + local_y * cos3;
                            let w3 = scale * (0.35 + 0.65 * clamp((ink - 0.68) / 0.32, 0.0, 1.0));
                            cov = max(cov, st_eval_line_set(
                                lx3, ly3, sp, w3, smoothness,
                                line_wobble, line_wave_freq, line_dash, jitter_pos, jitter_size, seed, 62674u,
                            ));
                        }
                    }
                }
            }
            case 12: { // PatternType::FocusLines
                let base_w = max(line_width * mod_size * density * ink, 0.0);
                cov = st_eval_focus_lines(
                    grid_x, grid_y, spacing_x, spacing_y, base_w, smoothness,
                    focus_inner_radius, line_wobble, line_wave_freq, line_dash, jitter_pos, jitter_size, seed,
                );
            }
            case 13: { // PatternType::SandNoise
                let target_cov = clamp(ink * density * mod_size, 0.0, 1.0);
                cov = st_eval_sand_noise(
                    grid_x, grid_y, spacing_x, spacing_y,
                    sand_aspect_x, sand_aspect_y, sand_octaves_mix, target_cov, smoothness, seed,
                );
            }
            case 14: { // PatternType::CustomTexture
                let target_cov = clamp(ink * density, 0.0, 1.0);
                cov = st_eval_custom_texture(
                    grid_x, grid_y, spacing_x, custom_tex_scale, mod_size,
                    mod_aspect_x, mod_aspect_y, target_cov, smoothness, pat_w, pat_h,
                );
            }
        case 3: { // PatternType::Noise
            let cx_idx = i32(floor(grid_x / spacing_x));
            let cy_idx = i32(floor(grid_y / spacing_y));
            for (var dy = -1; dy <= 1; dy = dy + 1) {
                for (var dx = -1; dx <= 1; dx = dx + 1) {
                    let ix = cx_idx + dx;
                    let iy = cy_idx + dy;
                    let h1 = hash_coord(ix, iy, seed);
                    if (h1 > density) { continue; }
                    let h2 = hash_coord(ix + 300, iy + 300, seed);
                    let h3 = hash_coord(ix + 700, iy + 700, seed);
                    let jx = (h2 - 0.5) * spacing_x * (jitter_pos * 0.01 + 0.8);
                    let jy = (h3 - 0.5) * spacing_y * (jitter_pos * 0.01 + 0.8);
                    let dot_c = vec2<f32>((f32(ix) + 0.5) * spacing_x + jx, (f32(iy) + 0.5) * spacing_y + jy);
                    let sz = max(dot_size * (1.0 + (h2 - 0.5) * jitter_size * 0.02) * mod_size * ink, 0.0);
                    let dist = length(grid_p - dot_c) - sz;
                    cov = max(cov, coverage_from_sdf(dist, smoothness));
                }
            }
        }
        case 4: { // PatternType::GaussianNoise
            let g_seed = seed + 137u;
            let cx_idx = i32(floor(grid_x / spacing_x));
            let cy_idx = i32(floor(grid_y / spacing_y));
            for (var dy = -1; dy <= 1; dy = dy + 1) {
                for (var dx = -1; dx <= 1; dx = dx + 1) {
                    let ix = cx_idx + dx;
                    let iy = cy_idx + dy;
                    let h1 = hash_coord(ix, iy, g_seed);
                    if (h1 > density) { continue; }
                    let g = hash_gaussian(ix, iy, g_seed);
                    let dot_c = vec2<f32>(
                        (f32(ix) + 0.5) * spacing_x + g.x * spacing_x * 0.4,
                        (f32(iy) + 0.5) * spacing_y + g.y * spacing_y * 0.4,
                    );
                    let sz = max(dot_size * (0.6 + h1 * 0.8) * mod_size * ink, 0.0);
                    let dist = length(grid_p - dot_c) - sz;
                    cov = max(cov, coverage_from_sdf(dist, smoothness));
                }
            }
        }
        case 5: { // PatternType::Stipple
            let s_seed = seed + 999u;
            let cx_idx = i32(round(grid_x / spacing_x));
            let cy_idx = i32(round(grid_y / spacing_y));
            for (var dy = -1; dy <= 1; dy = dy + 1) {
                for (var dx = -1; dx <= 1; dx = dx + 1) {
                    let ix = cx_idx + dx;
                    let iy = cy_idx + dy;
                    let h_keep = hash_coord(ix, iy, s_seed);
                    if (h_keep > density * ink) { continue; }
                    let h_jx = hash_coord(ix + 100, iy, s_seed);
                    let h_jy = hash_coord(ix + 200, iy, s_seed);
                    let h_sz = hash_coord(ix + 500, iy, s_seed);
                    var dot_cx = f32(ix) * spacing_x + (h_jx - 0.5) * jitter_pos * 0.005 * spacing_x;
                    let dot_cy = f32(iy) * spacing_y + (h_jy - 0.5) * jitter_pos * 0.005 * spacing_y;
                    if ((iy & 1) != 0) {
                        dot_cx = dot_cx + spacing_x * row_offset;
                    }
                    let sz = max(dot_size * (0.5 + h_sz * 0.5) * mod_size, 0.0);
                    let dist = eval_shape_sdf(
                        grid_p - vec2<f32>(dot_cx, dot_cy),
                        dot_shape,
                        sz,
                        mod_aspect_x,
                        mod_aspect_y,
                        roundness,
                        rot_pattern_rad,
                    );
                    cov = max(cov, coverage_from_sdf(dist, smoothness));
                }
            }
        }
        case 6: { // PatternType::Hexgrid
            let hy = spacing_y * 0.8660254;
            let cy_idx = i32(round(grid_y / hy));
            let size = select(
                max(dot_size * mod_size * density * st_area_ink(ink, equalize_area, auto_dot_size), 0.0),
                st_auto_size(spacing_x * hy, ink * density, 2.598076) * mod_size,
                auto_dot_size > 0.5,
            );
            for (var dy = -1; dy <= 1; dy = dy + 1) {
                let iy = cy_idx + dy;
                let cell_y = f32(iy) * hy;
                let row_shift = select(0.0, spacing_x * 0.5, (iy & 1) != 0);
                let cx_idx = i32(round((grid_x - row_shift) / spacing_x));
                for (var dx = -1; dx <= 1; dx = dx + 1) {
                    let ix = cx_idx + dx;
                    let cell_x = f32(ix) * spacing_x + row_shift;
                    let dist = eval_shape_sdf(
                        grid_p - vec2<f32>(cell_x, cell_y),
                        3u, // DotShape::Hexagon
                        size,
                        mod_aspect_x,
                        mod_aspect_y,
                        roundness,
                        rot_pattern_rad,
                    );
                    cov = max(cov, coverage_from_sdf(dist, smoothness));
                }
            }
        }
        case 7: { // PatternType::Checker
            let ix = i32(floor(grid_x / spacing_x));
            let iy = i32(floor(grid_y / spacing_y));
            if (((ix + iy) & 1) == 0) {
                let cell_c = vec2<f32>((f32(ix) + 0.5) * spacing_x, (f32(iy) + 0.5) * spacing_y);
                let size = max(spacing_x * 0.45 * mod_size * density * st_area_ink(ink, equalize_area, auto_dot_size), 0.0);
                if (size > 1e-4) {
                    let dist = eval_shape_sdf(
                        grid_p - cell_c,
                        1u, // DotShape::Square
                        size,
                        mod_aspect_x,
                        mod_aspect_y,
                        roundness,
                        rot_pattern_rad,
                    );
                    cov = coverage_from_sdf(dist, smoothness);
                }
            }
        }
        case 8: { // PatternType::Concentric
            let r = length(grid_p);
            let width = max(line_width * mod_size * density * ink, 0.0);
            if (width > 1e-4) {
                let sp = max(spacing_x, 1.0);
                let dist = abs(rem_euclid(r, sp) - sp * 0.5) - width * 0.5;
                cov = coverage_from_sdf(dist, smoothness);
            }
        }
        case 9, 10, 11: { // PatternType::Stars (9), Hearts (10), Triangles (11)
            let cy_idx = i32(round(grid_y / spacing_y));
            let sz = select(
                max(dot_size * mod_size * density * st_area_ink(ink, equalize_area, auto_dot_size), 0.0),
                st_auto_size(spacing_x * spacing_y, ink * density, st_area_k(op.kind, dot_shape)) * mod_size,
                auto_dot_size > 0.5,
            );
            for (var dy = -1; dy <= 1; dy = dy + 1) {
                let iy = cy_idx + dy;
                let row_shift = select(0.0, spacing_x * row_offset, (iy & 1) != 0);
                let cx_idx = i32(round((grid_x - row_shift) / spacing_x));
                for (var dx = -1; dx <= 1; dx = dx + 1) {
                    let ix = cx_idx + dx;
                    var dot_cx = f32(ix) * spacing_x + row_shift;
                    var dot_cy = f32(iy) * spacing_y;
                    if (jitter_pos > 0.0) {
                        dot_cx = dot_cx + (hash_coord(ix, iy, seed) - 0.5) * jitter_pos * 0.005 * spacing_x;
                        dot_cy = dot_cy + (hash_coord(ix + 1000, iy, seed) - 0.5) * jitter_pos * 0.005 * spacing_y;
                    }
                    let dist = eval_special_shape_sdf(
                        grid_p - vec2<f32>(dot_cx, dot_cy),
                        op.kind,
                        sz,
                        mod_aspect_x,
                        mod_aspect_y,
                        roundness,
                        rot_pattern_rad,
                    );
                    cov = max(cov, coverage_from_sdf(dist, smoothness));
                }
            }
        }
        default: { // PatternType::Dots (0) + Orbital Satellites
            if (dot_shape_ext == 4u) { // DotShape::Euclidean (O(1) analytical SDF)
                let t = clamp(ink * density * mod_size, 0.0, 1.0);
                if (t <= 1e-5) {
                    cov = 0.0;
                } else if (t >= 1.0 - 1e-5) {
                    cov = 1.0;
                } else {
                    let sp_x = max(spacing_x, 1.0);
                    let sp_y = max(spacing_y, 1.0);
                    let u = grid_x / sp_x;
                    let v = grid_y / sp_y;
                    let tau = 2.0 * ST_PI;
                    let e = 0.5 * (cos(u * tau) + cos(v * tau));
                    let thresh = st_euclidean_threshold(t);
                    let de_dx = -(ST_PI / sp_x) * sin(u * tau);
                    let de_dy = -(ST_PI / sp_y) * sin(v * tau);
                    let grad = max(length(vec2<f32>(de_dx, de_dy)), (ST_PI / max(sp_x, sp_y)) * 0.25);
                    var min_d = (thresh - e) / grad;
                    if (sat_enabled) {
                        let calibrated = st_area_ink(ink, equalize_area, auto_dot_size);
                        let merge = clamp(merge_factor, 0.0, 1.0);
                        let k_scale = select(density * calibrated, sqrt(t), auto_dot_size > 0.5);
                        let ssize = max((sat_size * k_scale + merge * sp_x * 0.4 * k_scale) * mod_size, 0.0);
                        if (ssize > 0.05) {
                            let sdist = sat_distance * (1.0 - merge * 0.6);
                            let smooth_k = merge * min(sp_x, sp_y) * 0.35;
                            let dot_cx = round(u) * sp_x;
                            let dot_cy = round(v) * sp_y;
                            let sin_sat = sin(sat_angle_rad);
                            let cos_sat = cos(sat_angle_rad);
                            var cross_dirs = array<vec2<f32>, 4>(
                                vec2<f32>(0.0, -1.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(-1.0, 0.0)
                            );
                            for (var si = 0; si < sat_count; si = si + 1) {
                                var dir = vec2<f32>(0.0, 0.0);
                                if (sat_even) {
                                    let th = sat_angle_rad + 6.283185307 * f32(si) / f32(max(sat_count, 1));
                                    dir = vec2<f32>(sin(th), -cos(th));
                                } else {
                                    let c = cross_dirs[min(si, 3)];
                                    dir = vec2<f32>(c.x * cos_sat - c.y * sin_sat, c.x * sin_sat + c.y * cos_sat);
                                }
                                var sp = grid_p - (vec2<f32>(dot_cx, dot_cy) + dir * sdist);
                                if (sat_stretch > 0.0) {
                                    let rot_sx = sp.x * dir.x + sp.y * dir.y;
                                    let rot_sy = -sp.x * dir.y + sp.y * dir.x;
                                    let scaled = rot_sx / max(1.0 + sat_stretch, 0.01);
                                    sp = vec2<f32>(scaled * dir.x - rot_sy * dir.y, scaled * dir.y + rot_sy * dir.x);
                                }
                                let ds = eval_shape_sdf(
                                    sp, sat_shape, ssize,
                                    mod_aspect_x, mod_aspect_y, roundness, rot_pattern_rad,
                                );
                                min_d = sdf_smooth_min(min_d, ds, smooth_k);
                            }
                        }
                    }
                    cov = coverage_from_sdf(min_d, smoothness);
                }
            } else {
            let eff_ink = ink;
            let cov_target = clamp(eff_ink * density, 0.0, 1.0);
            let calibrated = st_area_ink(eff_ink, equalize_area, auto_dot_size);
            let k_main = st_area_k(0, dot_shape_ext);
            let k_sat = st_area_k(0, sat_shape);
            var base_rad = 0.0;
            var ssize_base = 0.0;
            var k_scale = 0.0;
            if (auto_dot_size > 0.5) {
                let sat_ratio = select(0.0, sat_size / max(dot_size, 0.05), sat_enabled);
                let nf = f32(sat_count);
                let norm = 1.0 / sqrt(1.0 + nf * sat_ratio * sat_ratio * k_sat / k_main);
                let r = st_auto_size(spacing_x * spacing_y, cov_target, k_main) * norm;
                base_rad = r;
                ssize_base = r * sat_ratio;
                k_scale = sqrt(cov_target);
            } else {
                base_rad = dot_size * density * calibrated;
                ssize_base = sat_size * density * calibrated;
                k_scale = density * calibrated;
            }
            let merge = clamp(merge_factor, 0.0, 1.0);
            let psize = max((base_rad + merge * spacing_x * 0.2 * k_scale) * mod_size, 0.0);
            let ssize = max((ssize_base + merge * spacing_x * 0.4 * k_scale) * mod_size, 0.0);
            let sdist = sat_distance * (1.0 - merge * 0.6);
            let smooth_k = merge * min(spacing_x, spacing_y) * 0.35;
            let min_sp = max(min(spacing_x, spacing_y), 0.01);
            let stretch_gain = max(max(mod_aspect_x, mod_aspect_y), 1.0);
            let sat_gain = 1.0 + max(sat_stretch, 0.0);
            let jitter_pad = max(jitter_pos, 0.0) * 0.0025 * max(spacing_x, spacing_y);
            let max_reach = psize * stretch_gain
                + select(0.0, sdist + ssize * sat_gain * stretch_gain, sat_enabled && ssize > 0.05)
                + jitter_pad + smooth_k;
            let search_r = clamp(i32(ceil(max_reach / min_sp - 0.5)), 1, 3);
            let sin_sat = sin(sat_angle_rad);
            let cos_sat = cos(sat_angle_rad);
            var cross_dirs = array<vec2<f32>, 4>(
                vec2<f32>(0.0, -1.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(-1.0, 0.0)
            );

            let cy_idx = i32(round(grid_y / spacing_y));
            var min_d = F32_MAX;
            for (var dy = -search_r; dy <= search_r; dy = dy + 1) {
                let iy = cy_idx + dy;
                let row_shift = select(0.0, spacing_x * row_offset, (iy & 1) != 0);
                let cx_idx = i32(round((grid_x - row_shift) / spacing_x));
                for (var dx = -search_r; dx <= search_r; dx = dx + 1) {
                    let ix = cx_idx + dx;
                    var dot_cx = f32(ix) * spacing_x + row_shift;
                    var dot_cy = f32(iy) * spacing_y;
                    if (jitter_pos > 0.0) {
                        dot_cx = dot_cx + (hash_coord(ix, iy, seed) - 0.5) * jitter_pos * 0.005 * spacing_x;
                        dot_cy = dot_cy + (hash_coord(ix + 1000, iy, seed) - 0.5) * jitter_pos * 0.005 * spacing_y;
                    }
                    var final_size = psize;
                    if (jitter_size > 0.0) {
                        let jval = hash_coord(ix + 5000, iy + 5000, seed);
                        final_size = final_size * max(1.0 + (jval - 0.5) * jitter_size * 0.02, 0.0);
                    }
                    var cell_d = eval_shape_sdf(
                        grid_p - vec2<f32>(dot_cx, dot_cy), dot_shape_ext, final_size,
                        mod_aspect_x, mod_aspect_y, roundness, rot_pattern_rad,
                    );
                    if (sat_enabled && ssize > 0.05) {
                        for (var si = 0; si < sat_count; si = si + 1) {
                            var dir = vec2<f32>(0.0, 0.0);
                            if (sat_even) {
                                let th = sat_angle_rad + 6.283185307 * f32(si) / f32(max(sat_count, 1));
                                dir = vec2<f32>(sin(th), -cos(th));
                            } else {
                                let c = cross_dirs[min(si, 3)];
                                dir = vec2<f32>(c.x * cos_sat - c.y * sin_sat, c.x * sin_sat + c.y * cos_sat);
                            }
                            var sp = grid_p - (vec2<f32>(dot_cx, dot_cy) + dir * sdist);
                            if (sat_stretch > 0.0) {
                                let rot_sx = sp.x * dir.x + sp.y * dir.y;
                                let rot_sy = -sp.x * dir.y + sp.y * dir.x;
                                let scaled = rot_sx / max(1.0 + sat_stretch, 0.01);
                                sp = vec2<f32>(scaled * dir.x - rot_sy * dir.y, scaled * dir.y + rot_sy * dir.x);
                            }
                            let ds = eval_shape_sdf(
                                sp, sat_shape, ssize,
                                mod_aspect_x, mod_aspect_y, roundness, rot_pattern_rad,
                            );
                            cell_d = sdf_smooth_min(cell_d, ds, smooth_k);
                        }
                    }
                    min_d = sdf_smooth_min(min_d, cell_d, smooth_k * 0.5);
                }
            }
            cov = coverage_from_sdf(min_d, smoothness);
            }
        }
        }
        cov = st_apply_kezuri(cov, vec2<f32>(local_x, local_y), ink, scrape_strength, scrape_angle_rad, seed);
    }

    if (solid_line) {
        cov = 1.0;
    }

    cov = clamp(cov, 0.0, 1.0);

    // 5. Blend foreground and background matching `algo/screentone.rs` straight-alpha semantics
    if (bg.a <= 0.001) {
        let alpha = cov * cur_fg.a;
        if (alpha <= 1e-6) {
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }
        return vec4<f32>(cur_fg.rgb, alpha);
    }
    // Premultiplied alpha: no dark halo over translucent backgrounds.
    let out_a = mix(bg.a, cur_fg.a, cov);
    if (out_a <= 1e-6) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let bg_w = bg.a * (1.0 - cov);
    let fg_w = cur_fg.a * cov;
    return vec4<f32>(
        (bg.r * bg_w + cur_fg.r * fg_w) / out_a,
        (bg.g * bg_w + cur_fg.g * fg_w) / out_a,
        (bg.b * bg_w + cur_fg.b * fg_w) / out_a,
        out_a,
    );
}

// Fragment entry point for `Kernel::Screentone`: evaluates the procedural screentone
// and applies the layer's mask (`mask_value(d)`).
@fragment
fn fs_screentone(in: VOut) -> @location(0) vec4<f32> {
    let loc = local(in.pos);
    let d = doc_px(loc);
    var c = screentone_tone(d, loc);
    c.a = c.a * mask_value(d);
    return c;
}
