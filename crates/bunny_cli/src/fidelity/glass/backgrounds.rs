//! The pictures the panes lie over.
//!
//! Each is drawn here, in points, and sampled at the centre of every
//! device pixel, so the file holds exactly the pixels the window shows:
//! neither app resamples it. A hard edge sits on a whole point, which is
//! a whole pixel at any whole scale.
//!
//! Each picture isolates one thing the material does:
//!
//! - `edges` — colour bars and black/white steps. A step under a blur
//!   becomes a ramp whose width is the blur's sigma; the bars show what
//!   the material does to a saturated colour.
//! - `dots` — small squares on a dark field. A dot under a blur is the
//!   blur's kernel, and where the dot lands is the lens's displacement.
//! - `grid` — a ruled gradient with rings. A straight line shows a bend,
//!   a ring shows where the bend turns.
//! - `flat` — plain fields, light to dark. With nothing to blur or bend,
//!   what is left is the tint and the light on the rim.
//! - `clouds` — soft colour with a hard ridge across it: detail at every
//!   size, the way a photograph has it.

/// The pictures, in the order a sweep takes them.
pub const NAMES: [&str; 5] = ["edges", "dots", "grid", "flat", "clouds"];

type Rgb = [u8; 3];

const WHITE: Rgb = [255, 255, 255];
const BLACK: Rgb = [0, 0, 0];

/// `name` over a content of `width` × `height` points, as the RGBA
/// pixels of a device at `scale`. `None` for a name that is no picture.
#[must_use]
pub fn paint(name: &str, width: f64, height: f64, scale: u32) -> Option<Vec<u8>> {
    let painter: fn(f64, f64, f64, f64) -> Rgb = match name {
        "edges" => edges,
        "dots" => dots,
        "grid" => grid,
        "flat" => flat,
        "clouds" => clouds,
        _ => return None,
    };
    let ratio = f64::from(scale);
    let (columns, rows) = ((width * ratio).round() as usize, (height * ratio).round() as usize);
    let mut rgba = Vec::with_capacity(columns * rows * 4);
    for row in 0..rows {
        let y = (row as f64 + 0.5) / ratio;
        for column in 0..columns {
            let x = (column as f64 + 0.5) / ratio;
            let [r, g, b] = painter(x, y, width, height);
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Some(rgba)
}

/// Which of the stripes of `size` points the coordinate falls in.
fn stripe(at: f64, size: f64) -> usize {
    (at / size).floor().max(0.0) as usize
}

fn edges(x: f64, y: f64, width: f64, height: f64) -> Rgb {
    const BARS: [Rgb; 8] = [
        [232, 75, 75],
        [232, 169, 60],
        [75, 193, 122],
        [59, 168, 216],
        [139, 92, 246],
        [232, 75, 146],
        WHITE,
        BLACK,
    ];
    let band = height / 3.0;
    if y < band {
        BARS[stripe(x, width / 8.0).min(7)]
    } else if y < band * 2.0 {
        // steps a blur turns into ramps, along x
        if stripe(x, 50.0).is_multiple_of(2) { BLACK } else { WHITE }
    } else if stripe(y - band * 2.0, 25.0).is_multiple_of(2) {
        // and along y
        WHITE
    } else {
        BLACK
    }
}

fn dots(x: f64, y: f64, _width: f64, _height: f64) -> Rgb {
    const CELL: f64 = 16.0;
    const INKS: [Rgb; 4] = [WHITE, [255, 64, 64], [64, 255, 96], [80, 140, 255]];
    let (column, row) = (stripe(x, CELL), stripe(y, CELL));
    let (inside_x, inside_y) = (x - column as f64 * CELL, y - row as f64 * CELL);
    if (7.0..9.0).contains(&inside_x) && (7.0..9.0).contains(&inside_y) {
        INKS[(column + row * 2) % 4]
    } else {
        [16, 18, 28]
    }
}

fn grid(x: f64, y: f64, width: f64, height: f64) -> Rgb {
    if x % 16.0 < 1.0 || y % 16.0 < 1.0 {
        return WHITE;
    }
    let reach = (x - width / 2.0).hypot(y - height / 2.0);
    if reach % 48.0 < 2.0 {
        return [10, 10, 14];
    }
    let level = |part: f64| (part.clamp(0.0, 1.0) * 255.0).round() as u8;
    [level(x / width), level(y / height), 128]
}

fn flat(_x: f64, y: f64, _width: f64, height: f64) -> Rgb {
    const FIELDS: [Rgb; 4] = [WHITE, [128, 128, 128], [40, 90, 200], [16, 16, 20]];
    FIELDS[stripe(y, height / 4.0).min(3)]
}

/// A number in `0..1` for a cell of the lattice: the same cell, the same
/// number, on any machine.
fn lattice(column: i64, row: i64, seed: u64) -> f64 {
    let mut state = (column as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (row as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ seed.wrapping_mul(0x1656_67B1_9E37_79F9);
    state ^= state >> 30;
    state = state.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    state ^= state >> 27;
    state = state.wrapping_mul(0x94D0_49BB_1331_11EB);
    state ^= state >> 31;
    (state >> 11) as f64 / (1u64 << 53) as f64
}

/// Smooth noise of one size: the lattice's numbers, eased between.
fn noise(x: f64, y: f64, cell: f64, seed: u64) -> f64 {
    let (fx, fy) = (x / cell, y / cell);
    let (column, row) = (fx.floor(), fy.floor());
    let ease = |part: f64| part * part * (3.0 - 2.0 * part);
    let (across, down) = (ease(fx - column), ease(fy - row));
    let (column, row) = (column as i64, row as i64);
    let top = lattice(column, row, seed) + (lattice(column + 1, row, seed) - lattice(column, row, seed)) * across;
    let bottom =
        lattice(column, row + 1, seed) + (lattice(column + 1, row + 1, seed) - lattice(column, row + 1, seed)) * across;
    top + (bottom - top) * down
}

/// Noise at five sizes, each half the one before and half as loud.
fn turbulence(x: f64, y: f64, seed: u64) -> f64 {
    let mut sum = 0.0;
    let mut loud = 1.0;
    let mut cell = 128.0;
    let mut total = 0.0;
    for octave in 0..5 {
        sum += noise(x, y, cell, seed + octave) * loud;
        total += loud;
        loud *= 0.5;
        cell *= 0.5;
    }
    sum / total
}

fn clouds(x: f64, y: f64, _width: f64, height: f64) -> Rgb {
    let warm = turbulence(x, y, 11);
    let cool = turbulence(x, y, 23);
    let light = turbulence(x, y, 37);
    // a sky that runs from rose to blue, mottled
    let mut red = 0.95 * warm + 0.25 * light;
    let mut green = 0.35 + 0.45 * light;
    let mut blue = 0.9 * cool + 0.3 * (1.0 - warm);
    // the ridge: a hard, dark outline with the sky's detail still in it
    let ridge = height * 0.62 + 70.0 * (noise(x, 0.0, 90.0, 51) - 0.5) + 24.0 * (noise(x, 0.0, 23.0, 53) - 0.5);
    if y > ridge {
        red = red * 0.22 + 0.02;
        green = green * 0.25 + 0.04;
        blue = blue * 0.38 + 0.08;
    }
    // grain, a point across
    let grain = (lattice(x.floor() as i64, y.floor() as i64, 71) - 0.5) * 0.05;
    let level = |part: f64| ((part + grain).clamp(0.0, 1.0) * 255.0).round() as u8;
    [level(red), level(green), level(blue)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], columns: usize, x: usize, y: usize) -> Rgb {
        let at = (y * columns + x) * 4;
        [rgba[at], rgba[at + 1], rgba[at + 2]]
    }

    /// A picture is as many opaque pixels as the content has at the
    /// scale, and a name that is no picture paints nothing.
    #[test]
    fn a_picture_fills_the_content_at_the_scale() {
        for name in NAMES {
            let rgba = paint(name, 80.0, 60.0, 2).unwrap();
            assert_eq!(rgba.len(), 160 * 120 * 4, "{name}");
            assert!(rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255), "{name} is opaque");
        }
        assert!(paint("photo", 80.0, 60.0, 2).is_none());
    }

    /// A hard edge sits on a whole point: at twice the scale each pixel
    /// of the picture is the same colour four times over, so the two
    /// apps show one picture at either scale.
    #[test]
    fn a_hard_edge_is_a_whole_point_at_any_scale() {
        for name in ["edges", "dots", "flat"] {
            let single = paint(name, 96.0, 96.0, 1).unwrap();
            let double = paint(name, 96.0, 96.0, 2).unwrap();
            for y in 0..192 {
                for x in 0..192 {
                    assert_eq!(pixel(&double, 192, x, y), pixel(&single, 96, x / 2, y / 2), "{name} at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn the_same_picture_is_painted_twice_the_same() {
        assert_eq!(paint("clouds", 64.0, 48.0, 2), paint("clouds", 64.0, 48.0, 2));
        let cloud = paint("clouds", 64.0, 48.0, 1).unwrap();
        let first = pixel(&cloud, 64, 0, 0);
        assert!(cloud.as_chunks::<4>().0.iter().any(|pixel| pixel[..3] != first), "it is not one colour");
    }
}
