use crate::render::web::draw::area::Area;
use crate::render::web::vector::{SkiaPoint, SkiaRRect, SkiaRadii};

const SAMPLES: u32 = 4;

/// A rect in device pixels with an elliptic radius per corner (top left, top right, bottom
/// right, bottom left), each `(0, 0)` when square.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rounded {
    pub area: Area,
    corners: [(f64, f64); 4],
}

impl Rounded {
    pub const fn new(area: Area, corners: [(f64, f64); 4]) -> Self {
        Self { area, corners }
    }

    /// Its corner radii, horizontal then vertical, upper left first and clockwise.
    pub(crate) const fn radii(&self) -> [(f64, f64); 4] {
        self.corners
    }

    /// Whether a ring of `widths` (top, right, bottom, left) inside this rect draws at the
    /// device pixel whose centre is `(x, y)`, as Blink draws a border's sides: each shown side
    /// over the whole strip of its width along its edge, and within a rounded corner, either
    /// side that meets there.
    pub(crate) fn draws_side_at(&self, widths: [f64; 4], x: f64, y: f64) -> bool {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        let [top_left, top_right, bottom_right, bottom_left] = self.corners;
        let shown = |side: usize| widths[side] > 0.0;
        if x < left + top_left.0 && y < top + top_left.1 {
            return shown(0) || shown(3);
        }
        if x > right - top_right.0 && y < top + top_right.1 {
            return shown(0) || shown(1);
        }
        if x > right - bottom_right.0 && y > bottom - bottom_right.1 {
            return shown(1) || shown(2);
        }
        if x < left + bottom_left.0 && y > bottom - bottom_left.1 {
            return shown(2) || shown(3);
        }
        y < top + widths[0]
            || x > right - widths[1]
            || y > bottom - widths[2]
            || x < left + widths[3]
    }

    /// The same rounded rect as Skia keeps it, in single precision.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia draws in single precision"
    )]
    pub fn skia(&self) -> SkiaRRect {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        let radii = self
            .corners
            .map(|(x, y)| SkiaPoint::new(x as f32, y as f32));
        SkiaRRect::new(
            [left as f32, top as f32, right as f32, bottom as f32],
            SkiaRadii(radii),
        )
    }

    /// Blink's `IsSimpleDRRect`: the ring between this and `inner` is one width all round,
    /// with every corner circular and the inner radius the outer one less that width, so Blink
    /// strokes it down its middle.
    pub fn stroke_width(&self, inner: &Self) -> Option<f64> {
        let near = |a: f64, b: f64| (a - b).abs() <= 1.0e-4;
        let width = inner.area.left - self.area.left;
        let even = near(inner.area.top - self.area.top, width)
            && near(self.area.right - inner.area.right, width)
            && near(self.area.bottom - inner.area.bottom, width);
        let simple = self
            .corners
            .iter()
            .zip(&inner.corners)
            .all(|(&(ox, oy), &(ix, iy))| {
                let zero = ox == 0.0 && oy == 0.0 && ix == 0.0 && iy == 0.0;
                zero || (near(ox, oy) && near(ix, iy) && near(ox, ix + width))
            });
        (even && simple && width > 0.0).then_some(width)
    }

    /// The bits of every number the shape's coverage follows from.
    pub fn bits(&self) -> [u64; 12] {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        let [a, b, c, d] = self.corners;
        [
            left, top, right, bottom, a.0, a.1, b.0, b.1, c.0, c.1, d.0, d.1,
        ]
        .map(f64::to_bits)
    }

    pub fn is_plain(&self) -> bool {
        self.corners.iter().all(|&(x, y)| x <= 0.0 || y <= 0.0)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        self.contains_around(&self.centres(), x, y)
    }

    /// Whether the whole of `area` lies inside this shape: its four corners do, the shape
    /// being convex.
    pub(crate) fn holds(&self, area: Area) -> bool {
        let centres = self.centres();
        [
            (area.left, area.top),
            (area.right, area.top),
            (area.right, area.bottom),
            (area.left, area.bottom),
        ]
        .into_iter()
        .all(|(x, y)| self.contains_around(&centres, x, y))
    }

    /// The centre of each corner's ellipse.
    fn centres(&self) -> [(f64, f64); 4] {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        [
            (left + self.corners[0].0, top + self.corners[0].1),
            (right - self.corners[1].0, top + self.corners[1].1),
            (right - self.corners[2].0, bottom - self.corners[2].1),
            (left + self.corners[3].0, bottom - self.corners[3].1),
        ]
    }

    /// [`Rounded::contains`], the corners' `centres` worked out once for many points.
    fn contains_around(&self, centres: &[(f64, f64); 4], x: f64, y: f64) -> bool {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        if x < left || x >= right || y < top || y >= bottom {
            return false;
        }
        let inside_box = |index: usize| {
            let (cx, cy) = centres[index];
            match index {
                0 => x < cx && y < cy,
                1 => x > cx && y < cy,
                2 => x > cx && y > cy,
                _ => x < cx && y > cy,
            }
        };
        for (index, &(cx, cy)) in centres.iter().enumerate() {
            let (rx, ry) = self.corners[index];
            if inside_box(index) && rx > 0.0 && ry > 0.0 {
                let (dx, dy) = ((x - cx) / rx, (y - cy) / ry);
                return dx.mul_add(dx, dy * dy) <= 1.0;
            }
        }
        true
    }

    /// The coverage of each pixel of row `y` from column `left` on, `width` of them: what
    /// [`Rounded::coverage_at`] gives each, without asking each pixel about the corners when
    /// the row passes none.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pixel positions and row widths are far below 2^52, spans clamped to the row"
    )]
    pub fn row_coverage(&self, y: i64, left: i64, width: usize, out: &mut Vec<f64>) {
        self.row_into(y, (left, width), out, |coverage| coverage);
    }

    /// [`Rounded::row_coverage`] with each value through `map`, each run of one value mapped
    /// once.
    pub(crate) fn row_mapped<T: Copy>(
        &self,
        y: i64,
        (left, width): (i64, usize),
        out: &mut Vec<T>,
        map: impl Fn(f64) -> T,
    ) {
        self.row_into(y, (left, width), out, map);
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pixel positions and row widths are far below 2^52, spans clamped to the row"
    )]
    fn row_into<T: Copy>(
        &self,
        y: i64,
        (left, width): (i64, usize),
        out: &mut Vec<T>,
        map: impl Fn(f64) -> T,
    ) {
        let (y0, y1) = (y as f64, y as f64 + 1.0);
        let Area {
            left: area_left,
            top,
            right,
            bottom,
        } = self.area;
        let vertical = (y1.min(bottom) - y0.max(top)).clamp(0.0, 1.0);
        let upper = self.corners[0].1.max(self.corners[1].1);
        let lower = self.corners[2].1.max(self.corners[3].1);
        let clear = y0 >= top + upper && y1 <= bottom - lower;
        let start = out.len();
        out.resize(start + width, map(0.0));
        let finite = [area_left, top, right, bottom]
            .iter()
            .all(|side| side.is_finite())
            && self
                .corners
                .iter()
                .all(|&(x, y)| x.is_finite() && y.is_finite());
        if !finite {
            for (x, slot) in (left..).zip(&mut out[start..]) {
                *slot = map(self.coverage_at(x, y));
            }
            return;
        }
        if vertical <= 0.0 {
            return;
        }
        let end = left + width as i64;
        let column = |value: f64| (value.clamp(-1.0e15, 1.0e15) as i64).clamp(left, end);
        let row = &mut out[start..];
        let (first, last) = (column(area_left.floor()), column(right.ceil()));
        let (inner, outer) = (column(area_left.ceil()), column(right.floor()));
        let partial = |x: i64| {
            let (x0, x1) = (x as f64, x as f64 + 1.0);
            let horizontal = (x1.min(right) - x0.max(area_left)).clamp(0.0, 1.0);
            if horizontal <= 0.0 {
                0.0
            } else {
                horizontal * vertical
            }
        };
        let at = |x: i64| (x - left) as usize;
        if area_left < right && inner < outer {
            row[at(inner)..at(outer)].fill(map(vertical));
            for x in (first..inner).chain(outer..last) {
                row[at(x)] = map(partial(x));
            }
        } else {
            for x in first..last {
                row[at(x)] = map(partial(x));
            }
        }
        if clear {
            return;
        }
        for (low, high) in self.corner_columns(y0, y1).into_iter().flatten() {
            let (from, to) = (column(low.floor() - 1.0), column(high.ceil() + 1.0));
            for (x, slot) in (from..to).zip(&mut row[(from - left) as usize..]) {
                let (x0, x1) = (x as f64, x as f64 + 1.0);
                if x0 < high && x1 > low {
                    *slot = map(self.coverage_at(x, y));
                }
            }
        }
    }

    /// The offsets, among the `width` pixels of row `y` from column `left` on, whose coverage
    /// [`Rounded::row_coverage`] gives as exactly one: the row clear of the corners and wholly
    /// inside, between the whole columns the sides leave.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pixel positions and row widths are far below 2^52, spans clamped to the row"
    )]
    pub(crate) fn solid_span(&self, y: i64, left: i64, width: usize) -> std::ops::Range<usize> {
        let (y0, y1) = (y as f64, y as f64 + 1.0);
        let Area {
            left: area_left,
            top,
            right,
            bottom,
        } = self.area;
        let vertical = (y1.min(bottom) - y0.max(top)).clamp(0.0, 1.0);
        let upper = self.corners[0].1.max(self.corners[1].1);
        let lower = self.corners[2].1.max(self.corners[3].1);
        let clear = y0 >= top + upper && y1 <= bottom - lower;
        let finite = [area_left, top, right, bottom]
            .iter()
            .all(|side| side.is_finite())
            && self
                .corners
                .iter()
                .all(|&(x, y)| x.is_finite() && y.is_finite());
        if !finite || !clear || vertical < 1.0 || area_left >= right {
            return 0..0;
        }
        let end = left + width as i64;
        let column = |value: f64| (value.clamp(-1.0e15, 1.0e15) as i64).clamp(left, end);
        let (inner, outer) = (column(area_left.ceil()), column(right.floor()));
        if inner >= outer {
            return 0..0;
        }
        (inner - left) as usize..(outer - left) as usize
    }

    /// The column spans of the corner boxes the row between `y0` and `y1` passes through.
    fn corner_columns(&self, y0: f64, y1: f64) -> [Option<(f64, f64)>; 4] {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        let boxes = [
            (left, top, left + self.corners[0].0, top + self.corners[0].1),
            (
                right - self.corners[1].0,
                top,
                right,
                top + self.corners[1].1,
            ),
            (
                right - self.corners[2].0,
                bottom - self.corners[2].1,
                right,
                bottom,
            ),
            (
                left,
                bottom - self.corners[3].1,
                left + self.corners[3].0,
                bottom,
            ),
        ];
        boxes.map(|(bx0, by0, bx1, by1)| {
            (bx1 > bx0 && by1 > by0 && y0 < by1 && y1 > by0).then_some((bx0, bx1))
        })
    }

    fn touches_corner(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> bool {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        let boxes = [
            (left, top, left + self.corners[0].0, top + self.corners[0].1),
            (
                right - self.corners[1].0,
                top,
                right,
                top + self.corners[1].1,
            ),
            (
                right - self.corners[2].0,
                bottom - self.corners[2].1,
                right,
                bottom,
            ),
            (
                left,
                bottom - self.corners[3].1,
                left + self.corners[3].0,
                bottom,
            ),
        ];
        boxes.into_iter().any(|(bx0, by0, bx1, by1)| {
            bx1 > bx0 && by1 > by0 && x0 < bx1 && x1 > bx0 && y0 < by1 && y1 > by0
        })
    }

    pub fn coverage(&self, x: u32, y: u32) -> f64 {
        self.coverage_at(i64::from(x), i64::from(y))
    }

    /// [`Rounded::coverage`] of any pixel, left of or above the canvas too.
    #[allow(
        clippy::cast_precision_loss,
        reason = "pixel positions are far below 2^52"
    )]
    pub fn coverage_at(&self, x: i64, y: i64) -> f64 {
        let (x0, y0) = (x as f64, y as f64);
        let (x1, y1) = (x0 + 1.0, y0 + 1.0);
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        let horizontal = (x1.min(right) - x0.max(left)).clamp(0.0, 1.0);
        let vertical = (y1.min(bottom) - y0.max(top)).clamp(0.0, 1.0);
        if horizontal <= 0.0 || vertical <= 0.0 {
            return 0.0;
        }
        if !self.touches_corner(x0, y0, x1, y1) {
            return horizontal * vertical;
        }
        let step = 1.0 / f64::from(SAMPLES);
        let centres = self.centres();
        let mut inside = 0_u32;
        for row in 0..SAMPLES {
            for column in 0..SAMPLES {
                let sample_x = (f64::from(column) + 0.5).mul_add(step, x0);
                let sample_y = (f64::from(row) + 0.5).mul_add(step, y0);
                inside += u32::from(self.contains_around(&centres, sample_x, sample_y));
            }
        }
        f64::from(inside) / f64::from(SAMPLES * SAMPLES)
    }
}

pub(crate) struct Mask {
    pub(crate) left: i64,
    pub(crate) top: i64,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) alpha: Vec<f32>,
}

impl Mask {
    pub(crate) fn blur(&mut self, sigma: f64) {
        for radius in box_radii(sigma) {
            box_pass(&mut self.alpha, self.width, self.height, radius, true);
            box_pass(&mut self.alpha, self.width, self.height, radius, false);
        }
    }
}

pub(crate) fn box_radii(sigma: f64) -> [usize; 3] {
    if !sigma.is_finite() || sigma <= 0.0 {
        return [0; 3];
    }
    let ideal = 12.0f64.mul_add(sigma * sigma / 3.0, 1.0).sqrt();
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the box size is a small positive number"
    )]
    let size = (ideal.floor() as usize).max(1);
    let radius = size / 2;
    [radius; 3]
}

#[allow(
    clippy::cast_precision_loss,
    reason = "box windows are far below 2^24 samples"
)]
pub(crate) fn box_pass(
    values: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
    horizontal: bool,
) {
    if radius == 0 || width == 0 || height == 0 {
        return;
    }
    let window = (2 * radius + 1) as f32;
    let reach = isize::try_from(radius).unwrap_or(isize::MAX);
    if !horizontal {
        box_down(values, width, radius, window);
        return;
    }
    let mut line_values = vec![0.0_f32; width];
    for line in values.chunks_exact_mut(width).take(height) {
        line_values.copy_from_slice(line);
        let sample = |at: isize| -> f32 {
            usize::try_from(at)
                .ok()
                .and_then(|at| line_values.get(at))
                .copied()
                .unwrap_or(0.0)
        };
        let mut sum: f32 = (-reach..=reach).map(sample).sum();
        for (at, value) in (0..).zip(line.iter_mut()) {
            *value = sum / window;
            sum += sample(at + reach + 1) - sample(at - reach);
        }
    }
}

/// [`box_pass`] down every column of `values` (rows `width` long) at once, each column summed
/// as that pass sums one line.
fn box_down(values: &mut [f32], width: usize, radius: usize, window: f32) {
    let source = values.to_vec();
    let height = source.len() / width;
    let blank = vec![0.0_f32; width];
    let row = |at: usize| source.get(at * width..(at + 1) * width).unwrap_or(&blank);
    let first = |column: usize| -> f32 {
        (0..=2 * radius)
            .map(|at| at.checked_sub(radius).map_or(0.0, |at| row(at)[column]))
            .sum()
    };
    let mut sums: Vec<f32> = (0..width).map(first).collect();
    for (at, written) in values.chunks_exact_mut(width).take(height).enumerate() {
        let (entering, leaving) = (
            row(at + radius + 1),
            at.checked_sub(radius).map_or(&blank[..], row),
        );
        let (sums, written) = (&mut sums[..width], &mut written[..width]);
        let (entering, leaving) = (&entering[..width], &leaving[..width]);
        for column in 0..width {
            written[column] = sums[column] / window;
            sums[column] += entering[column] - leaving[column];
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Polygon {
    points: Vec<(f64, f64)>,
    even_odd: bool,
}

impl Polygon {
    pub const fn new(points: Vec<(f64, f64)>, even_odd: bool) -> Self {
        Self { points, even_odd }
    }

    pub fn points(&self) -> &[(f64, f64)] {
        &self.points
    }

    pub const fn is_even_odd(&self) -> bool {
        self.even_odd
    }

    pub fn area(&self) -> Area {
        let mut area = Area {
            left: f64::INFINITY,
            top: f64::INFINITY,
            right: f64::NEG_INFINITY,
            bottom: f64::NEG_INFINITY,
        };
        for &(x, y) in &self.points {
            area.left = area.left.min(x);
            area.top = area.top.min(y);
            area.right = area.right.max(x);
            area.bottom = area.bottom.max(y);
        }
        area
    }

    fn winding(&self, x: f64, y: f64) -> i32 {
        let mut winding = 0;
        let count = self.points.len();
        for index in 0..count {
            let (x0, y0) = self.points[index];
            let (x1, y1) = self.points[(index + 1) % count];
            let side = (x1 - x0).mul_add(y - y0, -((x - x0) * (y1 - y0)));
            if y0 <= y {
                if y1 > y && side > 0.0 {
                    winding += 1;
                }
            } else if y1 <= y && side < 0.0 {
                winding -= 1;
            }
        }
        winding
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        let winding = self.winding(x, y);
        if self.even_odd {
            winding % 2 != 0
        } else {
            winding != 0
        }
    }

    pub fn coverage(&self, x: u32, y: u32) -> f64 {
        let step = 1.0 / f64::from(SAMPLES);
        let mut inside = 0_u32;
        for row in 0..SAMPLES {
            for column in 0..SAMPLES {
                let sample_x = (f64::from(column) + 0.5).mul_add(step, f64::from(x));
                let sample_y = (f64::from(row) + 0.5).mul_add(step, f64::from(y));
                inside += u32::from(self.contains(sample_x, sample_y));
            }
        }
        f64::from(inside) / f64::from(SAMPLES * SAMPLES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn circle(size: f64) -> Rounded {
        let area = Area {
            left: 0.0,
            top: 0.0,
            right: size,
            bottom: size,
        };
        Rounded::new(area, [(size / 2.0, size / 2.0); 4])
    }

    #[test]
    fn rounded_corners_cut_the_rectangle() {
        let shape = circle(10.0);
        assert!(shape.contains(5.0, 5.0));
        assert!(!shape.contains(0.5, 0.5));
        assert!(shape.contains(5.0, 0.5));
        assert!(!shape.contains(10.5, 5.0));
    }

    #[test]
    fn polygons_cover_by_winding_or_parity() {
        let triangle = Polygon::new(vec![(0.0, 0.0), (8.0, 0.0), (0.0, 8.0)], false);
        assert!((triangle.coverage(1, 1) - 1.0).abs() < f64::EPSILON);
        assert!(triangle.coverage(7, 7) < f64::EPSILON);
        let edge = triangle.coverage(3, 4);
        assert!(edge > 0.0 && edge < 1.0, "edge coverage {edge}");
        let star = |even_odd| {
            Polygon::new(
                vec![
                    (5.0, 0.0),
                    (8.0, 10.0),
                    (0.0, 3.0),
                    (10.0, 3.0),
                    (2.0, 10.0),
                ],
                even_odd,
            )
        };
        assert!(star(false).contains(5.0, 5.0));
        assert!(!star(true).contains(5.0, 5.0));
    }

    #[test]
    fn coverage_is_partial_on_the_curve_and_full_inside() {
        let shape = circle(20.0);
        assert!((shape.coverage(10, 10) - 1.0).abs() < f64::EPSILON);
        assert!(shape.coverage(0, 0) < 0.1);
        let edge = shape.coverage(1, 5);
        assert!(edge > 0.0 && edge < 1.0, "edge coverage {edge}");
        assert!(
            (Rounded {
                area: Area {
                    left: 0.5,
                    top: 0.0,
                    right: 2.0,
                    bottom: 1.0
                },
                corners: [(0.0, 0.0); 4]
            }
            .coverage(0, 0)
                - 0.5)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn rows_cover_each_pixel_as_the_pixel_alone_does() {
        let shapes = [
            Rounded {
                area: Area {
                    left: 3.25,
                    top: 2.5,
                    right: 40.75,
                    bottom: 31.125,
                },
                corners: [(6.5, 6.5), (0.0, 0.0), (11.0, 4.0), (2.3, 9.7)],
            },
            Rounded {
                area: Area {
                    left: -4.0,
                    top: 0.0,
                    right: 12.0,
                    bottom: 8.0,
                },
                corners: [(8.0, 4.0); 4],
            },
            circle(13.0),
            Rounded {
                area: Area {
                    left: 5.1,
                    top: 1.9,
                    right: 5.4,
                    bottom: 30.0,
                },
                corners: [(0.2, 3.0); 4],
            },
            Rounded {
                area: Area {
                    left: 10.0,
                    top: 1.0,
                    right: 5.0,
                    bottom: 9.0,
                },
                corners: [(1.0, 1.0); 4],
            },
            Rounded {
                area: Area {
                    left: 2.0,
                    top: 3.0,
                    right: f64::INFINITY,
                    bottom: 20.0,
                },
                corners: [(4.0, 4.0); 4],
            },
            Rounded {
                area: Area {
                    left: 2.0,
                    top: 3.0,
                    right: 30.0,
                    bottom: 20.0,
                },
                corners: [(f64::NAN, 4.0); 4],
            },
        ];
        let mut row = vec![0.25];
        for shape in shapes {
            for y in -6..40 {
                row.truncate(1);
                shape.row_coverage(y, -7, 56, &mut row);
                let alone = (-7..49).map(|x| shape.coverage_at(x, y).to_bits());
                let alone: Vec<u64> = std::iter::once(0.25_f64.to_bits()).chain(alone).collect();
                assert_eq!(
                    row.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    alone,
                    "row {y}"
                );
            }
        }
    }

    #[test]
    fn solid_spans_cover_only_pixels_of_full_coverage() {
        let shapes = [
            Rounded::new(
                Area {
                    left: 3.25,
                    top: 2.5,
                    right: 40.75,
                    bottom: 31.125,
                },
                [(6.5, 6.5), (0.0, 0.0), (11.0, 4.0), (2.3, 9.7)],
            ),
            Rounded::new(
                Area {
                    left: -4.0,
                    top: 0.0,
                    right: 12.0,
                    bottom: 8.0,
                },
                [(0.0, 0.0); 4],
            ),
            circle(13.0),
        ];
        for shape in shapes {
            for y in -3..36 {
                let mut row = Vec::new();
                shape.row_coverage(y, -7, 56, &mut row);
                let solid = shape.solid_span(y, -7, 56);
                for (at, coverage) in row.iter().enumerate() {
                    if solid.contains(&at) {
                        assert_eq!(coverage.to_bits(), 1.0_f64.to_bits(), "row {y} at {at}");
                    }
                }
                let full = row.iter().filter(|&&coverage| coverage >= 1.0).count();
                assert!(solid.len() <= full);
            }
        }
    }

    #[test]
    fn box_passes_down_columns_give_the_bits_of_one_column_at_a_time() {
        let (width, height) = (13, 29);
        let mut seed = 0x9e37_79b9_u32;
        let values: Vec<f32> = (0..width * height)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                f32::from(u8::try_from(seed % 256).unwrap_or(0)) / 255.0 * 0.7
            })
            .collect();
        for radius in [1, 2, 5, 20, 40] {
            let mut columns = values.clone();
            box_pass(&mut columns, width, height, radius, false);
            let mut alone = values.clone();
            let window = f32::from(u16::try_from(2 * radius + 1).unwrap_or(1));
            let reach = isize::try_from(radius).unwrap_or(0);
            for column in 0..width {
                let line: Vec<f32> = (0..height)
                    .map(|row| values[row * width + column])
                    .collect();
                let sample = |at: isize| {
                    usize::try_from(at)
                        .ok()
                        .and_then(|at| line.get(at))
                        .copied()
                        .unwrap_or(0.0)
                };
                let mut sum: f32 = (-reach..=reach).map(sample).sum();
                for at in 0..height {
                    alone[at * width + column] = sum / window;
                    let at = isize::try_from(at).unwrap_or(0);
                    sum += sample(at + reach + 1) - sample(at - reach);
                }
            }
            let bits = |values: &[f32]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&columns), bits(&alone), "radius {radius}");
        }
    }

    #[test]
    fn blur_spreads_a_spike_and_keeps_its_mass() {
        let mut mask = Mask {
            left: 0,
            top: 0,
            width: 21,
            height: 21,
            alpha: vec![0.0; 441],
        };
        mask.alpha[220] = 1.0;
        mask.blur(2.0);
        let total: f32 = mask.alpha.iter().sum();
        assert!((total - 1.0).abs() < 0.01, "mass {total}");
        assert!(mask.alpha[220] < 1.0 && mask.alpha[218] > 0.0);
    }
}
