// The liquid-glass material — `bunny_ui::glass`, evaluated. Every
// constant below is that module's, and the parity tests hold the two
// answers together. gl_FragCoord is already the raster's top-left
// space, and so is the pyramid's uv: no flip anywhere.
#version 450

layout(push_constant) uniform Push {
    vec4 round_box;
    vec4 quad;
    vec4 round_radii;
    vec2 viewport;
    uint first_stroke;
} pc;

layout(set = 0, binding = 0) uniform sampler2D pyramid;
// the strokes of every fused piece of the frame
layout(std430, set = 1, binding = 0) readonly buffer Strokes {
    vec4 strokes[];
};

layout(location = 0) flat in vec4 v_rect;
layout(location = 1) flat in vec4 v_radii;
layout(location = 2) flat in vec4 v_lens;
layout(location = 3) flat in vec4 v_finish;
layout(location = 4) flat in vec4 v_touch;
layout(location = 5) flat in vec4 v_tint;
layout(location = 6) flat in vec4 v_highlight;
layout(location = 7) flat in float v_spot_alpha;
layout(location = 8) flat in float v_opacity;
layout(location = 9) flat in vec4 v_slab;

// One source, two modules. Baked as it stands, the fragment writes one
// colour with straight alpha, for the house blend. Baked with `-DPANE`
// (`glass_pane.frag.spv`) it writes what a pane's own blend reads: the
// pixel with the coverage in its alpha, and in a second output how
// solid that pixel is. The scene a pane reads may not be solid, in a
// window the system composites by its own alpha, and the pixel it
// answers then takes the PLACE of what the pane covers. The second
// output is a blend source, which a device gives only with
// `dualSrcBlend`.
#ifdef PANE
layout(location = 0, index = 0) out vec4 out_color;
layout(location = 0, index = 1) out vec4 out_solid;
#else
layout(location = 0) out vec4 out_color;
#endif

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

float clip_cov(vec2 p) {
    return any(greaterThan(pc.round_radii, vec4(0.0)))
        ? clamp(0.5 - rect_sdf(p, pc.round_box, pc.round_radii), 0.0, 1.0)
        : 1.0;
}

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

// the analytic gradient of the rounded-rect field — never a
// screen-space derivative, which is quantised to 2x2 quads and shows as
// a stair-stepped rim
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
        vec4 stroke = strokes[pc.first_stroke + uint(i)];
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
    vec2 p = gl_FragCoord.xy;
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
    vec2 inv_viewport = 1.0 / pc.viewport;
    vec2 base = p * inv_viewport;
    vec4 sampled;
    if (v_lens.w > 0.0) {
        float spread = v_lens.w;
        vec4 red = textureLod(pyramid, base + displace * (1.0 - spread) * inv_viewport, mip);
        vec4 green = textureLod(pyramid, base + displace * inv_viewport, mip);
        vec4 blue = textureLod(pyramid, base + displace * (1.0 + spread) * inv_viewport, mip);
        sampled = vec4(red.r, green.g, blue.b, green.a);
    } else {
        sampled = textureLod(pyramid, base + displace * inv_viewport, mip);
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

#ifdef PANE
    // the pane's own blend: the colour lands by the coverage, the
    // destination keeps the rest, and the alpha that lands is the
    // pixel's own
    out_color = vec4(color.rgb, coverage * v_opacity * clip_cov(p));
    out_solid = vec4(0.0, 0.0, 0.0, color.a);
#else
    // straight alpha out — the blend state premultiplies, exactly as it
    // does for a rect
    out_color = vec4(color.rgb, color.a * coverage * v_opacity * clip_cov(p));
#endif
}
