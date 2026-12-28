//! CoreGraphics' antialiased glyph rasterizer (`aa_add_edges` and `aa_cache_render`), integer
//! for integer: points in 20.12 fixed point, one signed area delta per cell of a row in a
//! wrapping 16-bit accumulator, and each pixel the prefix sum's magnitude over 16.

use super::winding::Edge as Line;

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

/// The rows of coverage CoreGraphics leaves for the contours (glyph space, y up), with the
/// whole-pixel column and row of their bottom left corner, rows listed top first.
pub struct Coverage {
    pub column: i32,
    pub row: i32,
    pub width: usize,
    pub height: usize,
    pub rows: Vec<u8>,
}

/// The points halving a curve leaves keep their doubles all the way here.
#[allow(
    clippy::cast_possible_truncation,
    reason = "glyph coordinates are a few hundred pixels, well inside 20.12 fixed point"
)]
fn fixed(value: f64) -> i32 {
    value.mul_add(f64::from(ONE), 0.5) as i32
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "CoreGraphics keeps the quotient in 32 bits"
)]
fn quotient(numerator: i64, denominator: i64) -> i32 {
    (numerator / denominator) as i32
}

fn edges(lines: impl Iterator<Item = Line>) -> (Vec<Edge>, Option<[i32; 4]>) {
    let mut edges = Vec::with_capacity(lines.size_hint().0.max(64));
    let mut bounds: Option<[i32; 4]> = None;
    for (from, to) in lines {
        let ((px, py), (x, y)) = ((fixed(from.x), fixed(from.y)), (fixed(to.x), fixed(to.y)));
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
    (edges, bounds)
}

/// One row's accumulator.
struct Cells<'a> {
    values: &'a mut [u16],
    first: i32,
}

impl Cells<'_> {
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

/// The coverage CoreGraphics rasterizes for the closed contours `lines` draw, or none when they enclose
/// less than 31/4096 of a pixel across either way.
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    reason = "mask sides are small and positive"
)]
pub fn coverage(lines: impl Iterator<Item = Line>) -> Option<Coverage> {
    let (edges, bounds) = edges(lines);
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
    let stride = width + 2 * Cells::PAD as usize + 4;
    let mut values = vec![0; stride * height];
    for edge in &edges {
        let (first, last) = ((edge.low_y >> 12) - row0, ((edge.high_y - 1) >> 12) - row0);
        for index in first as usize..=last as usize {
            let mut cells = Cells {
                values: &mut values[index * stride..][..stride],
                first: column,
            };
            row(&mut cells, edge, (row0 + index as i32) << 12);
        }
    }
    let mut rows = Vec::with_capacity(width * height);
    for cells in values.chunks_exact(stride).rev() {
        let mut sum = 0i32;
        rows.extend(cells[Cells::PAD as usize..][..width].iter().map(|&cell| {
            sum += i32::from(cell as i16);
            (sum.unsigned_abs() >> 4).min(255) as u8
        }));
    }
    Some(Coverage {
        column,
        row: row0,
        width,
        height,
        rows,
    })
}
