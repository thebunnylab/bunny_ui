//! The rect fast paths of `SkScan_Antihair.cpp`: `AntiFillRect` and `AntiFrameRect`, in 24.8
//! fixed point.

use super::SkiaPoint;
use super::blit::Canvas;
use crate::render::web::vector::raster::IntRect;

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "alphas fit a byte"
)]
const fn alpha(value: i32) -> u8 {
    value as u8
}

const fn alpha_mul(a: i32, scale: i32) -> u8 {
    alpha((a * scale) >> 8)
}

/// `1 - (1 - a)(1 - b)` with `SkMulDiv255Round`.
const fn inv_alpha_mul(a: i32, b: i32) -> u8 {
    let product = a * b + 128;
    alpha(a + b - ((product + (product >> 8)) >> 8))
}

fn hline(canvas: &mut Canvas, x: i32, y: i32, width: i32, a: i32) {
    canvas.blit_anti_h(x, y, &vec![alpha(a); usize::try_from(width).unwrap_or(0)]);
}

fn scanline(canvas: &mut Canvas, l: i32, top: i32, r: i32, a: i32) {
    if (l >> 8) == ((r - 1) >> 8) {
        canvas.blit_v(l >> 8, top, 1, alpha_mul(a, r - l));
        return;
    }
    let mut left = l >> 8;
    if l & 0xFF != 0 {
        canvas.blit_v(left, top, 1, alpha_mul(a, 256 - (l & 0xFF)));
        left += 1;
    }
    let rite = r >> 8;
    if rite > left {
        hline(canvas, left, top, rite - left, a);
    }
    if r & 0xFF != 0 {
        canvas.blit_v(rite, top, 1, alpha_mul(a, r & 0xFF));
    }
}

/// `antifilldot8`: a rect with 24.8 edges, its middle left empty unless `fill_inner`.
pub(crate) fn anti_fill_dot8(
    canvas: &mut Canvas,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    fill_inner: bool,
) {
    if l >= r || t >= b {
        return;
    }
    let mut top = t >> 8;
    if top == ((b - 1) >> 8) {
        scanline(canvas, l, top, r, b - t - 1);
        return;
    }
    if t & 0xFF != 0 {
        scanline(canvas, l, top, r, 256 - (t & 0xFF));
        top += 1;
    }
    let bot = b >> 8;
    let height = bot - top;
    if height > 0 {
        let mut left = l >> 8;
        if left == ((r - 1) >> 8) {
            canvas.blit_v(left, top, height, alpha(r - l - 1));
        } else {
            if l & 0xFF != 0 {
                canvas.blit_v(left, top, height, alpha(256 - (l & 0xFF)));
                left += 1;
            }
            let rite = r >> 8;
            if rite > left && fill_inner {
                canvas.blit_rect(left, top, rite - left, height);
            }
            if r & 0xFF != 0 {
                canvas.blit_v(rite, top, height, alpha(r & 0xFF));
            }
        }
    }
    if b & 0xFF != 0 {
        scanline(canvas, l, bot, r, b & 0xFF);
    }
}

fn inner_scanline(canvas: &mut Canvas, l: i32, top: i32, r: i32, a: i32) {
    if (l >> 8) == ((r - 1) >> 8) {
        let width = r - l;
        canvas.blit_v(l >> 8, top, 1, inv_alpha_mul(a, width - (width >> 8)));
        return;
    }
    let mut left = l >> 8;
    if l & 0xFF != 0 {
        canvas.blit_v(left, top, 1, inv_alpha_mul(a, l & 0xFF));
        left += 1;
    }
    let rite = r >> 8;
    if rite > left {
        hline(canvas, left, top, rite - left, a);
    }
    if r & 0xFF != 0 {
        canvas.blit_v(rite, top, 1, inv_alpha_mul(a, !r & 0xFF));
    }
}

fn inner_stroke_dot8(canvas: &mut Canvas, l: i32, t: i32, r: i32, b: i32) {
    let mut top = t >> 8;
    if top == ((b - 1) >> 8) {
        let a = 256 - (b - t);
        if a != 0 {
            inner_scanline(canvas, l, top, r, a);
        }
        return;
    }
    if t & 0xFF != 0 {
        inner_scanline(canvas, l, top, r, t & 0xFF);
        top += 1;
    }
    let bot = b >> 8;
    let height = bot - top;
    if height > 0 {
        if l & 0xFF != 0 {
            canvas.blit_v(l >> 8, top, height, alpha(l & 0xFF));
        }
        if r & 0xFF != 0 {
            canvas.blit_v(r >> 8, top, height, alpha(!r & 0xFF));
        }
    }
    if b & 0xFF != 0 {
        inner_scanline(canvas, l, bot, r, !b & 0xFF);
    }
}

#[allow(clippy::cast_possible_truncation, reason = "Skia truncates to 24.8")]
const fn to_dot8(x: f32) -> i32 {
    (x * 256.0) as i32
}

const fn align_thin_stroke(edge1: &mut i32, edge2: &mut i32) {
    if (*edge1 >> 8) == (*edge2 >> 8) {
        *edge2 -= *edge1 & 0xFF;
        *edge1 &= !0xFF;
    }
}

fn fill_check_rect(canvas: &mut Canvas, l: i32, t: i32, r: i32, b: i32) {
    if l < r && t < b {
        canvas.blit_rect(l, t, r - l, b - t);
    }
}

/// `SkScan::AntiFrameRect`: the band between a rect grown and shrunk by half the stroke.
pub(crate) fn anti_frame_rect(canvas: &mut Canvas, r: [f32; 4], stroke: SkiaPoint) {
    let [left, top, right, bottom] = r;
    let mut rx = if bottom - top == 0.0 {
        0.0
    } else {
        stroke.x / 2.0
    };
    let mut ry = if right - left == 0.0 {
        0.0
    } else {
        stroke.y / 2.0
    };
    let mut outer_l = to_dot8(left - rx);
    let mut outer_t = to_dot8(top - ry);
    let mut outer_r = to_dot8(right + rx);
    let mut outer_b = to_dot8(bottom + ry);
    rx = stroke.x - rx;
    ry = stroke.y - ry;
    let mut inner_l = to_dot8(left + rx);
    let mut inner_t = to_dot8(top + ry);
    let mut inner_r = to_dot8(right - rx);
    let mut inner_b = to_dot8(bottom - ry);
    if stroke.x < 1.0 || stroke.y < 1.0 {
        align_thin_stroke(&mut outer_l, &mut inner_l);
        align_thin_stroke(&mut outer_t, &mut inner_t);
        align_thin_stroke(&mut inner_r, &mut outer_r);
        align_thin_stroke(&mut inner_b, &mut outer_b);
    }
    anti_fill_dot8(canvas, outer_l, outer_t, outer_r, outer_b, false);
    let ceil = |v: i32| (v + 0xFF) >> 8;
    let outer = IntRect::new(ceil(outer_l), ceil(outer_t), outer_r >> 8, outer_b >> 8);
    if inner_l >= inner_r || inner_t >= inner_b {
        fill_check_rect(canvas, outer.left, outer.top, outer.right, outer.bottom);
        return;
    }
    let inner = IntRect::new(inner_l >> 8, inner_t >> 8, ceil(inner_r), ceil(inner_b));
    fill_check_rect(canvas, outer.left, outer.top, outer.right, inner.top);
    fill_check_rect(canvas, outer.left, inner.top, inner.left, inner.bottom);
    fill_check_rect(canvas, inner.right, inner.top, outer.right, inner.bottom);
    fill_check_rect(canvas, outer.left, inner.bottom, outer.right, outer.bottom);
    inner_stroke_dot8(canvas, inner_l, inner_t, inner_r, inner_b);
}
