use crate::render::web::vector::color::Premultiplied;
use crate::render::web::vector::composite::Rgba;
use crate::render::web::vector::geometry::Point;
use crate::render::web::vector::paint::Shader;
use crate::render::web::vector::pixmap::Pixmap;
use crate::render::web::vector::transform::Transform;

/// Canvas `createPattern()` repetition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Repeat,
    RepeatX,
    RepeatY,
    NoRepeat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    Nearest,
    #[default]
    Bilinear,
}

/// An image tiled across paint space; `transform` maps pattern space to the device.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pattern<'a> {
    pub image: &'a Pixmap,
    pub repeat: Repeat,
    pub filter: Filter,
    pub transform: Transform,
}

impl<'a> Pattern<'a> {
    pub fn new(image: &'a Pixmap, repeat: Repeat) -> Self {
        Self {
            image,
            repeat,
            filter: Filter::Bilinear,
            transform: Transform::IDENTITY,
        }
    }
}

/// What a sample beyond the image's side reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edge {
    Wrap,
    Transparent,
    Clamp { low: i64, high: i64 },
}

impl Edge {
    fn resolve(self, index: i64, size: i64) -> Option<i64> {
        match self {
            Self::Wrap => Some(index.rem_euclid(size)),
            Self::Transparent => (0..size).contains(&index).then_some(index),
            Self::Clamp { low, high } => Some(index.clamp(low, high)),
        }
    }
}

/// Samples a pixmap at pixel centers mapped back through `inverse`.
pub(crate) struct Image<'a> {
    pixels: &'a [Premultiplied],
    width: i64,
    height: i64,
    inverse: Transform,
    edges: (Edge, Edge),
    filter: Filter,
}

impl<'a> Image<'a> {
    /// `None` when the image is empty or the transform cannot be inverted.
    pub(crate) fn new(
        image: &'a Pixmap,
        transform: Transform,
        edges: (Edge, Edge),
        filter: Filter,
    ) -> Option<Self> {
        let inverse = transform.invert()?;
        let (width, height) = (i64::from(image.width()), i64::from(image.height()));
        (width > 0 && height > 0).then_some(Self {
            pixels: image.pixels(),
            width,
            height,
            inverse,
            edges,
            filter,
        })
    }

    pub(crate) fn pattern(pattern: &Pattern<'a>) -> Option<Self> {
        let edges = match pattern.repeat {
            Repeat::Repeat => (Edge::Wrap, Edge::Wrap),
            Repeat::RepeatX => (Edge::Wrap, Edge::Transparent),
            Repeat::RepeatY => (Edge::Transparent, Edge::Wrap),
            Repeat::NoRepeat => (Edge::Transparent, Edge::Transparent),
        };
        Self::new(pattern.image, pattern.transform, edges, pattern.filter)
    }

    fn fetch(&self, x: i64, y: i64) -> Rgba {
        let (Some(x), Some(y)) = (
            self.edges.0.resolve(x, self.width),
            self.edges.1.resolve(y, self.height),
        ) else {
            return [0.0; 4];
        };
        usize::try_from(y * self.width + x)
            .ok()
            .and_then(|index| self.pixels.get(index))
            .map_or([0.0; 4], |pixel| pixel.to_unit())
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "float to int casts saturate, which wrapping absorbs"
    )]
    fn sample(&self, at: Point) -> Rgba {
        match self.filter {
            Filter::Nearest => self.fetch(at.x.floor() as i64, at.y.floor() as i64),
            Filter::Bilinear => {
                let (u, v) = (at.x - 0.5, at.y - 0.5);
                let (left, top) = (u.floor(), v.floor());
                let (across, down) = ((u - left) as f32, (v - top) as f32);
                let (left, top) = (left as i64, top as i64);
                let corners = [
                    (self.fetch(left, top), (1.0 - across) * (1.0 - down)),
                    (
                        self.fetch(left.saturating_add(1), top),
                        across * (1.0 - down),
                    ),
                    (
                        self.fetch(left, top.saturating_add(1)),
                        (1.0 - across) * down,
                    ),
                    (
                        self.fetch(left.saturating_add(1), top.saturating_add(1)),
                        across * down,
                    ),
                ];
                let mut sum = [0.0; 4];
                for (color, weight) in corners {
                    for channel in 0..4 {
                        sum[channel] += color[channel] * weight;
                    }
                }
                sum
            }
        }
    }
}

/// Fractions of a pixel in bilinear weights.
const SUBPIXELS: i64 = 256;

/// Mixes two spread pixels lane by lane, `weight` out of 256 towards `to`, rounded.
const fn lerp(from: u64, to: u64, weight: u64) -> u64 {
    ((from * (256 - weight) + to * weight + 0x0080_0080_0080_0080) >> 8) & 0x00ff_00ff_00ff_00ff
}

impl Image<'_> {
    fn fetch_byte(&self, x: i64, y: i64) -> Premultiplied {
        let (Some(x), Some(y)) = (
            self.edges.0.resolve(x, self.width),
            self.edges.1.resolve(y, self.height),
        ) else {
            return Premultiplied::TRANSPARENT;
        };
        usize::try_from(y * self.width + x)
            .ok()
            .and_then(|index| self.pixels.get(index))
            .copied()
            .unwrap_or(Premultiplied::TRANSPARENT)
    }

    /// A row that samples whole source pixels one after another, as an unscaled image at a
    /// whole-pixel position does: a copy, cut by the edges.
    fn copy_row(&self, left: i64, top: i64, out: &mut [Premultiplied]) {
        let Some(row) = self.edges.1.resolve(top, self.height) else {
            out.fill(Premultiplied::TRANSPARENT);
            return;
        };
        let span = i64::try_from(out.len()).unwrap_or(i64::MAX);
        let within = left >= 0 && left.saturating_add(span) <= self.width;
        if within && let (Ok(start), Ok(row)) = (usize::try_from(left), usize::try_from(row)) {
            let width = usize::try_from(self.width).unwrap_or(0);
            let from = row * width + start;
            if let Some(source) = self.pixels.get(from..from + out.len()) {
                out.copy_from_slice(source);
                return;
            }
        }
        for (offset, pixel) in (0..).zip(out.iter_mut()) {
            *pixel = self.fetch_byte(left + offset, row);
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "fixed-point positions are clamped first, weights stay within 0..=256"
    )]
    fn bilinear_byte(&self, at: Point) -> Premultiplied {
        let limit = 1e15;
        let u = ((at.x - 0.5) * 256.0).clamp(-limit, limit) as i64;
        let v = ((at.y - 0.5) * 256.0).clamp(-limit, limit) as i64;
        let (left, top) = (u.div_euclid(SUBPIXELS), v.div_euclid(SUBPIXELS));
        let (across, down) = (
            u.rem_euclid(SUBPIXELS) as u32,
            v.rem_euclid(SUBPIXELS) as u32,
        );
        let corners = [
            (self.fetch_byte(left, top), (256 - across) * (256 - down)),
            (self.fetch_byte(left + 1, top), across * (256 - down)),
            (self.fetch_byte(left, top + 1), (256 - across) * down),
            (self.fetch_byte(left + 1, top + 1), across * down),
        ];
        let mut sum = [0_u32; 4];
        for (pixel, weight) in corners {
            for (total, channel) in sum.iter_mut().zip(pixel.channels()) {
                *total += u32::from(channel) * weight;
            }
        }
        let [red, green, blue, alpha] = sum.map(|total| ((total + 32768) >> 16) as u8);
        Premultiplied::clamped(red, green, blue, alpha)
    }
}

impl Image<'_> {
    /// The columns whose pixel and right neighbour both read straight from the image.
    fn plain_columns(&self) -> (i64, i64) {
        match self.edges.0 {
            Edge::Clamp { low, high } => (low, high),
            Edge::Wrap | Edge::Transparent => (0, self.width - 1),
        }
    }

    /// Bilinear samples along a row that stays on one image row pair, as unrotated images do:
    /// the vertical weights are shared and positions step in fixed point.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "fixed-point positions are clamped far inside f64 and i64 range first"
    )]
    fn bilinear_row(&self, start: Point, step: f64, out: &mut [Premultiplied]) {
        let limit = 1e12;
        let v = ((start.y - 0.5) * 256.0).clamp(-limit, limit) as i64;
        let (top, down) = (v.div_euclid(SUBPIXELS), v.rem_euclid(SUBPIXELS) as u32);
        let rows = [top, top + 1].map(|row| {
            self.edges
                .1
                .resolve(row, self.height)
                .and_then(|row| usize::try_from(row).ok())
        });
        let width = usize::try_from(self.width).unwrap_or(0);
        let first = ((start.x - 0.5) * 65536.0).clamp(-limit, limit) as i64;
        let delta = (step * 65536.0).clamp(-limit, limit).round() as i64;
        let (low, high) = self.plain_columns();
        for (index, pixel) in (0_i64..).zip(out.iter_mut()) {
            let u = first + delta * index;
            let left = u.div_euclid(65536);
            let across = (u.rem_euclid(65536) >> 8) as u32;
            if left < low || left >= high {
                let at = Point::new(u as f64 / 65536.0 + 0.5, start.y);
                *pixel = self.bilinear_byte(at);
                continue;
            }
            let column = usize::try_from(left).unwrap_or(0);
            let pair = |row: Option<usize>| {
                let at = row? * width + column;
                Some((
                    self.pixels.get(at)?.lanes(),
                    self.pixels.get(at + 1)?.lanes(),
                ))
            };
            let across = u64::from(across);
            let upper = pair(rows[0]).map_or(0, |(near, far)| lerp(near, far, across));
            let lower = pair(rows[1]).map_or(0, |(near, far)| lerp(near, far, across));
            *pixel = Premultiplied::from_lanes(lerp(upper, lower, u64::from(down)));
        }
    }
}

#[allow(clippy::cast_precision_loss, reason = "run offsets are far below 2^52")]
impl Shader for Image<'_> {
    fn shade(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let start = self
            .inverse
            .apply(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
        let step = self.inverse.apply_vector(Point::new(1.0, 0.0));
        for (index, color) in out.iter_mut().enumerate() {
            *color = self.sample(start + step * index as f64);
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::float_cmp,
        reason = "whole source pixels are recognised exactly; float to int casts saturate"
    )]
    fn shade_bytes(&self, x: i32, y: i32, out: &mut [Premultiplied]) -> bool {
        let start = self
            .inverse
            .apply(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
        let step = self.inverse.apply_vector(Point::new(1.0, 0.0));
        let unit = step.x == 1.0 && step.y == 0.0;
        match self.filter {
            Filter::Nearest => {
                if unit {
                    self.copy_row(start.x.floor() as i64, start.y.floor() as i64, out);
                } else {
                    for (index, pixel) in out.iter_mut().enumerate() {
                        let at = start + step * index as f64;
                        *pixel = self.fetch_byte(at.x.floor() as i64, at.y.floor() as i64);
                    }
                }
            }
            Filter::Bilinear => {
                let (u, v) = (start.x - 0.5, start.y - 0.5);
                if unit && u == u.floor() && v == v.floor() {
                    self.copy_row(u as i64, v as i64, out);
                } else if step.y == 0.0 {
                    self.bilinear_row(start, step.x, out);
                } else {
                    for (index, pixel) in out.iter_mut().enumerate() {
                        *pixel = self.bilinear_byte(start + step * index as f64);
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::web::vector::color::Color;

    fn checker() -> Pixmap {
        let mut image = Pixmap::new(2, 2).expect("a tiny image");
        image.set_pixel(
            0,
            0,
            Premultiplied::from_color(Color::new(1.0, 0.0, 0.0, 1.0)),
        );
        image.set_pixel(
            1,
            0,
            Premultiplied::from_color(Color::new(0.0, 1.0, 0.0, 1.0)),
        );
        image.set_pixel(
            0,
            1,
            Premultiplied::from_color(Color::new(0.0, 0.0, 1.0, 1.0)),
        );
        image.set_pixel(1, 1, Premultiplied::from_color(Color::WHITE));
        image
    }

    fn row(image: &Image<'_>, x: i32, y: i32, len: usize) -> Vec<Rgba> {
        let mut out = vec![[9.0; 4]; len];
        image.shade(x, y, &mut out);
        out
    }

    fn gradient_image() -> Pixmap {
        let mut image = Pixmap::new(16, 9).expect("an image");
        for y in 0..9 {
            for x in 0..16 {
                let (red, alpha) = (
                    u8::try_from(x * 16).unwrap_or(0),
                    u8::try_from(255 - y * 20).unwrap_or(0),
                );
                image.set_pixel(
                    x,
                    y,
                    Premultiplied::from_unpremultiplied(red, 90, 200, alpha),
                );
            }
        }
        image
    }

    /// The byte path matches the float path within rounding for every edge, filter and kind
    /// of placement.
    #[test]
    fn byte_shading_matches_float_shading() {
        let image = gradient_image();
        let placements = [
            Transform::translation(3.0, 2.0),
            Transform::translation(3.4, 2.75),
            Transform::translation(-2.0, 1.0).pre_scale(2.5, 1.5),
            Transform::translation(20.0, -3.0).pre_scale(0.4, 0.7),
            Transform::translation(8.0, 4.0)
                .pre_rotate(0.6)
                .pre_scale(1.3, 1.3),
        ];
        let edges = [
            (Edge::Wrap, Edge::Wrap),
            (Edge::Transparent, Edge::Transparent),
            (
                Edge::Clamp { low: 2, high: 12 },
                Edge::Clamp { low: 1, high: 7 },
            ),
        ];
        for transform in placements {
            for edges in edges {
                for filter in [Filter::Nearest, Filter::Bilinear] {
                    let shader = Image::new(&image, transform, edges, filter).expect("invertible");
                    for y in -2..14 {
                        let floats = row(&shader, -4, y, 40);
                        let mut bytes = vec![Premultiplied::TRANSPARENT; 40];
                        assert!(shader.shade_bytes(-4, y, &mut bytes));
                        for (index, (float, byte)) in floats.iter().zip(&bytes).enumerate() {
                            let expected = Premultiplied::from_unit(*float).channels();
                            let differ = expected
                                .iter()
                                .zip(byte.channels())
                                .any(|(a, b)| a.abs_diff(b) > 2);
                            assert!(
                                !differ,
                                "{transform:?} {edges:?} {filter:?} at ({index}, {y}): {expected:?} vs {byte:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn nearest_repeat_tiles_in_both_directions() {
        let image = checker();
        let pattern = Pattern {
            filter: Filter::Nearest,
            ..Pattern::new(&image, Repeat::Repeat)
        };
        let shader = Image::pattern(&pattern).expect("an invertible pattern");
        let colors = row(&shader, -1, 3, 5);
        let greens: Vec<f32> = colors.iter().map(|color| color[1]).collect();
        assert_eq!(greens, [1.0, 0.0, 1.0, 0.0, 1.0]);
        assert_eq!(colors[0], [1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn single_axis_repeats_leave_the_rest_transparent() {
        let image = checker();
        let along = Image::pattern(&Pattern {
            filter: Filter::Nearest,
            ..Pattern::new(&image, Repeat::RepeatX)
        })
        .expect("invertible");
        assert_eq!(row(&along, 5, 1, 1)[0], [1.0; 4]);
        assert_eq!(row(&along, 5, 2, 1)[0], [0.0; 4]);
        let down = Image::pattern(&Pattern {
            filter: Filter::Nearest,
            ..Pattern::new(&image, Repeat::RepeatY)
        })
        .expect("invertible");
        assert_eq!(row(&down, 0, 7, 1)[0], [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(row(&down, 2, 7, 1)[0], [0.0; 4]);
        let once = Image::pattern(&Pattern {
            filter: Filter::Nearest,
            ..Pattern::new(&image, Repeat::NoRepeat)
        })
        .expect("invertible");
        assert_eq!(row(&once, 1, 0, 2), [[0.0, 1.0, 0.0, 1.0], [0.0; 4]]);
    }

    #[test]
    fn bilinear_blends_neighbours_in_premultiplied_space() {
        let mut image = Pixmap::new(2, 1).expect("a tiny image");
        image.set_pixel(0, 0, Premultiplied::from_color(Color::BLACK));
        image.set_pixel(1, 0, Premultiplied::from_color(Color::TRANSPARENT));
        let pattern = Pattern {
            transform: Transform::scale(2.0, 1.0),
            ..Pattern::new(&image, Repeat::NoRepeat)
        };
        let shader = Image::pattern(&pattern).expect("invertible");
        let alphas: Vec<f32> = row(&shader, 0, 0, 4).iter().map(|color| color[3]).collect();
        assert_eq!(alphas, [0.75, 0.75, 0.25, 0.0]);
    }

    #[test]
    fn clamped_edges_repeat_the_border() {
        let image = checker();
        let shader = Image::new(
            &image,
            Transform::IDENTITY,
            (
                Edge::Clamp { low: 0, high: 0 },
                Edge::Clamp { low: 0, high: 1 },
            ),
            Filter::Nearest,
        )
        .expect("invertible");
        assert_eq!(row(&shader, 5, 9, 1)[0], [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn singular_transforms_and_empty_images_have_no_shader() {
        let image = checker();
        let flat = Pattern {
            transform: Transform::scale(1.0, 0.0),
            ..Pattern::new(&image, Repeat::Repeat)
        };
        assert!(Image::pattern(&flat).is_none());
        let empty = Pixmap::new(0, 4).expect("an empty image");
        assert!(Image::pattern(&Pattern::new(&empty, Repeat::Repeat)).is_none());
    }
}
