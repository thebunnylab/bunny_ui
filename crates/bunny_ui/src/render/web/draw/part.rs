//! The texels of a picture one raster tile reads, so that a tile is drawn from a piece of a
//! picture kept elsewhere (as planes, or rows) without the whole of it ever made pixels.

use std::sync::Arc;

use crate::render::web::draw::area::Area;
use crate::render::web::draw::pixmap::Pixmap;
use crate::render::web::draw::resample::cut_from_whole;

/// How far past the texels a draw maps to a sample may still read: the far tap, and what a
/// row of steps in fixed point drifts.
const APRON: f64 = 2.0;

/// Some of the texels of a picture at the mipmap level it is drawn from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The sides of the picture the level was made from.
    pub source: (u32, u32),
    /// The level, and its sides.
    pub level: u32,
    pub size: (u32, u32),
    /// Where the texels held start in the level.
    pub corner: (u32, u32),
    pub pixels: Arc<Pixmap>,
}

impl Part {
    /// The texels `[left, top, right, bottom]` of a level of `size` texels that drawing it over
    /// `area` reads where it shows inside `clip`: `None` where it shows none.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to the level's sides"
    )]
    pub fn read(size: (u32, u32), area: Area, clip: Area) -> Option<[u32; 4]> {
        let target = area.intersect(clip);
        if target.is_empty() || size.0 == 0 || size.1 == 0 {
            return None;
        }
        let axis = |(start, end): (f64, f64), (from, to): (f64, f64), side: u32| {
            let ratio = f64::from(side) / (end - start);
            let last = f64::from(side - 1);
            let first = ((from.floor() - start) * ratio - APRON).floor().clamp(0.0, last);
            let past = ((to.ceil() - start) * ratio + APRON).ceil().clamp(first + 1.0, last + 1.0);
            (first as u32, past as u32)
        };
        let (left, right) = axis((area.left, area.right), (target.left, target.right), size.0);
        let (top, bottom) = axis((area.top, area.bottom), (target.top, target.bottom), size.1);
        Some([left, top, right, bottom])
    }

    /// The texels that drawing the texels `source` of a picture of `size` over `area` reads where
    /// it shows inside `clip`, as [`Part::read`] of a whole one. `None` as well where they are read
    /// from a smaller level, which only the whole picture gives ([`Part::cuts`]).
    #[must_use]
    pub fn read_cut(
        size: (u32, u32),
        source: [f32; 4],
        area: Area,
        clip: Area,
    ) -> Option<[u32; 4]> {
        if !Self::cuts(size, source, area) {
            return None;
        }
        // the whole picture placed so that `source` lies on `area`
        let [left, top, right, bottom] = source.map(f64::from);
        let axis = |start: f64, end: f64, (from, to): (f64, f64), side: u32| {
            let ratio = (end - start) / (to - from);
            (start - from * ratio, start + (f64::from(side) - from) * ratio)
        };
        let across = axis(area.left, area.right, (left, right), size.0);
        let down = axis(area.top, area.bottom, (top, bottom), size.1);
        let whole = Area {
            left: across.0,
            top: down.0,
            right: across.1,
            bottom: down.1,
        };
        Self::read(size, whole, area.intersect(clip))
    }

    /// Whether drawing the texels `source` of a picture of `size` over `area` reads them at the
    /// picture's own size, so that a part of it draws them.
    #[must_use]
    pub fn cuts(size: (u32, u32), source: [f32; 4], area: Area) -> bool {
        cut_from_whole(size, source, area)
    }

    /// Whether the texels lie in the level, laid out as their sides say.
    #[must_use]
    pub fn sound(&self) -> bool {
        let (width, height) = (self.pixels.width, self.pixels.height);
        width > 0
            && height > 0
            && self.corner.0.checked_add(width).is_some_and(|right| right <= self.size.0)
            && self.corner.1.checked_add(height).is_some_and(|bottom| bottom <= self.size.1)
            && self.pixels.pixels.len() == width as usize * height as usize
    }
}
