use super::color::SkiaBlit;
use crate::render::web::vector::raster::{IntRect, Span, SpanSink};

/// The final blitter: one coverage byte per device pixel, with the `SkARGB32_Blitter` entry
/// point that wrote it. A pixel Skia blends twice keeps the alpha the two blends leave on a
/// transparent pixel, and the second blend apart for sinks that blend colors.
#[derive(Debug)]
pub(crate) struct Canvas {
    area: IntRect,
    clip: IntRect,
    coverage: Vec<u8>,
    blits: Vec<SkiaBlit>,
    again: Vec<(i32, i32, u8, SkiaBlit)>,
    rewrites: usize,
    clipped: bool,
}

#[allow(
    clippy::cast_sign_loss,
    reason = "offsets are checked against the area first"
)]
impl Canvas {
    pub(crate) fn new(area: IntRect, clip: IntRect) -> Self {
        let area = area.intersect(clip);
        let size = area.width() as usize * area.height() as usize;
        Self {
            area,
            clip,
            coverage: vec![0; size],
            blits: vec![SkiaBlit::Run; size],
            again: Vec::new(),
            rewrites: 0,
            clipped: false,
        }
    }

    /// Blits pass through `SkRectClipBlitter`, which turns `blitAntiH2` into `blitAntiH`.
    pub(crate) const fn clipped(mut self, clipped: bool) -> Self {
        self.clipped = clipped;
        self
    }

    pub(crate) const fn rewrites(&self) -> usize {
        self.rewrites
    }

    fn blend(&mut self, x: i32, y: i32, alpha: u8, blit: SkiaBlit) {
        if alpha == 0 || !self.area.contains(x, y) {
            return;
        }
        let index = (y - self.area.top) as usize * self.area.width() as usize
            + (x - self.area.left) as usize;
        if self.coverage[index] == 0 {
            self.coverage[index] = alpha;
            self.blits[index] = blit;
        } else {
            self.rewrites += 1;
            self.again.push((x, y, alpha, blit));
        }
    }

    /// [`Canvas::blend`] of each of `alphas` along row `y` from column `x` on.
    fn blend_row(&mut self, x: i32, y: i32, alphas: &[u8], blit: SkiaBlit) {
        let width = i32::try_from(alphas.len()).unwrap_or(i32::MAX);
        if y < self.area.top
            || y >= self.area.bottom
            || x < self.area.left
            || x.saturating_add(width) > self.area.right
        {
            for (at, &alpha) in (x..).zip(alphas) {
                self.blend(at, y, alpha, blit);
            }
            return;
        }
        let start = (y - self.area.top) as usize * self.area.width() as usize
            + (x - self.area.left) as usize;
        let coverage = &mut self.coverage[start..start + alphas.len()];
        let blits = &mut self.blits[start..start + alphas.len()];
        for (((value, kept), &alpha), at) in coverage.iter_mut().zip(blits).zip(alphas).zip(x..) {
            if alpha == 0 {
                continue;
            }
            if *value == 0 {
                *value = alpha;
                *kept = blit;
            } else {
                self.rewrites += 1;
                self.again.push((at, y, alpha, blit));
            }
        }
    }

    /// Each pixel's coverage after all its blends, as they leave a transparent pixel.
    fn merged(&self) -> Vec<u8> {
        let mut coverage = self.coverage.clone();
        for &(x, y, alpha, _) in &self.again {
            let index = (y - self.area.top) as usize * self.area.width() as usize
                + (x - self.area.left) as usize;
            let kept = (u32::from(coverage[index]) * (256 - u32::from(alpha))) >> 8;
            coverage[index] = alpha.saturating_add(kept as u8);
        }
        coverage
    }

    pub(crate) fn blit_h(&mut self, x: i32, y: i32, width: i32) {
        if y < self.area.top || y >= self.area.bottom || width <= 0 {
            return;
        }
        let (start, end) = (
            x.max(self.area.left),
            x.saturating_add(width).min(self.area.right),
        );
        if start >= end {
            return;
        }
        let row = (y - self.area.top) as usize * self.area.width() as usize;
        let (from, to) = (
            row + (start - self.area.left) as usize,
            row + (end - self.area.left) as usize,
        );
        let (coverage, blits) = (&mut self.coverage[from..to], &mut self.blits[from..to]);
        if coverage.iter().fold(0, |any, &value| any | value) == 0 {
            coverage.fill(255);
            blits.fill(SkiaBlit::Run);
            return;
        }
        for ((value, blit), at) in coverage.iter_mut().zip(blits.iter_mut()).zip(start..) {
            if *value == 0 {
                *value = 255;
                *blit = SkiaBlit::Run;
            } else {
                self.rewrites += 1;
                self.again.push((at, y, 255, SkiaBlit::Run));
            }
        }
    }

    pub(crate) fn blit_anti_h(&mut self, x: i32, y: i32, alphas: &[u8]) {
        for (i, &alpha) in (0..).zip(alphas) {
            self.blend(x + i, y, alpha, SkiaBlit::Run);
        }
    }

    pub(crate) fn blit_anti_h2(&mut self, x: i32, y: i32, a0: u8, a1: u8) {
        let blit = if self.clipped {
            SkiaBlit::Run
        } else {
            SkiaBlit::Pair
        };
        self.blend(x, y, a0, blit);
        self.blend(x + 1, y, a1, blit);
    }

    pub(crate) fn blit_anti_v2(&mut self, x: i32, y: i32, a0: u8, a1: u8) {
        let blit = if self.clipped {
            SkiaBlit::Run
        } else {
            SkiaBlit::Pair
        };
        self.blend(x, y, a0, blit);
        self.blend(x, y + 1, a1, blit);
    }

    pub(crate) fn blit_v(&mut self, x: i32, y: i32, height: i32, alpha: u8) {
        for i in 0..height {
            self.blend(x, y + i, alpha, SkiaBlit::Run);
        }
    }

    pub(crate) fn blit_rect(&mut self, x: i32, y: i32, width: i32, height: i32) {
        for row in 0..height {
            self.blit_h(x, y + row, width);
        }
    }

    pub(crate) fn blit_anti_rect(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        left: u8,
        right: u8,
    ) {
        if left > 0 {
            self.blit_v(x, y, height, left);
        }
        let mut x = x + 1;
        if width > 0 {
            self.blit_rect(x, y, width, height);
            x += width;
        }
        if right > 0 {
            self.blit_v(x, y, height, right);
        }
    }

    /// `SkBlitter::blitFatAntiRect`: a rect at least three pixels wide, edges snapped like Skia.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia truncates the float coverage"
    )]
    pub(crate) fn blit_fat_anti_rect(&mut self, rect: [f32; 4], bounds: IntRect) {
        let to_alpha = |a: f32| {
            let alpha = (a * 255.0) as u8;
            if alpha > 247 {
                255
            } else if alpha < 8 {
                0
            } else {
                alpha
            }
        };
        let [left, top, right, bottom] = rect;
        if bounds.height() == 0 {
            return;
        }
        let width = bounds.right - bounds.left;
        let partial_l = (bounds.left + 1) as f32 - left;
        let partial_r = right - (bounds.right - 1) as f32;
        let mut partial_t = (bounds.top + 1) as f32 - top;
        let partial_b = bottom - (bounds.bottom - 1) as f32;
        if bounds.height() == 1 {
            partial_t = bottom - top;
        }
        let row = |partial: f32| {
            let mut alphas = vec![to_alpha(partial); width as usize];
            alphas[0] = to_alpha(partial_l * partial);
            alphas[width as usize - 1] = to_alpha(partial_r * partial);
            alphas
        };
        self.blit_anti_h(bounds.left, bounds.top, &row(partial_t));
        if bounds.height() > 2 {
            self.blit_anti_rect(
                bounds.left,
                bounds.top + 1,
                width - 2,
                bounds.bottom - bounds.top - 2,
                to_alpha(partial_l),
                to_alpha(partial_r),
            );
        }
        if bounds.height() > 1 {
            self.blit_anti_h(bounds.left, bounds.bottom - 1, &row(partial_b));
        }
    }

    pub(crate) fn emit<S: SpanSink>(&self, sink: &mut S) {
        if S::BLENDS {
            self.emit_blits(sink);
            return;
        }
        let width = self.area.width() as usize;
        if width == 0 {
            return;
        }
        let merged;
        let coverage = if self.again.is_empty() {
            &self.coverage
        } else {
            merged = self.merged();
            &merged
        };
        for (row, values) in (self.area.top..).zip(coverage.chunks(width)) {
            let mut start = 0;
            while start < width {
                let value = values[start];
                let end = start + 1 + run_length(&values[start + 1..], value);
                if value != 0 {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                    sink.span(Span {
                        x: self.area.left + start as i32,
                        y: row,
                        len: (end - start) as u32,
                        coverage: value,
                    });
                }
                start = end;
            }
        }
    }

    /// Every blit in the order a color blend needs: first writes as runs, then second ones.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    fn emit_blits<S: SpanSink>(&self, sink: &mut S) {
        let width = self.area.width() as usize;
        if width == 0 {
            return;
        }
        let rows = self.coverage.chunks(width).zip(self.blits.chunks(width));
        for (row, (values, blits)) in (self.area.top..).zip(rows) {
            let mut start = 0;
            while start < width {
                let (value, blit) = (values[start], blits[start]);
                let mut end = start + 1 + run_length(&values[start + 1..], value);
                end = end.min(start + 1 + run_length(&blits[start + 1..end], blit));
                if value != 0 {
                    let x = self.area.left + start as i32;
                    let len = (end - start) as u32;
                    sink.blit(
                        Span {
                            x,
                            y: row,
                            len,
                            coverage: value,
                        },
                        blit,
                    );
                }
                start = end;
            }
        }
        for &(x, y, coverage, blit) in &self.again {
            sink.blit(
                Span {
                    x,
                    y,
                    len: 1,
                    coverage,
                },
                blit,
            );
        }
    }

    pub(crate) const fn clip(&self) -> IntRect {
        self.clip
    }
}

/// How many of `values` from the first on equal `value`, sixteen compared at a time.
fn run_length<T: Copy + PartialEq>(values: &[T], value: T) -> usize {
    let (whole, _) = values.as_chunks::<16>();
    let same = whole
        .iter()
        .position(|chunk| *chunk != [value; 16])
        .unwrap_or(whole.len());
    let start = same * 16;
    start
        + values[start..]
            .iter()
            .position(|&next| next != value)
            .unwrap_or(values.len() - start)
}

const fn catch_overflow(alpha: i32) -> u8 {
    (alpha - (alpha >> 8)) as u8
}

fn safely_add(alpha: u8, delta: u8) -> u8 {
    alpha.saturating_add(delta)
}

/// `MaskAdditiveBlitter`: a small mask with one slack byte at either end, as rows wrap in Skia.
#[derive(Debug)]
struct MaskBlitter {
    bounds: IntRect,
    clip: IntRect,
    storage: Vec<u8>,
}

#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "indices are range-checked"
)]
impl MaskBlitter {
    fn index(&self, x: i32, y: i32) -> Option<usize> {
        let width = self.bounds.right - self.bounds.left;
        let offset = 1 + (y - self.bounds.top) * width + (x - self.bounds.left);
        (offset >= 0 && (offset as usize) < self.storage.len()).then_some(offset as usize)
    }

    /// The storage of `len` pixels from `x` on along row `y`, as [`MaskBlitter::index`] finds
    /// each, those past either end of the storage left out.
    fn span(&mut self, x: i32, y: i32, len: i32) -> &mut [u8] {
        let width = i64::from(self.bounds.right - self.bounds.left);
        let offset = 1 + i64::from(y - self.bounds.top) * width + i64::from(x - self.bounds.left);
        let size = self.storage.len() as i64;
        let (from, to) = (offset.clamp(0, size), (offset + i64::from(len.max(0))).clamp(0, size));
        &mut self.storage[from as usize..to.max(from) as usize]
    }

    fn update(&mut self, x: i32, y: i32, op: impl FnOnce(u8) -> u8) {
        if let Some(index) = self.index(x, y) {
            self.storage[index] = op(self.storage[index]);
        }
    }

    fn finish(&self, canvas: &mut Canvas) {
        if self.clip.is_empty() {
            return;
        }
        for y in self.clip.top..self.clip.bottom {
            let (Some(first), Some(last)) = (
                self.index(self.clip.left, y),
                self.index(self.clip.right - 1, y),
            ) else {
                for x in self.clip.left..self.clip.right {
                    if let Some(index) = self.index(x, y) {
                        canvas.blend(x, y, self.storage[index], SkiaBlit::Mask);
                    }
                }
                continue;
            };
            canvas.blend_row(self.clip.left, y, &self.storage[first..=last], SkiaBlit::Mask);
        }
    }
}

/// `RunBasedAdditiveBlitter`, or `SafeRLEAdditiveBlitter` when `safe`.
#[derive(Debug)]
struct RowBlitter {
    left: i32,
    top: i32,
    current: i32,
    alphas: Vec<u8>,
    safe: bool,
}

#[allow(
    clippy::cast_sign_loss,
    reason = "offsets are checked against the row first"
)]
impl RowBlitter {
    fn width(&self) -> i32 {
        i32::try_from(self.alphas.len()).unwrap_or(i32::MAX)
    }

    fn flush(&mut self, canvas: &mut Canvas) {
        if self.current >= self.top {
            for (i, alpha) in (0..).zip(&mut self.alphas) {
                let snapped = if *alpha > 247 {
                    255
                } else if *alpha < 8 {
                    0
                } else {
                    *alpha
                };
                canvas.blend(self.left + i, self.current, snapped, SkiaBlit::Run);
                *alpha = 0;
            }
            self.current = self.top - 1;
        }
    }

    fn check_y(&mut self, y: i32, canvas: &mut Canvas) {
        if y != self.current {
            self.flush(canvas);
            self.current = y;
        }
    }

    fn add(&mut self, x: usize, delta: u8) {
        let alpha = &mut self.alphas[x];
        *alpha = if self.safe {
            safely_add(*alpha, delta)
        } else {
            catch_overflow(i32::from(*alpha) + i32::from(delta))
        };
    }
}

#[derive(Debug)]
enum Additive {
    Mask(MaskBlitter),
    Row(RowBlitter),
}

/// The additive blitter AAA accumulates partial rows into, over the canvas it blits to.
#[derive(Debug)]
pub(crate) struct Blitter {
    pub(crate) canvas: Canvas,
    additive: Additive,
}

impl Blitter {
    pub(crate) fn mask(canvas: Canvas, bounds: IntRect) -> Self {
        let clip = bounds.intersect(canvas.clip());
        let size = bounds.width() as usize * bounds.height() as usize + 2;
        let additive = Additive::Mask(MaskBlitter {
            bounds,
            clip,
            storage: vec![0; size],
        });
        Self { canvas, additive }
    }

    pub(crate) fn rows(canvas: Canvas, bounds: IntRect, safe: bool) -> Self {
        let sect = bounds.intersect(canvas.clip());
        let additive = Additive::Row(RowBlitter {
            left: sect.left,
            top: sect.top,
            current: sect.top - 1,
            alphas: vec![0; sect.width() as usize],
            safe,
        });
        Self { canvas, additive }
    }

    pub(crate) const fn is_mask(&self) -> bool {
        matches!(self.additive, Additive::Mask(_))
    }

    pub(crate) fn finish(mut self) -> Canvas {
        match &mut self.additive {
            Additive::Mask(mask) => mask.finish(&mut self.canvas),
            Additive::Row(row) => row.flush(&mut self.canvas),
        }
        self.canvas
    }

    /// `AdditiveBlitter::blitAntiH(x, y, alpha)`.
    #[allow(clippy::cast_sign_loss, reason = "checked against the row width")]
    pub(crate) fn add_pixel(&mut self, x: i32, y: i32, alpha: u8) {
        match &mut self.additive {
            Additive::Mask(mask) => {
                mask.update(x, y, |old| {
                    catch_overflow(i32::from(old) + i32::from(alpha))
                });
            }
            Additive::Row(row) => {
                row.check_y(y, &mut self.canvas);
                let x = x - row.left;
                if x >= 0 && x < row.width() {
                    row.add(x as usize, alpha);
                }
            }
        }
    }

    /// `AdditiveBlitter::blitAntiH(x, y, width, alpha)`.
    #[allow(clippy::cast_sign_loss, reason = "checked against the row width")]
    pub(crate) fn add_run(&mut self, x: i32, y: i32, width: i32, alpha: u8) {
        match &mut self.additive {
            Additive::Mask(mask) => {
                for old in mask.span(x, y, width) {
                    *old = catch_overflow(i32::from(*old) + i32::from(alpha));
                }
            }
            Additive::Row(row) => {
                row.check_y(y, &mut self.canvas);
                let x = x - row.left;
                if x >= 0 && x + width <= row.width() {
                    for i in 0..width {
                        row.add((x + i) as usize, alpha);
                    }
                }
            }
        }
    }

    /// `AdditiveBlitter::blitAntiH(x, y, antialias[], len)`; never called on the mask.
    #[allow(clippy::cast_sign_loss, reason = "clamped to the row")]
    pub(crate) fn add_alphas(&mut self, x: i32, y: i32, alphas: &[u8]) {
        if let Additive::Row(row) = &mut self.additive {
            row.check_y(y, &mut self.canvas);
            let mut x = x - row.left;
            let mut alphas = alphas;
            if x < 0 {
                alphas = alphas.get(x.unsigned_abs() as usize..).unwrap_or(&[]);
                x = 0;
            }
            let len = alphas.len().min((row.width() - x).max(0) as usize);
            for (i, &alpha) in alphas[..len].iter().enumerate() {
                row.add(x as usize + i, alpha);
            }
        }
    }

    pub(crate) fn flush_if_y_changed(&mut self, y: i32, next_y: i32) {
        if let Additive::Row(row) = &mut self.additive
            && (y >> 16) != (next_y >> 16)
        {
            row.flush(&mut self.canvas);
        }
    }

    pub(crate) fn flush(&mut self) {
        if let Additive::Row(row) = &mut self.additive {
            row.flush(&mut self.canvas);
        }
    }

    /// `getRealBlitter()->blitV`, which the mask takes as a plain store.
    pub(crate) fn real_v(&mut self, x: i32, y: i32, height: i32, alpha: u8) {
        match &mut self.additive {
            Additive::Mask(mask) => {
                if alpha != 0 {
                    for i in 0..height {
                        mask.update(x, y + i, |_| alpha);
                    }
                }
            }
            Additive::Row(_) => self.canvas.blit_v(x, y, height, alpha),
        }
    }

    /// `getRealBlitter()->blitAntiRect`.
    pub(crate) fn real_anti_rect(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        left: u8,
        right: u8,
    ) {
        match &mut self.additive {
            Additive::Mask(_) => {
                self.real_v(x, y, height, left);
                self.real_v(x + 1 + width, y, height, right);
                if let Additive::Mask(mask) = &mut self.additive {
                    for row in 0..height {
                        for i in 0..width {
                            mask.update(x + 1 + i, y + row, |_| 255);
                        }
                    }
                }
            }
            Additive::Row(_) => self.canvas.blit_anti_rect(x, y, width, height, left, right),
        }
    }

    pub(crate) fn mask_set(&mut self, x: i32, y: i32, alpha: u8) {
        if let Additive::Mask(mask) = &mut self.additive {
            mask.update(x, y, |_| alpha);
        }
    }

    /// [`Blitter::mask_add`] of `alpha` to `len` pixels from `x` on.
    pub(crate) fn mask_add_run(&mut self, x: i32, y: i32, len: i32, alpha: u8) {
        if let Additive::Mask(mask) = &mut self.additive {
            for old in mask.span(x, y, len) {
                *old = safely_add(*old, alpha);
            }
        }
    }

    /// [`Blitter::mask_add`] of each of `alphas` from `x` on.
    pub(crate) fn mask_add_alphas(&mut self, x: i32, y: i32, alphas: &[u8]) {
        if let Additive::Mask(mask) = &mut self.additive {
            let len = i32::try_from(alphas.len()).unwrap_or(i32::MAX);
            let width = i64::from(mask.bounds.right - mask.bounds.left);
            let offset =
                1 + i64::from(y - mask.bounds.top) * width + i64::from(x - mask.bounds.left);
            // the alphas that fall before the storage are skipped
            let skip = usize::try_from(-offset).unwrap_or(0).min(alphas.len());
            for (old, &alpha) in mask.span(x, y, len).iter_mut().zip(&alphas[skip..]) {
                *old = safely_add(*old, alpha);
            }
        }
    }

    pub(crate) fn mask_add(&mut self, x: i32, y: i32, alpha: u8) {
        if let Additive::Mask(mask) = &mut self.additive {
            mask.update(x, y, |old| safely_add(old, alpha));
        }
    }
}
