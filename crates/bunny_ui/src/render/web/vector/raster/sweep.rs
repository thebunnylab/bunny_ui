use crate::render::web::vector::raster::edges::Edge;
use crate::render::web::vector::raster::{FillRule, Span, SpanSink};

pub(crate) const BAND: usize = 16;
const BLOCK: usize = 16;
const BLOCKS_PER_WORD: usize = 64;

/// Signed-area accumulation over bands of rows. Each edge adds, per cell, the exact area it
/// leaves to its right; a running sum along a row then gives every pixel its winding coverage.
/// Blocks of cells no edge touched are summed without reading them.
#[derive(Debug, Default)]
pub(crate) struct Accumulator {
    cells: Vec<f32>,
    touched: Vec<u64>,
    active: Vec<usize>,
}

/// Cells for the columns the edges reach, from `shift` on; columns right of them hold the
/// row's final sum, so they need no cells.
struct Grid<'a> {
    cells: &'a mut [f32],
    touched: &'a mut [u64],
    width: usize,
    stride: usize,
    words: usize,
    shift: f32,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "edge coordinates are clipped to the grid, whose sides fit f32 exactly"
)]
impl Grid<'_> {
    fn add(&mut self, edge: &Edge, band_top: usize, band_bottom: usize) {
        let top = edge.top.max(band_top as f32);
        let bottom = edge.bottom.min(band_bottom as f32);
        if top >= bottom {
            return;
        }
        let height = edge.bottom - edge.top;
        let (top_x, bottom_x) = (edge.top_x - self.shift, edge.bottom_x - self.shift);
        let run = bottom_x - top_x;
        let (low, high) = (top_x.min(bottom_x), top_x.max(bottom_x));
        let x_at = |y: f32| (top_x + run * ((y - edge.top) / height)).clamp(low, high);
        let mut y = top;
        let mut x = x_at(top);
        for row in top.floor() as usize..bottom.ceil() as usize {
            let next_y = ((row + 1) as f32).min(bottom);
            let next_x = x_at(next_y);
            self.line(row - band_top, x, next_x, (next_y - y) * edge.winding);
            y = next_y;
            x = next_x;
        }
    }

    fn line(&mut self, row: usize, from: f32, to: f32, area: f32) {
        let limit = self.width as f32;
        let (left, right) = (
            from.min(to).clamp(0.0, limit),
            from.max(to).clamp(0.0, limit),
        );
        let first = left as usize;
        let last = right as usize;
        let cells = &mut self.cells[row * self.stride..(row + 1) * self.stride];
        if first == last || right - left < 1e-6 {
            let middle = f32::midpoint(left, right) - first as f32;
            cells[first] += area * (1.0 - middle);
            cells[first + 1] += area * middle;
        } else {
            let slope = area / (right - left);
            for cell in first..=last {
                let low = left.max(cell as f32);
                let high = right.min((cell + 1) as f32);
                if high <= low {
                    continue;
                }
                let part = (high - low) * slope;
                let middle = f32::midpoint(low, high) - cell as f32;
                cells[cell] += part * (1.0 - middle);
                cells[cell + 1] += part * middle;
            }
        }
        let touched = &mut self.touched[row * self.words..(row + 1) * self.words];
        for block in first / BLOCK..=(last + 1) / BLOCK {
            touched[block / BLOCKS_PER_WORD] |= 1 << (block % BLOCKS_PER_WORD);
        }
    }

    fn emit<S: SpanSink>(
        &mut self,
        row: usize,
        y: i32,
        left: i32,
        tail: usize,
        rule: FillRule,
        sink: &mut S,
    ) {
        let cells = &mut self.cells[row * self.stride..(row + 1) * self.stride];
        let touched = &mut self.touched[row * self.words..(row + 1) * self.words];
        let mut runs = Runs {
            sink,
            y,
            left,
            start: 0,
            length: 0,
            coverage: 0,
        };
        let mut sum = 0.0_f32;
        for (word, bits) in touched.iter_mut().enumerate() {
            let flags = std::mem::take(bits);
            let word_start = word * BLOCKS_PER_WORD * BLOCK;
            if flags == 0 {
                let end = (word_start + BLOCKS_PER_WORD * BLOCK).min(self.width);
                runs.push(
                    word_start,
                    end.saturating_sub(word_start),
                    coverage(sum, rule),
                );
                continue;
            }
            for bit in 0..BLOCKS_PER_WORD {
                let start = word_start + bit * BLOCK;
                if start >= self.stride {
                    break;
                }
                if flags & (1 << bit) == 0 {
                    let end = (start + BLOCK).min(self.width);
                    runs.push(start, end.saturating_sub(start), coverage(sum, rule));
                    continue;
                }
                let end = (start + BLOCK).min(self.stride);
                let mut flat = start;
                let mut level = coverage(sum, rule);
                for (index, cell) in (start..end).zip(&mut cells[start..end]) {
                    let cell = std::mem::take(cell);
                    if cell == 0.0 {
                        continue;
                    }
                    runs.push(flat, index.min(self.width).saturating_sub(flat), level);
                    sum += cell;
                    level = coverage(sum, rule);
                    flat = index;
                }
                runs.push(flat, end.min(self.width).saturating_sub(flat), level);
            }
        }
        runs.push(self.width, tail, coverage(sum, rule));
        runs.flush();
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "coverage is clamped to 0..=1 before scaling to a byte"
)]
fn coverage(sum: f32, rule: FillRule) -> u8 {
    let amount = match rule {
        FillRule::NonZero => sum.abs().min(1.0),
        FillRule::EvenOdd => {
            let folded = sum.abs() % 2.0;
            if folded > 1.0 { 2.0 - folded } else { folded }
        }
    };
    (amount * 255.0 + 0.5) as u8
}

/// Merges neighbouring pixels of equal coverage into spans.
struct Runs<'a, S> {
    sink: &'a mut S,
    y: i32,
    left: i32,
    start: usize,
    length: usize,
    coverage: u8,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "run positions are inside the clip, whose sides fit i32"
)]
impl<S: SpanSink> Runs<'_, S> {
    fn push(&mut self, start: usize, length: usize, coverage: u8) {
        if length == 0 {
            return;
        }
        if coverage == self.coverage && start == self.start + self.length {
            self.length += length;
            return;
        }
        self.flush();
        (self.start, self.length, self.coverage) = (start, length, coverage);
    }

    fn flush(&mut self) {
        if self.length > 0 && self.coverage > 0 {
            self.sink.span(Span {
                x: self.left + self.start as i32,
                y: self.y,
                len: self.length as u32,
                coverage: self.coverage,
            });
        }
        self.length = 0;
    }
}

impl Accumulator {
    /// Sweeps `edges`, sorted by their tops, over a grid `width` by `height` whose corner sits at
    /// `origin` on the device.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::cast_precision_loss,
        reason = "rows are clamped to the grid height, which fits i32 and f32 exactly"
    )]
    pub(crate) fn sweep<S: SpanSink>(
        &mut self,
        edges: &[Edge],
        size: (usize, usize),
        origin: (i32, i32),
        rule: FillRule,
        sink: &mut S,
    ) {
        let (width, height) = size;
        let Some(first) = edges.first() else {
            return;
        };
        if width == 0 || height == 0 {
            return;
        }
        let (mut leftmost, mut rightmost, mut lowest) = (f32::INFINITY, 0.0_f32, 0.0_f32);
        for edge in edges {
            leftmost = leftmost.min(edge.top_x).min(edge.bottom_x);
            rightmost = rightmost.max(edge.top_x).max(edge.bottom_x);
            lowest = lowest.max(edge.bottom);
        }
        let start = (leftmost.floor().max(0.0) as usize).min(width);
        let end = ((rightmost.ceil().max(0.0) as usize) + 1).min(width);
        if start >= end {
            return;
        }
        let last_row = (lowest.ceil().max(0.0) as usize).min(height);
        let mut band_top = (first.top.floor().max(0.0) as usize).min(height);
        let band = BAND.min(last_row.saturating_sub(band_top)).max(1);
        let columns = end - start;
        let stride = columns + 2;
        let words = stride.div_ceil(BLOCK).div_ceil(BLOCKS_PER_WORD);
        self.cells.clear();
        self.cells.resize(stride * band, 0.0);
        self.touched.clear();
        self.touched.resize(words * band, 0);
        self.active.clear();
        let Self {
            cells,
            touched,
            active,
        } = self;
        let mut grid = Grid {
            cells,
            touched,
            width: columns,
            stride,
            words,
            shift: start as f32,
        };
        let left = origin.0 + start as i32;
        let tail = width - end;
        let mut next = 0;
        while band_top < last_row {
            let band_bottom = (band_top + band).min(last_row);
            while next < edges.len() && edges[next].top < band_bottom as f32 {
                active.push(next);
                next += 1;
            }
            active.retain(|&index| edges[index].bottom > band_top as f32);
            for &index in active.iter() {
                grid.add(&edges[index], band_top, band_bottom);
            }
            for row in band_top..band_bottom {
                let y = origin.1 + row as i32;
                grid.emit(row - band_top, y, left, tail, rule, sink);
            }
            band_top = band_bottom;
        }
    }
}
