use crate::render::web::vector::skia::ChromeTiles;

/// Skia's ordered dither, which Chrome turns on for every gradient.
///
/// An 8×8 matrix laid over the device pixels of the raster tile a pixel is drawn in nudges
/// each color by less than half a step of 8 bits before it is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dither {
    origin: (i32, i32),
    columns: ChromeTiles,
    rows: ChromeTiles,
}

impl Dither {
    /// A dither for a pixmap whose top left pixel is `origin` in the layer Chrome tiles.
    pub const fn at(origin: (i32, i32)) -> Self {
        Self {
            origin,
            columns: ChromeTiles::SOFTWARE,
            rows: ChromeTiles::SOFTWARE,
        }
    }

    /// The dither in a layer Chrome cuts into `tiles` by default.
    #[must_use]
    pub const fn on(self, tiles: ChromeTiles) -> Self {
        Self {
            columns: tiles,
            rows: tiles,
            ..self
        }
    }

    /// Where the pixmap's top left pixel lies in the layer Chrome tiles.
    #[must_use]
    pub const fn origin(self) -> (i32, i32) {
        self.origin
    }

    /// The dither in a composited layer `width` by `height` pixels: `cc` stretches the tiles
    /// of a narrow or short layer along it, and rasters a small one in a single tile. The
    /// tiles so far are the default ones it fits.
    #[must_use]
    pub fn in_layer(self, width: f64, height: f64) -> Self {
        let (columns, rows) = self.columns.in_layer(width, height);
        Self {
            columns,
            rows,
            ..self
        }
    }

    /// The dither of a pixmap whose top left pixel is `left`, `top` in this one's.
    #[must_use]
    pub const fn moved(self, left: i32, top: i32) -> Self {
        Self {
            origin: (
                self.origin.0.saturating_add(left),
                self.origin.1.saturating_add(top),
            ),
            ..self
        }
    }

    /// The nudge for the pixmap pixel `x`, `y`, in steps of 8 bits: within ±63/128.
    #[allow(
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "Skia reads tile coordinates as unsigned bits; the matrix entry is below 64"
    )]
    pub(crate) fn nudge(self, x: i32, y: i32) -> f32 {
        let x = self.columns.local(self.origin.0.saturating_add(x)) as u32;
        let y = self.rows.local(self.origin.1.saturating_add(y)) as u32 ^ x;
        let entry = ((y & 1) << 5)
            | ((x & 1) << 4)
            | ((y & 2) << 2)
            | ((x & 2) << 1)
            | ((y & 4) >> 1)
            | ((x & 4) >> 2);
        (entry as f32).mul_add(2.0 / 128.0, -63.0 / 128.0)
    }

    /// [`Dither::nudge`] of the pixmap pixels `x`, `x + 1`, ... of row `y`, one per `out` slot.
    #[allow(
        clippy::cast_sign_loss,
        reason = "Skia reads tile coordinates as unsigned bits"
    )]
    pub(crate) fn nudges(self, x: i32, y: i32, out: &mut [f32]) {
        let start = self.origin.0.saturating_add(x);
        let len = i32::try_from(out.len()).unwrap_or(i32::MAX);
        if start.checked_add(len).is_none() {
            for (offset, slot) in (0..).zip(out.iter_mut()) {
                *slot = self.nudge(x.saturating_add(offset), y);
            }
            return;
        }
        let row = &NUDGES[(self.rows.local(self.origin.1.saturating_add(y)) as u32 & 7) as usize];
        let (mut v, mut local, mut end) =
            (start, self.columns.local(start), self.columns.end(start));
        for slot in out {
            if v == end {
                local = self.columns.local(v);
                end = self.columns.end(v);
            }
            *slot = row[(local as u32 & 7) as usize];
            v += 1;
            local += 1;
        }
    }
}

/// [`Dither::nudge`] by the low three bits of the tile row and column.
#[allow(clippy::cast_precision_loss, reason = "the matrix entry is below 64")]
const NUDGES: [[f32; 8]; 8] = {
    let mut table = [[0.0; 8]; 8];
    let mut row = 0;
    while row < 8 {
        let mut column = 0;
        while column < 8 {
            let (x, y) = (column as u32, row as u32 ^ column as u32);
            let entry = ((y & 1) << 5)
                | ((x & 1) << 4)
                | ((y & 2) << 2)
                | ((x & 2) << 1)
                | ((y & 4) >> 1)
                | ((x & 4) >> 2);
            table[row][column] = entry as f32 * (2.0 / 128.0) - 63.0 / 128.0;
            column += 1;
        }
        row += 1;
    }
    table
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudges_follow_the_eight_by_eight_matrix() {
        let dither = Dither::at((0, 0));
        assert_eq!(dither.nudge(0, 0), -63.0 / 128.0);
        assert_eq!(dither.nudge(1, 1), -63.0 / 128.0 + 16.0 * 2.0 / 128.0);
        assert_eq!(dither.nudge(0, 1), -63.0 / 128.0 + 32.0 * 2.0 / 128.0);
        assert_eq!(dither.nudge(8, 8), dither.nudge(0, 0));
    }

    #[test]
    fn a_small_layer_rasters_in_one_tile() {
        let dither = Dither::at((0, 0)).in_layer(208.0, 477.0);
        assert_eq!(dither.nudge(0, 460), Dither::at((0, 0)).nudge(0, 460 % 8));
        let wide = Dither::at((0, 0)).in_layer(1280.0, 477.0);
        assert_eq!(wide.nudge(0, 460), Dither::at((0, 0)).nudge(0, 460));
    }

    #[test]
    fn rows_of_nudges_match_each_pixel_alone() {
        let layers = [(0, 0), (250, 3), (-37, -5), (1000, 700)];
        for origin in layers {
            for dither in [
                Dither::at(origin),
                Dither::at(origin).in_layer(208.0, 477.0),
                Dither::at(origin).in_layer(1280.0, 300.0),
            ] {
                for y in [-3, 0, 5, 253, 254, 255, 600] {
                    let mut row = vec![9.0; 900];
                    dither.nudges(-20, y, &mut row);
                    for (x, nudge) in (-20..).zip(&row) {
                        assert_eq!(
                            nudge.to_bits(),
                            dither.nudge(x, y).to_bits(),
                            "{origin:?} {x} {y}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn each_tile_restarts_the_matrix() {
        let dither = Dither::at((250, 0));
        assert_eq!(
            dither.nudge(4, 0),
            Dither::at((0, 0)).nudge(254, 0),
            "x 254 is tile 0's"
        );
        assert_eq!(
            dither.nudge(5, 0),
            Dither::at((0, 0)).nudge(1, 0),
            "x 255 is tile 1's"
        );
    }
}
