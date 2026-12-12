use super::fixed::{
    self, FDot6, Fixed, INVERSE_TABLE_SIZE, MAX_S32, ONE, fdot6_div, fdot6_round, fdot6_to_fixed,
    fixed_to_fdot6, quick_div, quick_inverse, shl, trunc,
};
use super::geometry::SkiaPoint;

pub(crate) const ACCURACY: u32 = 2;
const MAX_COEFF_SHIFT: i32 = 6;

pub(crate) const fn snap_y(y: Fixed) -> Fixed {
    let half = (ONE >> (ACCURACY + 1)) as u32;
    ((((y as u32).wrapping_add(half)) >> (16 - ACCURACY)) << (16 - ACCURACY)) as i32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Line,
    Quad,
    Cubic,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Quad {
    qx: Fixed,
    qy: Fixed,
    pub(crate) qdx: Fixed,
    pub(crate) qdy: Fixed,
    pub(crate) qddx: Fixed,
    pub(crate) qddy: Fixed,
    last_x: Fixed,
    last_y: Fixed,
    snapped_x: Fixed,
    snapped_y: Fixed,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Cubic {
    cx: Fixed,
    cy: Fixed,
    pub(crate) cdx: Fixed,
    pub(crate) cdy: Fixed,
    pub(crate) cddx: Fixed,
    pub(crate) cddy: Fixed,
    cdddx: Fixed,
    cdddy: Fixed,
    last_x: Fixed,
    last_y: Fixed,
    snapped_y: Fixed,
    pub(crate) to_fixed_shift: u8,
}

/// `SkAnalyticEdge` and its curve subclasses, linked by index into the walker's list.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Edge {
    pub(crate) next: usize,
    pub(crate) prev: usize,
    pub(crate) x: Fixed,
    pub(crate) dx: Fixed,
    pub(crate) upper_x: Fixed,
    pub(crate) y: Fixed,
    pub(crate) upper_y: Fixed,
    pub(crate) lower_y: Fixed,
    pub(crate) dy: Fixed,
    pub(crate) kind: Kind,
    pub(crate) curve_count: i8,
    pub(crate) curve_shift: u8,
    pub(crate) winding: i8,
    pub(crate) quad: Quad,
    pub(crate) cubic: Cubic,
}

impl Edge {
    pub(crate) const fn sentinel(y: Fixed, x: Fixed) -> Self {
        Self {
            next: usize::MAX,
            prev: usize::MAX,
            x,
            dx: 0,
            upper_x: x,
            y: 0,
            upper_y: y,
            lower_y: y,
            dy: MAX_S32,
            kind: Kind::Line,
            curve_count: 0,
            curve_shift: 0,
            winding: 1,
            quad: Quad {
                qx: 0,
                qy: 0,
                qdx: 0,
                qdy: 0,
                qddx: 0,
                qddy: 0,
                last_x: 0,
                last_y: 0,
                snapped_x: 0,
                snapped_y: 0,
            },
            cubic: Cubic {
                cx: 0,
                cy: 0,
                cdx: 0,
                cdy: 0,
                cddx: 0,
                cddy: 0,
                cdddx: 0,
                cdddy: 0,
                last_x: 0,
                last_y: 0,
                snapped_y: 0,
                to_fixed_shift: 0,
            },
        }
    }

    pub(crate) fn go_y(&mut self, y: Fixed) {
        if y == self.y.wrapping_add(ONE) {
            self.x = self.x.wrapping_add(self.dx);
            self.y = y;
        } else if y != self.y {
            self.x = self
                .upper_x
                .wrapping_add(fixed::mul(self.dx, y.wrapping_sub(self.upper_y)));
            self.y = y;
        }
    }

    pub(crate) fn go_y_shift(&mut self, y: Fixed, shift: u32) {
        self.y = y;
        self.x = self.x.wrapping_add(self.dx >> shift);
    }

    pub(crate) fn line(p0: SkiaPoint, p1: SkiaPoint) -> Option<Self> {
        let conv = |v: f32| trunc(v * 4.0 * 64.0);
        let mut x0 = shl(conv(p0.x), 10) >> ACCURACY;
        let mut y0 = snap_y(shl(conv(p0.y), 10) >> ACCURACY);
        let mut x1 = shl(conv(p1.x), 10) >> ACCURACY;
        let mut y1 = snap_y(shl(conv(p1.y), 10) >> ACCURACY);
        let winding = if y0 > y1 {
            std::mem::swap(&mut x0, &mut x1);
            std::mem::swap(&mut y0, &mut y1);
            -1
        } else {
            1
        };
        let dy = fixed_to_fdot6(y1.wrapping_sub(y0));
        if dy == 0 {
            return None;
        }
        let dx = fixed_to_fdot6(x1.wrapping_sub(x0));
        let slope = quick_div(dx, dy);
        let mut edge = Self::sentinel(y0, x0);
        edge.dx = slope;
        edge.y = y0;
        edge.lower_y = y1;
        edge.dy = inverse_slope(dx, dy, slope, slope.wrapping_abs());
        edge.winding = winding;
        Some(edge)
    }

    fn update_line(&mut self, x0: Fixed, y0: Fixed, x1: Fixed, y1: Fixed, slope: Fixed) -> bool {
        let (x0, y0, x1, y1) = if y0 > y1 {
            self.winding = -self.winding;
            (x1, y1, x0, y0)
        } else {
            (x0, y0, x1, y1)
        };
        let dx = fixed_to_fdot6(x1.wrapping_sub(x0));
        let dy = fixed_to_fdot6(y1.wrapping_sub(y0));
        if dy == 0 {
            return false;
        }
        let abs_slope = fixed_to_fdot6(slope).wrapping_abs();
        self.x = x0;
        self.dx = slope;
        self.upper_x = x0;
        self.y = y0;
        self.upper_y = y0;
        self.lower_y = y1;
        self.dy = inverse_slope(dx, dy, slope, abs_slope);
        true
    }

    /// Moves on to the curve's next line segment; false once the curve is done.
    pub(crate) fn update(&mut self) -> bool {
        match self.curve_count.cmp(&0) {
            std::cmp::Ordering::Less => self.update_cubic(),
            std::cmp::Ordering::Greater => self.update_quadratic(),
            std::cmp::Ordering::Equal => false,
        }
    }

    pub(crate) fn quadratic(points: [SkiaPoint; 3]) -> Option<Self> {
        let scale = 256.0;
        let mut x0 = trunc(points[0].x * scale);
        let mut y0 = trunc(points[0].y * scale);
        let x1 = trunc(points[1].x * scale);
        let y1 = trunc(points[1].y * scale);
        let mut x2 = trunc(points[2].x * scale);
        let mut y2 = trunc(points[2].y * scale);
        let winding = if y0 > y2 {
            std::mem::swap(&mut x0, &mut x2);
            std::mem::swap(&mut y0, &mut y2);
            -1
        } else {
            1
        };
        if fdot6_round(y0) == fdot6_round(y2) {
            return None;
        }
        let dx = shl(x1, 1).wrapping_sub(x0).wrapping_sub(x2) >> 2;
        let dy = shl(y1, 1).wrapping_sub(y0).wrapping_sub(y2) >> 2;
        let shift = diff_to_shift(dx, dy, 2).clamp(1, MAX_COEFF_SHIFT);
        let shift = shift as u32;
        let mut edge = Self::sentinel(0, 0);
        edge.winding = winding;
        edge.kind = Kind::Quad;
        edge.curve_count = 1 << shift;
        edge.curve_shift = (shift - 1) as u8;
        let a = fdot6_to_fixed_div2(x0.wrapping_sub(x1).wrapping_sub(x1).wrapping_add(x2));
        let b = fdot6_to_fixed(x1.wrapping_sub(x0));
        let mut quad = Quad {
            qx: fdot6_to_fixed(x0),
            qdx: b.wrapping_add(a >> shift),
            qddx: a >> (shift - 1),
            ..Quad::default()
        };
        let a = fdot6_to_fixed_div2(y0.wrapping_sub(y1).wrapping_sub(y1).wrapping_add(y2));
        let b = fdot6_to_fixed(y1.wrapping_sub(y0));
        quad.qy = fdot6_to_fixed(y0);
        quad.qdy = b.wrapping_add(a >> shift);
        quad.qddy = a >> (shift - 1);
        quad.last_x = fdot6_to_fixed(x2);
        quad.last_y = fdot6_to_fixed(y2);

        quad.qx >>= ACCURACY;
        quad.qy >>= ACCURACY;
        quad.qdx >>= ACCURACY;
        quad.qdy >>= ACCURACY;
        quad.qddx >>= ACCURACY;
        quad.qddy >>= ACCURACY;
        quad.last_x >>= ACCURACY;
        quad.last_y >>= ACCURACY;
        quad.qy = snap_y(quad.qy);
        quad.last_y = snap_y(quad.last_y);
        quad.snapped_x = quad.qx;
        quad.snapped_y = quad.qy;
        edge.quad = quad;
        edge.update_quadratic().then_some(edge)
    }

    pub(crate) fn update_quadratic(&mut self) -> bool {
        let mut success = false;
        let mut count = i32::from(self.curve_count);
        let mut q = self.quad;
        let mut old_x = q.qx;
        let mut old_y = q.qy;
        let mut dx = q.qdx;
        let mut dy = q.qdy;
        let shift = u32::from(self.curve_shift);
        let (mut new_x, mut new_y, mut new_snapped_x, mut new_snapped_y);
        loop {
            let slope;
            count -= 1;
            if count > 0 {
                new_x = old_x.wrapping_add(dx >> shift);
                new_y = old_y.wrapping_add(dy >> shift);
                if (dy >> shift).wrapping_abs() >= ONE * 2
                    && (i64::from(dy.wrapping_abs()) << 6) > i64::from(dx.wrapping_abs())
                {
                    let diff_y = fixed_to_fdot6(new_y.wrapping_sub(q.snapped_y));
                    slope = if diff_y == 0 {
                        MAX_S32
                    } else {
                        quick_div(fixed_to_fdot6(new_x.wrapping_sub(q.snapped_x)), diff_y)
                    };
                    new_snapped_y = q.last_y.min(fixed::round_to_fixed(new_y));
                    new_snapped_x =
                        new_x.wrapping_sub(fixed::mul(slope, new_y.wrapping_sub(new_snapped_y)));
                } else {
                    new_snapped_y = q.last_y.min(snap_y(new_y));
                    new_snapped_x = new_x;
                    let diff_y = fixed_to_fdot6(new_snapped_y.wrapping_sub(q.snapped_y));
                    slope = if diff_y == 0 {
                        MAX_S32
                    } else {
                        quick_div(fixed_to_fdot6(new_x.wrapping_sub(q.snapped_x)), diff_y)
                    };
                }
                dx = dx.wrapping_add(q.qddx);
                dy = dy.wrapping_add(q.qddy);
            } else {
                new_x = q.last_x;
                new_y = q.last_y;
                new_snapped_y = new_y;
                new_snapped_x = new_x;
                let diff_y = fixed_to_fdot6(new_y.wrapping_sub(q.snapped_y));
                slope = if diff_y == 0 {
                    MAX_S32
                } else {
                    quick_div(fixed_to_fdot6(new_x.wrapping_sub(q.snapped_x)), diff_y)
                };
            }
            if slope < MAX_S32 {
                success = self.update_line(
                    q.snapped_x,
                    q.snapped_y,
                    new_snapped_x,
                    new_snapped_y,
                    slope,
                );
            }
            old_x = new_x;
            old_y = new_y;
            if count <= 0 || success {
                break;
            }
        }
        q.qx = new_x;
        q.qy = new_y;
        q.qdx = dx;
        q.qdy = dy;
        q.snapped_x = new_snapped_x;
        q.snapped_y = new_snapped_y;
        self.quad = q;
        self.curve_count = count as i8;
        success
    }

    pub(crate) const fn keep_continuous_quad(&mut self) {
        self.quad.snapped_x = self.x;
        self.quad.snapped_y = self.y;
    }

    pub(crate) fn cubic(points: [SkiaPoint; 4]) -> Option<Self> {
        let scale = 256.0;
        let mut x0 = trunc(points[0].x * scale);
        let mut y0 = trunc(points[0].y * scale);
        let mut x1 = trunc(points[1].x * scale);
        let mut y1 = trunc(points[1].y * scale);
        let mut x2 = trunc(points[2].x * scale);
        let mut y2 = trunc(points[2].y * scale);
        let mut x3 = trunc(points[3].x * scale);
        let mut y3 = trunc(points[3].y * scale);
        let winding = if y0 > y3 {
            std::mem::swap(&mut x0, &mut x3);
            std::mem::swap(&mut x1, &mut x2);
            std::mem::swap(&mut y0, &mut y3);
            std::mem::swap(&mut y1, &mut y2);
            -1
        } else {
            1
        };
        if fdot6_round(y0) == fdot6_round(y3) {
            return None;
        }
        let dx = cubic_delta_from_line(x0, x1, x2, x3);
        let dy = cubic_delta_from_line(y0, y1, y2, y3);
        let shift = (diff_to_shift(dx, dy, 2) + 1).min(MAX_COEFF_SHIFT);
        let mut up_shift = 6;
        let mut down_shift = shift + up_shift - 10;
        if down_shift < 0 {
            down_shift = 0;
            up_shift = 10 - shift;
        }
        let shift_u = shift as u32;
        let up = up_shift as u32;
        let mut edge = Self::sentinel(0, 0);
        edge.winding = winding;
        edge.kind = Kind::Cubic;
        edge.curve_count = shl(-1, shift_u) as i8;
        edge.curve_shift = shift_u as u8;
        let coefficients = |p0: i32, p1: i32, p2: i32, p3: i32| {
            let b = shl(3i32.wrapping_mul(p1.wrapping_sub(p0)), up);
            let c = shl(
                3i32.wrapping_mul(p0.wrapping_sub(p1).wrapping_sub(p1).wrapping_add(p2)),
                up,
            );
            let d = shl(
                p3.wrapping_add(3i32.wrapping_mul(p1.wrapping_sub(p2)))
                    .wrapping_sub(p0),
                up,
            );
            let first = b
                .wrapping_add(c >> shift_u)
                .wrapping_add(d >> (2 * shift_u));
            let second = (2 * i64::from(c) + ((3 * i64::from(d)) >> (shift_u - 1))) as i32;
            let third = ((3 * i64::from(d)) >> (shift_u - 1)) as i32;
            (first, second, third)
        };
        let (cdx, cddx, cdddx) = coefficients(x0, x1, x2, x3);
        let (cdy, cddy, cdddy) = coefficients(y0, y1, y2, y3);
        let mut cubic = Cubic {
            cx: fdot6_to_fixed(x0),
            cy: fdot6_to_fixed(y0),
            cdx,
            cdy,
            cddx,
            cddy,
            cdddx,
            cdddy,
            last_x: fdot6_to_fixed(x3),
            last_y: fdot6_to_fixed(y3),
            snapped_y: 0,
            to_fixed_shift: down_shift as u8,
        };
        cubic.cx >>= ACCURACY;
        cubic.cy >>= ACCURACY;
        cubic.cdx >>= ACCURACY;
        cubic.cdy >>= ACCURACY;
        cubic.cddx >>= ACCURACY;
        cubic.cddy >>= ACCURACY;
        cubic.cdddx >>= ACCURACY;
        cubic.cdddy >>= ACCURACY;
        cubic.last_x >>= ACCURACY;
        cubic.last_y >>= ACCURACY;
        cubic.cy = snap_y(cubic.cy);
        cubic.snapped_y = cubic.cy;
        cubic.last_y = snap_y(cubic.last_y);
        edge.cubic = cubic;
        edge.update_cubic().then_some(edge)
    }

    pub(crate) fn update_cubic(&mut self) -> bool {
        let mut success;
        let mut count = i32::from(self.curve_count);
        let mut c = self.cubic;
        let mut old_x = c.cx;
        let mut old_y = c.cy;
        let (mut new_x, mut new_y);
        let ddshift = u32::from(self.curve_shift);
        let dshift = u32::from(c.to_fixed_shift);
        loop {
            count += 1;
            if count < 0 {
                new_x = old_x.wrapping_add(c.cdx >> dshift);
                c.cdx = c.cdx.wrapping_add(c.cddx >> ddshift);
                c.cddx = c.cddx.wrapping_add(c.cdddx);
                new_y = old_y.wrapping_add(c.cdy >> dshift);
                c.cdy = c.cdy.wrapping_add(c.cddy >> ddshift);
                c.cddy = c.cddy.wrapping_add(c.cdddy);
            } else {
                new_x = c.last_x;
                new_y = c.last_y;
            }
            if new_y < old_y {
                new_y = old_y;
            }
            let mut new_snapped_y = snap_y(new_y);
            if c.last_y < new_snapped_y {
                new_snapped_y = c.last_y;
                count = 0;
            }
            let diff = fixed_to_fdot6(new_snapped_y.wrapping_sub(c.snapped_y));
            let slope = if diff == 0 {
                MAX_S32
            } else {
                fdot6_div(fixed_to_fdot6(new_x.wrapping_sub(old_x)), diff)
            };
            success = self.update_line(old_x, c.snapped_y, new_x, new_snapped_y, slope);
            old_x = new_x;
            old_y = new_y;
            c.snapped_y = new_snapped_y;
            if count >= 0 || success {
                break;
            }
        }
        c.cx = new_x;
        c.cy = new_y;
        self.cubic = c;
        self.curve_count = count as i8;
        success
    }

    pub(crate) const fn keep_continuous_cubic(&mut self) {
        self.cubic.cx = self.x;
        self.cubic.snapped_y = self.y;
    }
}

fn inverse_slope(dx: FDot6, dy: FDot6, slope: Fixed, abs_slope: i32) -> Fixed {
    if dx == 0 || slope == 0 {
        MAX_S32
    } else if abs_slope < INVERSE_TABLE_SIZE {
        quick_inverse(abs_slope)
    } else {
        quick_div(dy, dx).wrapping_abs()
    }
}

const fn fdot6_to_fixed_div2(value: FDot6) -> Fixed {
    shl(value, 16 - 6 - 1)
}

fn cheap_distance(dx: FDot6, dy: FDot6) -> FDot6 {
    let dx = dx.wrapping_abs();
    let dy = dy.wrapping_abs();
    if dx > dy {
        dx + (dy >> 1)
    } else {
        dy + (dx >> 1)
    }
}

fn diff_to_shift(dx: FDot6, dy: FDot6, shift_aa: i32) -> i32 {
    let distance = cheap_distance(dx, dy);
    let distance = (distance + (1 << (2 + shift_aa))) >> (3 + shift_aa);
    let bits = 32 - distance.leading_zeros() as i32;
    bits >> 1
}

fn cubic_delta_from_line(a: FDot6, b: FDot6, c: FDot6, d: FDot6) -> FDot6 {
    let one_third = ((a * 8 - b * 15 + 6 * c + d) * 19) >> 9;
    let two_thirds = ((a + 6 * b - c * 15 + d * 8) * 19) >> 9;
    one_third.wrapping_abs().max(two_thirds.wrapping_abs())
}
