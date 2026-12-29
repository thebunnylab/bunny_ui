//! The shader sources every GPU tier compiles, and the coverage math
//! they all evaluate.
//!
//! One body, two dialects. A tier brings its own prelude — desktop GL
//! speaks `#version 330 core`, a browser speaks `#version 300 es` and
//! must name its precisions — and the text below is the same string
//! for both. That is the point: the rasterizer next door is the
//! oracle, these are its transliteration, and a second copy of the
//! same ramp is a second thing to drift.
//!
//! The vulkan tier is the counter-example. Its GLSL lives on disk
//! because SPIR-V is baked, and it has diverged into a hand-kept
//! twin — `gl_VertexIndex`, push constants, no flip. Two copies of
//! this math already exist. There must not be a third.

/// Desktop GL: the core profile the linux tier asks for.
pub const PRELUDE_330: &str = r#"#version 330 core
"#;

/// The browser: GLSL ES 3.00. The three precisions are not decoration.
/// A fragment stage in ES has NO default float precision and will not
/// compile without one; `texelFetch` addresses a four-thousand-texel
/// atlas with an int; and `gl_FragCoord` inherits the default float,
/// which is the snapping contract itself.
pub const PRELUDE_300ES: &str = r#"#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
"#;

// MARK: - Shaders (compiled at runtime; the structs above, as attributes)

// The coverage math is the CPU raster's, rewritten once — the same
// kernels the windows shell ships in HLSL, spoken in GLSL 330:
// `clamp(0.5 - sdf, 0, 1)` IS `clamp(radius - distance + 0.5, 0, 1)`
// for the rounded corner, and the full signed distance (outside +
// inside terms) reproduces the straight spans exactly. The instance
// arrives as divisor-1 attributes; the per-run base is the byte offset
// the attrib pointers carry — no shader-side index at all. Colors are
// normalized ubyte attributes (exactly c/255). `gl_FragCoord` counts
// from the bottom — every fragment flips into the raster's top-left
// space first, keeping the +0.5 pixel center intact.

pub const SHARED_FRAG: &str = r#"
layout(std140) uniform Frame {
    vec2 viewport;
};
layout(std140) uniform Round {
    vec4 round_box;
    vec4 round_radii;
};

// which of the four a pixel answers to: the box's own midpoint splits
// it in quarters, and a pixel far from every corner reads the same
// coverage whichever radius it picked — a straight edge does not
// depend on it
float corner_at(vec2 p, vec4 rect, vec4 radii) {
    vec2 mid = (rect.xy + rect.zw) * 0.5;
    return p.x < mid.x ? (p.y < mid.y ? radii.x : radii.w)
                       : (p.y < mid.y ? radii.y : radii.z);
}

float rect_sdf(vec2 p, vec4 rect, vec4 radii) {
    float radius = corner_at(p, rect, radii);
    vec2 shifted = max(rect.xy + radius - p, p - (rect.zw - radius));
    float outside = length(max(shifted, vec2(0.0)));
    float inside = min(max(shifted.x, shifted.y), 0.0);
    return outside + inside - radius;
}

float rect_cov(vec2 p, vec4 rect, vec4 radii) {
    return clamp(0.5 - rect_sdf(p, rect, radii), 0.0, 1.0);
}

// the curve that softens the run's clip. radius 0 is the straight
// rectangle the quad clamp already cut — and multiplying by 1.0 is
// exact, so a scene without a rounded clip leaves both shaders
// untouched, bit for bit
float clip_cov(vec2 p) {
    return any(greaterThan(round_radii, vec4(0.0)))
        ? rect_cov(p, round_box, round_radii)
        : 1.0;
}

// gl_FragCoord counts from the bottom-left; the raster counts from the
// top — flip once, the +0.5 pixel center survives the mirror
vec2 raster_p() {
    return vec2(gl_FragCoord.x, viewport.y - gl_FragCoord.y);
}
"#;

pub const RECT_VERT: &str = r#"
layout(std140) uniform Frame {
    vec2 viewport;
};

in vec4 a_rect;
in vec4 a_clip;
in vec4 a_params;
in vec4 a_color;
in vec4 a_color2;
in vec2 a_point2;
in vec4 a_radii;

flat out vec4 v_rect;
flat out vec4 v_params;
flat out vec4 v_color;
flat out vec4 v_color2;
flat out vec2 v_point2;
flat out vec4 v_radii;

const vec2 unit_corners[6] = vec2[6](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
    vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0)
);

void main() {
    // the clip cuts the QUAD, not the coverage: clips are snapped to
    // integers, so the cut falls between pixel centers — exactly the
    // CPU's integer clip
    vec2 low = max(a_rect.xy, a_clip.xy);
    vec2 high = max(min(a_rect.zw, a_clip.zw), low);
    vec2 corner = unit_corners[gl_VertexID];
    vec2 unit = mix(low, high, corner) / viewport;
    gl_Position = vec4(unit.x * 2.0 - 1.0, 1.0 - unit.y * 2.0, 0.0, 1.0);
    v_rect = a_rect;
    v_params = a_params;
    v_color = a_color;
    v_color2 = a_color2;
    v_point2 = a_point2;
    v_radii = a_radii;
}
"#;

pub const RECT_FRAG_BODY: &str = r#"
flat in vec4 v_rect;
flat in vec4 v_params;
flat in vec4 v_color;
flat in vec4 v_color2;
flat in vec2 v_point2;
flat in vec4 v_radii;
out vec4 out_color;

void main() {
    vec2 p = raster_p();
    // a piece of a longer ramp carries its stretch in the kind's tens
    float band = floor(v_params.z / 10.0);
    float kind = v_params.z - band * 10.0;
    float coverage;
    if (kind == 0.0) {
        // fill: the cpu corner ramp, clamp(radius - d + 0.5, 0, 1)
        coverage = rect_cov(p, v_rect, v_radii);
    } else if (kind == 1.0) {
        // stroke: outer coverage minus the inner rect's — the inset
        // keeps the same corner center as the cpu ring, and integer
        // edges keep the straight bars exact and never double-blended
        float thickness = v_params.y;
        vec4 inner = vec4(v_rect.xy + thickness, v_rect.zw - thickness);
        vec4 inner_radii = max(v_radii - thickness, vec4(0.0));
        coverage = clamp(
            rect_cov(p, v_rect, v_radii) - rect_cov(p, inner, inner_radii),
            0.0, 1.0);
    } else if (kind == 2.0) {
        // shadow: quadratic falloff outside the rounded core — the quad
        // arrives pre-expanded, params.w undoes the expansion
        float expansion = v_params.w;
        vec4 base = vec4(v_rect.xy + expansion, v_rect.zw - expansion);
        float corner = corner_at(p, base, v_radii);
        float reach = v_params.y;
        vec2 delta = p - clamp(p, base.xy + corner, base.zw - corner);
        float dist = length(delta) - corner;
        float strength = 1.0 - dist / reach;
        coverage = (dist > 0.0 && dist < reach) ? strength * strength : 0.0;
    } else {
        // the gradients cover the fill's shape and change color per
        // pixel: rings from point2 (params.y and .w are the radii), or
        // a ramp from params to point2. The cpu resolved every number
        // in f64 — this only mixes.
        coverage = rect_cov(p, v_rect, v_radii);
        float raw;
        if (kind == 3.0) {
            float dist = length(p - v_point2);
            raw = (dist - v_params.y) / (v_params.w - v_params.y);
        } else if (kind == 5.0) {
            // the ellipse is a circle in a Y-scaled space; its corner
            // slot carries the aspect, so the cover is the plain box
            coverage = rect_cov(p, v_rect, vec4(0.0));
            vec2 away = p - v_point2;
            float dist = length(vec2(away.x, away.y / v_params.x));
            raw = (dist - v_params.y) / (v_params.w - v_params.y);
        } else {
            vec2 origin = vec2(v_params.y, v_params.w);
            vec2 axis = v_point2 - origin;
            float length2 = dot(axis, axis);
            raw = length2 > 0.0 ? dot(p - origin, axis) / length2 : 1.0;
        }
        // a piece paints its own stretch of the ramp alone: from its
        // start, short of its end — the next piece owns that line
        if (((band == 1.0 || band == 3.0) && raw < 0.0) || (band >= 2.0 && raw >= 1.0)) {
            coverage = 0.0;
        }
        float t = clamp(raw, 0.0, 1.0);
        // the cpu rounds the mixed color to bytes before blending;
        // rounding here keeps the two within one step (the attributes
        // are already c/255 — scale up, round, scale back)
        vec4 mixed = floor(mix(v_color, v_color2, t) * 255.0 + 0.5) / 255.0;
        out_color = vec4(mixed.rgb, mixed.a * coverage * clip_cov(p));
        return;
    }
    out_color = vec4(v_color.rgb, v_color.a * coverage * clip_cov(p));
}
"#;

pub const SPRITE_VERT: &str = r#"
layout(std140) uniform Frame {
    vec2 viewport;
};

in vec4 a_dest;
in vec4 a_tex;
in vec4 a_clip;

flat out vec4 v_dest;
flat out vec4 v_tex;

const vec2 unit_corners[6] = vec2[6](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
    vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0)
);

void main() {
    vec2 low = max(a_dest.xy, a_clip.xy);
    vec2 high = max(min(a_dest.zw, a_clip.zw), low);
    vec2 corner = unit_corners[gl_VertexID];
    vec2 unit = mix(low, high, corner) / viewport;
    gl_Position = vec4(unit.x * 2.0 - 1.0, 1.0 - unit.y * 2.0, 0.0, 1.0);
    v_dest = a_dest;
    v_tex = a_tex;
}
"#;

pub const SPRITE_FRAG_BODY: &str = r#"
flat in vec4 v_dest;
flat in vec4 v_tex;
out vec4 out_color;
uniform sampler2D atlas;

void main() {
    vec2 p = raster_p();
    vec2 texel = v_tex.xy + (floor(p) - floor(v_dest.xy));
    // straight alpha in, straight alpha out — only the coverage moves,
    // and text under a rounded corner loses its square edge at last
    vec4 ink = texelFetch(atlas, ivec2(texel), 0);
    out_color = vec4(ink.rgb, ink.a * clip_cov(p));
}
"#;

/// A premultiplied picture (`RunKind::Premultiplied`): the pixel's centre
/// mapped onto its texels, whatever the two sizes, and read as it is.
/// Every channel already carries its alpha, so the clip's coverage scales
/// all four, and the tier lays it `ONE, ONE_MINUS_SRC_ALPHA`: an 8-bit
/// target rounds that to the compositor's own bytes. A live texture is
/// read this way too, never through its sampler.
pub const PREMULTIPLIED_FRAG_BODY: &str = r#"
flat in vec4 v_dest;
flat in vec4 v_tex;
out vec4 out_color;
uniform sampler2D atlas;

void main() {
    vec2 p = raster_p();
    vec2 ratio = (v_tex.zw - v_tex.xy) / (v_dest.zw - v_dest.xy);
    vec4 ink = texelFetch(atlas, ivec2(v_tex.xy + (p - v_dest.xy) * ratio), 0);
    out_color = ink * clip_cov(p);
}
"#;

/// A feed's sprite: the picture is its own size and the box is another,
/// so the sampler scales — linear — from the pixel's centre in the box
/// to its place in the picture. `v_tex` is the picture's extent, `v_dest`
/// the box; the ratio between them is the scale.
pub const LIVE_FRAG_BODY: &str = r#"
flat in vec4 v_dest;
flat in vec4 v_tex;
out vec4 out_color;
uniform sampler2D atlas;

void main() {
    vec2 p = raster_p();
    vec2 ratio = (v_tex.zw - v_tex.xy) / (v_dest.zw - v_dest.xy);
    vec2 texel = v_tex.xy + (p - v_dest.xy) * ratio;
    vec4 ink = texture(atlas, texel / vec2(textureSize(atlas, 0)));
    out_color = vec4(ink.rgb, ink.a * clip_cov(p));
}
"#;

/// A picture under an affine map: the texel box one texel wider all
/// round, mapped — the fade past the picture's edge lands inside the quad.
pub const TURNED_VERT: &str = r#"
layout(std140) uniform Frame {
    vec2 viewport;
};

in vec4 a_axes;
in vec4 a_origin;
in vec4 a_tex;
in vec4 a_clip;

flat out vec4 v_axes;
flat out vec4 v_origin;
flat out vec4 v_tex;
flat out vec4 v_clip;

const vec2 unit_corners[6] = vec2[6](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
    vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0)
);

void main() {
    vec2 texel = mix(a_tex.xy - 1.0, a_tex.zw + 1.0, unit_corners[gl_VertexID]) - a_tex.xy;
    vec2 p = a_origin.xy + a_axes.xy * texel.x + a_axes.zw * texel.y;
    vec2 unit = p / viewport;
    gl_Position = vec4(unit.x * 2.0 - 1.0, 1.0 - unit.y * 2.0, 0.0, 1.0);
    v_axes = a_axes;
    v_origin = a_origin;
    v_tex = a_tex;
    v_clip = a_clip;
}
"#;

/// The pixel's centre mapped back onto the picture, and the four texels
/// around it summed premultiplied — a texel past the picture's edge is
/// clear, so the turned edge fades over one texel, as the raster's
/// `composite_affine` does it.
pub const TURNED_FRAG_BODY: &str = r#"
flat in vec4 v_axes;
flat in vec4 v_origin;
flat in vec4 v_tex;
flat in vec4 v_clip;
out vec4 out_color;
uniform sampler2D atlas;

void main() {
    vec2 p = raster_p();
    if (any(lessThan(p, v_clip.xy)) || any(greaterThanEqual(p, v_clip.zw))) {
        discard;
    }
    vec4 m = v_axes;
    vec2 d = p - v_origin.xy;
    vec2 local = vec2(m.w * d.x - m.z * d.y, m.x * d.y - m.y * d.x) / (m.x * m.w - m.z * m.y);
    vec2 at = v_tex.xy + local - 0.5;
    vec2 low = floor(at);
    vec2 f = at - low;
    vec4 sum = vec4(0.0);
    for (int dy = 0; dy < 2; dy++) {
        for (int dx = 0; dx < 2; dx++) {
            vec2 texel = low + vec2(float(dx), float(dy));
            float share = (dx == 0 ? 1.0 - f.x : f.x) * (dy == 0 ? 1.0 - f.y : f.y);
            if (share > 0.0 && all(greaterThanEqual(texel, v_tex.xy)) && all(lessThan(texel, v_tex.zw))) {
                vec4 ink = texelFetch(atlas, ivec2(texel), 0);
                sum += share * vec4(ink.rgb * ink.a, ink.a);
            }
        }
    }
    if (sum.a <= 0.0) {
        discard;
    }
    out_color = vec4(sum.rgb / sum.a, sum.a * v_origin.z * clip_cov(p));
}
"#;

// the scene's corner pass: the CPU road multiplies the corner squares
// of its ARGB backing by the rounded-window coverage (premultiplied);
// the GPU twin draws the same four squares with dst *= coverage —
// blend (ZERO, SRC_ALPHA) — over an alpha-carrying surface. An opaque
// frame times coverage IS the premultiplied corner, no extra pass.
pub const MASK_VERT: &str = r#"
layout(std140) uniform Frame {
    vec2 viewport;
};
uniform vec4 u_quad;

const vec2 unit_corners[6] = vec2[6](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
    vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0)
);

void main() {
    vec2 corner = unit_corners[gl_VertexID];
    vec2 unit = mix(u_quad.xy, u_quad.zw, corner) / viewport;
    gl_Position = vec4(unit.x * 2.0 - 1.0, 1.0 - unit.y * 2.0, 0.0, 1.0);
}
"#;

pub const MASK_FRAG_BODY: &str = r#"
out vec4 out_color;

void main() {
    // the window's own rounded box rides the Round block
    out_color = vec4(0.0, 0.0, 0.0, rect_cov(raster_p(), round_box, round_radii));
}
"#;


// MARK: - Liquid glass (the material of `glass.rs`, in GLSL)
//
// A pane READS the scene, and no pass can sample the target it is
// drawing into. So a frame with glass renders into a scene texture of
// its own, blurs it into the pyramid, draws the panes over it, and
// blits the result onto the real target at the end. A frame without
// glass never binds one of these programs.
//
// The pyramid is `SRGB8_ALPHA8` on purpose: sampling decodes and — with
// `GL_FRAMEBUFFER_SRGB` on for those passes alone — writing encodes, so
// the whole chain averages in LINEAR light for free.

/// The fullscreen triangle both the blur and the blit ride: three
/// vertices, no attributes, no shared edge for the rasterizer to seam.
pub const FULL_VERT: &str = r#"
void main() {
    vec2 uv = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}
"#;

pub const BLIT_FRAG: &str = r#"
uniform sampler2D source;
out vec4 out_color;

void main() {
    // an exact copy: one texel fetch, no filter, no conversion
    out_color = texelFetch(source, ivec2(gl_FragCoord.xy), 0);
}
"#;

pub const BLUR_FRAG: &str = r#"
uniform sampler2D source;
// x, y = 1 / destination size; z, w = the direction, (1,0) or (0,1)
uniform vec4 blur_step;
// x = the mip this pass reads; y = 1 when the source is raw scene
// colour, which no format decodes for us
uniform vec4 blur_mode;
out vec4 out_color;

const float BLUR_W[5] = float[5](0.153584, 0.256886, 0.125975, 0.034902, 0.005445);
const float BLUR_O[5] = float[5](0.0, 1.44475, 3.37341, 5.30746, 7.24824);

vec3 srgb_to_linear3(vec3 c) {
    return mix(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92,
               lessThanEqual(c, vec3(0.04045)));
}

vec4 blur_tap(vec2 uv) {
    vec4 c = textureLod(source, uv, blur_mode.x);
    // colour only: a transfer function never applies to alpha
    return blur_mode.y != 0.0 ? vec4(srgb_to_linear3(c.rgb), c.a) : c;
}

void main() {
    // the destination is half the resolution of the source and the
    // offsets are in DESTINATION texels — which is what makes the
    // downsample free: each bilinear tap already averages a 2x2
    vec2 inv = blur_step.xy;
    vec2 uv = gl_FragCoord.xy * inv;
    vec2 stride = blur_step.zw * inv;
    vec4 acc = blur_tap(uv) * BLUR_W[0];
    for (int i = 1; i < 5; i++) {
        vec2 away = stride * BLUR_O[i];
        acc += (blur_tap(uv + away) + blur_tap(uv - away)) * BLUR_W[i];
    }
    out_color = acc;
}
"#;

pub const GLASS_VERT: &str = r#"
layout(std140) uniform Frame {
    vec2 viewport;
};

in vec4 a_rect;
in vec4 a_clip;
in vec4 a_radii;
in vec4 a_lens;
in vec4 a_finish;
in vec4 a_touch;
in vec4 a_tint;
in vec4 a_highlight;
in vec4 a_spot;
in vec4 a_slab;

flat out vec4 v_rect;
flat out vec4 v_radii;
flat out vec4 v_lens;
flat out vec4 v_finish;
flat out vec4 v_touch;
flat out vec4 v_tint;
flat out vec4 v_highlight;
flat out float v_spot_alpha;
flat out float v_opacity;
flat out vec4 v_slab;

const vec2 unit_corners[6] = vec2[6](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
    vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0)
);

void main() {
    vec2 low = max(a_rect.xy, a_clip.xy);
    vec2 high = max(min(a_rect.zw, a_clip.zw), low);
    vec2 corner = unit_corners[gl_VertexID];
    vec2 unit = mix(low, high, corner) / viewport;
    gl_Position = vec4(unit.x * 2.0 - 1.0, 1.0 - unit.y * 2.0, 0.0, 1.0);
    v_rect = a_rect;
    v_radii = a_radii;
    v_lens = a_lens;
    v_finish = a_finish;
    v_touch = a_touch;
    v_tint = a_tint;
    v_highlight = a_highlight;
    v_spot_alpha = a_spot.x;
    v_opacity = a_spot.y;
    v_slab = a_slab;
}
"#;

pub const GLASS_FRAG_BODY: &str = r#"
uniform sampler2D pyramid;
// the strokes of the fused piece this draw is
uniform vec4 strokes[64];

flat in vec4 v_rect;
flat in vec4 v_radii;
flat in vec4 v_lens;
flat in vec4 v_finish;
flat in vec4 v_touch;
flat in vec4 v_tint;
flat in vec4 v_highlight;
flat in float v_spot_alpha;
flat in float v_opacity;
flat in vec4 v_slab;
out vec4 out_color;

const float GLASS_SIGMA_L0 = 5.2;
const float GLASS_MAX_LEVEL = 3.0;
const float GLASS_RIM_FLOOR = 0.1;
const float GLASS_RIM_FALLOFF = 1.7;
const vec2 GLASS_LIGHT_DIR = vec2(-0.70710678, -0.70710678);
const vec3 GLASS_LUMA = vec3(0.2126, 0.7152, 0.0722);
const float GLASS_OUTER_AMOUNT_RATIO = 0.25;
const float GLASS_OUTER_HEIGHT_RATIO = 0.5;
const float GLASS_VIBRANT_SATURATION = 2.069;
const float GLASS_VIBRANT_GAIN = 1.45;
const float GLASS_VIBRANT_BIAS = 0.05;
const float GLASS_GRAD_RADIUS_FACTOR = 1.5;
const float GLASS_DIP_STEEPEST = 3.493856;
const float GLASS_SEAM_LIGHT = 0.1;

vec3 linear_to_srgb3(vec3 c) {
    return mix(1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, c * 12.92,
               lessThanEqual(c, vec3(0.0031308)));
}

// the lens profile: a quarter circle, one at the rim and flat at the
// centre, with an INFINITE slope at the rim
float glass_circle_map(float x) {
    float c = clamp(x, 0.0, 1.0);
    return 1.0 - sqrt(max(1.0 - c * c, 0.0));
}

float glass_level(float sigma) {
    return clamp(log2(max(sigma, GLASS_SIGMA_L0) / GLASS_SIGMA_L0), 0.0, GLASS_MAX_LEVEL);
}

// the analytic gradient of the rounded-rect field — never a screen-space
// derivative, which is quantised to 2x2 quads and shows as a
// stair-stepped rim
vec2 glass_normal(vec2 center_to_point, vec2 corner_center) {
    vec2 s = vec2(center_to_point.x < 0.0 ? -1.0 : 1.0,
                  center_to_point.y < 0.0 ? -1.0 : 1.0);
    vec2 m = max(corner_center, vec2(0.0));
    float l = length(m);
    if (l > 1e-5) {
        return s * (m / l);
    }
    return corner_center.x > corner_center.y ? vec2(s.x, 0.0) : vec2(0.0, s.y);
}

// the scene texture and its pyramid are GL-oriented (row zero at the
// bottom); the material thinks in raster space, so the sample flips on
// the way out
vec2 to_uv(vec2 raster) {
    return vec2(raster.x / viewport.x, 1.0 - raster.y / viewport.y);
}

// A fused piece (`glass::slab`): the nearest stroke of its outline gives
// the distance and the way out, exactly, and the seams are one worked
// surface: how it leans, and how much of a seam there is. The codes are
// that module's.
struct GlassContour {
    float sdf;
    vec2 normal;
    vec2 slope;
    float seam;
};

// the profile of a worked edge, `t` half bands from its line, and how
// steep it is there
float glass_dip(float t) {
    float c = max(1.0 - t * t, 0.0);
    return c * c * c;
}

float glass_dip_slope(float t) {
    float c = max(1.0 - t * t, 0.0);
    return GLASS_DIP_STEEPEST * t * c * c;
}

// how much of a seam there is `room` from its end, and how that grows
vec2 glass_run(float run, float room) {
    if (run <= 0.0) {
        return vec2(1.0, 0.0);
    }
    float span = max(run, 1.0);
    float x = clamp(room / span, 0.0, 1.0);
    return vec2(x * x * (3.0 - 2.0 * x), 6.0 * x * (1.0 - x) / span);
}

GlassContour glass_contour(vec2 p, vec4 slab) {
    GlassContour found;
    found.sdf = 1e9;
    found.normal = vec2(0.0, 0.0);
    found.slope = vec2(0.0, 0.0);
    found.seam = 0.0;
    float nearest = 1e9;
    float half_band = max(slab.y * 0.5, 0.5);
    // what is left of the surface's height, and the way it falls
    float left = 1.0;
    vec2 fall = vec2(0.0, 0.0);
    int count = int(slab.x);
    for (int i = 0; i < count; i++) {
        vec4 stroke = strokes[i];
        int code = int(stroke.w);
        if (code < 4) {
            // a straight edge: right, left, down, up
            bool down = code >= 2;
            float across = down ? p.y : p.x;
            float along = down ? p.x : p.y;
            if (along < stroke.y || along > stroke.z) {
                continue;
            }
            float side = (code & 1) == 0 ? 1.0 : -1.0;
            float sdf = (across - stroke.x) * side;
            if (abs(sdf) < nearest) {
                nearest = abs(sdf);
                found.sdf = sdf;
                found.normal = down ? vec2(0.0, side) : vec2(side, 0.0);
            }
        } else if (code < 16) {
            // a corner, convex and then concave, in its own quarter
            vec2 away = p - stroke.xy;
            float sx = (code & 1) == 0 ? 1.0 : -1.0;
            float sy = (code & 2) == 0 ? 1.0 : -1.0;
            if (away.x * sx < 0.0 || away.y * sy < 0.0) {
                continue;
            }
            float span = length(away);
            float turn = code < 8 ? 1.0 : -1.0;
            float sdf = (span - stroke.z) * turn;
            if (abs(sdf) < nearest) {
                nearest = abs(sdf);
                found.sdf = sdf;
                found.normal = away * (turn / max(span, 1e-5));
            }
        } else {
            // a seam: a groove, and from 32 on a step
            bool level_run = (code & 1) != 0;
            float across = level_run ? p.y : p.x;
            float along = level_run ? p.x : p.y;
            if (along < stroke.y || along > stroke.z) {
                continue;
            }
            float away = (across - stroke.x) / half_band;
            if (abs(away) >= 1.0) {
                continue;
            }
            float stops = code >= 32 ? half_band : 0.0;
            vec2 first = glass_run((code & 2) != 0 ? slab.w : ((code & 64) != 0 ? stops : 0.0),
                                   along - stroke.y);
            vec2 last = glass_run((code & 4) != 0 ? slab.w : ((code & 128) != 0 ? stops : 0.0),
                                  stroke.z - along);
            float held = first.x * last.x;
            float deep = glass_dip(away);
            if (code >= 32) {
                float steep = ((code & 8) == 0 ? 1.0 : -1.0) * deep * held;
                fall += level_run ? vec2(0.0, steep) : vec2(steep, 0.0);
                left *= 1.0 - deep * held;
                continue;
            }
            // it falls toward its line, and along it as it fills
            float over = (away < 0.0 ? 1.0 : -1.0) * glass_dip_slope(abs(away)) * held;
            float down_run = deep * (first.y * last.x - last.y * first.x)
                * half_band * GLASS_DIP_STEEPEST / 6.0;
            float keep = 1.0 - deep * held;
            fall = fall * keep + (level_run ? vec2(down_run, over) : vec2(over, down_run)) * left;
            left *= keep;
        }
    }
    if (slab.y > 0.0) {
        found.slope = fall / max(length(fall), 1.0);
        found.seam = 1.0 - left;
    }
    return found;
}

void main() {
    vec2 p = raster_p();
    float sdf;
    vec2 normal;
    vec2 slope = vec2(0.0, 0.0);
    float seam = 0.0;
    if (v_slab.x > 0.0) {
        GlassContour found = glass_contour(p, v_slab);
        sdf = found.sdf;
        normal = found.normal;
        slope = found.slope;
        seam = found.seam;
    } else {
        vec2 half_size = (v_rect.zw - v_rect.xy) * 0.5;
        vec2 center_to_point = p - v_rect.xy - half_size;
        float radius = corner_at(p, v_rect, v_radii);
        vec2 corner_to_point = abs(center_to_point) - half_size;
        vec2 corner_center = corner_to_point + radius;
        sdf = length(max(corner_center, vec2(0.0)))
            + min(max(corner_center.x, corner_center.y), 0.0) - radius;

        // the direction field, ovalised so a corner sweeps instead of
        // kinking. The true radius already cut the shape above
        float grad_radius = min(radius * GLASS_GRAD_RADIUS_FACTOR, min(half_size.x, half_size.y));
        normal = glass_normal(center_to_point, corner_to_point + grad_radius);
    }
    float coverage = clamp(0.5 - sdf, 0.0, 1.0);
    if (coverage <= 0.0) {
        discard;
    }
    float depth = max(-sdf, 0.0);

    // two opposed bands on one quarter-circle profile. The main one
    // samples INWARD: the rim magnifies, a convex lens. Outward pinches
    float band = max(v_lens.y, 1.0);
    float inner = glass_circle_map(1.0 - depth / band);
    float outer = glass_circle_map(1.0 - depth / (band * GLASS_OUTER_HEIGHT_RATIO));
    float profile = inner - outer * GLASS_OUTER_AMOUNT_RATIO;
    vec2 displace = normal * (-v_lens.z * profile)
        // a seam falls into the glass and bends what it shows the same way
        - slope * v_slab.z;

    // sharper where the lens works, frosted on the face
    float sharpen = max(1.0 - clamp(depth / band, 0.0, 1.0), seam);
    float mip = max(glass_level(v_lens.x) - sharpen, 0.0);
    vec4 sampled;
    if (v_lens.w > 0.0) {
        float spread = v_lens.w;
        vec4 red = textureLod(pyramid, to_uv(p + displace * (1.0 - spread)), mip);
        vec4 green = textureLod(pyramid, to_uv(p + displace), mip);
        vec4 blue = textureLod(pyramid, to_uv(p + displace * (1.0 + spread)), mip);
        sampled = vec4(red.r, green.g, blue.b, green.a);
    } else {
        sampled = textureLod(pyramid, to_uv(p + displace), mip);
    }

    // back to the engine's colour space FIRST: the saturation this
    // material is tuned against runs on ENCODED values, unlike the
    // blur, which must average in linear light
    float alpha = max(sampled.a, 1e-4);
    vec3 rgb = linear_to_srgb3(sampled.rgb / alpha);
    float luma = dot(rgb, GLASS_LUMA);
    rgb = (luma + (rgb - luma) * v_finish.z) * v_finish.w;
    vec4 color = vec4(rgb, sampled.a);

    // the tint, over
    color = vec4(mix(color.rgb, v_tint.rgb, v_tint.a),
                 v_tint.a + color.a * (1.0 - v_tint.a));

    // the specular rim: a thin band lit along BOTH diagonals, in the
    // colour of the scene under it, ADDED instead of painted
    float rim = 1.0 - clamp(depth / max(v_finish.x, 1.0), 0.0, 1.0);
    float axis = abs(dot(normal, GLASS_LIGHT_DIR));
    float ring = GLASS_RIM_FLOOR + (1.0 - GLASS_RIM_FLOOR) * pow(axis, GLASS_RIM_FALLOFF);
    // a seam is that rim folded into the piece: the same light, by how
    // much of the seam there is. Glass that is bright already has little
    // room for more, and takes less
    float grey = dot(color.rgb, GLASS_LUMA);
    float room = max(1.0 - grey * grey, 0.0);
    float along = GLASS_RIM_FLOOR
        + (1.0 - GLASS_RIM_FLOOR) * pow(abs(GLASS_LIGHT_DIR.x), GLASS_RIM_FALLOFF);
    float strength = v_finish.y * (rim * rim * ring + seam * seam * along * room * GLASS_SEAM_LIGHT) * v_highlight.a;
    if (strength > 0.0) {
        vec3 vibrant = clamp(
            (grey + (color.rgb - grey) * GLASS_VIBRANT_SATURATION) * GLASS_VIBRANT_GAIN
            + GLASS_VIBRANT_BIAS, 0.0, 1.0);
        color = vec4(clamp(color.rgb + vibrant * v_highlight.rgb * strength, 0.0, 1.0), color.a);
    }

    // the touch: a flat wash plus a pool of light, both additive and
    // both zero unless the pane asked
    float spot = 0.0;
    if (v_spot_alpha > 0.0 && v_touch.w > 0.0) {
        float away = distance(p, v_touch.yz);
        float fall = 1.0 - clamp(away / v_touch.w, 0.0, 1.0);
        spot = v_spot_alpha * fall * fall;
    }
    float touch = clamp(v_touch.x + spot, 0.0, 1.0);
    if (touch > 0.0) {
        color = vec4(clamp(color.rgb + touch, 0.0, 1.0), color.a);
    }

    // straight alpha out — the blend state premultiplies, exactly as it
    // does for a rect
    out_color = vec4(color.rgb, color.a * coverage * v_opacity * clip_cov(p));
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every source a tier concatenates, by name, so a new one cannot
    /// join the set without joining the guards below.
    const BODIES: [(&str, &str); 16] = [
        ("SHARED_FRAG", SHARED_FRAG),
        ("RECT_VERT", RECT_VERT),
        ("RECT_FRAG_BODY", RECT_FRAG_BODY),
        ("SPRITE_VERT", SPRITE_VERT),
        ("SPRITE_FRAG_BODY", SPRITE_FRAG_BODY),
        ("LIVE_FRAG_BODY", LIVE_FRAG_BODY),
        ("PREMULTIPLIED_FRAG_BODY", PREMULTIPLIED_FRAG_BODY),
        ("TURNED_VERT", TURNED_VERT),
        ("TURNED_FRAG_BODY", TURNED_FRAG_BODY),
        ("MASK_VERT", MASK_VERT),
        ("MASK_FRAG_BODY", MASK_FRAG_BODY),
        ("FULL_VERT", FULL_VERT),
        ("BLIT_FRAG", BLIT_FRAG),
        ("BLUR_FRAG", BLUR_FRAG),
        ("GLASS_VERT", GLASS_VERT),
        ("GLASS_FRAG_BODY", GLASS_FRAG_BODY),
    ];

    /// A shader is a STRING until a device compiles it, and the devices
    /// that compile these are not all reachable from here — so nothing
    /// but a browser ever told us when Rust leaked into the GLSL. It
    /// did: a careless rewrite once spelled every `const` in this file
    /// `pub const`, which is not a word the other compiler knows, and
    /// four commits went by before anything said so.
    ///
    /// This is that sentence, said on every machine, in a millisecond.
    #[test]
    fn no_rust_leaks_into_the_shader_sources() {
        // words that belong to the language this file is WRITTEN in and
        // never to the language it CARRIES
        const RUST_ONLY: [&str; 6] = ["pub ", "fn ", "let ", "->", "&str", "r#\""];
        for (name, body) in BODIES {
            for (number, line) in body.lines().enumerate() {
                for word in RUST_ONLY {
                    assert!(
                        !line.contains(word),
                        "{name} line {} carries `{word}`, which is Rust, not GLSL: {line}",
                        number + 1,
                    );
                }
            }
        }
    }

    /// The version directive must be the first line of a compiled unit
    /// and there must be exactly one — so it lives in the prelude and
    /// nowhere else. A body that grew its own would put a second
    /// `#version` halfway down a stage and refuse to compile.
    #[test]
    fn the_version_comes_from_the_prelude_and_only_from_it() {
        for prelude in [PRELUDE_330, PRELUDE_300ES] {
            assert!(
                prelude.starts_with("#version "),
                "a prelude opens with its version: {prelude}",
            );
        }
        for (name, body) in BODIES {
            assert!(!body.contains("#version"), "{name} names a version of its own");
        }
    }

    /// The fragment stage in GLSL ES has NO default float precision and
    /// will not compile without one; `texelFetch` addresses a
    /// four-thousand-texel atlas with an int; and `gl_FragCoord`
    /// inherits the default float, which is the snapping contract.
    #[test]
    fn the_es_prelude_names_every_precision_it_owes() {
        for kind in ["precision highp float;", "precision highp int;", "precision highp sampler2D;"] {
            assert!(PRELUDE_300ES.contains(kind), "the ES prelude owes `{kind}`");
        }
        // and the desktop prelude must NOT: a core profile rejects them
        assert!(!PRELUDE_330.contains("precision"), "a core profile takes no precision qualifier");
    }

    /// A stage is a prelude plus a body, and what a tier hands the
    /// device has to look like one compiled unit — not two glued badly.
    #[test]
    fn a_stage_reads_as_one_unit() {
        for prelude in [PRELUDE_330, PRELUDE_300ES] {
            for (name, body) in BODIES {
                let stage = format!("{prelude}{body}");
                assert_eq!(
                    stage.matches("#version").count(),
                    1,
                    "{name} under this prelude has more than one version line",
                );
                assert!(
                    stage.lines().next().is_some_and(|line| line.starts_with("#version ")),
                    "{name} under this prelude does not open with its version",
                );
            }
        }
    }
}
