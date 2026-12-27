//! The Gaussian shadow of a rounded box ([`BoxShadow`]): the sum every
//! painter runs. The Metal rect shader mirrors it line by line.
//!
//! A Gaussian over a box splits in two axes, and only a rounded corner ties
//! them together: the shadow is cut in rows, each row's share of the blur
//! taken exactly, its width where the corners leave it.

use std::cell::RefCell;
use std::rc::Rc;

use crate::layout::{BoxShadow, Color, Corners, Point, Rect};

/// How far past its box a blur of `sigma` is drawn.
pub const REACH: f64 = 3.0;
/// The rows a blur is cut in. The shader's `SHADOW_ROWS` is the same number.
const ROWS: u32 = 16;

/// Bytes of shadows the CPU painter keeps drawn.
const KEPT: usize = 16 << 20;

struct Mask {
    cast: Cast,
    size: (usize, usize),
    mask: Rc<[u8]>,
}

thread_local! {
    /// The shadows drawn last, the latest at the end.
    static MASKS: RefCell<Vec<Mask>> = const { RefCell::new(Vec::new()) };
}

/// A [`BoxShadow`] on the device grid: edges `[left, top, right, bottom]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cast {
    pub shape: [f64; 4],
    pub radii: Corners,
    pub sigma: f64,
    pub cut: [f64; 4],
    pub cut_radii: Corners,
    pub inset: bool,
}

impl Cast {
    /// `shadow` drawn from `corner`, `scale` device pixels a point.
    pub fn new(shadow: &BoxShadow, corner: Point, scale: f64) -> Cast {
        let edges = |rect: Rect| {
            let (left, top) = (corner.x + rect.origin.x, corner.y + rect.origin.y);
            [left, top, left + rect.size.width, top + rect.size.height].map(|edge| edge * scale)
        };
        // the element's box lies on whole pixels, as its background does
        let cut = edges(shadow.cut).map(f64::round);
        let shape = edges(shadow.shape);
        let clamp = |radii: Corners, edges: [f64; 4]| {
            (radii * scale).clamped((edges[2] - edges[0]).max(0.0), (edges[3] - edges[1]).max(0.0))
        };
        Cast {
            shape,
            radii: clamp(shadow.radii, shape),
            sigma: (shadow.sigma * scale).max(0.01),
            cut,
            cut_radii: clamp(shadow.cut_radii, cut),
            inset: shadow.inset,
        }
    }

    /// The coverage of every pixel of the box `[left, top, right, bottom]`,
    /// row by row, in bytes, kept while the same shadow is drawn, wherever
    /// it moves by whole pixels: a page that scrolls casts it once.
    pub(crate) fn mask(&self, [left, top, right, bottom]: [i64; 4]) -> Rc<[u8]> {
        let (dx, dy) = (left as f64, top as f64);
        let near = |[x0, y0, x1, y1]: [f64; 4]| [x0 - dx, y0 - dy, x1 - dx, y1 - dy];
        // what is left of a place once the pixels are taken off is noise
        // past a thousandth
        let grid = |edges: [f64; 4]| edges.map(|edge| (edge * 1024.0).round() / 1024.0);
        let cast = Cast { shape: grid(near(self.shape)), cut: grid(near(self.cut)), ..*self };
        let size = ((right - left).max(0) as usize, (bottom - top).max(0) as usize);
        MASKS.with_borrow_mut(|masks| {
            if let Some(at) = masks.iter().position(|kept| kept.size == size && kept.cast == cast) {
                let kept = masks.remove(at);
                let mask = kept.mask.clone();
                masks.push(kept);
                return mask;
            }
            let mask: Rc<[u8]> = cast.drawn(size).into();
            masks.push(Mask { cast, size, mask: mask.clone() });
            let mut bytes: usize = masks.iter().map(|kept| kept.mask.len()).sum();
            while bytes > KEPT && masks.len() > 1 {
                bytes -= masks.remove(0).mask.len();
            }
            mask
        })
    }

    fn drawn(&self, (width, height): (usize, usize)) -> Vec<u8> {
        let mut mask = vec![0; width * height];
        let reach = REACH * self.sigma;
        let corner = [self.radii.top_left, self.radii.top_right, self.radii.bottom_right, self.radii.bottom_left];
        let corner = corner.into_iter().fold(0.0, f64::max);
        let cut_corner = [self.cut_radii.top_left, self.cut_radii.top_right, self.cut_radii.bottom_right, self.cut_radii.bottom_left];
        let cut_corner = cut_corner.into_iter().fold(0.0, f64::max);
        // the columns no side and no corner is felt in all read the same
        let sides = [self.shape[0] + corner + reach, self.cut[0] + cut_corner + 1.0];
        let other = [self.shape[2] - corner - reach, self.cut[2] - cut_corner - 1.0];
        let first = (sides[0].max(sides[1]).ceil().max(0.0) as usize).min(width);
        let last = (other[0].min(other[1]).floor().max(0.0) as usize).min(width);
        for (row, line) in mask.chunks_exact_mut(width.max(1)).enumerate() {
            let y = row as f64 + 0.5;
            let level = |column: usize| (self.coverage(column as f64 + 0.5, y) * 255.0).round() as u8;
            if first + 1 < last {
                (0..first).for_each(|column| line[column] = level(column));
                line[first..last].fill(level(first));
                (last..width).for_each(|column| line[column] = level(column));
            } else {
                (0..width).for_each(|column| line[column] = level(column));
            }
        }
        mask
    }

    /// How much of the shadow's colour lands on the pixel centred at `x`, `y`.
    fn coverage(&self, x: f64, y: f64) -> f64 {
        let own = box_coverage(x, y, self.cut, self.cut_radii);
        if self.inset {
            if own <= 0.0 { 0.0 } else { own * (1.0 - self.blurred(x, y)) }
        } else if own >= 1.0 {
            0.0
        } else {
            (1.0 - own) * self.blurred(x, y)
        }
    }

    fn blurred(&self, x: f64, y: f64) -> f64 {
        let [left, top, right, bottom] = self.shape;
        if right <= left || bottom <= top {
            return 0.0;
        }
        let scale = 1.0 / (self.sigma * std::f64::consts::SQRT_2);
        let within = |from: f64, to: f64, at: f64| 0.5 * (erf((at - from) * scale) - erf((at - to) * scale));
        let reach = REACH * self.sigma;
        let (upper, lower) = (
            self.radii.top_left.max(self.radii.top_right),
            self.radii.bottom_left.max(self.radii.bottom_right),
        );
        if y - reach >= top + upper && y + reach <= bottom - lower || upper + lower <= 0.0 {
            return within(left, right, x) * within(top, bottom, y);
        }
        let (from, to) = ((y - reach).max(top), (y + reach).min(bottom));
        if to <= from {
            return 0.0;
        }
        let row = (to - from) / f64::from(ROWS);
        (0..ROWS)
            .map(|index| {
                let start = row.mul_add(f64::from(index), from);
                let middle = start + row * 0.5;
                let (above, below) = (middle - top, bottom - middle);
                let west = indent(self.radii.top_left, above).max(indent(self.radii.bottom_left, below));
                let east = indent(self.radii.top_right, above).max(indent(self.radii.bottom_right, below));
                within(start, start + row, y) * within(left + west, right - east, x)
            })
            .sum()
    }
}

/// How far a corner of `radius` holds an edge back `depth` into the box.
fn indent(radius: f64, depth: f64) -> f64 {
    if depth >= radius {
        return 0.0;
    }
    let rise = radius - depth;
    radius - (radius * radius - rise * rise).max(0.0).sqrt()
}

/// The error function to 2e-5: Abramowitz and Stegun 7.1.25.
fn erf(x: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.47047 * x.abs());
    let tail = t * (0.348_024_2 + t * (-0.095_879_8 + t * 0.747_855_6)) * (-x * x).exp();
    (1.0 - tail).copysign(x)
}

/// The coverage of a rounded box at a pixel's centre, as every fill ramps it.
fn box_coverage(x: f64, y: f64, [left, top, right, bottom]: [f64; 4], radii: Corners) -> f64 {
    let radius = match (x < (left + right) * 0.5, y < (top + bottom) * 0.5) {
        (true, true) => radii.top_left,
        (false, true) => radii.top_right,
        (false, false) => radii.bottom_right,
        (true, false) => radii.bottom_left,
    };
    let across = (left + radius - x).max(x - (right - radius));
    let down = (top + radius - y).max(y - (bottom - radius));
    let distance = across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0) - radius;
    (0.5 - distance).clamp(0.0, 1.0)
}

/// The halo a tier draws whose shader has no Gaussian: the shape, how far it
/// fades, and its colour. An inset shadow has none.
pub(crate) fn halo(cast: &Cast, color: Color) -> Option<([f64; 4], f64, Color)> {
    (!cast.inset).then_some((cast.shape, 2.0 * cast.sigma, color))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Size;

    fn cast(radius: f64, sigma: f64, inset: bool) -> Cast {
        let rect = Rect { origin: Point { x: 0.0, y: 0.0 }, size: Size { width: 100.0, height: 60.0 } };
        let radii = Corners::all(radius);
        let shadow = BoxShadow { shape: rect, radii, sigma, cut: rect, cut_radii: radii, inset };
        Cast::new(&shadow, Point { x: 50.0, y: 50.0 }, 1.0)
    }

    #[test]
    fn the_edge_of_a_wide_box_is_half_its_shadow() {
        let square = cast(0.0, 4.0, false);
        assert!((square.blurred(50.0, 80.0) - 0.5).abs() < 1e-3);
        assert!((square.blurred(100.0, 80.0) - 1.0).abs() < 1e-3);
        assert!(square.blurred(30.0, 80.0) < 1e-3);
    }

    #[test]
    fn rows_add_up_to_the_split_a_square_box_takes() {
        let square = cast(0.0, 4.0, false);
        // a corner too small to see sends the sum down the rows
        let rows = Cast { radii: Corners::all(1e-9), ..square };
        for (x, y) in [(48.0, 47.0), (52.0, 53.0), (100.0, 108.0), (151.0, 49.0)] {
            assert!((square.blurred(x, y) - rows.blurred(x, y)).abs() < 3e-3, "{x} {y}");
        }
    }

    #[test]
    fn a_shadow_moved_by_whole_pixels_is_drawn_once_and_reads_as_the_sum() {
        let here = cast(12.0, 5.0, false);
        let there = Cast {
            shape: here.shape.map(|edge| edge + 7.0),
            cut: here.cut.map(|edge| edge + 7.0),
            ..here
        };
        let mask = here.mask([30, 30, 170, 130]);
        assert!(Rc::ptr_eq(&mask, &there.mask([37, 37, 177, 137])));
        for (index, level) in mask.iter().enumerate() {
            let (x, y) = (30 + index % 140, 30 + index / 140);
            let sum = here.coverage(x as f64 + 0.5, y as f64 + 0.5) * 255.0;
            assert!((sum - f64::from(*level)).abs() <= 1.0, "{x} {y}: {sum} {level}");
        }
    }

    #[test]
    fn an_outer_shadow_stays_out_of_its_box_and_an_inset_one_in() {
        assert!(cast(8.0, 4.0, false).coverage(100.0, 80.0).abs() < 1e-9);
        assert!(cast(8.0, 4.0, false).coverage(100.0, 111.0) > 0.3);
        assert!(cast(8.0, 4.0, true).coverage(100.0, 111.0).abs() < 1e-9);
        assert!(cast(8.0, 4.0, true).coverage(100.0, 109.0) > 0.3);
    }
}
