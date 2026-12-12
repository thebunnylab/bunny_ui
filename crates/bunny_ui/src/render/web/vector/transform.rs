use crate::render::web::vector::geometry::{Bounds, Point};

/// The affine matrix `[a c e; b d f; 0 0 1]`, laid out like Canvas `setTransform(a, b, c, d, e, f)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);

    #[allow(
        clippy::many_single_char_names,
        reason = "Canvas names the entries a to f"
    )]
    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self { a, b, c, d, e, f }
    }

    pub const fn translation(x: f64, y: f64) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, x, y)
    }

    pub const fn scale(x: f64, y: f64) -> Self {
        Self::new(x, 0.0, 0.0, y, 0.0, 0.0)
    }

    pub fn rotation(angle: f64) -> Self {
        let (sin, cos) = angle.sin_cos();
        Self::new(cos, sin, -sin, cos, 0.0, 0.0)
    }

    /// `self × other`: `other` maps a point first, then `self`.
    #[must_use]
    #[allow(
        clippy::suspicious_operation_groupings,
        reason = "this is the matrix product"
    )]
    pub fn multiply(self, other: Self) -> Self {
        Self::new(
            self.a * other.a + self.c * other.b,
            self.b * other.a + self.d * other.b,
            self.a * other.c + self.c * other.d,
            self.b * other.c + self.d * other.d,
            self.a * other.e + self.c * other.f + self.e,
            self.b * other.e + self.d * other.f + self.f,
        )
    }

    /// Maps by `self` first, then by `other`.
    #[must_use]
    pub fn then(self, other: Self) -> Self {
        other.multiply(self)
    }

    #[must_use]
    pub fn pre_translate(self, x: f64, y: f64) -> Self {
        self.multiply(Self::translation(x, y))
    }

    #[must_use]
    pub fn pre_scale(self, x: f64, y: f64) -> Self {
        self.multiply(Self::scale(x, y))
    }

    #[must_use]
    pub fn pre_rotate(self, angle: f64) -> Self {
        self.multiply(Self::rotation(angle))
    }

    pub fn determinant(self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    pub const fn is_finite(self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.e.is_finite()
            && self.f.is_finite()
    }

    pub fn is_identity(self) -> bool {
        self == Self::IDENTITY
    }

    pub fn is_invertible(self) -> bool {
        self.invert().is_some()
    }

    pub fn invert(self) -> Option<Self> {
        let determinant = self.determinant();
        if determinant == 0.0 || !determinant.is_finite() {
            return None;
        }
        let inverse = Self::new(
            self.d / determinant,
            -self.b / determinant,
            -self.c / determinant,
            self.a / determinant,
            (self.c * self.f - self.d * self.e) / determinant,
            (self.b * self.e - self.a * self.f) / determinant,
        );
        inverse.is_finite().then_some(inverse)
    }

    pub fn apply(self, point: Point) -> Point {
        Point::new(
            self.a * point.x + self.c * point.y + self.e,
            self.b * point.x + self.d * point.y + self.f,
        )
    }

    pub fn apply_vector(self, vector: Point) -> Point {
        Point::new(
            self.a * vector.x + self.c * vector.y,
            self.b * vector.x + self.d * vector.y,
        )
    }

    /// The largest factor by which the matrix stretches any vector.
    pub fn max_scale(self) -> f64 {
        let sum = self.a * self.a + self.b * self.b + self.c * self.c + self.d * self.d;
        let determinant = self.determinant();
        let spread = (sum * sum - 4.0 * determinant * determinant)
            .max(0.0)
            .sqrt();
        f64::midpoint(sum, spread).sqrt()
    }

    pub fn map_bounds(self, bounds: Bounds) -> Bounds {
        let [first, rest @ ..] = bounds.corners().map(|corner| self.apply(corner));
        rest.into_iter().fold(Bounds::at(first), Bounds::including)
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use super::*;

    fn close(a: Point, b: Point) -> bool {
        a.distance(b) < 1e-9
    }

    #[test]
    fn multiply_applies_the_right_operand_first() {
        let moved_then_scaled =
            Transform::scale(2.0, 3.0).multiply(Transform::translation(1.0, 1.0));
        assert_eq!(
            moved_then_scaled.apply(Point::new(0.0, 0.0)),
            Point::new(2.0, 3.0)
        );
        let scaled_then_moved = Transform::scale(2.0, 3.0).then(Transform::translation(1.0, 1.0));
        assert_eq!(
            scaled_then_moved.apply(Point::new(1.0, 1.0)),
            Point::new(3.0, 4.0)
        );
    }

    #[test]
    fn rotation_turns_x_towards_y() {
        let turned = Transform::rotation(FRAC_PI_2).apply(Point::new(1.0, 0.0));
        assert!(close(turned, Point::new(0.0, 1.0)));
    }

    #[test]
    fn invert_undoes_the_transform() {
        let transform = Transform::new(2.0, 0.5, -1.0, 3.0, 7.0, -4.0)
            .pre_rotate(0.3)
            .pre_translate(5.0, 1.0);
        let inverse = transform.invert().expect("the matrix is invertible");
        let point = Point::new(12.5, -3.25);
        assert!(close(inverse.apply(transform.apply(point)), point));
        assert!(transform.multiply(inverse).apply(point).distance(point) < 1e-9);
    }

    #[test]
    fn singular_and_non_finite_matrices_do_not_invert() {
        assert_eq!(Transform::scale(0.0, 1.0).invert(), None);
        assert_eq!(Transform::new(1.0, 2.0, 2.0, 4.0, 0.0, 0.0).invert(), None);
        assert_eq!(
            Transform::new(f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0).invert(),
            None
        );
        assert_eq!(Transform::scale(1e-300, 1e-300).invert(), None);
    }

    #[test]
    fn max_scale_is_the_largest_singular_value() {
        assert!((Transform::scale(3.0, -5.0).max_scale() - 5.0).abs() < 1e-12);
        assert!((Transform::rotation(0.7).pre_scale(2.0, 2.0).max_scale() - 2.0).abs() < 1e-12);
        let shear = Transform::new(1.0, 0.0, 1.0, 1.0, 0.0, 0.0);
        assert!((shear.max_scale() - f64::midpoint(1.0, 5.0_f64.sqrt())).abs() < 1e-12);
    }

    #[test]
    fn map_bounds_covers_rotated_corners() {
        let bounds = Transform::rotation(FRAC_PI_2).map_bounds(Bounds::new(0.0, 0.0, 2.0, 1.0));
        assert!((bounds.min_x - -1.0).abs() < 1e-12 && (bounds.max_x - 0.0).abs() < 1e-12);
        assert!((bounds.min_y - 0.0).abs() < 1e-12 && (bounds.max_y - 2.0).abs() < 1e-12);
    }
}
