//! Where two pictures of a scene differ, by what part of the material
//! each place answers to.
//!
//! Every pixel of the content belongs to one zone, by its distance from
//! the nearest pane's outline:
//!
//! - **face** — inside, deeper than the rim: the blur, the tint and the
//!   saturation, with no bend in the way.
//! - **rim** — the band inside the edge, and the edge itself: the lens,
//!   the light on it, and the pixels the outline only partly covers.
//! - **halo** — the band outside the edge: whatever the material casts
//!   around itself.
//! - **far** — beyond every halo: the picture alone. The two apps show
//!   the same file here, so a difference is the harness's, not the
//!   material's.
//! - **edge** — the border of the content, where the window's rounded
//!   corners are. Counted, and kept out of `far`.
//!
//! Pixels are compared exactly, as the page harness compares them. A
//! count alone says little where every pixel is a level or two off, so
//! each zone also keeps the largest channel difference and the mean.

use super::scene::Scene;

/// How deep the rim goes, in points.
pub const RIM: f64 = 16.0;
/// How far outside the outline the rim still is, in points: the pixels
/// an antialiased edge shares with the picture are the pane's, so the
/// halo is the picture and what is cast on it, and nothing a pane draws.
pub const SKIN: f64 = 1.0;
/// How far the halo reaches, in points.
pub const HALO: f64 = 48.0;
/// The border of the content left to the window's corners, in points.
pub const EDGE: f64 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Zone {
    Face,
    Rim,
    Halo,
    Far,
    Edge,
}

impl Zone {
    pub const ALL: [Self; 5] = [Self::Face, Self::Rim, Self::Halo, Self::Far, Self::Edge];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Face => "face",
            Self::Rim => "rim",
            Self::Halo => "halo",
            Self::Far => "far",
            Self::Edge => "edge",
        }
    }

    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|zone| zone.name() == name)
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// A picture: RGBA, rows top down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Picture {
    /// The rows from `top` down, `height` of them.
    #[must_use]
    pub fn rows(&self, top: u32, height: u32) -> Picture {
        let stride = self.width as usize * 4;
        let from = top as usize * stride;
        Picture { width: self.width, height, rgba: self.rgba[from..from + height as usize * stride].to_vec() }
    }

    /// The box at `(x, y)`, each pixel `zoom` across, clipped to the
    /// picture.
    #[must_use]
    pub fn magnified(&self, x: u32, y: u32, width: u32, height: u32, zoom: u32) -> Picture {
        let (x, y) = (x.min(self.width), y.min(self.height));
        let (width, height) = (width.min(self.width - x), height.min(self.height - y));
        let mut rgba = Vec::with_capacity((width * zoom * height * zoom * 4) as usize);
        for row in 0..height * zoom {
            for column in 0..width * zoom {
                let at = (((y + row / zoom) * self.width + x + column / zoom) * 4) as usize;
                rgba.extend_from_slice(&self.rgba[at..at + 4]);
            }
        }
        Picture { width: width * zoom, height: height * zoom, rgba }
    }
}

/// Pictures of one height in a row, a white gap between them.
#[must_use]
pub fn side_by_side(pictures: &[Picture]) -> Picture {
    const GAP: u32 = 8;
    let height = pictures.iter().map(|picture| picture.height).max().unwrap_or(0);
    let width = pictures.iter().map(|picture| picture.width).sum::<u32>() + GAP * (pictures.len().max(1) as u32 - 1);
    let mut rgba = vec![255u8; (width * height * 4) as usize];
    let mut left = 0;
    for picture in pictures {
        for row in 0..picture.height {
            let from = (row * picture.width * 4) as usize;
            let to = ((row * width + left) * 4) as usize;
            let stride = picture.width as usize * 4;
            rgba[to..to + stride].copy_from_slice(&picture.rgba[from..from + stride]);
        }
        left += picture.width + GAP;
    }
    Picture { width, height, rgba }
}

/// Which zone each device pixel of a scene's content is in, and which
/// pane it answers to.
#[derive(Clone, Debug)]
pub struct Map {
    pub width: usize,
    pub height: usize,
    zones: Vec<Zone>,
    /// The nearest pane of a pixel in a face, a rim or a halo.
    panes: Vec<u8>,
    /// How many pixels each zone holds.
    pub sizes: [usize; 5],
}

impl Map {
    /// The zones of `scene` at `scale`, with or without its panes: a
    /// scene shown without them is all picture.
    #[must_use]
    pub fn of(scene: &Scene, scale: u32, with_panes: bool) -> Map {
        let (width, height) = scene.pixels(scale);
        let (width, height) = (width as usize, height as usize);
        let ratio = f64::from(scale);
        let mut zones = Vec::with_capacity(width * height);
        let mut panes = Vec::with_capacity(width * height);
        let mut sizes = [0usize; 5];
        for row in 0..height {
            let y = (row as f64 + 0.5) / ratio;
            for column in 0..width {
                let x = (column as f64 + 0.5) / ratio;
                let nearest = scene
                    .panes
                    .iter()
                    .enumerate()
                    .filter(|_| with_panes)
                    .map(|(index, pane)| (pane.distance(x, y), index))
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                let border = x.min(y).min(scene.width - x).min(scene.height - y);
                let (zone, pane) = match nearest {
                    Some((distance, index)) if distance <= -RIM => (Zone::Face, index),
                    Some((distance, index)) if distance <= SKIN => (Zone::Rim, index),
                    Some((distance, index)) if distance <= HALO => (Zone::Halo, index),
                    _ if border < EDGE => (Zone::Edge, usize::from(u8::MAX)),
                    _ => (Zone::Far, usize::from(u8::MAX)),
                };
                sizes[zone.index()] += 1;
                zones.push(zone);
                panes.push(u8::try_from(pane).unwrap_or(u8::MAX));
            }
        }
        Map { width, height, zones, panes, sizes }
    }

    #[must_use]
    pub fn zone(&self, x: usize, y: usize) -> Zone {
        self.zones[y * self.width + x]
    }
}

/// What a zone differs by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// The pixels the zone holds.
    pub pixels: usize,
    /// Those that differ in any channel.
    pub differing: usize,
    /// The largest difference of one channel.
    pub max: u8,
    /// Every channel's difference, summed over red, green and blue.
    pub sum: u64,
}

impl Tally {
    /// The mean difference of a colour channel, in thousandths of a
    /// level: 1000 is one step of 255.
    #[must_use]
    pub fn mean_milli(&self) -> usize {
        if self.pixels == 0 {
            return 0;
        }
        let channels = self.pixels as u64 * 3;
        usize::try_from((self.sum * 1000 + channels / 2) / channels).unwrap_or(usize::MAX)
    }

    /// The three numbers the ratchet holds.
    #[must_use]
    pub fn score(&self) -> [usize; 3] {
        [self.differing, usize::from(self.max), self.mean_milli()]
    }

    fn add(&mut self, delta: [u8; 4]) {
        self.pixels += 1;
        let worst = delta.into_iter().max().unwrap_or(0);
        if worst > 0 {
            self.differing += 1;
            self.max = self.max.max(worst);
        }
        self.sum += u64::from(delta[0]) + u64::from(delta[1]) + u64::from(delta[2]);
    }
}

/// Two pictures of one scene, compared.
#[derive(Clone, Debug)]
pub struct Comparison {
    /// One tally per zone, in [`Zone::ALL`]'s order.
    pub zones: [Tally; 5],
    /// Per pane: its face, its rim and its halo.
    pub panes: Vec<[Tally; 3]>,
    /// The first picture faded to gray, each differing pixel coloured by
    /// how far off it is, the zones' borders drawn over.
    pub diff: Picture,
    /// The difference itself, four times as loud: what the error looks
    /// like.
    pub delta: Picture,
}

impl Comparison {
    #[must_use]
    pub fn zone(&self, zone: Zone) -> Tally {
        self.zones[zone.index()]
    }
}

/// A differing pixel's colour in the diff picture, by its largest
/// channel difference: a level or two, up to eight, up to thirty-two,
/// beyond.
const fn heat(delta: u8) -> [u8; 4] {
    match delta {
        0 => [0, 0, 0, 0],
        1..=2 => [245, 205, 60, 255],
        3..=8 => [240, 135, 25, 255],
        9..=32 => [225, 30, 30, 255],
        _ => [130, 0, 110, 255],
    }
}

/// Compares `second` against `first` over the zones of `map`. Pictures of
/// another size than the map differ everywhere.
#[must_use]
pub fn compare(first: &Picture, second: &Picture, map: &Map) -> Comparison {
    let (width, height) = (map.width, map.height);
    let fits = |picture: &Picture| picture.width as usize == width && picture.height as usize == height;
    let same_size = fits(first) && fits(second);
    let pane_count = map.panes.iter().filter(|pane| **pane != u8::MAX).max().map_or(0, |pane| usize::from(*pane) + 1);
    let mut zones = [Tally::default(); 5];
    let mut panes = vec![[Tally::default(); 3]; pane_count];
    let mut diff = Vec::with_capacity(width * height * 4);
    let mut delta_picture = Vec::with_capacity(width * height * 4);
    for at in 0..width * height {
        let delta: [u8; 4] = if same_size {
            std::array::from_fn(|channel| first.rgba[at * 4 + channel].abs_diff(second.rgba[at * 4 + channel]))
        } else {
            [255; 4]
        };
        let zone = map.zones[at];
        zones[zone.index()].add(delta);
        if let Some(pane) = panes.get_mut(usize::from(map.panes[at]))
            && zone.index() < 3
        {
            pane[zone.index()].add(delta);
        }
        let worst = delta.into_iter().max().unwrap_or(0);
        if worst == 0 {
            let pixel = if fits(first) { &first.rgba[at * 4..at * 4 + 3] } else { &[255, 255, 255][..] };
            let gray = (u32::from(pixel[0]) * 3 + u32::from(pixel[1]) * 6 + u32::from(pixel[2])) / 10;
            let pale = u8::try_from(200 + gray * 55 / 255).unwrap_or(u8::MAX);
            diff.extend_from_slice(&[pale, pale, pale, 255]);
        } else {
            diff.extend_from_slice(&heat(worst));
        }
        let loud = |level: u8| level.saturating_mul(4);
        delta_picture.extend_from_slice(&[loud(delta[0]), loud(delta[1]), loud(delta[2]), 255]);
    }
    // the borders between zones, a pixel wide, over both pictures
    for row in 0..height {
        for column in 0..width {
            let here = map.zones[row * width + column];
            let right = (column + 1 < width).then(|| map.zones[row * width + column + 1]);
            let below = (row + 1 < height).then(|| map.zones[(row + 1) * width + column]);
            if right.is_some_and(|zone| zone != here) || below.is_some_and(|zone| zone != here) {
                let at = (row * width + column) * 4;
                diff[at..at + 4].copy_from_slice(&[30, 100, 235, 255]);
            }
        }
    }
    let picture = |rgba| Picture { width: width as u32, height: height as u32, rgba };
    Comparison { zones, panes, diff: picture(diff), delta: picture(delta_picture) }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::scene;
    use super::*;

    fn stage() -> Scene {
        scene::parse("s", Path::new("s.tsv"), "window\t300\t240\npane\tcard\t110\t90\t80\t60\t10\trect\n").unwrap()
    }

    fn flat(map: &Map, level: u8) -> Picture {
        Picture { width: map.width as u32, height: map.height as u32, rgba: vec![level; map.width * map.height * 4] }
    }

    /// The zones are rings around the pane, and every pixel is in one.
    #[test]
    fn every_pixel_is_in_one_zone_by_its_distance() {
        let map = Map::of(&stage(), 2, true);
        assert_eq!((map.width, map.height), (600, 480));
        assert_eq!(map.sizes.iter().sum::<usize>(), 600 * 480);
        // the pane spans 110..190 × 90..150 points; the middle is 30 deep
        assert_eq!(map.zone(300, 240), Zone::Face);
        assert_eq!(map.zone(300, 190), Zone::Rim, "five points inside the top edge");
        assert_eq!(map.zone(300, 179), Zone::Rim, "the pixel just outside is still the edge's");
        assert_eq!(map.zone(300, 160), Zone::Halo, "ten points above it");
        assert_eq!(map.zone(300, 20), Zone::Edge, "the content's border");
        assert_eq!(map.zone(80, 240), Zone::Far, "seventy points left of it, forty from the border");
        // without its panes a scene is picture all the way
        let bare = Map::of(&stage(), 2, false);
        assert_eq!(bare.zone(300, 240), Zone::Far);
        assert_eq!(bare.sizes[Zone::Face.index()] + bare.sizes[Zone::Rim.index()] + bare.sizes[Zone::Halo.index()], 0);
    }

    /// A difference lands in the zone of its pixel, with its size.
    #[test]
    fn a_difference_is_counted_where_it_is() {
        let map = Map::of(&stage(), 2, true);
        let first = flat(&map, 100);
        let mut second = first.clone();
        let mut put = |x: usize, y: usize, level: u8| second.rgba[(y * map.width + x) * 4] = level;
        put(300, 240, 103); // the face, three levels
        put(300, 190, 110); // the rim, ten
        let comparison = compare(&first, &second, &map);
        assert_eq!(comparison.zone(Zone::Face).differing, 1);
        assert_eq!(comparison.zone(Zone::Face).max, 3);
        assert_eq!(comparison.zone(Zone::Rim).score()[..2], [1, 10]);
        assert_eq!(comparison.zone(Zone::Far).differing, 0);
        assert_eq!(comparison.panes[0][0].differing, 1, "the pane's own face");
        // identical pictures differ nowhere
        let same = compare(&first, &first, &map);
        assert!(same.zones.iter().all(|tally| tally.differing == 0 && tally.sum == 0));
        // another size differs everywhere
        let small = Picture { width: 10, height: 10, rgba: vec![0; 400] };
        assert_eq!(compare(&first, &small, &map).zone(Zone::Far).differing, map.sizes[Zone::Far.index()]);
    }

    #[test]
    fn the_mean_is_in_thousandths_of_a_level() {
        // four pixels, one of them off by 6 in one channel: 6 / 12 channels
        let tally = Tally { pixels: 4, differing: 1, max: 6, sum: 6 };
        assert_eq!(tally.mean_milli(), 500);
        assert_eq!(Tally::default().mean_milli(), 0);
        assert_eq!(tally.score(), [1, 6, 500]);
    }

    #[test]
    fn a_box_is_magnified_and_pictures_stand_in_a_row() {
        let picture = Picture { width: 2, height: 1, rgba: vec![1, 2, 3, 255, 9, 8, 7, 255] };
        let big = picture.magnified(1, 0, 1, 1, 2);
        assert_eq!((big.width, big.height), (2, 2));
        assert_eq!(big.rgba, [9, 8, 7, 255].repeat(4));
        let row = side_by_side(&[big.clone(), big]);
        assert_eq!((row.width, row.height), (2 + 8 + 2, 2));
        assert_eq!(picture.rows(0, 1), picture);
    }
}
