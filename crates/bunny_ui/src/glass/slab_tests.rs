use super::*;
use crate::layout::{Point, Size};

fn pane(x: f64, y: f64, w: f64, h: f64, radius: f64) -> SlabPane {
    SlabPane {
        rect: Rect { origin: Point { x, y }, size: Size { width: w, height: h } },
        corners: Corners::all(radius),
    }
}

fn slab(panes: Vec<SlabPane>, spacing: f64, fillet: f64, seam: GlassSeam) -> GlassSlab {
    GlassSlab { panes, join: GlassJoin { spacing, fillet, seam } }
}

fn plain(panes: Vec<SlabPane>, fillet: f64) -> Cut {
    slab(panes, 4.0, fillet, GlassSeam::smooth()).cut(1.0).expect("a piece")
}

fn sdf(cut: &Cut, x: f64, y: f64) -> f64 {
    contour(&cut.strokes, (x, y), 10.0, 10.0).sdf
}

fn arcs(cut: &Cut, base: u32) -> usize {
    cut.strokes.iter().filter(|s| (base..base + 4).contains(&(s[3] as u32))).count()
}

fn seams_of(cut: &Cut) -> Vec<Stroke> {
    cut.strokes.iter().copied().filter(|s| s[3] as u32 >= CODE_GROOVE).collect()
}

/// The quads cover no pixel twice.
fn disjoint(cut: &Cut) {
    for (index, a) in cut.quads.iter().enumerate() {
        for b in &cut.quads[index + 1..] {
            assert!(a.0 >= b.2 || b.0 >= a.2 || a.1 >= b.3 || b.1 >= a.3, "{a:?} covers {b:?}");
        }
    }
}

/// Every pixel the outline has glass in is in a quad, and the distance is
/// the true one to the outline: no two neighbours differ by more than the
/// step between them.
fn sound(cut: &Cut) {
    disjoint(cut);
    let (x0, y0, x1, y1) = cut.bounds;
    for y in y0 - 6..y1 + 6 {
        for x in x0 - 6..x1 + 6 {
            let here = sdf(cut, x as f64 + 0.5, y as f64 + 0.5);
            assert!(here.is_finite(), "nothing answers at {x},{y}");
            let right = sdf(cut, x as f64 + 1.5, y as f64 + 0.5);
            let below = sdf(cut, x as f64 + 0.5, y as f64 + 1.5);
            assert!((here - right).abs() <= 1.01 && (here - below).abs() <= 1.01, "a jump at {x},{y}: {here} {right} {below}");
            if here < 0.5 {
                let held = cut.quads.iter().any(|q| q.0 <= x && x < q.2 && q.1 <= y && y < q.3);
                assert!(held, "glass out of every quad at {x},{y}: {here}");
            }
        }
    }
}

#[test]
fn one_pane_is_its_rounded_rect() {
    let cut = plain(vec![pane(10.0, 10.0, 80.0, 40.0, 12.0)], 18.0);
    assert_eq!((arcs(&cut, CODE_CONVEX), arcs(&cut, CODE_CONCAVE)), (4, 0));
    assert_eq!(cut.quads, vec![(10, 10, 90, 50)]);
    assert!((sdf(&cut, 10.5, 30.0) + 0.5).abs() < 1e-6);
    let corner = (12.0 - 0.5f64).hypot(12.0 - 0.5) - 12.0;
    assert!((sdf(&cut, 10.5, 10.5) - corner).abs() < 1e-5);
    sound(&cut);
}

#[test]
fn an_l_takes_a_concave_corner_and_no_edge_between() {
    let cut = plain(vec![pane(0.0, 0.0, 120.0, 30.0, 0.0), pane(0.0, 31.0, 40.0, 80.0, 0.0)], 16.0);
    assert_eq!((arcs(&cut, CODE_CONVEX), arcs(&cut, CODE_CONCAVE)), (5, 1));
    // across the gap it is glass all through
    assert!(sdf(&cut, 20.0, 30.5) < -19.0, "the gap is glass: {}", sdf(&cut, 20.0, 30.5));
    // the corner is filled, by the arc and no further
    assert!(sdf(&cut, 41.5, 31.5) < 0.0);
    assert!(sdf(&cut, 55.5, 45.5) > 0.0);
    // the normal there points into the hollow
    let at = contour(&cut.strokes, (42.0, 32.0), 10.0, 10.0);
    assert!(at.normal.0 > 0.6 && at.normal.1 > 0.6, "{at:?}");
    sound(&cut);
}

#[test]
fn a_t_and_a_frame_around_a_hollow() {
    let t = plain(vec![pane(0.0, 0.0, 120.0, 30.0, 8.0), pane(40.0, 30.0, 40.0, 60.0, 8.0)], 12.0);
    assert_eq!((arcs(&t, CODE_CONVEX), arcs(&t, CODE_CONCAVE)), (6, 2));
    sound(&t);
    let frame = plain(
        vec![
            pane(0.0, 0.0, 160.0, 20.0, 0.0),
            pane(0.0, 21.0, 20.0, 78.0, 0.0),
            pane(140.0, 21.0, 20.0, 78.0, 0.0),
            pane(0.0, 100.0, 160.0, 20.0, 0.0),
        ],
        14.0,
    );
    assert_eq!((arcs(&frame, CODE_CONVEX), arcs(&frame, CODE_CONCAVE)), (4, 4));
    assert!(sdf(&frame, 80.0, 60.0) > 30.0, "the hollow is no glass");
    assert!(!frame.quads.iter().any(|q| q.0 <= 80 && 80 < q.2 && q.1 <= 60 && 60 < q.3), "nor shaded");
    sound(&frame);
}

#[test]
fn a_gap_joins_up_to_the_spacing() {
    let join = GlassJoin { spacing: 8.0, ..GlassJoin::TUNED };
    let at = |x: f64, y: f64| pane(x, y, 40.0, 40.0, 0.0).rect;
    assert!(join.joins(at(0.0, 0.0), at(48.0, 0.0)));
    assert!(!join.joins(at(0.0, 0.0), at(48.5, 0.0)));
    assert!(!join.joins(at(0.0, 0.0), at(40.0, 40.0)), "a shared corner is no side");
    assert!(join.joins(at(0.0, 0.0), at(20.0, 20.0)), "panes that overlap are one");
}

#[test]
fn a_pinhole_where_gaps_cross_is_closed() {
    let four = plain(
        vec![
            pane(0.0, 0.0, 40.0, 40.0, 6.0),
            pane(43.0, 0.0, 40.0, 40.0, 6.0),
            pane(0.0, 43.0, 40.0, 40.0, 6.0),
            pane(43.0, 43.0, 40.0, 40.0, 6.0),
        ],
        10.0,
    );
    assert_eq!((arcs(&four, CODE_CONVEX), arcs(&four, CODE_CONCAVE)), (4, 0));
    assert_eq!(four.quads, vec![(0, 0, 83, 83)]);
}

#[test]
fn a_jog_of_a_pixel_and_a_radius_no_edge_holds_stay_sound() {
    sound(&plain(vec![pane(0.0, 0.0, 60.0, 30.0, 10.0), pane(60.0, 1.0, 60.0, 30.0, 10.0)], 18.0));
    sound(&plain(vec![pane(0.0, 0.0, 60.0, 12.0, 40.0), pane(0.0, 12.0, 14.0, 9.0, 40.0)], 90.0));
}

#[test]
fn panes_that_share_a_corner_stay_two_loops_there() {
    let cut = slab(
        vec![pane(0.0, 0.0, 30.0, 30.0, 0.0), pane(30.0, 30.0, 30.0, 30.0, 0.0)],
        0.0,
        10.0,
        GlassSeam::smooth(),
    )
    .cut(1.0)
    .expect("a piece");
    assert_eq!((arcs(&cut, CODE_CONVEX), arcs(&cut, CODE_CONCAVE)), (8, 0));
}

#[test]
fn a_seam_runs_along_the_gap_and_into_the_edge_at_a_concave_corner() {
    let l = || vec![pane(0.0, 0.0, 120.0, 30.0, 0.0), pane(0.0, 32.0, 40.0, 80.0, 0.0)];
    let cut = slab(l(), 4.0, 16.0, GlassSeam::chamfer()).cut(1.0).expect("a piece");
    let seams = seams_of(&cut);
    assert_eq!(seams, vec![[31.0, 0.0, 56.0, (CODE_GROOVE + 1 + 4) as f32]]);
    // the faces fall to the middle, and it is level there
    let slope = |x: f64, y: f64| contour(&cut.strokes, (x, y), 10.0, 16.0).slope.1;
    assert!(slope(10.0, 29.0) > 0.5 && slope(10.0, 33.0) < -0.5);
    assert!(slope(10.0, 31.0).abs() < 1e-9);
    // the light of a seam is the same on both sides of its line
    let seam = |y: f64| contour(&cut.strokes, (10.0, y), 10.0, 16.0).seam;
    assert!((seam(29.0) - seam(33.0)).abs() < 1e-9 && seam(31.0) > 0.999);
    // it runs on to where the edge turns the corner, and never jumps
    assert!(contour(&cut.strokes, (42.0, 30.0), 10.0, 16.0).seam > 0.5);
    let mut before = contour(&cut.strokes, (10.0, 28.0), 10.0, 16.0);
    for x in 11..100 {
        let here = contour(&cut.strokes, (f64::from(x), 28.0), 10.0, 16.0);
        assert!((here.slope.1 - before.slope.1).abs() < 0.2 && (here.seam - before.seam).abs() < 0.2, "it jumped at {x}");
        before = here;
    }
    assert_eq!(slope(10.0, 20.0), 0.0);
    // a step has one face, down from the later pane
    let cut = slab(l(), 4.0, 16.0, GlassSeam::step()).cut(1.0).expect("a piece");
    let slope = |y: f64| contour(&cut.strokes, (10.0, y), 10.0, 16.0).slope.1;
    assert!(slope(29.0) < -0.3 && slope(33.0) < -0.3, "the lower pane is the one above, the first");
    assert!(slope(31.0) < slope(29.0) && slope(31.0) < slope(33.0), "steepest at the line");
    let mut turned = l();
    turned.reverse();
    let cut = slab(turned, 4.0, 16.0, GlassSeam::step()).cut(1.0).expect("a piece");
    assert!(contour(&cut.strokes, (10.0, 31.0), 10.0, 16.0).slope.1 > 0.8);
    // and smooth has none
    assert!(seams_of(&slab(l(), 4.0, 16.0, GlassSeam::smooth()).cut(1.0).unwrap()).is_empty());
}

#[test]
fn seams_in_one_line_are_one_and_one_that_stops_at_another_reaches_it() {
    // a bar over two columns, a pixel between each
    let cut = slab(
        vec![
            pane(0.0, 0.0, 101.0, 30.0, 0.0),
            pane(0.0, 31.0, 50.0, 60.0, 0.0),
            pane(51.0, 31.0, 50.0, 60.0, 0.0),
        ],
        2.0,
        10.0,
        GlassSeam::chamfer(),
    )
    .cut(1.0)
    .expect("a piece");
    let mut seams = seams_of(&cut);
    seams.sort_by(|a, b| a[3].total_cmp(&b[3]));
    assert_eq!(
        seams,
        vec![
            [50.5, 30.5, 91.0, CODE_GROOVE as f32],
            [30.5, 0.0, 101.0, (CODE_GROOVE + 1) as f32],
        ]
    );
    // where they meet both are at their bottom, so there is no crease:
    // the way the surface falls changes little from a pixel to the next
    let at = |x: f64, y: f64| contour(&cut.strokes, (x, y), 18.0, 10.0).slope;
    for y in 24..44 {
        for x in 40..61 {
            let (here, next) = (at(f64::from(x), f64::from(y)), at(f64::from(x) + 1.0, f64::from(y)));
            let turn = (here.0 - next.0).hypot(here.1 - next.1);
            assert!(turn < 0.45, "a crease at {x},{y}: {turn}");
        }
    }
}

#[test]
fn more_strokes_than_a_tier_holds_is_no_piece() {
    let comb: Vec<SlabPane> = std::iter::once(pane(0.0, 0.0, 600.0, 10.0, 0.0))
        .chain((0..12).map(|i| pane(f64::from(i) * 50.0, 10.0, 20.0, 30.0, 0.0)))
        .collect();
    assert!(slab(comb, 2.0, 5.0, GlassSeam::chamfer()).cut(1.0).is_none());
    assert!(slab(Vec::new(), 2.0, 5.0, GlassSeam::chamfer()).cut(1.0).is_none());
}

#[test]
fn the_snap_does_not_part_what_joined() {
    // 0.3 px of gap over the limit's edge at an odd scale still bridges
    for factor in [1.0, 1.25, 1.5, 2.0, 3.0] {
        let cut = slab(
            vec![pane(0.3, 0.0, 40.4, 30.0, 0.0), pane(48.6, 0.0, 40.0, 30.0, 0.0)],
            8.0,
            10.0,
            GlassSeam::smooth(),
        )
        .cut(factor)
        .expect("a piece");
        assert_eq!(cut.quads.len(), 1, "one box at {factor}");
        sound(&cut);
    }
}
