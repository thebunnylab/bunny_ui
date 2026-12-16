//! The clips Blink's `BoxBorderPainter::ClipBorderSidePolygon` puts around each side of a
//! rounded border it paints side by side: a quad from the outer corners to the inner ones,
//! pulled in along the miter to where it meets the chord of a rounded inner corner, and, when
//! the two ends of a side miter differently, two clips each bounded by the side's box and one
//! miter, pushed a tenth of a pixel along it so that the sides overlap. A miter against a side
//! of the same color is clipped without anti-aliasing, one against a side not shown with it.
//!
//! The geometry is `gfx::PointF` arithmetic in single precision, as Blink does it.

use crate::render::web::draw::shapes::Rounded;
use crate::render::web::vector::SkiaPoint;

/// One polygon a side is clipped to, and whether the clip is anti-aliased.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SideClip {
    pub(crate) points: [SkiaPoint; 4],
    pub(crate) anti_aliased: bool,
}

/// The sides of a border in the order Blink paints sides of one color and style (top,
/// bottom, right, left), each shown side with the clips it is painted through; `None` where
/// Blink would not paint the ring this way: a side that does not arc around an inner corner,
/// or an inner shape whose radii do not fit it.
pub(crate) fn side_clips(
    outer: &Rounded,
    inner: &Rounded,
    widths: [f64; 4],
) -> Option<Vec<Vec<SideClip>>> {
    sides(outer, inner, widths, |radius| {
        radius.x == 0.0 || radius.y == 0.0
    })
}

/// [`side_clips`] as Blink decides it under a transform: a side's inner edge arcs unless both
/// its inner corners are of no size at all (`gfx::SizeF::IsZero`), so a corner whose radius
/// the border's width eats on one axis only still clips its sides by their polygons.
pub(crate) fn transformed_side_clips(
    outer: &Rounded,
    inner: &Rounded,
    widths: [f64; 4],
) -> Option<Vec<Vec<SideClip>>> {
    sides(outer, inner, widths, |radius| {
        radius.x == 0.0 && radius.y == 0.0
    })
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Blink lays borders out in single precision"
)]
fn sides(
    outer: &Rounded,
    inner: &Rounded,
    widths: [f64; 4],
    zero: impl Fn(SkiaPoint) -> bool,
) -> Option<Vec<Vec<SideClip>>> {
    let point = |x: f64, y: f64| SkiaPoint {
        x: x as f32,
        y: y as f32,
    };
    let corners = |shape: &Rounded| {
        let area = shape.area;
        [
            point(area.left, area.top),
            point(area.right, area.top),
            point(area.right, area.bottom),
            point(area.left, area.bottom),
        ]
    };
    let radii = |shape: &Rounded| shape.radii().map(|(x, y)| point(x, y));
    let (outer_points, inner_points, inner_radii) = (corners(outer), corners(inner), radii(inner));
    if !renderable(inner, inner_radii) {
        return None;
    }
    // The inner corners each side runs between: top, right, bottom, left.
    let ends = [[0, 1], [1, 2], [2, 3], [3, 0]];
    let shown = |side: usize| widths[side] > 0.0;
    let mut sides = Vec::new();
    for side in [0, 2, 1, 3] {
        if !shown(side) {
            continue;
        }
        let [a, b] = ends[side];
        if zero(inner_radii[a]) && zero(inner_radii[b]) {
            return None;
        }
        // Each side's first and second neighbours: top and bottom go left then right, left
        // and right go top then bottom.
        let (first, second) = match side {
            0 | 2 => (3, 1),
            _ => (0, 2),
        };
        let soft = |neighbour: usize| !shown(neighbour);
        sides.push(clips(
            side,
            (outer_points, inner_points, inner_radii),
            (soft(first), soft(second)),
        ));
    }
    Some(sides)
}

/// Whether Blink's `FloatRoundedRect::IsRenderable` holds for `inner`: its radii fit along
/// each of its sides.
fn renderable(inner: &Rounded, radii: [SkiaPoint; 4]) -> bool {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Blink lays borders out in single precision"
    )]
    let (width, height) = (
        (inner.area.right - inner.area.left) as f32,
        (inner.area.bottom - inner.area.top) as f32,
    );
    let [top_left, top_right, bottom_right, bottom_left] = radii;
    top_left.x + top_right.x <= width
        && bottom_left.x + bottom_right.x <= width
        && top_left.y + bottom_left.y <= height
        && top_right.y + bottom_right.y <= height
}

const fn add(a: SkiaPoint, b: SkiaPoint) -> SkiaPoint {
    SkiaPoint {
        x: a.x + b.x,
        y: a.y + b.y,
    }
}

const fn sub(a: SkiaPoint, b: SkiaPoint) -> SkiaPoint {
    SkiaPoint {
        x: a.x - b.x,
        y: a.y - b.y,
    }
}

/// `gfx::CrossProduct`, in double precision.
fn cross(a: SkiaPoint, b: SkiaPoint) -> f64 {
    f64::from(a.x) * f64::from(b.y) - f64::from(a.y) * f64::from(b.x)
}

/// Blink's `FindIntersection`: where the line through `p1`, `p2` meets the one through `d1`,
/// `d2`, as `gfx::LineF::IntersectionWith` finds it; `at` is left alone for parallel lines.
#[allow(
    clippy::cast_possible_truncation,
    reason = "gfx::LineF keeps its products in single precision"
)]
fn find(p1: SkiaPoint, p2: SkiaPoint, d1: SkiaPoint, d2: SkiaPoint, at: &mut SkiaPoint) {
    let (a, b) = (sub(p2, p1), sub(d2, d1));
    let denom = cross(a, b) as f32;
    if denom == 0.0 {
        return;
    }
    let param = cross(sub(d1, p1), b) as f32 / denom;
    *at = add(
        p1,
        SkiaPoint {
            x: a.x * param,
            y: a.y * param,
        },
    );
}

const EXTENSION: f32 = 0.1;

/// `ClipBorderSidePolygon` for `side` (top, right, bottom, left) of a rounded border whose
/// miters against its first and second neighbours are soft where `soft` says so.
#[allow(
    clippy::too_many_lines,
    reason = "one arm per side, as Blink writes it"
)]
fn clips(
    side: usize,
    (outer, inner, radii): ([SkiaPoint; 4], [SkiaPoint; 4], [SkiaPoint; 4]),
    (first_soft, second_soft): (bool, bool),
) -> Vec<SideClip> {
    let point = |x: f32, y: f32| SkiaPoint { x, y };
    let zero = |radius: SkiaPoint| radius.x == 0.0 || radius.y == 0.0;
    let [top_left, top_right, bottom_right, bottom_left] = radii;
    let (mut first_soft, mut second_soft) = (first_soft, second_soft);
    let (mut quad, mut bound1, mut bound2, extension);
    match side {
        0 => {
            quad = [outer[0], inner[0], inner[1], outer[1]];
            bound1 = point(quad[0].x, quad[1].y);
            bound2 = point(quad[3].x, quad[2].y);
            extension = point(-EXTENSION, 0.0);
            if !zero(top_left) {
                let (p, q) = (quad[0], quad[1]);
                find(
                    p,
                    q,
                    point(q.x + top_left.x, q.y),
                    point(q.x, q.y + top_left.y),
                    &mut quad[1],
                );
                bound1.y = quad[1].y;
                bound2.y = quad[1].y;
                if quad[1].y > inner[2].y {
                    find(quad[0], quad[1], inner[3], inner[2], &mut quad[1]);
                }
                if quad[1].x > inner[2].x {
                    find(quad[0], quad[1], inner[1], inner[2], &mut quad[1]);
                }
            }
            if !zero(top_right) {
                let (p, q) = (quad[3], quad[2]);
                find(
                    p,
                    q,
                    point(q.x - top_right.x, q.y),
                    point(q.x, q.y + top_right.y),
                    &mut quad[2],
                );
                if bound1.y < quad[2].y {
                    bound1.y = quad[2].y;
                    bound2.y = quad[2].y;
                }
                if quad[2].y > inner[3].y {
                    find(quad[3], quad[2], inner[3], inner[2], &mut quad[2]);
                }
                if quad[2].x < inner[3].x {
                    find(quad[3], quad[2], inner[0], inner[3], &mut quad[2]);
                }
            }
        }
        3 => {
            (first_soft, second_soft) = (second_soft, first_soft);
            quad = [outer[3], inner[3], inner[0], outer[0]];
            bound1 = point(quad[1].x, quad[0].y);
            bound2 = point(quad[2].x, quad[3].y);
            extension = point(0.0, EXTENSION);
            if !zero(top_left) {
                let (p, q) = (quad[3], quad[2]);
                find(
                    p,
                    q,
                    point(q.x + top_left.x, q.y),
                    point(q.x, q.y + top_left.y),
                    &mut quad[2],
                );
                bound1.x = quad[2].x;
                bound2.x = quad[2].x;
                if quad[2].y > inner[2].y {
                    find(quad[3], quad[2], inner[3], inner[2], &mut quad[2]);
                }
                if quad[2].x > inner[2].x {
                    find(quad[3], quad[2], inner[1], inner[2], &mut quad[2]);
                }
            }
            if !zero(bottom_left) {
                let (p, q) = (quad[0], quad[1]);
                find(
                    p,
                    q,
                    point(q.x + bottom_left.x, q.y),
                    point(q.x, q.y - bottom_left.y),
                    &mut quad[1],
                );
                if bound1.x < quad[1].x {
                    bound1.x = quad[1].x;
                    bound2.x = quad[1].x;
                }
                if quad[1].y < inner[1].y {
                    find(quad[0], quad[1], inner[0], inner[1], &mut quad[1]);
                }
                if quad[1].x > inner[1].x {
                    find(quad[0], quad[1], inner[1], inner[2], &mut quad[1]);
                }
            }
        }
        2 => {
            (first_soft, second_soft) = (second_soft, first_soft);
            quad = [outer[2], inner[2], inner[3], outer[3]];
            bound1 = point(quad[0].x, quad[1].y);
            bound2 = point(quad[3].x, quad[2].y);
            extension = point(EXTENSION, 0.0);
            if !zero(bottom_left) {
                let (p, q) = (quad[3], quad[2]);
                find(
                    p,
                    q,
                    point(q.x + bottom_left.x, q.y),
                    point(q.x, q.y - bottom_left.y),
                    &mut quad[2],
                );
                bound1.y = quad[2].y;
                bound2.y = quad[2].y;
                if quad[2].y < inner[1].y {
                    find(quad[3], quad[2], inner[0], inner[1], &mut quad[2]);
                }
                if quad[2].x > inner[1].x {
                    find(quad[3], quad[2], inner[1], inner[2], &mut quad[2]);
                }
            }
            if !zero(bottom_right) {
                let (p, q) = (quad[0], quad[1]);
                find(
                    p,
                    q,
                    point(q.x - bottom_right.x, q.y),
                    point(q.x, q.y - bottom_right.y),
                    &mut quad[1],
                );
                if bound1.y > quad[1].y {
                    bound1.y = quad[1].y;
                    bound2.y = quad[1].y;
                }
                if quad[1].y < inner[0].y {
                    find(quad[0], quad[1], inner[0], inner[1], &mut quad[1]);
                }
                if quad[1].x < inner[0].x {
                    find(quad[0], quad[1], inner[0], inner[3], &mut quad[1]);
                }
            }
        }
        _ => {
            quad = [outer[1], inner[1], inner[2], outer[2]];
            bound1 = point(quad[1].x, quad[0].y);
            bound2 = point(quad[2].x, quad[3].y);
            extension = point(0.0, -EXTENSION);
            if !zero(top_right) {
                let (p, q) = (quad[0], quad[1]);
                find(
                    p,
                    q,
                    point(q.x - top_right.x, q.y),
                    point(q.x, q.y + top_right.y),
                    &mut quad[1],
                );
                bound1.x = quad[1].x;
                bound2.x = quad[1].x;
                if quad[1].y > inner[3].y {
                    find(quad[0], quad[1], inner[3], inner[2], &mut quad[1]);
                }
                if quad[1].x < inner[3].x {
                    find(quad[0], quad[1], inner[0], inner[3], &mut quad[1]);
                }
            }
            if !zero(bottom_right) {
                let (p, q) = (quad[3], quad[2]);
                find(
                    p,
                    q,
                    point(q.x - bottom_right.x, q.y),
                    point(q.x, q.y - bottom_right.y),
                    &mut quad[2],
                );
                if bound1.x > quad[2].x {
                    bound1.x = quad[2].x;
                    bound2.x = quad[2].x;
                }
                if quad[2].y < inner[0].y {
                    find(quad[3], quad[2], inner[0], inner[1], &mut quad[2]);
                }
                if quad[2].x < inner[0].x {
                    find(quad[3], quad[2], inner[0], inner[3], &mut quad[2]);
                }
            }
        }
    }
    if first_soft == second_soft {
        return vec![SideClip {
            points: quad,
            anti_aliased: first_soft,
        }];
    }
    let mut first = point(0.0, 0.0);
    find(quad[0], quad[1], bound1, bound2, &mut first);
    let mut second = point(0.0, 0.0);
    find(quad[2], quad[3], bound1, bound2, &mut second);
    vec![
        SideClip {
            points: [
                add(quad[0], extension),
                add(first, extension),
                bound2,
                quad[3],
            ],
            anti_aliased: first_soft,
        },
        SideClip {
            points: [
                quad[0],
                bound1,
                sub(second, extension),
                sub(quad[3], extension),
            ],
            anti_aliased: second_soft,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::web::draw::area::Area;

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    fn quad(points: [(f32, f32); 4]) -> [SkiaPoint; 4] {
        points.map(|(x, y)| SkiaPoint { x, y })
    }

    #[test]
    fn a_border_without_its_top_clips_its_sides_as_blink_records_them() {
        let outer = Rounded::new(
            area(16.0, 347.0, 712.0, 839.0),
            [(0.0, 0.0), (0.0, 0.0), (6.0, 6.0), (6.0, 6.0)],
        );
        let inner = Rounded::new(
            area(17.0, 347.0, 711.0, 838.0),
            [(0.0, 0.0), (0.0, 0.0), (5.0, 5.0), (5.0, 5.0)],
        );
        let sides =
            side_clips(&outer, &inner, [0.0, 1.0, 1.0, 1.0]).expect("every shown side arcs");
        assert_eq!(
            sides[0],
            vec![SideClip {
                points: quad([(712.0, 839.0), (708.5, 835.5), (19.5, 835.5), (16.0, 839.0)]),
                anti_aliased: false,
            }]
        );
        let right = &sides[1];
        assert!(right[0].anti_aliased && !right[1].anti_aliased);
        assert_eq!(
            right[0].points[1],
            SkiaPoint {
                x: 708.5,
                y: 347.0 - 0.1
            }
        );
        assert_eq!(
            right[1].points,
            quad([
                (712.0, 347.0),
                (708.5, 347.0),
                (708.5, 835.5 + 0.1),
                (712.0, 839.0 + 0.1)
            ])
        );
        let left = &sides[2];
        assert!(!left[0].anti_aliased && left[1].anti_aliased);
        assert_eq!(
            left[0].points,
            quad([
                (16.0, 839.0 + 0.1),
                (19.5, 835.5 + 0.1),
                (19.5, 347.0),
                (16.0, 347.0)
            ])
        );
    }
}
