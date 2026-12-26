use crate::render::web::draw::area::Area;

const MAX_OFFSCREEN_PIXELS: f64 = 16_777_216.0;

/// A 2D affine map: `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Matrix {
    pub const fn scaling(factor: f64) -> Self {
        Self {
            a: factor,
            b: 0.0,
            c: 0.0,
            d: factor,
            e: 0.0,
            f: 0.0,
        }
    }

    #[must_use]
    pub fn then(self, inner: Self) -> Self {
        Self {
            a: self.a.mul_add(inner.a, self.c * inner.b),
            b: self.b.mul_add(inner.a, self.d * inner.b),
            c: self.a.mul_add(inner.c, self.c * inner.d),
            d: self.b.mul_add(inner.c, self.d * inner.d),
            e: self.a.mul_add(inner.e, self.c.mul_add(inner.f, self.e)),
            f: self.b.mul_add(inner.e, self.d.mul_add(inner.f, self.f)),
        }
    }

    pub fn inverse(self) -> Option<Self> {
        let determinant = self.a.mul_add(self.d, -(self.b * self.c));
        if !determinant.is_finite() || determinant.abs() < 1e-12 {
            return None;
        }
        let (a, b, c, d) = (
            self.d / determinant,
            -self.b / determinant,
            -self.c / determinant,
            self.a / determinant,
        );
        Some(Self {
            a,
            b,
            c,
            d,
            e: -a.mul_add(self.e, c * self.f),
            f: -b.mul_add(self.e, d * self.f),
        })
    }

    /// Whether it maps rows to rows and columns to columns.
    pub fn is_straight(self) -> bool {
        self.b == 0.0 && self.c == 0.0 && (self.a + self.d + self.e + self.f).is_finite()
    }

    pub fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a.mul_add(x, self.c.mul_add(y, self.e)),
            self.b.mul_add(x, self.d.mul_add(y, self.f)),
        )
    }

    pub fn translation(self) -> Option<(f64, f64)> {
        (self.b == 0.0
            && self.c == 0.0
            && (self.a - 1.0).abs() < f64::EPSILON
            && (self.d - 1.0).abs() < f64::EPSILON)
            .then_some((self.e, self.f))
    }

    pub fn bounds(self, area: Area) -> Area {
        let corners = [
            self.apply(area.left, area.top),
            self.apply(area.right, area.top),
            self.apply(area.right, area.bottom),
            self.apply(area.left, area.bottom),
        ];
        let mut out = Area {
            left: f64::INFINITY,
            top: f64::INFINITY,
            right: f64::NEG_INFINITY,
            bottom: f64::NEG_INFINITY,
        };
        for (x, y) in corners {
            out.left = out.left.min(x);
            out.top = out.top.min(y);
            out.right = out.right.max(x);
            out.bottom = out.bottom.max(y);
        }
        out
    }

    fn stretch(self) -> f64 {
        self.a.hypot(self.b).max(self.c.hypot(self.d))
    }
}

/// A projective map of the plane, rows of three: `(x, y)` lands at the first two rows over the
/// third.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography {
    pub m: [f64; 9],
}

/// How close to the viewer's plane a point may come before it counts as behind the viewer.
const NEAR: f64 = 1e-6;

impl Homography {
    /// Where `(x, y)` lands, or `None` when it lies behind the viewer.
    pub fn apply(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let m = self.m;
        let w = m[6].mul_add(x, m[7].mul_add(y, m[8]));
        (w > NEAR).then(|| {
            (
                m[0].mul_add(x, m[1].mul_add(y, m[2])) / w,
                m[3].mul_add(x, m[4].mul_add(y, m[5])) / w,
            )
        })
    }
}

/// Where the offscreen of a group drawn under `page` lies: its corner in the group's own
/// pixels, its resolution, its size, and the inverse of the device map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Offscreen {
    pub origin: (f64, f64),
    pub resolution: f64,
    pub width: u32,
    pub height: u32,
    pub inverse: Matrix,
}

/// The offscreen a group under `page` is drawn into to cover `clip`.
///
/// Its pixels lie on the grid through what lands on `origin`, the device pixel where the layer
/// starts: a window of a layer draws the same offscreen pixels the whole layer does, and a
/// quarter turn lays them on device pixels.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the offscreen size is clamped to a fixed pixel budget first"
)]
pub fn offscreen(
    page: Matrix,
    scale: f64,
    (clip, origin): (Area, (f64, f64)),
) -> Option<Offscreen> {
    let device = Matrix::scaling(scale).then(page);
    let inverse = device.inverse()?;
    let anchor = inverse.apply(origin.0, origin.1);
    if clip.is_empty() {
        return None;
    }
    let local = inverse.bounds(clip);
    let (width, height) = (local.right - local.left, local.bottom - local.top);
    if !(width.is_finite() && height.is_finite()) || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let mut resolution = (scale * page.stretch()).clamp(0.01, 4.0 * scale.max(1.0));
    let budget = (MAX_OFFSCREEN_PIXELS / (width * height * resolution * resolution)).sqrt();
    if budget < 1.0 {
        resolution *= budget;
    }
    let snap = |low: f64, shift: f64| ((low - shift) * resolution).floor() / resolution + shift;
    let (left, top) = (snap(local.left, anchor.0), snap(local.top, anchor.1));
    let (width, height) = (local.right - left, local.bottom - top);
    let (columns, rows) = ((width * resolution).ceil(), (height * resolution).ceil());
    if columns < 1.0 || rows < 1.0 {
        return None;
    }
    Some(Offscreen {
        origin: (left, top),
        resolution,
        width: columns as u32,
        height: rows as u32,
        inverse,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offscreen_covers_the_preimage_of_the_clip() {
        let half = Matrix {
            a: 0.5,
            b: 0.0,
            c: 0.0,
            d: 0.5,
            e: 10.0,
            f: 0.0,
        };
        let clip = Area {
            left: 0.0,
            top: 0.0,
            right: 20.0,
            bottom: 10.0,
        };
        let target = offscreen(half, 1.0, (clip, (0.0, 0.0))).expect("invertible");
        assert_eq!(target.origin, (-20.0, 0.0));
        assert_eq!((target.width, target.height), (20, 10));
        assert!((target.resolution - 0.5).abs() < f64::EPSILON);
        assert_eq!(target.inverse.apply(10.0, 0.0), (0.0, 0.0));
    }
}
