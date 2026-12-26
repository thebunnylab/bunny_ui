use crate::render::web::draw::area::Area;
use crate::render::web::draw::canvas::{CLEAR_RUN, is_clear};
use crate::render::web::draw::color::Rgba;
use crate::render::web::draw::gauss::Gauss;
use crate::render::web::draw::pixmap::Pixmap;
use crate::render::web::draw::shapes::{box_pass, box_radii};

/// One step of a filter chain, in device pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Filter {
    /// A Gaussian blur of this standard deviation.
    Blur(f64),
    /// The alpha of the input tinted `color`, moved by `offset` whole pixels and blurred by
    /// `sigma`, laid under the input.
    DropShadow {
        offset: (i64, i64),
        sigma: f64,
        color: Rgba,
    },
    /// A color matrix over straight channels in 0..=1, rows of five.
    Matrix([f32; 20]),
}

/// Filters run one after another, and how far past what they filter they read: the sum of
/// their reaches in whole device pixels, plus one.
#[derive(Debug, Clone, PartialEq)]
pub struct Chain {
    pub filters: Vec<Filter>,
    pub margin: i64,
}

/// Pixels a canvas holds, and the surface pixel the first of them shows.
pub(crate) type Held<'a> = (&'a Pixmap, (u32, u32));

/// One eighth-bit step, as Skia's raster pipeline reads a byte: times the reciprocal of 255,
/// which rounds otherwise than dividing by it.
const STEP: f32 = 1.0 / 255.0;

/// Applies a color matrix to one straight color, as Skia's `matrix_4x5` stage chains its fused
/// multiply-adds from the offset out.
fn apply_matrix(matrix: &[f32; 20], color: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|row| {
        let m = &matrix[row * 5..row * 5 + 5];
        color[0]
            .mul_add(
                m[0],
                color[1].mul_add(m[1], color[2].mul_add(m[2], color[3].mul_add(m[3], m[4]))),
            )
            .clamp(0.0, 1.0)
    })
}

/// What a filter reads past the pixels it filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beyond {
    Transparent,
    /// Chrome blurs a backdrop with Skia's mirror tiling: what lies outside the element never
    /// bleeds in.
    Mirrored,
}

/// `at` reflected into `first..=last`, the edge pixel repeated as Skia's mirror tiling does.
fn mirror(at: i64, first: i64, last: i64) -> i64 {
    if last < first {
        return at;
    }
    let span = last - first + 1;
    let offset = (at - first).rem_euclid(2 * span);
    first
        + if offset < span {
            offset
        } else {
            2 * span - 1 - offset
        }
}

/// Premultiplied channels in 0..=1 of a window of a bitmap of premultiplied pixels whose top
/// left corner is `left`, `top` in device pixels.
struct Planes {
    left: i64,
    top: i64,
    width: usize,
    height: usize,
    channels: [Vec<f32>; 4],
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "windows lie within a few blur radii of the bitmap, whose sides fit in u32"
)]
impl Planes {
    /// The window `margin` pixels around `area`; pixels beyond the bitmap read as transparent,
    /// or, for a backdrop, pixels beyond `area` read as their mirror image inside it.
    fn read((bitmap, (ox, oy)): Held<'_>, area: Area, margin: i64, beyond: Beyond) -> Self {
        let (left, top) = (
            area.left.floor() as i64 - margin,
            area.top.floor() as i64 - margin,
        );
        let width = (area.right.ceil() as i64 + margin - left).max(0) as usize;
        let height = (area.bottom.ceil() as i64 + margin - top).max(0) as usize;
        let mut channels: [Vec<f32>; 4] = std::array::from_fn(|_| vec![0.0; width * height]);
        let (fx, fy) = (f64::from(ox), f64::from(oy));
        let (ox, oy) = (i64::from(ox), i64::from(oy));
        let first = (
            area.left.floor().max(fx) as i64,
            area.top.floor().max(fy) as i64,
        );
        let last = (
            (area.right.ceil() as i64).min(ox + i64::from(bitmap.width)) - 1,
            (area.bottom.ceil() as i64).min(oy + i64::from(bitmap.height)) - 1,
        );
        for row in 0..height {
            for column in 0..width {
                let (mut x, mut y) = (left + column as i64, top + row as i64);
                if beyond == Beyond::Mirrored {
                    x = mirror(x, first.0, last.0);
                    y = mirror(y, first.1, last.1);
                }
                if x < ox || y < oy {
                    continue;
                }
                let Some(color) = bitmap.pixel((x - ox) as u32, (y - oy) as u32) else {
                    continue;
                };
                let at = row * width + column;
                for (channel, value) in channels
                    .iter_mut()
                    .zip(crate::render::web::draw::color::bytes(color))
                {
                    channel[at] = f32::from(value) * STEP;
                }
            }
        }
        Self {
            left,
            top,
            width,
            height,
            channels,
        }
    }

    /// Writes the pixels of `area` back.
    fn write(&self, (bitmap, (ox, oy)): (&mut Pixmap, (u32, u32)), area: Area) {
        let (fx, fy) = (f64::from(ox), f64::from(oy));
        let (ox, oy) = (i64::from(ox), i64::from(oy));
        let (x0, y0) = (
            area.left.floor().max(fx) as i64,
            area.top.floor().max(fy) as i64,
        );
        let x1 = (area.right.ceil() as i64).min(ox + i64::from(bitmap.width));
        let y1 = (area.bottom.ceil() as i64).min(oy + i64::from(bitmap.height));
        for y in y0..y1 {
            for x in x0..x1 {
                let (column, row) = (x - self.left, y - self.top);
                if column < 0 || row < 0 || column as usize >= self.width {
                    continue;
                }
                let at = row as usize * self.width + column as usize;
                let Some(&alpha) = self.channels[3].get(at) else {
                    continue;
                };
                let alpha = byte(alpha);
                let channel = |value: f32| byte(value).min(alpha);
                let color = Rgba::new(
                    channel(self.channels[0][at]),
                    channel(self.channels[1][at]),
                    channel(self.channels[2][at]),
                    alpha,
                );
                let index = (y - oy) as usize * bitmap.width as usize + (x - ox) as usize;
                if let Some(target) = bitmap.pixels.get_mut(index) {
                    *target = color;
                }
            }
        }
    }

    fn color(&mut self, matrix: &[f32; 20], keeps_transparent: bool) {
        for at in 0..self.width * self.height {
            let alpha = self.channels[3][at];
            if alpha <= 0.0 && keeps_transparent {
                continue;
            }
            let reciprocal = if alpha > 0.0 { alpha.recip() } else { 0.0 };
            let straight = |value: f32| value * reciprocal;
            let color = [
                straight(self.channels[0][at]),
                straight(self.channels[1][at]),
                straight(self.channels[2][at]),
                alpha,
            ];
            let [r, g, b, a] = apply_matrix(matrix, color);
            self.channels[0][at] = r * a;
            self.channels[1][at] = g * a;
            self.channels[2][at] = b * a;
            self.channels[3][at] = a;
        }
    }

    /// Blurs as Skia's raster blur does, on the eight-bit pixels each filter of a chain hands
    /// the next; a window too wide for its passes falls back to box passes in floats.
    fn blur(&mut self, sigma: f64) {
        if Gauss::is_identity(sigma) {
            return;
        }
        if let Some(gauss) = Gauss::new(sigma) {
            let mut pixels: Vec<[u8; 4]> = (0..self.width * self.height)
                .map(|at| std::array::from_fn(|channel| byte(self.channels[channel][at])))
                .collect();
            gauss.blur(&mut pixels, self.width);
            for (at, pixel) in pixels.iter().enumerate() {
                for (channel, value) in self.channels.iter_mut().zip(pixel) {
                    channel[at] = f32::from(*value) / 255.0;
                }
            }
            return;
        }
        for radius in box_radii(sigma) {
            for channel in &mut self.channels {
                box_pass(channel, self.width, self.height, radius, true);
                box_pass(channel, self.width, self.height, radius, false);
            }
        }
    }

    fn drop_shadow(&mut self, (dx, dy): (i64, i64), sigma: f64, color: Rgba) {
        let tint = f32::from(color.a) / 255.0;
        let ink = [color.r, color.g, color.b].map(|channel| f32::from(channel) / 255.0 * tint);
        let (width, height) = (self.width, self.height);
        let mut shadow = Self {
            channels: std::array::from_fn(|_| vec![0.0; width * height]),
            ..*self
        };
        for row in 0..height {
            for column in 0..width {
                let (from_x, from_y) = (column as i64 - dx, row as i64 - dy);
                if from_x < 0 || from_y < 0 || from_x as usize >= width || from_y as usize >= height
                {
                    continue;
                }
                let alpha = self.channels[3][from_y as usize * width + from_x as usize];
                let at = row * width + column;
                for (channel, value) in ink.iter().enumerate() {
                    shadow.channels[channel][at] = value * alpha;
                }
                shadow.channels[3][at] = tint * alpha;
            }
        }
        shadow.blur(sigma);
        for at in 0..width * height {
            let cover = 1.0 - self.channels[3][at];
            for channel in 0..4 {
                let below = shadow.channels[channel][at];
                self.channels[channel][at] = below.mul_add(cover, self.channels[channel][at]);
            }
        }
    }

    fn run(&mut self, filters: &[Filter]) {
        for filter in filters {
            match *filter {
                Filter::Blur(sigma) => self.blur(sigma),
                Filter::DropShadow {
                    offset,
                    sigma,
                    color,
                } => {
                    self.drop_shadow(offset, sigma, color);
                }
                Filter::Matrix(matrix) => self.color(&matrix, matrix[19] <= 0.0),
            }
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255"
)]
fn byte(value: f32) -> u8 {
    // Skia stores to eight bits rounding halves to even, as the arm64 conversion does
    (value * 255.0).round_ties_even().clamp(0.0, 255.0) as u8
}

/// Runs `filters` over what a layer painted inside `clip`: the bounds of its painted pixels,
/// grown by how far the filters reach.
pub(crate) fn filter_layer((bitmap, origin): (&mut Pixmap, (u32, u32)), clip: Area, chain: &Chain) {
    let Some(painted) = painted_bounds((bitmap, origin), clip) else {
        return;
    };
    let margin = chain.margin;
    #[allow(clippy::cast_precision_loss, reason = "pixel coordinates")]
    let reach = Area {
        left: painted.left - margin as f64,
        top: painted.top - margin as f64,
        right: painted.right + margin as f64,
        bottom: painted.bottom + margin as f64,
    };
    let reach = reach.intersect(clip);
    if blurred((bitmap, origin), (painted, reach), chain, Beyond::Transparent) {
        return;
    }
    let mut planes = Planes::read((bitmap, origin), painted, margin, Beyond::Transparent);
    planes.run(&chain.filters);
    planes.write((bitmap, origin), reach);
}

/// Runs `filters` over what is painted inside `area`, as `backdrop-filter` does: blurs see
/// the area's own pixels mirrored past its edges.
pub(crate) fn filter_backdrop(
    (bitmap, origin): (&mut Pixmap, (u32, u32)),
    area: Area,
    chain: &Chain,
) {
    if area.is_empty() || bitmap.width == 0 || bitmap.height == 0 {
        return;
    }
    if blurred((bitmap, origin), (area, area), chain, Beyond::Mirrored) {
        return;
    }
    let mut planes = Planes::read((bitmap, origin), area, chain.margin, Beyond::Mirrored);
    planes.run(&chain.filters);
    planes.write((bitmap, origin), area);
}

/// Blurs `area` into `reach` as the planes do when `filters` do no more than blur, without parting the
/// channels: the raster blur takes and leaves bytes. Whether it did.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "windows lie within a few blur radii of the bitmap, whose sides fit in u32"
)]
fn blurred(
    (bitmap, (ox, oy)): (&mut Pixmap, (u32, u32)),
    (area, reach): (Area, Area),
    chain: &Chain,
    beyond: Beyond,
) -> bool {
    let mut passes = Vec::with_capacity(chain.filters.len());
    for filter in &chain.filters {
        let Filter::Blur(sigma) = *filter else {
            return false;
        };
        if Gauss::is_identity(sigma) {
            continue;
        }
        let Some(gauss) = Gauss::new(sigma) else {
            return false;
        };
        passes.push(gauss);
    }
    let (ox, oy) = (i64::from(ox), i64::from(oy));
    let (floor_x, floor_y) = (area.left.floor() as i64, area.top.floor() as i64);
    let (ceil_x, ceil_y) = (area.right.ceil() as i64, area.bottom.ceil() as i64);
    let (x0, y0) = (floor_x.max(ox), floor_y.max(oy));
    let x1 = ceil_x.min(ox + i64::from(bitmap.width));
    let y1 = ceil_y.min(oy + i64::from(bitmap.height));
    if x0 >= x1 || y0 >= y1 {
        return false;
    }
    let (left, top) = (floor_x - chain.margin, floor_y - chain.margin);
    let width = (ceil_x + chain.margin - left).max(0) as usize;
    let height = (ceil_y + chain.margin - top).max(0) as usize;
    // where each column and row of the window lies in the bitmap, if it does
    let place = |at: i64, (first, last): (i64, i64), (from, side): (i64, u32)| {
        let at = if beyond == Beyond::Mirrored { mirror(at, first, last) } else { at };
        u32::try_from(at - from).ok().filter(|at| *at < side).map(|at| at as usize)
    };
    let columns: Vec<Option<usize>> = (left..left + width as i64)
        .map(|x| place(x, (x0, x1 - 1), (ox, bitmap.width)))
        .collect();
    let stride = bitmap.width as usize;
    let mut pixels = vec![[0_u8; 4]; width * height];
    for (y, line) in (top..).zip(pixels.chunks_exact_mut(width)) {
        let Some(row) = place(y, (y0, y1 - 1), (oy, bitmap.height)) else {
            continue;
        };
        let row = &bitmap.pixels[row * stride..(row + 1) * stride];
        for (pixel, column) in line.iter_mut().zip(&columns) {
            if let Some(column) = column {
                *pixel = crate::render::web::draw::color::bytes(row[*column]);
            }
        }
    }
    for gauss in passes {
        gauss.blur(&mut pixels, width);
    }
    let (x0, y0) = ((reach.left.floor() as i64).max(ox), (reach.top.floor() as i64).max(oy));
    let x1 = (reach.right.ceil() as i64).min(ox + i64::from(bitmap.width));
    let y1 = (reach.bottom.ceil() as i64).min(oy + i64::from(bitmap.height));
    let (x0, x1) = (x0.max(left), x1.min(left + width as i64));
    let (y0, y1) = (y0.max(top), y1.min(top + height as i64));
    for y in y0..y1 {
        if x0 >= x1 {
            break;
        }
        let from = (y - top) as usize * width + (x0 - left) as usize;
        let to = (y - oy) as usize * stride + (x0 - ox) as usize;
        let many = (x1 - x0) as usize;
        for (target, [r, g, b, a]) in
            bitmap.pixels[to..to + many].iter_mut().zip(&pixels[from..from + many])
        {
            *target = Rgba::new((*r).min(*a), (*g).min(*a), (*b).min(*a), *a);
        }
    }
    true
}

/// Share the mirror boundary and write-back rules with the software filter.
pub(super) fn blur_backdrop(
    (bitmap, origin): (&mut Pixmap, (u32, u32)),
    area: Area,
    margin: i64,
    blur: impl FnOnce(Pixmap) -> Option<Pixmap>,
) -> Option<()> {
    if area.is_empty() {
        return Some(());
    }
    let mut planes = Planes::read((bitmap, origin), area, margin, Beyond::Mirrored);
    let pixels = (0..planes.width * planes.height)
        .map(|i| super::color::pixel(std::array::from_fn(|c| byte(planes.channels[c][i]))))
        .collect();
    let output = blur(Pixmap {
        width: u32::try_from(planes.width).ok()?,
        height: u32::try_from(planes.height).ok()?,
        pixels,
    })?;
    if output.pixels.len() != planes.width * planes.height {
        return None;
    }
    for (i, p) in output.pixels.into_iter().enumerate() {
        for (channel, v) in planes.channels.iter_mut().zip(super::color::bytes(p)) {
            channel[i] = f32::from(v) * STEP;
        }
    }
    planes.write((bitmap, origin), area);
    Some(())
}

/// The first pixel of `row` with alpha, skipping clear runs a vector at a time.
fn first_inked(row: &[Rgba]) -> Option<usize> {
    let run = row.chunks(CLEAR_RUN).position(|pixels| !is_clear(pixels))?;
    let start = run * CLEAR_RUN;
    row[start..]
        .iter()
        .position(|pixel| pixel.a > 0)
        .map(|at| start + at)
}

/// The last pixel of `row` with alpha, skipping clear runs a vector at a time.
fn last_inked(row: &[Rgba]) -> Option<usize> {
    let (runs, tail) = row.as_chunks::<CLEAR_RUN>();
    let body = runs.len() * CLEAR_RUN;
    if let Some(at) = tail.iter().rposition(|pixel| pixel.a > 0) {
        return Some(body + at);
    }
    let run = runs.iter().rposition(|pixels| !is_clear(pixels))?;
    runs[run]
        .iter()
        .rposition(|pixel| pixel.a > 0)
        .map(|at| run * CLEAR_RUN + at)
}

/// The bounds, in the surface's pixels, of the pixels with alpha that `bitmap` (the surface from
/// `origin` on) holds inside `clip`.
pub(crate) fn painted_bounds((bitmap, (ox, oy)): Held<'_>, clip: Area) -> Option<Area> {
    let width = bitmap.width as usize;
    let (x0, y0) = (
        clip.left.floor().max(f64::from(ox)),
        clip.top.floor().max(f64::from(oy)),
    );
    let x1 = clip.right.ceil().min(f64::from(ox + bitmap.width));
    let y1 = clip.bottom.ceil().min(f64::from(oy + bitmap.height));
    let mut found: Option<(usize, usize, usize, usize)> = None;
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "within the bitmap"
    )]
    let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    for y in y0..y1 {
        let (ox, oy) = (ox as usize, oy as usize);
        let at = (y - oy) * width;
        let row = &bitmap.pixels[at + x0 - ox..at + x1.max(x0) - ox];
        let Some(first) = first_inked(row) else {
            continue;
        };
        let last = last_inked(row).unwrap_or(first);
        let (left, right) = (x0 + first, x0 + last + 1);
        found = Some(match found {
            None => (left, y, right, y + 1),
            Some((l, t, r, _)) => (l.min(left), t, r.max(right), y + 1),
        });
    }
    #[allow(clippy::cast_precision_loss, reason = "pixel coordinates")]
    found.map(|(left, top, right, bottom)| Area {
        left: left as f64,
        top: top as f64,
        right: right as f64,
        bottom: bottom as f64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgba = Rgba::opaque(255, 0, 0);

    fn chain(filters: &[Filter], margin: i64) -> Chain {
        Chain {
            filters: filters.to_vec(),
            margin,
        }
    }

    fn diagonal(scale: f32, offset: f32) -> Filter {
        let mut matrix = [0.0; 20];
        for row in 0..3 {
            matrix[row * 6] = scale;
            matrix[row * 5 + 4] = offset;
        }
        matrix[18] = 1.0;
        Filter::Matrix(matrix)
    }

    fn grayscale() -> Filter {
        let mut matrix = [0.0; 20];
        for row in 0..3 {
            matrix[row * 5..row * 5 + 3].copy_from_slice(&[0.2126, 0.7152, 0.0722]);
        }
        matrix[18] = 1.0;
        Filter::Matrix(matrix)
    }

    fn square(size: u32, color: Rgba, inset: u32) -> Pixmap {
        let mut bitmap = Pixmap::new(size, size);
        for y in inset..size - inset {
            for x in inset..size - inset {
                bitmap.blend(x, y, color, 1.0);
            }
        }
        bitmap
    }

    fn whole(size: u32) -> Area {
        Area {
            left: 0.0,
            top: 0.0,
            right: f64::from(size),
            bottom: f64::from(size),
        }
    }

    #[test]
    fn inked_ends_of_a_row_are_found_past_clear_runs() {
        for length in [0, 1, 15, 16, 17, 40, 64, 70] {
            for first in 0..length {
                for last in first..length.min(first + 20) {
                    let mut row = vec![Rgba::TRANSPARENT; length];
                    row[first] = RED;
                    row[last] = RED;
                    assert_eq!(first_inked(&row), Some(first), "{length} {first}");
                    assert_eq!(last_inked(&row), Some(last), "{length} {last}");
                }
            }
            let clear = vec![Rgba::new(9, 9, 9, 0); length];
            assert_eq!((first_inked(&clear), last_inked(&clear)), (None, None));
        }
    }

    #[test]
    fn grayscale_and_invert_change_only_painted_pixels() {
        let mut bitmap = square(8, RED, 2);
        filter_layer((&mut bitmap, (0, 0)), whole(8), &chain(&[grayscale()], 1));
        assert_eq!(bitmap.pixel(4, 4), Some(Rgba::opaque(54, 54, 54)));
        assert_eq!(bitmap.pixel(0, 0), Some(Rgba::TRANSPARENT));
        filter_layer(
            (&mut bitmap, (0, 0)),
            whole(8),
            &chain(&[diagonal(0.0, 0.5)], 1),
        );
        assert_eq!(bitmap.pixel(4, 4), Some(Rgba::opaque(128, 128, 128)));
    }

    #[test]
    fn a_color_matrix_rounds_as_skia_reads_and_stores_bytes() {
        // 5 / 255 * 0.9 * 255 is 4.5 to the last bit when the byte is read times the
        // reciprocal of 255: Skia stores that half to the even 4, where 25 stores 22.5 as 22
        for (byte, dimmed) in [(5, 4), (25, 22), (200, 180), (255, 230)] {
            let mut bitmap = square(4, Rgba::opaque(byte, byte, byte), 0);
            filter_layer((&mut bitmap, (0, 0)), whole(4), &chain(&[diagonal(0.9, 0.0)], 1));
            assert_eq!(bitmap.pixel(1, 1), Some(Rgba::opaque(dimmed, dimmed, dimmed)), "{byte}");
        }
    }

    #[test]
    fn blur_spreads_beyond_the_painted_pixels() {
        let mut bitmap = square(20, RED, 4);
        filter_layer(
            (&mut bitmap, (0, 0)),
            whole(20),
            &chain(&[Filter::Blur(2.0)], 7),
        );
        let center = bitmap.pixel(10, 10).map_or_default(|pixel| pixel.a);
        let edge = bitmap.pixel(4, 10).map_or_default(|pixel| pixel.a);
        let spill = bitmap.pixel(2, 10).map_or_default(|pixel| pixel.a);
        assert!(center > 250, "{center}");
        assert!(edge < 200, "{edge}");
        assert!(spill > 0, "{spill}");
        assert_eq!(bitmap.pixel(10, 10).map(|pixel| pixel.r), Some(255));
    }

    #[test]
    fn a_drop_shadow_lands_under_the_moved_alpha() {
        let mut bitmap = square(20, RED, 8);
        let shadow = Filter::DropShadow {
            offset: (4, 0),
            sigma: 0.0,
            color: Rgba::BLACK,
        };
        filter_layer((&mut bitmap, (0, 0)), whole(20), &chain(&[shadow], 5));
        assert_eq!(bitmap.pixel(10, 10), Some(RED));
        assert_eq!(bitmap.pixel(13, 10), Some(Rgba::BLACK));
        assert_eq!(bitmap.pixel(16, 10), Some(Rgba::TRANSPARENT));
    }

    #[test]
    fn a_backdrop_reads_around_its_area_and_writes_inside_it() {
        let mut bitmap = square(10, RED, 0);
        let area = Area {
            left: 2.0,
            top: 2.0,
            right: 6.0,
            bottom: 6.0,
        };
        filter_backdrop(
            (&mut bitmap, (0, 0)),
            area,
            &chain(&[diagonal(0.5, 0.0)], 1),
        );
        assert_eq!(bitmap.pixel(3, 3), Some(Rgba::opaque(128, 0, 0)));
        assert_eq!(bitmap.pixel(7, 7), Some(RED));
    }

    #[test]
    fn a_blur_of_bytes_is_the_one_the_planes_draw() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |most: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % most
        };
        let mut taken = 0;
        for round in 0..300 {
            let (width, height) = (1 + next(40) as u32, 1 + next(40) as u32);
            let pixels = (0..width * height)
                .map(|_| {
                    let a = [0, 255, next(256) as u8][next(3) as usize];
                    let mut channel = || next(u64::from(a) + 1) as u8;
                    Rgba::new(channel(), channel(), channel(), a)
                })
                .collect();
            let bitmap = Pixmap { width, height, pixels };
            let origin = (next(9) as u32, next(9) as u32);
            let mut edge = |most: u64| next(most * 4) as f64 / 4.0;
            let (left, top) = (edge(40), edge(40));
            let area = Area { left, top, right: left + 0.25 + edge(40), bottom: top + 0.25 + edge(40) };
            let sigmas = [[0.4, 1.0, 2.5, 6.0][next(4) as usize], 1.5];
            let filters = sigmas[..1 + next(2) as usize].iter().map(|s| Filter::Blur(*s)).collect();
            let chain = Chain { filters, margin: 1 + next(20) as i64 };
            let grown = Area {
                left: left - next(5) as f64,
                top: top - next(5) as f64,
                right: area.right + next(5) as f64,
                bottom: area.bottom + next(5) as f64,
            };
            for (reach, beyond) in [(area, Beyond::Mirrored), (grown, Beyond::Transparent)] {
                let (mut bytes, mut planed) = (bitmap.clone(), bitmap.clone());
                if !blurred((&mut bytes, origin), (area, reach), &chain, beyond) {
                    continue;
                }
                taken += 1;
                let mut planes = Planes::read((&planed, origin), area, chain.margin, beyond);
                planes.run(&chain.filters);
                planes.write((&mut planed, origin), reach);
                assert!(bytes.pixels == planed.pixels, "round {round} {beyond:?}");
            }
        }
        assert!(taken > 150, "{taken}");
    }
}
