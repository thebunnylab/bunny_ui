//! `SkScan::FillPath` without anti-aliasing for a polygon: what `SkRegion::setPath` makes of a
//! clip path that is not anti-aliased. Each edge steps in 16.16 fixed point from where it crosses
//! the first pixel centre it spans, and a row keeps the pixels from the rounded left crossing up
//! to the rounded right one, with non-zero winding.

use crate::render::web::vector::raster::IntRect;
use crate::render::web::vector::skia::SkiaPoint;
use crate::render::web::vector::skia::fixed::{
    FDot6, Fixed, fdot6_div, fdot6_round, fdot6_to_fixed, mul, round_to_int, trunc,
};

/// One `SkEdge` set by `SkEdge::setLine`.
#[derive(Debug, Clone, Copy)]
struct Edge {
    x: Fixed,
    dx: Fixed,
    first: i32,
    last: i32,
    winding: i32,
}

impl Edge {
    fn line(from: SkiaPoint, to: SkiaPoint, clip: IntRect) -> Option<Self> {
        let fdot6 = |value: f32| -> FDot6 { trunc(value * 64.0) };
        let (mut x0, mut y0, mut x1, mut y1) =
            (fdot6(from.x), fdot6(from.y), fdot6(to.x), fdot6(to.y));
        let mut winding = 1;
        if y0 > y1 {
            (x0, x1) = (x1, x0);
            (y0, y1) = (y1, y0);
            winding = -1;
        }
        let (top, bottom) = (fdot6_round(y0), fdot6_round(y1));
        if top == bottom || top >= clip.bottom || bottom <= clip.top {
            return None;
        }
        let slope = fdot6_div(x1 - x0, y1 - y0);
        let dy = ((top << 6) + 32) - y0;
        Some(Self {
            x: fdot6_to_fixed(x0 + mul(slope, dy)),
            dx: slope,
            first: top,
            last: bottom - 1,
            winding,
        })
    }
}

/// The pixel runs `(y, left, right)` of the closed polygon `points` filled without
/// anti-aliasing inside `clip`, top to bottom.
pub(crate) fn aliased_runs(points: &[SkiaPoint], clip: IntRect) -> Vec<(i32, i32, i32)> {
    let mut edges: Vec<Edge> = points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .filter_map(|(&from, &to)| Edge::line(from, to, clip))
        .collect();
    edges.sort_by_key(|edge| (edge.first, edge.x, edge.dx));
    let (Some(top), Some(bottom)) = (
        edges.iter().map(|edge| edge.first).min(),
        edges.iter().map(|edge| edge.last).max(),
    ) else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    let mut active: Vec<Edge> = Vec::new();
    let mut pending = edges.into_iter().peekable();
    for y in top..=bottom {
        while let Some(edge) = pending.next_if(|edge| edge.first <= y) {
            let at = active.partition_point(|held| held.x <= edge.x);
            active.insert(at, edge);
        }
        if (clip.top..clip.bottom).contains(&y) {
            let mut winding = 0;
            let mut left = 0;
            for edge in &active {
                let x = round_to_int(edge.x);
                if winding == 0 {
                    left = x;
                }
                winding += edge.winding;
                if winding == 0 {
                    let (from, to) = (left.max(clip.left), x.min(clip.right));
                    if from < to {
                        runs.push((y, from, to));
                    }
                }
            }
        }
        active.retain(|edge| edge.last > y);
        for edge in &mut active {
            edge.x += edge.dx;
        }
        active.sort_by_key(|edge| edge.x);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: f32, y: f32) -> SkiaPoint {
        SkiaPoint { x, y }
    }

    #[test]
    fn a_pixel_whose_centre_lies_on_a_left_edge_is_filled_and_on_a_right_edge_is_not() {
        let clip = IntRect::new(0, 0, 100, 100);
        let square = [
            point(1.5, 1.5),
            point(4.5, 1.5),
            point(4.5, 3.5),
            point(1.5, 3.5),
        ];
        assert_eq!(aliased_runs(&square, clip), vec![(2, 2, 5), (3, 2, 5)]);
    }

    #[test]
    fn a_miter_polygon_rounds_its_slanted_sides_as_skia_does() {
        let clip = IntRect::new(0, 0, 992, 900);
        let bottom = [
            point(712.0, 839.0),
            point(708.5, 835.5),
            point(19.5, 835.5),
            point(16.0, 839.0),
        ];
        let runs = aliased_runs(&bottom, clip);
        assert_eq!(runs.first(), Some(&(836, 19, 710)));
        assert_eq!(runs.last(), Some(&(838, 17, 712)));
    }
}
