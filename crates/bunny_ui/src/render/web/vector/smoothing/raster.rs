//! CoreGraphics' antialiased glyph rasterizer (`aa_add_edges` and `aa_cache_render`), integer
//! for integer: points in 20.12 fixed point, one signed area delta per cell of a row in a
//! wrapping 16-bit accumulator, and each pixel the prefix sum's magnitude over 16.

use crate::render::web::vector::geometry::Point;

const ONE: i32 = 4096;
const FRACTION: i32 = 0xfff;
const SMALLEST: i32 = 0x1f;

#[derive(Debug, Clone, Copy)]
struct Edge {
    up: bool,
    low_x: i32,
    high_x: i32,
    low_y: i32,
    high_y: i32,
    dy_dx: i32,
    dx_dy: i32,
}

/// The rows of coverage CoreGraphics leaves for `contours` (glyph space, y up), with the
/// whole-pixel column and row of their bottom left corner, rows listed top first.
pub struct Coverage {
    pub column: i32,
    pub row: i32,
    pub width: usize,
    pub height: usize,
    pub rows: Vec<u8>,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "glyph coordinates are a few hundred pixels, well inside 20.12 fixed point"
)]
fn fixed(value: f64) -> i32 {
    (f64::from(value as f32) * f64::from(ONE) + 0.5) as i32
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "CoreGraphics keeps the quotient in 32 bits"
)]
fn quotient(numerator: i64, denominator: i64) -> i32 {
    (numerator / denominator) as i32
}

fn edges(contours: &[Vec<Point>]) -> (Vec<Edge>, Option<[i32; 4]>) {
    let mut edges = Vec::new();
    let mut bounds: Option<[i32; 4]> = None;
    for contour in contours {
        let points: Vec<(i32, i32)> = contour
            .iter()
            .map(|point| (fixed(point.x), fixed(point.y)))
            .collect();
        for (index, &(px, py)) in points.iter().enumerate() {
            let (x, y) = points[(index + 1) % points.len()];
            let dy = y - py;
            if dy == 0 {
                continue;
            }
            let dx = x - px;
            let [left, bottom, right, top] = bounds.get_or_insert([px, py, px, py]);
            *left = (*left).min(px).min(x);
            *right = (*right).max(px).max(x);
            *bottom = (*bottom).min(py).min(y);
            *top = (*top).max(py).max(y);
            let (mut start, mut end) = (px, x);
            let (mut dy_dx, mut dx_dy) = (0, 0);
            if dx != 0 {
                dx_dy = quotient(i64::from(dx) << 12, i64::from(dy));
                if dx_dy == 0 {
                    (start, end) = ((x + px) >> 1, (x + px) >> 1);
                } else {
                    dy_dx = quotient(i64::from(dy) << 12, i64::from(dx));
                    if dy_dx == 0 {
                        (start, end) = ((x + px) >> 1, (x + px) >> 1);
                    }
                }
            }
            edges.push(if dy > 0 {
                Edge {
                    up: true,
                    low_x: start,
                    high_x: end,
                    low_y: py,
                    high_y: y,
                    dy_dx,
                    dx_dy,
                }
            } else {
                Edge {
                    up: false,
                    low_x: end,
                    high_x: start,
                    low_y: y,
                    high_y: py,
                    dy_dx,
                    dx_dy,
                }
            });
        }
    }
    (edges, bounds)
}

struct Cells {
    values: Vec<u16>,
    first: i32,
}

impl Cells {
    const PAD: i32 = 8;

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the accumulator wraps at 16 bits as CoreGraphics' does"
    )]
    fn add(&mut self, column: i32, value: i32) {
        let index = column - self.first + Self::PAD;
        if let Some(cell) = usize::try_from(index)
            .ok()
            .and_then(|index| self.values.get_mut(index))
        {
            *cell = cell.wrapping_add(value as u16);
        }
    }
}

/// The step of a clipped edge's x along `rise` fixed units of y.
fn step(rise: i32, dx_dy: i32) -> i32 {
    #[allow(clippy::cast_possible_truncation, reason = "within a pixel row")]
    let step = ((i64::from(rise) * i64::from(dx_dy)) >> 12) as i32;
    step
}

#[allow(clippy::too_many_lines, reason = "one scanline pass, kept whole")]
fn row(cells: &mut Cells, edge: &Edge, base: i32) {
    let (start_y, end_y, mut start_x, mut end_x) = if edge.up {
        (edge.low_y, edge.high_y, edge.low_x, edge.high_x)
    } else {
        (edge.high_y, edge.low_y, edge.high_x, edge.low_x)
    };
    let (mut a, mut b) = (start_y - base, end_y - base);
    if start_x == end_x {
        a = a.clamp(0, FRACTION);
        b = b.clamp(0, FRACTION);
        let rise = b - a;
        let share = (rise * (ONE - (start_x & FRACTION))) >> 12;
        cells.add(start_x >> 12, share);
        cells.add((start_x >> 12) + 1, rise - share);
        return;
    }
    if end_y > start_y {
        if a < 0 {
            if b < 1 {
                return;
            }
            start_x = start_x.wrapping_add(step(-a, edge.dx_dy));
            a = 0;
            if b > ONE {
                end_x = end_x.wrapping_add(step(ONE - b, edge.dx_dy));
                b = ONE;
            }
        } else if b > ONE {
            if a > FRACTION {
                return;
            }
            end_x = end_x.wrapping_add(step(ONE - b, edge.dx_dy));
            b = ONE;
        }
    } else if a > ONE {
        if b > FRACTION {
            return;
        }
        start_x = start_x.wrapping_add(step(ONE - a, edge.dx_dy));
        a = ONE;
        if b < 0 {
            end_x = end_x.wrapping_add(step(-b, edge.dx_dy));
            b = 0;
        }
    } else if b < 0 {
        if a < 1 {
            return;
        }
        end_x = end_x.wrapping_add(step(-b, edge.dx_dy));
        b = 0;
    }
    let (first, last) = (start_x >> 12, end_x >> 12);
    let rise = b - a;
    let run = i64::from((end_x - start_x).abs());
    let (low, high) = (start_x.min(end_x), start_x.max(end_x));
    if first == last {
        #[allow(clippy::cast_possible_truncation, reason = "within a pixel")]
        let share = (((i64::from(end_x.abs_diff(start_x)) - i64::from((high & FRACTION) << 1)
            + 0x2000)
            * i64::from(rise))
            >> 13) as i32;
        let column = (start_x + end_x) >> 13;
        cells.add(column, share);
        cells.add(column + 1, rise - share);
    } else if (first - last).abs() == 1 {
        let column = low >> 12;
        let left = i64::from(ONE - (low & FRACTION));
        let area = left * i64::from(rise);
        #[allow(clippy::cast_possible_truncation, reason = "within two pixels")]
        let near = ((area * left / run) >> 13) as i32;
        let right = i64::from(high & FRACTION);
        #[allow(clippy::cast_possible_truncation, reason = "within two pixels")]
        let far = ((right * i64::from(rise) - area * right / run) >> 13) as i32;
        cells.add(column, near);
        cells.add(column + 1, rise - near - far);
        cells.add(column + 2, far);
    } else {
        let forward = end_x >= start_x;
        let slope = if forward { edge.dy_dx } else { -edge.dy_dx };
        let (left_column, right_column) = if forward {
            (first, last)
        } else {
            (last, first)
        };
        let left = ONE - (low & FRACTION);
        let head = left.wrapping_mul(slope) >> 12;
        let corner = head.wrapping_mul(left) >> 13;
        let mut sum = head + (slope >> 1);
        cells.add(left_column, corner);
        cells.add(left_column + 1, sum - corner);
        for column in left_column + 2..right_column {
            cells.add(column, slope);
            sum += slope;
        }
        let right = ONE - (high & FRACTION);
        let tail = slope - ((right.wrapping_mul(slope) >> 12).wrapping_mul(right) >> 13);
        cells.add(right_column, tail);
        cells.add(right_column + 1, (b - (a + sum)) - tail);
    }
}

/// The coverage CoreGraphics rasterizes for closed `contours`, or none when they enclose
/// less than 31/4096 of a pixel across either way.
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    reason = "mask sides are small and positive"
)]
pub fn coverage(contours: &[Vec<Point>]) -> Option<Coverage> {
    let (edges, bounds) = edges(contours);
    let [left, bottom, right, top] = bounds?;
    if right - left < SMALLEST || top - bottom < SMALLEST {
        return None;
    }
    let (column, row0) = (left >> 12, bottom >> 12);
    let (width, height) = (
        ((right + FRACTION) >> 12) - column,
        ((top + FRACTION) >> 12) - row0,
    );
    let (width, height) = (width as usize, height as usize);
    let mut cells = Cells {
        values: vec![0; width + 2 * Cells::PAD as usize + 4],
        first: column,
    };
    let mut rows = vec![0u8; width * height];
    for index in 0..height {
        let base = (row0 + index as i32) << 12;
        for edge in &edges {
            if edge.high_y <= base || edge.low_y >= base + ONE {
                continue;
            }
            row(&mut cells, edge, base);
        }
        let out = &mut rows[(height - 1 - index) * width..][..width];
        let mut sum = 0i32;
        for (pixel, cell) in out.iter_mut().zip(&mut cells.values[Cells::PAD as usize..]) {
            sum += i32::from(*cell as i16);
            *cell = 0;
            *pixel = (sum.unsigned_abs() >> 4).min(255) as u8;
        }
    }
    Some(Coverage {
        column,
        row: row0,
        width,
        height,
        rows,
    })
}
