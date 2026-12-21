use std::error::Error;
use std::fmt;
use std::sync::OnceLock;

use crate::render::web::vector::color::{Color, Premultiplied};
use crate::render::web::vector::composite::Rgba;
use crate::render::web::vector::geometry::Point;
use crate::render::web::vector::paint::{Shader, ShaderVisitor, Solid};
use crate::render::web::vector::transform::Transform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientError {
    NonFinite,
    NegativeRadius,
    OffsetOutOfRange,
}

impl fmt::Display for GradientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NonFinite => "gradient values must be finite",
            Self::NegativeRadius => "gradient radii must not be negative",
            Self::OffsetOutOfRange => "stop offsets must lie between 0 and 1",
        })
    }
}

impl Error for GradientError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientKind {
    Linear {
        start: Point,
        end: Point,
    },
    Radial {
        start: Point,
        start_radius: f64,
        end: Point,
        end_radius: f64,
    },
    Conic {
        center: Point,
        angle: f64,
    },
}

/// How a gradient continues past its first and last stops.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Spread {
    #[default]
    Pad,
    Reflect,
    Repeat,
}

impl Spread {
    fn fold(self, t: f64) -> f64 {
        match self {
            Self::Pad => t,
            Self::Repeat => t - t.floor(),
            Self::Reflect => {
                let turn = t.rem_euclid(2.0);
                if turn > 1.0 { 2.0 - turn } else { turn }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stop {
    pub offset: f64,
    pub color: Color,
}

/// A Canvas gradient in its own space: the geometry plus sorted color stops.
///
/// Stops at equal offsets keep the order they were added in. The color table source-over fills
/// look colors up in is built once, on first use.
#[derive(Debug, Clone)]
pub struct Gradient {
    kind: GradientKind,
    stops: Vec<Stop>,
    spread: Spread,
    premultiplied: bool,
    table: OnceLock<Option<Box<[Premultiplied; TABLE]>>>,
}

impl PartialEq for Gradient {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.stops == other.stops
            && self.spread == other.spread
            && self.premultiplied == other.premultiplied
    }
}

/// Entries of the color table, as many as a byte channel has levels.
const TABLE: usize = 256;

fn finite(values: &[f64]) -> Result<(), GradientError> {
    if values.iter().all(|value| value.is_finite()) {
        Ok(())
    } else {
        Err(GradientError::NonFinite)
    }
}

impl Gradient {
    pub fn linear(x0: f64, y0: f64, x1: f64, y1: f64) -> Result<Self, GradientError> {
        finite(&[x0, y0, x1, y1])?;
        let kind = GradientKind::Linear {
            start: Point::new(x0, y0),
            end: Point::new(x1, y1),
        };
        Ok(Self::of(kind))
    }

    pub fn radial(
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
    ) -> Result<Self, GradientError> {
        finite(&[x0, y0, r0, x1, y1, r1])?;
        if r0 < 0.0 || r1 < 0.0 {
            return Err(GradientError::NegativeRadius);
        }
        let kind = GradientKind::Radial {
            start: Point::new(x0, y0),
            start_radius: r0,
            end: Point::new(x1, y1),
            end_radius: r1,
        };
        Ok(Self::of(kind))
    }

    /// Starts at `angle` from the positive x axis and turns clockwise around `(x, y)`.
    pub fn conic(angle: f64, x: f64, y: f64) -> Result<Self, GradientError> {
        finite(&[angle, x, y])?;
        Ok(Self::of(GradientKind::Conic {
            center: Point::new(x, y),
            angle,
        }))
    }

    const fn of(kind: GradientKind) -> Self {
        Self {
            kind,
            stops: Vec::new(),
            spread: Spread::Pad,
            premultiplied: false,
            table: OnceLock::new(),
        }
    }

    /// The gradient with its colors mixed premultiplied, as CSS gradients mix them; canvas
    /// gradients mix them straight.
    #[must_use]
    pub fn premultiplied(mut self) -> Self {
        self.premultiplied = true;
        self.table = OnceLock::new();
        self
    }

    pub fn add_stop(&mut self, offset: f64, color: Color) -> Result<(), GradientError> {
        if !offset.is_finite() {
            return Err(GradientError::NonFinite);
        }
        if !(0.0..=1.0).contains(&offset) {
            return Err(GradientError::OffsetOutOfRange);
        }
        let index = self.stops.partition_point(|stop| stop.offset <= offset);
        self.stops.insert(index, Stop { offset, color });
        self.table = OnceLock::new();
        Ok(())
    }

    #[must_use]
    pub fn with_spread(mut self, spread: Spread) -> Self {
        self.set_spread(spread);
        self
    }

    pub fn set_spread(&mut self, spread: Spread) {
        self.spread = spread;
        self.table = OnceLock::new();
    }

    /// The colors at `TABLE` even steps from 0 to 1, or `None` when stops sit so close that a
    /// table would soften their edge.
    #[allow(clippy::cast_precision_loss, reason = "table indices are below 256")]
    fn table(&self) -> Option<&[Premultiplied; TABLE]> {
        self.table
            .get_or_init(|| {
                let close = self
                    .stops
                    .windows(2)
                    .any(|pair| pair[1].offset - pair[0].offset < 1.0 / (TABLE - 1) as f64);
                if close {
                    return None;
                }
                let pieces = pieces(&self.stops, self.premultiplied);
                let ramp = Ramp {
                    stops: &self.stops,
                    pieces: &pieces,
                    spread: Spread::Pad,
                    premultiplied: self.premultiplied,
                    table: None,
                };
                let entries = std::array::from_fn(|index| {
                    Premultiplied::from_unit(ramp.at(index as f64 / (TABLE - 1) as f64))
                });
                Some(Box::new(entries))
            })
            .as_deref()
    }

    pub const fn spread(&self) -> Spread {
        self.spread
    }

    pub const fn kind(&self) -> GradientKind {
        self.kind
    }

    pub fn stops(&self) -> &[Stop] {
        &self.stops
    }

    /// Shades through `transform`, which maps gradient space to the device. A gradient that
    /// paints nothing becomes transparent black.
    pub(crate) fn dispatch<V: ShaderVisitor>(&self, transform: Transform, visitor: V) -> V::Output {
        let transparent = Solid(Color::TRANSPARENT.premultiplied());
        let Some(inverse) = transform.invert() else {
            return visitor.visit(&transparent);
        };
        let pieces = pieces(&self.stops, self.premultiplied);
        let ramp = Ramp {
            stops: &self.stops,
            pieces: &pieces,
            spread: self.spread,
            premultiplied: self.premultiplied,
            table: self.table(),
        };
        match self.kind {
            _ if self.stops.is_empty() => visitor.visit(&transparent),
            GradientKind::Linear { start, end } => {
                let axis = end - start;
                let length = axis.dot(axis);
                if length <= 0.0 || !length.is_finite() {
                    return visitor.visit(&transparent);
                }
                visitor.visit(&Linear {
                    inverse,
                    start,
                    axis: axis * (1.0 / length),
                    ramp,
                })
            }
            GradientKind::Radial {
                start,
                start_radius,
                end,
                end_radius,
            } => {
                if start == end && start_radius.total_cmp(&end_radius).is_eq() {
                    return visitor.visit(&transparent);
                }
                let radial = Radial {
                    inverse,
                    start,
                    start_radius,
                    shift: end - start,
                    growth: end_radius - start_radius,
                    ramp,
                };
                visitor.visit(&radial)
            }
            GradientKind::Conic { center, angle } => visitor.visit(&Conic {
                inverse,
                center,
                angle,
                ramp,
            }),
        }
    }
}

/// Color stops, extended past the ends by the gradient's spread.
#[derive(Debug, Clone, Copy)]
struct Ramp<'a> {
    stops: &'a [Stop],
    /// Each stop's components, and the color between it and the next as `t * factor + bias`.
    pieces: &'a [Piece],
    spread: Spread,
    premultiplied: bool,
    table: Option<&'a [Premultiplied; TABLE]>,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "interpolation weights only need f32 precision"
)]
impl Ramp<'_> {
    /// The premultiplied color at `t`, as Skia's gradient stages work it out in single
    /// precision: each interval's color as `t * factor + bias`, then premultiplied; or, mixed
    /// premultiplied, from colors premultiplied first.
    #[inline]
    fn at(self, t: f64) -> Rgba {
        let t = if t.is_finite() {
            self.spread.fold(t)
        } else {
            t
        };
        self.at_in(self.stops.partition_point(|stop| stop.offset <= t), t)
    }

    /// [`Ramp::at`] of a folded `t` whose first stop past it is `after`.
    #[inline]
    fn at_in(self, after: usize, t: f64) -> Rgba {
        let color = match (after.checked_sub(1), after < self.pieces.len()) {
            (Some(before), true) => {
                let Piece { factor, bias, .. } = self.pieces[before];
                let t = t as f32;
                std::array::from_fn(|channel| t.mul_add(factor[channel], bias[channel]))
            }
            (Some(only), false) => self.pieces[only].components,
            (None, true) => self.pieces[0].components,
            (None, false) => [0.0; 4],
        };
        if self.premultiplied {
            return color;
        }
        let [red, green, blue, alpha] = color;
        [red * alpha, green * alpha, blue * alpha, alpha]
    }

    /// Padded colors at `first`, `first + delta`, ... in fixed point; `false` when the run
    /// is too long or steep for it.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        reason = "positions are clamped to the table before the casts"
    )]
    fn steps(self, first: f64, delta: f64, out: &mut [Premultiplied]) -> bool {
        let Some(table) = self.table else {
            return false;
        };
        let scale = (TABLE - 1) as f64 * 65536.0;
        let (start, step) = (first * scale, delta * scale);
        if !(start.is_finite() && step.is_finite()) || start.abs() > 1e15 || step.abs() > 1e12 {
            return false;
        }
        let last = i64::try_from((TABLE - 1) << 16).unwrap_or(i64::MAX) - 1;
        let (mut position, step) = (start.round() as i64, step.round() as i64);
        let color = |position: i64| {
            let at = position.clamp(0, last) as usize;
            let (index, weight) = (at >> 16, ((at >> 8) & 0xff) as u64);
            Premultiplied::from_lanes(lerp(table[index].lanes(), table[index + 1].lanes(), weight))
        };
        let end = position
            .saturating_add(step.saturating_mul(i64::try_from(out.len()).unwrap_or(i64::MAX)));
        if step == 0 || (position.min(end) >= last) || position.max(end) <= 0 {
            out.fill(color(position));
            return true;
        }
        for pixel in out.iter_mut() {
            *pixel = color(position);
            position = position.saturating_add(step);
        }
        true
    }

    /// The color at `t` between the two nearest table entries, when the ramp has a table.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "the position is clamped to the table first"
    )]
    fn byte(self, t: f64) -> Option<Premultiplied> {
        let table = self.table?;
        let t = if t.is_finite() {
            self.spread.fold(t)
        } else {
            0.0
        };
        let position = t.clamp(0.0, 1.0) * (TABLE - 1) as f64;
        let index = (position as usize).min(TABLE - 2);
        let weight = ((position - index as f64) * 256.0 + 0.5) as u32;
        let (low, high) = (table[index].channels(), table[index + 1].channels());
        let mix = |channel: usize| {
            let mixed =
                u32::from(low[channel]) * (256 - weight) + u32::from(high[channel]) * weight;
            ((mixed + 128) >> 8) as u8
        };
        Some(Premultiplied::clamped(mix(0), mix(1), mix(2), mix(3)))
    }
}

/// A stop's components, premultiplied when the ramp mixes them so, and the line through them
/// and the next stop's.
#[derive(Debug, Clone, Copy)]
struct Piece {
    components: Rgba,
    factor: Rgba,
    bias: Rgba,
}

/// The pieces of `stops`, as Skia's gradient stages work them out in single precision.
#[allow(
    clippy::cast_possible_truncation,
    reason = "interpolation weights only need f32 precision"
)]
fn pieces(stops: &[Stop], premultiplied: bool) -> Vec<Piece> {
    let components = |color: Color| {
        let [red, green, blue, alpha] = color.components();
        if premultiplied {
            [red * alpha, green * alpha, blue * alpha, alpha]
        } else {
            [red, green, blue, alpha]
        }
    };
    stops
        .iter()
        .enumerate()
        .map(|(index, before)| {
            let low = components(before.color);
            let Some(next) = stops.get(index + 1) else {
                return Piece {
                    components: low,
                    factor: [0.0; 4],
                    bias: low,
                };
            };
            let span = (next.offset - before.offset) as f32;
            let high = components(next.color);
            let factor: Rgba = std::array::from_fn(|channel| (high[channel] - low[channel]) / span);
            let bias = std::array::from_fn(|channel| {
                factor[channel].mul_add(-(before.offset as f32), low[channel])
            });
            Piece {
                components: low,
                factor,
                bias,
            }
        })
        .collect()
}

/// Mixes two pixels' lanes, `weight` out of 256 towards `to`, rounded.
const fn lerp(from: u64, to: u64, weight: u64) -> u64 {
    ((from * (256 - weight) + to * weight + 0x0080_0080_0080_0080) >> 8) & 0x00ff_00ff_00ff_00ff
}

/// The paint-space position of each pixel center in a run, as a start and a step.
fn walk(inverse: Transform, x: i32, y: i32) -> (Point, Point) {
    let start = inverse.apply(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
    (start, inverse.apply_vector(Point::new(1.0, 0.0)))
}

#[allow(clippy::cast_precision_loss, reason = "run offsets are far below 2^52")]
fn offset(index: usize) -> f64 {
    index as f64
}

struct Linear<'a> {
    inverse: Transform,
    start: Point,
    axis: Point,
    ramp: Ramp<'a>,
}

impl Shader for Linear<'_> {
    fn dithers(&self) -> bool {
        true
    }

    /// Each pixel's position along the gradient as Skia's `matrix_2x3` stage finds it: from
    /// the pixel center through one single-precision matrix, with fused multiply-adds.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "as Skia"
    )]
    fn shade(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let origin = self.inverse.apply(Point::new(0.0, 0.0));
        let across = self
            .inverse
            .apply_vector(Point::new(1.0, 0.0))
            .dot(self.axis) as f32;
        let down = self
            .inverse
            .apply_vector(Point::new(0.0, 1.0))
            .dot(self.axis) as f32;
        let shift = (origin - self.start).dot(self.axis) as f32;
        let row = (y as f32 + 0.5).mul_add(down, shift);
        let at = |index: usize| ((x as f32 + index as f32) + 0.5).mul_add(across, row);
        let (first, last) = (f64::from(at(0)), f64::from(at(out.len().saturating_sub(1))));
        let after = |t: f64| self.ramp.stops.partition_point(|stop| stop.offset <= t);
        if self.ramp.spread == Spread::Pad
            && first.is_finite()
            && last.is_finite()
            && after(first) == after(last)
        {
            let after = after(first);
            if across == 0.0 {
                out.fill(self.ramp.at_in(after, first));
                return;
            }
            if let Some(before) = after.checked_sub(1)
                && after < self.ramp.pieces.len()
            {
                let Piece { factor, bias, .. } = self.ramp.pieces[before];
                let premultiplied = self.ramp.premultiplied;
                for (index, color) in out.iter_mut().enumerate() {
                    let t = at(index);
                    let [red, green, blue, alpha] =
                        std::array::from_fn(|channel| t.mul_add(factor[channel], bias[channel]));
                    *color = if premultiplied {
                        [red, green, blue, alpha]
                    } else {
                        [red * alpha, green * alpha, blue * alpha, alpha]
                    };
                }
                return;
            }
            for (index, color) in out.iter_mut().enumerate() {
                *color = self.ramp.at_in(after, f64::from(at(index)));
            }
            return;
        }
        for (index, color) in out.iter_mut().enumerate() {
            *color = self.ramp.at(f64::from(at(index)));
        }
    }

    fn shade_bytes(&self, x: i32, y: i32, out: &mut [Premultiplied]) -> bool {
        if self.ramp.table.is_none() {
            return false;
        }
        let (point, step) = walk(self.inverse, x, y);
        let first = (point - self.start).dot(self.axis);
        let delta = step.dot(self.axis);
        if self.ramp.spread == Spread::Pad && self.ramp.steps(first, delta, out) {
            return true;
        }
        for (index, pixel) in out.iter_mut().enumerate() {
            *pixel = self
                .ramp
                .byte(first + delta * offset(index))
                .unwrap_or_default();
        }
        true
    }
}

/// Canvas two-circle gradient: each point takes the largest `ω` whose circle passes through it
/// with a non-negative radius, and is left unpainted when there is none.
struct Radial<'a> {
    inverse: Transform,
    start: Point,
    start_radius: f64,
    shift: Point,
    growth: f64,
    ramp: Ramp<'a>,
}

impl Radial<'_> {
    #[allow(
        clippy::suspicious_operation_groupings,
        reason = "the discriminant of a ω² − 2b ω + c"
    )]
    fn omega(&self, point: Point) -> Option<f64> {
        let local = point - self.start;
        let a = self.shift.dot(self.shift) - self.growth * self.growth;
        let b = local.dot(self.shift) + self.start_radius * self.growth;
        let c = local.dot(local) - self.start_radius * self.start_radius;
        let radius = |omega: f64| self.start_radius + omega * self.growth;
        let scale = self.shift.dot(self.shift) + self.growth * self.growth;
        if a.abs() <= scale * 1e-12 {
            if b == 0.0 {
                return None;
            }
            let omega = c / (2.0 * b);
            return (radius(omega) >= 0.0).then_some(omega);
        }
        let discriminant = b * b - a * c;
        if discriminant < 0.0 {
            return None;
        }
        let root = discriminant.sqrt();
        let (first, second) = ((b + root) / a, (b - root) / a);
        let (high, low) = if first > second {
            (first, second)
        } else {
            (second, first)
        };
        if radius(high) >= 0.0 {
            Some(high)
        } else if radius(low) >= 0.0 {
            Some(low)
        } else {
            None
        }
    }
}

impl Shader for Radial<'_> {
    fn dithers(&self) -> bool {
        true
    }

    fn shade(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let (point, step) = walk(self.inverse, x, y);
        for (index, color) in out.iter_mut().enumerate() {
            let at = point + step * offset(index);
            *color = self.omega(at).map_or([0.0; 4], |omega| self.ramp.at(omega));
        }
    }

    fn shade_bytes(&self, x: i32, y: i32, out: &mut [Premultiplied]) -> bool {
        if self.ramp.table.is_none() {
            return false;
        }
        let (point, step) = walk(self.inverse, x, y);
        for (index, pixel) in out.iter_mut().enumerate() {
            let at = point + step * offset(index);
            *pixel = self
                .omega(at)
                .and_then(|omega| self.ramp.byte(omega))
                .unwrap_or_default();
        }
        true
    }
}

struct Conic<'a> {
    inverse: Transform,
    center: Point,
    angle: f64,
    ramp: Ramp<'a>,
}

impl Shader for Conic<'_> {
    fn dithers(&self) -> bool {
        true
    }

    fn shade(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let (point, step) = walk(self.inverse, x, y);
        let turn = self.turning();
        for (index, color) in out.iter_mut().enumerate() {
            *color = self.ramp.at(turn(point + step * offset(index)));
        }
    }

    fn shade_bytes(&self, x: i32, y: i32, out: &mut [Premultiplied]) -> bool {
        if self.ramp.table.is_none() {
            return false;
        }
        let (point, step) = walk(self.inverse, x, y);
        let turn = self.turning();
        for (index, pixel) in out.iter_mut().enumerate() {
            *pixel = self
                .ramp
                .byte(turn(point + step * offset(index)))
                .unwrap_or_default();
        }
        true
    }
}

impl Conic<'_> {
    /// The turn of a paint-space point around the center from the start angle, in 0..1.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia turns points in single precision"
    )]
    fn turning(&self) -> impl Fn(Point) -> f64 + use<'_> {
        let (sin, cos) = self.angle.sin_cos();
        move |point| {
            let local = point - self.center;
            let x = local.x.mul_add(cos, local.y * sin) as f32;
            let y = local.y.mul_add(cos, -(local.x * sin)) as f32;
            f64::from(unit_angle(x, y))
        }
    }
}

/// Skia's `xy_to_unit_angle`: the turn from the x axis to `x`, `y`, in 0..1, from its
/// polynomial fit of atan in single precision, the same bits on every platform.
fn unit_angle(x: f32, y: f32) -> f32 {
    let (across, down) = (x.abs(), y.abs());
    let slope = across.min(down) / across.max(down);
    let square = slope * slope;
    let fit = square * -7.054_738_2e-3 + 2.476_102e-2;
    let fit = square * fit + -5.185_397e-2;
    let mut phi = slope * (square * fit + 0.159_121_17);
    if across < down {
        phi = 0.25 - phi;
    }
    if x < 0.0 {
        phi = 0.5 - phi;
    }
    if y < 0.0 {
        phi = 1.0 - phi;
    }
    if phi.is_nan() { 0.0 } else { phi }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sample(i32, i32, usize);

    impl ShaderVisitor for Sample {
        type Output = Vec<Rgba>;

        fn visit<S: Shader>(self, shader: &S) -> Vec<Rgba> {
            let mut out = vec![[9.0; 4]; self.2];
            shader.shade(self.0, self.1, &mut out);
            out
        }
    }

    fn red_to_blue(mut gradient: Gradient) -> Gradient {
        gradient
            .add_stop(0.0, Color::new(1.0, 0.0, 0.0, 1.0))
            .expect("a valid stop");
        gradient
            .add_stop(1.0, Color::new(0.0, 0.0, 1.0, 1.0))
            .expect("a valid stop");
        gradient
    }

    fn close(a: Rgba, b: Rgba) -> bool {
        a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 1e-4)
    }

    struct Bytes(i32, i32, usize);

    impl ShaderVisitor for Bytes {
        type Output = Option<Vec<Premultiplied>>;

        fn visit<S: Shader>(self, shader: &S) -> Option<Vec<Premultiplied>> {
            let mut out = vec![Premultiplied::TRANSPARENT; self.2];
            shader.shade_bytes(self.0, self.1, &mut out).then_some(out)
        }
    }

    /// Table lookups stay within rounding of the exact ramp for every kind and spread; hard
    /// stops keep the exact path.
    #[test]
    fn table_colors_match_the_exact_ramp() {
        let kinds = [
            Gradient::linear(10.0, 0.0, 90.0, 30.0),
            Gradient::radial(30.0, 20.0, 5.0, 50.0, 25.0, 40.0),
            Gradient::conic(0.7, 40.0, 20.0),
        ];
        for kind in kinds {
            for spread in [Spread::Pad, Spread::Repeat, Spread::Reflect] {
                let mut gradient = kind.clone().expect("finite").with_spread(spread);
                gradient
                    .add_stop(0.1, Color::new(1.0, 0.0, 0.0, 0.3))
                    .expect("valid");
                gradient
                    .add_stop(0.6, Color::new(0.0, 1.0, 0.5, 1.0))
                    .expect("valid");
                gradient
                    .add_stop(0.9, Color::new(0.2, 0.0, 1.0, 0.8))
                    .expect("valid");
                let transform = Transform::IDENTITY.pre_scale(0.5, 0.5);
                for y in [0, 7, 19, 33] {
                    let floats = gradient.dispatch(transform, Sample(-5, y, 120));
                    let bytes = gradient
                        .dispatch(transform, Bytes(-5, y, 120))
                        .expect("a table");
                    for (float, byte) in floats.iter().zip(&bytes) {
                        let expected = Premultiplied::from_unit(*float).channels();
                        let differ = expected
                            .iter()
                            .zip(byte.channels())
                            .any(|(a, b)| a.abs_diff(b) > 2);
                        assert!(!differ, "{spread:?} row {y}: {expected:?} vs {byte:?}");
                    }
                }
            }
        }
        let mut hard = Gradient::linear(0.0, 0.0, 100.0, 0.0).expect("finite");
        hard.add_stop(0.5, Color::BLACK).expect("valid");
        hard.add_stop(0.5, Color::WHITE).expect("valid");
        assert_eq!(hard.dispatch(Transform::IDENTITY, Bytes(0, 0, 4)), None);
    }

    #[test]
    fn stops_sort_and_keep_insertion_order_at_equal_offsets() {
        let mut gradient = Gradient::linear(0.0, 0.0, 1.0, 0.0).expect("finite");
        gradient.add_stop(0.5, Color::WHITE).expect("valid");
        gradient.add_stop(0.0, Color::BLACK).expect("valid");
        gradient.add_stop(0.5, Color::TRANSPARENT).expect("valid");
        let offsets: Vec<_> = gradient
            .stops()
            .iter()
            .map(|stop| (stop.offset, stop.color.alpha()))
            .collect();
        assert_eq!(offsets, [(0.0, 1.0), (0.5, 1.0), (0.5, 0.0)]);
        assert_eq!(
            gradient.add_stop(1.5, Color::BLACK),
            Err(GradientError::OffsetOutOfRange)
        );
        assert_eq!(
            gradient.add_stop(f64::NAN, Color::BLACK),
            Err(GradientError::NonFinite)
        );
    }

    #[test]
    fn constructors_reject_bad_geometry() {
        assert_eq!(
            Gradient::linear(0.0, f64::NAN, 1.0, 1.0),
            Err(GradientError::NonFinite)
        );
        assert_eq!(
            Gradient::radial(0.0, 0.0, -1.0, 1.0, 1.0, 1.0),
            Err(GradientError::NegativeRadius)
        );
        assert_eq!(
            Gradient::conic(f64::INFINITY, 0.0, 0.0),
            Err(GradientError::NonFinite)
        );
    }

    #[test]
    fn linear_interpolates_straight_colors_and_pads() {
        let gradient = red_to_blue(Gradient::linear(2.0, 0.0, 6.0, 0.0).expect("finite"));
        let colors = gradient.dispatch(Transform::IDENTITY, Sample(0, 0, 8));
        assert!(close(colors[0], [1.0, 0.0, 0.0, 1.0]));
        assert!(
            close(colors[3], [0.625, 0.0, 0.375, 1.0]),
            "{:?}",
            colors[3]
        );
        assert!(close(colors[7], [0.0, 0.0, 1.0, 1.0]));
    }

    #[test]
    fn interpolation_ignores_premultiplication() {
        let mut gradient = Gradient::linear(0.0, 0.0, 100.0, 0.0).expect("finite");
        gradient
            .add_stop(0.0, Color::new(1.0, 1.0, 0.0, 0.0))
            .expect("valid");
        gradient
            .add_stop(1.0, Color::new(0.0, 0.0, 1.0, 1.0))
            .expect("valid");
        let colors = gradient.dispatch(Transform::IDENTITY, Sample(25, 0, 1));
        let alpha = 25.5 / 100.0;
        let expected = [
            (1.0 - alpha) * alpha,
            (1.0 - alpha) * alpha,
            alpha * alpha,
            alpha,
        ];
        assert!(close(colors[0], expected), "{:?}", colors[0]);
    }

    #[test]
    fn premultiplied_gradient_mixes_premultiplied_colors() {
        let mut gradient = Gradient::linear(0.0, 0.0, 100.0, 0.0)
            .expect("finite")
            .premultiplied();
        gradient
            .add_stop(0.0, Color::new(1.0, 1.0, 0.0, 0.0))
            .expect("valid");
        gradient
            .add_stop(1.0, Color::new(0.0, 0.0, 1.0, 1.0))
            .expect("valid");
        let colors = gradient.dispatch(Transform::IDENTITY, Sample(25, 0, 1));
        let alpha = 25.5 / 100.0;
        assert!(
            close(colors[0], [0.0, 0.0, alpha, alpha]),
            "{:?}",
            colors[0]
        );
    }

    #[test]
    fn degenerate_gradients_paint_transparent() {
        let flat = red_to_blue(Gradient::linear(3.0, 3.0, 3.0, 3.0).expect("finite"));
        assert!(close(
            flat.dispatch(Transform::IDENTITY, Sample(0, 0, 1))[0],
            [0.0; 4]
        ));
        let same = red_to_blue(Gradient::radial(3.0, 3.0, 2.0, 3.0, 3.0, 2.0).expect("finite"));
        assert!(close(
            same.dispatch(Transform::IDENTITY, Sample(3, 3, 1))[0],
            [0.0; 4]
        ));
        let empty = Gradient::linear(0.0, 0.0, 10.0, 0.0).expect("finite");
        assert!(close(
            empty.dispatch(Transform::IDENTITY, Sample(5, 0, 1))[0],
            [0.0; 4]
        ));
        let singular = red_to_blue(Gradient::linear(0.0, 0.0, 10.0, 0.0).expect("finite"));
        assert!(close(
            singular.dispatch(Transform::scale(0.0, 1.0), Sample(5, 0, 1))[0],
            [0.0; 4]
        ));
    }

    #[test]
    fn spread_repeats_and_reflects_past_the_ends() {
        let blue = |spread: Spread, x: i32| {
            let gradient = red_to_blue(Gradient::linear(0.0, 0.0, 10.0, 0.0).expect("finite"))
                .with_spread(spread);
            gradient.dispatch(Transform::translation(0.5, 0.5), Sample(x, 0, 1))[0][2]
        };
        assert!((blue(Spread::Pad, 13) - 1.0).abs() < 1e-6);
        assert!((blue(Spread::Repeat, 13) - 0.3).abs() < 1e-6);
        assert!((blue(Spread::Reflect, 13) - 0.7).abs() < 1e-6);
        assert!((blue(Spread::Repeat, -2) - 0.8).abs() < 1e-6);
        assert!((blue(Spread::Reflect, -2) - 0.2).abs() < 1e-6);
        assert!((blue(Spread::Reflect, 25) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn radial_spread_repeats_rings() {
        let gradient =
            red_to_blue(Gradient::radial(0.0, 0.0, 0.0, 0.0, 0.0, 10.0).expect("finite"))
                .with_spread(Spread::Repeat);
        assert_eq!(gradient.spread(), Spread::Repeat);
        let colors = gradient.dispatch(Transform::translation(0.5, 0.5), Sample(14, 0, 1));
        assert!(close(colors[0], [0.6, 0.0, 0.4, 1.0]), "{:?}", colors[0]);
    }

    #[test]
    fn concentric_radial_grows_with_distance() {
        let gradient =
            red_to_blue(Gradient::radial(0.0, 0.0, 0.0, 0.0, 0.0, 10.0).expect("finite"));
        let colors = gradient.dispatch(Transform::translation(0.5, 0.5), Sample(0, 0, 12));
        for (index, color) in (0_u8..).zip(&colors) {
            let t = (f32::from(index) / 10.0).min(1.0);
            assert!(close(*color, [1.0 - t, 0.0, t, 1.0]), "{index}: {color:?}");
        }
    }

    #[test]
    fn two_circle_radial_leaves_the_outside_of_the_cone_unpainted() {
        let gradient =
            red_to_blue(Gradient::radial(0.0, 0.0, 5.0, 20.0, 0.0, 1.0).expect("finite"));
        let inside = gradient.dispatch(Transform::translation(0.5, 0.5), Sample(10, 0, 1));
        assert!(inside[0][3] > 0.99, "between the circles: {:?}", inside[0]);
        let beyond = gradient.dispatch(Transform::translation(0.5, 0.5), Sample(30, 0, 1));
        assert!(
            close(beyond[0], [0.0; 4]),
            "past the cone's tip: {:?}",
            beyond[0]
        );
        let behind = gradient.dispatch(Transform::translation(0.5, 0.5), Sample(-10, 0, 1));
        assert!(
            behind[0][3] > 0.99,
            "the cone opens backwards: {:?}",
            behind[0]
        );
    }

    #[test]
    fn radial_with_touching_circles_solves_the_linear_case() {
        let gradient =
            red_to_blue(Gradient::radial(10.0, 0.0, 0.0, 0.0, 0.0, 10.0).expect("finite"));
        let colors = gradient.dispatch(Transform::translation(0.5, 0.5), Sample(5, 0, 1));
        assert!((colors[0][2] - 0.25).abs() < 1e-6, "{:?}", colors[0]);
        let behind = gradient.dispatch(Transform::translation(0.5, 0.5), Sample(15, 0, 1));
        assert!(
            close(behind[0], [0.0; 4]),
            "behind the focal point: {:?}",
            behind[0]
        );
    }

    #[test]
    fn conic_turns_clockwise_from_its_angle() {
        let gradient = red_to_blue(Gradient::conic(0.0, 0.0, 0.0).expect("finite"));
        let at = |x: f64, y: f64| {
            let transform = Transform::translation(0.5 - x, 0.5 - y);
            gradient.dispatch(transform, Sample(0, 0, 1))[0][2]
        };
        assert!(at(10.0, 0.001) < 0.01);
        assert!((at(0.0, 10.0) - 0.25).abs() < 1e-3);
        assert!((at(-10.0, 0.0) - 0.5).abs() < 1e-3);
        assert!((at(0.0, -10.0) - 0.75).abs() < 1e-3);
        let turned =
            red_to_blue(Gradient::conic(std::f64::consts::FRAC_PI_2, 0.0, 0.0).expect("finite"));
        let blue = turned.dispatch(Transform::translation(0.5 + 10.0, 0.5), Sample(0, 0, 1))[0][2];
        assert!(
            (blue - 0.25).abs() < 1e-3,
            "a quarter turn past the start, on the left: {blue}"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "test points in single precision"
    )]
    fn unit_angles_follow_atan_within_skias_fit() {
        assert_eq!([unit_angle(1.0, 0.0), unit_angle(0.0, 1.0)], [0.0, 0.25]);
        assert_eq!([unit_angle(-1.0, 0.0), unit_angle(0.0, -1.0)], [0.5, 0.75]);
        assert_eq!(unit_angle(0.0, 0.0), 0.0);
        for step in 0..3600 {
            let angle = f64::from(step) * std::f64::consts::TAU / 3600.0;
            let (y, x) = angle.sin_cos();
            let turn = f64::from(unit_angle(x as f32, y as f32));
            let off = (turn - angle / std::f64::consts::TAU).abs();
            assert!(off.min(1.0 - off) < 3.0e-5, "{step}: {turn}");
        }
    }
}
