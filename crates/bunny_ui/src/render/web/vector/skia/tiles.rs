use crate::render::web::vector::raster::IntRect;

/// Chrome's software raster tiles: squares of `size` pixels overlapping by `border` pixels.
///
/// Each tile is drawn in its own coordinates and clipped to itself. A shape that
/// crosses a tile edge is cut there, so its edges come out as Skia's edge clipper leaves them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromeTiles {
    size: i32,
    border: i32,
}

/// One raster tile under a shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromeTile {
    /// Where tile space starts in layer space: draw with this subtracted.
    pub origin: (i32, i32),
    /// The tile's raster clip, in tile space.
    pub clip: IntRect,
    /// The layer pixels this tile shows; its border pixels belong to its neighbours.
    pub owned: IntRect,
}

impl Default for ChromeTiles {
    fn default() -> Self {
        Self::SOFTWARE
    }
}

/// The side of a layer `cc` rasters whole in one tile on the CPU.
const UNTILED: i32 = 512;
/// What `cc` rounds the side of a tile it fits to a small layer up to.
const ROUND_UP: i32 = 64;

impl ChromeTiles {
    /// `cc`'s default tile for software raster: 256 pixels with a one-pixel border.
    pub const SOFTWARE: Self = Self {
        size: 256,
        border: 1,
    };

    /// Its default tile on a display of two device pixels a CSS pixel or more.
    pub const DENSE: Self = Self {
        size: 512,
        border: 1,
    };

    /// The default tile for software raster on a display of `scale` device pixels a CSS pixel.
    #[must_use]
    pub const fn on_display(scale: f64) -> Self {
        if scale >= 2.0 {
            Self::DENSE
        } else {
            Self::SOFTWARE
        }
    }

    pub const fn new(size: i32, border: i32) -> Self {
        Self { size, border }
    }

    const fn inner(self) -> i32 {
        self.size - 2 * self.border
    }

    const fn index(self, v: i32) -> i32 {
        if v < self.border {
            0
        } else {
            (v - self.border) / self.inner()
        }
    }

    /// Where the layer pixel `v` (a column or a row) falls in the tile that owns it.
    pub const fn local(self, v: i32) -> i32 {
        v - self.index(v) * self.inner()
    }

    /// The first layer pixel past the ones the tile that owns `v` owns, or the largest pixel
    /// when the tile runs past it.
    pub const fn end(self, v: i32) -> i32 {
        (self.index(v) + 1)
            .saturating_mul(self.inner())
            .saturating_add(self.border)
    }

    /// Where the tile that owns layer pixel `v` starts: what it is drawn from.
    pub const fn origin(self, v: i32) -> i32 {
        v - self.local(v)
    }

    /// Whether layer pixel `v` is the first one a tile after the first owns.
    pub const fn starts(self, v: i32) -> bool {
        self.index(v) > 0 && self.local(v) == self.border
    }

    /// The tiles `cc` rasters a composited layer `width` by `height` pixels in, across and
    /// down, where these are its default: it stretches the tiles of a narrow or short layer
    /// along it, rounded up to 64 pixels, and rasters a layer under 512 pixels both ways in one
    /// tile.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "layer sides are clamped first"
    )]
    pub fn in_layer(self, width: f64, height: f64) -> (Self, Self) {
        let side = |value: f64| value.ceil().clamp(0.0, f64::from(i32::MAX)) as i32;
        let (width, height) = (side(width), side(height));
        let (mut wide, mut tall) = (self.size, self.size);
        if width < wide {
            tall = UNTILED;
        }
        if height < tall {
            wide = UNTILED;
        }
        if width < UNTILED && height < UNTILED {
            (wide, tall) = (UNTILED, UNTILED);
        }
        let fit = |content: i32, most: i32| {
            if content < most {
                let rounded = content.saturating_add(ROUND_UP - 1) / ROUND_UP * ROUND_UP;
                rounded.min(most)
            } else {
                most
            }
        };
        (
            Self::new(fit(width, wide), self.border),
            Self::new(fit(height, tall), self.border),
        )
    }

    /// The tiles of a layer `layer` big that `bounds` (layer pixels) touches, top to bottom.
    pub fn covering(self, bounds: IntRect, layer: IntRect) -> impl Iterator<Item = ChromeTile> {
        LayerTiles {
            layer,
            columns: self,
            rows: self,
        }
        .covering(bounds)
    }

    /// The layer pixels the tiles `bounds` touches draw, borders and all: a canvas this large
    /// cuts no tile under `bounds` short.
    pub fn hull(self, bounds: IntRect, layer: IntRect) -> IntRect {
        self.covering(bounds, layer)
            .fold(IntRect::EMPTY, |hull, tile| {
                let (x, y) = tile.origin;
                let extent = IntRect::new(
                    tile.clip.left + x,
                    tile.clip.top + y,
                    tile.clip.right + x,
                    tile.clip.bottom + y,
                );
                if hull.is_empty() {
                    extent
                } else {
                    IntRect::new(
                        hull.left.min(extent.left),
                        hull.top.min(extent.top),
                        hull.right.max(extent.right),
                        hull.bottom.max(extent.bottom),
                    )
                }
            })
    }
}

/// The tiles `cc` rasters one layer in: its columns and rows cut as [`ChromeTiles::in_layer`]
/// fits them to the layer's size, so a small layer is drawn in one tile and a narrow one in
/// tiles as wide as it.
///
/// Each tile rasters whole, past the layer's far sides too, as `cc` gives every tile the full
/// tile size: what the layer holds is clipped only where a tile ends. The grid goes on past the
/// layer, where `cc` has no tiles as nothing is recorded there, so that what draws beyond a
/// layer bounded short still shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerTiles {
    layer: IntRect,
    columns: ChromeTiles,
    rows: ChromeTiles,
}

impl LayerTiles {
    /// The tiles of the layer `layer`, whose pixels start at its corner, where `tiles` are the
    /// default ones.
    #[must_use]
    pub fn of(layer: IntRect, tiles: ChromeTiles) -> Self {
        let (columns, rows) = tiles.in_layer(
            f64::from(layer.right - layer.left),
            f64::from(layer.bottom - layer.top),
        );
        Self {
            layer,
            columns,
            rows,
        }
    }

    /// The tiles that `bounds` (layer pixels) touches, top to bottom.
    pub fn covering(self, bounds: IntRect) -> impl Iterator<Item = ChromeTile> {
        let (columns, rows) = if bounds.is_empty() {
            (1..1, 1..1)
        } else {
            (
                self.columns.index(bounds.left)..self.columns.index(bounds.right - 1) + 1,
                self.rows.index(bounds.top)..self.rows.index(bounds.bottom - 1) + 1,
            )
        };
        rows.flat_map(move |j| columns.clone().map(move |i| self.tile(i, j)))
    }

    fn tile(self, i: i32, j: i32) -> ChromeTile {
        let (across, down) = (self.columns, self.rows);
        let origin = (i * across.inner(), j * down.inner());
        let extent = IntRect::new(
            origin.0,
            origin.1,
            origin.0 + across.size,
            origin.1 + down.size,
        );
        let start = |tiles: ChromeTiles, index: i32, at: i32| {
            if index == 0 { at } else { at + tiles.border }
        };
        let owned = IntRect::new(
            start(across, i, origin.0),
            start(down, j, origin.1),
            origin.0 + across.border + across.inner(),
            origin.1 + down.border + down.inner(),
        );
        ChromeTile {
            origin,
            clip: IntRect::new(0, 0, extent.right - origin.0, extent.bottom - origin.1),
            owned,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_tile_ends_at_the_largest_pixel() {
        let tiles = ChromeTiles::SOFTWARE;
        assert_eq!(tiles.end(0), 255);
        assert_eq!(tiles.end(255), 509);
        assert_eq!(tiles.end(i32::MAX - 10), i32::MAX - 6);
        assert_eq!(tiles.end(i32::MAX - 6), i32::MAX);
        assert_eq!(tiles.end(i32::MAX), i32::MAX);
    }

    #[test]
    fn a_tile_rasters_whole_past_the_layer_and_the_grid_goes_on_beyond_it() {
        let tiles = LayerTiles::of(IntRect::new(0, 0, 487, 528), ChromeTiles::SOFTWARE);
        let corner: Vec<_> = tiles.covering(IntRect::new(470, 520, 480, 528)).collect();
        assert_eq!(corner.len(), 1);
        assert_eq!(corner[0].origin, (254, 508));
        assert_eq!(corner[0].clip, IntRect::new(0, 0, 256, 256));
        assert_eq!(corner[0].owned, IntRect::new(255, 509, 509, 763));
        let beyond: Vec<_> = tiles.covering(IntRect::new(600, 10, 601, 11)).collect();
        assert_eq!(
            beyond.iter().map(|tile| tile.origin).collect::<Vec<_>>(),
            [(508, 0)]
        );
    }
}
