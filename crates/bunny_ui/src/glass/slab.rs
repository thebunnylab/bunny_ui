//! Panes of glass fused into one piece — the geometry.
//!
//! Panes that stand side by side in a
//! [`glass_container`](crate::views::glass_container) are one slab: one
//! outline, one capture of the scene, and a rim that runs around the
//! whole and never between two of them. This module turns the boxes into
//! what the material reads: the STROKES of the outline and of the seams,
//! and the quads to shade.
//!
//! Everything here is in snapped device pixels, after the snap every
//! other box takes, so a slab's straight edges are as sharp as a rect's.
//! The rasterizer and the GPU walk call the same [`GlassSlab::cut`], and
//! the shaders only evaluate strokes.
//!
//! The outline is EXACT: segments and quarter arcs, each corner where two
//! panes meet at a right angle filled by a concave arc. A smooth minimum
//! of the boxes' own fields would round those corners too, and would also
//! swell the outline where two panes stand flush.

use crate::layout::{Corners, Px, Rect};

/// How the glass is worked where two fused panes meet.
///
/// The piece is whole under every one of them: the seam bends what is
/// seen through it and catches the light, and nothing is cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassSeam {
    pub kind: SeamKind,
    /// How wide the worked band is, across the seam, in logical px.
    pub width: Px,
    /// The peak displacement of what is seen through it, in logical px.
    pub depth: Px,
}

/// The profile of a [`GlassSeam`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeamKind {
    /// A shallow groove: the surface dips to the line and comes back up,
    /// and at the edge of the piece it opens into the edge.
    Chamfer,
    /// One face: the pane declared LATER stands higher, the order a
    /// `zstack` paints in.
    Step,
    /// Nothing at all. What parts the panes is what they hold.
    Smooth,
}

impl GlassSeam {
    /// A groove, the tuned seam.
    pub const fn chamfer() -> GlassSeam {
        GlassSeam { kind: SeamKind::Chamfer, width: 3.5, depth: 12.0 }
    }

    /// A ramp down from the pane declared later.
    pub const fn step() -> GlassSeam {
        GlassSeam { kind: SeamKind::Step, width: 3.5, depth: 12.0 }
    }

    /// One smooth face across the panes.
    pub const fn smooth() -> GlassSeam {
        GlassSeam { kind: SeamKind::Smooth, width: 0.0, depth: 0.0 }
    }

    pub const fn width(mut self, width: Px) -> GlassSeam {
        self.width = width;
        self
    }

    pub const fn depth(mut self, depth: Px) -> GlassSeam {
        self.depth = depth;
        self
    }
}

impl Default for GlassSeam {
    fn default() -> GlassSeam {
        GlassSeam::chamfer()
    }
}

/// How a container joins its panes — every number in logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassJoin {
    /// The widest gap two panes are joined across.
    pub spacing: Px,
    /// The radius of the concave corner where two panes meet at a right
    /// angle.
    pub fillet: Px,
    pub seam: GlassSeam,
}

impl GlassJoin {
    pub const TUNED: GlassJoin =
        GlassJoin { spacing: 8.0, fillet: 18.0, seam: GlassSeam::chamfer() };

    /// Whether two boxes are close enough to be one piece: they overlap,
    /// or stand side by side with no more than the spacing between them.
    /// Two boxes that only share a corner are not.
    pub fn joins(&self, a: Rect, b: Rect) -> bool {
        let gap = |a0: Px, a1: Px, b0: Px, b1: Px| (b0 - a1).max(a0 - b1);
        let end = |rect: Rect| (rect.origin.x + rect.size.width, rect.origin.y + rect.size.height);
        let ((ax, ay), (bx, by)) = (end(a), end(b));
        let across = gap(a.origin.x, ax, b.origin.x, bx);
        let down = gap(a.origin.y, ay, b.origin.y, by);
        let near = self.spacing.max(0.0);
        (across < 0.0 && down <= near) || (down < 0.0 && across <= near)
    }
}

/// One pane of a slab: its box in the coordinates of the command that
/// carries it, and its own corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlabPane {
    pub rect: Rect,
    pub corners: Corners,
}

/// The panes of one piece, as a draw command carries them. The later of
/// two is the higher one under [`SeamKind::Step`].
#[derive(Clone, Debug, PartialEq)]
pub struct GlassSlab {
    pub panes: Vec<SlabPane>,
    pub join: GlassJoin,
}

/// A box in device pixels, `[x0, y0, x1, y1)`.
pub type Quad = (i64, i64, i64, i64);

/// One stroke, the four floats a shader reads: see the `CODE_*` numbers.
pub type Stroke = [f32; 4];

/// The most strokes a slab carries — the length of the uniform array the
/// GL tiers read them from.
pub const MAX_STROKES: usize = 64;

/// `(line, from, to, code)`: a straight edge. `+0` faces right, `+1`
/// left, `+2` down, `+3` up: the side the outside is on.
pub const CODE_EDGE: u32 = 0;
/// `(cx, cy, radius, code)`: a convex quarter arc. `+1` when its corner
/// is to the LEFT of the centre, `+2` when it is ABOVE.
pub const CODE_CONVEX: u32 = 4;
/// The same for a concave arc, whose centre is outside the glass.
pub const CODE_CONCAVE: u32 = 8;
/// `(line, from, to, code)`: a groove. `+1` when it runs across (its
/// line is a y), `+2` when it runs out into the outline at `from`, `+4`
/// at `to`.
pub const CODE_GROOVE: u32 = 16;
/// A step, with the bits of a groove, and `+8` when the HIGHER side is
/// the one past the line (right of it, or below), `+64` when it stops at
/// another seam at `from`, `+128` at `to`.
pub const CODE_STEP: u32 = 32;

/// A slab ready to shade.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cut {
    /// The outline first, then the seams.
    pub strokes: Vec<Stroke>,
    /// The boxes to shade. They cover the piece and never each other, so
    /// one capture serves them all and no pixel is laid twice.
    pub quads: Vec<Quad>,
    /// The box around them.
    pub bounds: Quad,
}

/// What the strokes answer for one point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contour {
    /// Signed distance to the outline: negative inside.
    pub sdf: f64,
    /// The way out, a unit vector.
    pub normal: (f64, f64),
    /// The way the worked surface falls here, times how steep it is,
    /// `0..=1`.
    pub slope: (f64, f64),
    /// How much of a seam there is here, `0..=1`: one on its line, on
    /// both sides alike.
    pub seam: f64,
}

/// The profile of a worked edge: how far down the surface is at `t` half
/// bands from the line. It is level at the line and where it ends, and
/// it grows steep from nothing there, so the light on it has no edge.
fn dip(t: f64) -> f64 {
    let c = (1.0 - t * t).max(0.0);
    c * c * c
}

/// How steep [`dip`] is, `0..=1`: its derivative over the greatest one,
/// `6t(1 - t²)²` over what it is at `1 / √5`.
fn dip_slope(t: f64) -> f64 {
    let c = (1.0 - t * t).max(0.0);
    DIP_STEEPEST * t * c * c
}

/// What makes the steepest of [`dip_slope`] one.
pub const DIP_STEEPEST: f64 = 3.493_856;

/// Reads a point against the strokes. `width` is the seam's band and
/// `fade` how long a seam takes to run out into the outline, both in
/// device px. No width works nothing.
///
/// The seams are ONE surface. Each is a dip of the same profile, and dips
/// are joined as `1 - (1 - a)(1 - b)`, which is level wherever either is
/// at its bottom: where two meet they flow into one another.
pub fn contour(strokes: &[Stroke], point: (f64, f64), width: f64, fade: f64) -> Contour {
    let mut near = f64::INFINITY;
    let mut out = Contour { sdf: f64::INFINITY, normal: (0.0, 0.0), slope: (0.0, 0.0), seam: 0.0 };
    let half = (width / 2.0).max(0.5);
    // what is left of the surface's height, and the way it falls
    let mut left = 1.0;
    let mut slope = (0.0, 0.0);
    for stroke in strokes {
        let [a, b, c, code] = stroke.map(f64::from);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a small whole code")]
        let code = code as u32;
        if code < CODE_CONVEX {
            let down = code >= 2;
            let (across, along) = if down { (point.1, point.0) } else { (point.0, point.1) };
            if along < b || along > c {
                continue;
            }
            let side = if code.is_multiple_of(2) { 1.0 } else { -1.0 };
            let sdf = (across - a) * side;
            if sdf.abs() < near {
                near = sdf.abs();
                out.sdf = sdf;
                out.normal = if down { (0.0, side) } else { (side, 0.0) };
            }
        } else if code < CODE_GROOVE {
            let sign = |bit: u32| if code & bit == 0 { 1.0 } else { -1.0 };
            let away = (point.0 - a, point.1 - b);
            if away.0 * sign(1) < 0.0 || away.1 * sign(2) < 0.0 {
                continue;
            }
            let length = away.0.hypot(away.1);
            let turn = if code < CODE_CONCAVE { 1.0 } else { -1.0 };
            let sdf = (length - c) * turn;
            if sdf.abs() < near {
                near = sdf.abs();
                out.sdf = sdf;
                let unit = turn / length.max(1e-5);
                out.normal = (away.0 * unit, away.1 * unit);
            }
        } else {
            let flat = code & 1 != 0;
            let (across, along) = if flat { (point.1, point.0) } else { (point.0, point.1) };
            if along < b || along > c {
                continue;
            }
            let away = (across - a) / half;
            if away.abs() >= 1.0 {
                continue;
            }
            // how much of it there is this far along, and how that grows
            let ends = |run: f64, room: f64| {
                let x = (room / run.max(1.0)).clamp(0.0, 1.0);
                (x * x * (3.0 - 2.0 * x), 6.0 * x * (1.0 - x) / run.max(1.0))
            };
            let run = |out: u32, stop: u32| {
                if code & out != 0 {
                    fade
                } else if code >= CODE_STEP && code & stop != 0 {
                    half
                } else {
                    0.0
                }
            };
            let (first, last) = (run(2, 64), run(4, 128));
            let (one, up) = if first > 0.0 { ends(first, along - b) } else { (1.0, 0.0) };
            let (other, down) = if last > 0.0 { ends(last, c - along) } else { (1.0, 0.0) };
            let held = one * other;
            if code >= CODE_STEP {
                let falls = if code & 8 == 0 { 1.0 } else { -1.0 };
                let steep = falls * dip(away) * held;
                slope = if flat { (slope.0, slope.1 + steep) } else { (slope.0 + steep, slope.1) };
                left *= 1.0 - dip(away) * held;
                continue;
            }
            let deep = dip(away);
            // it falls toward its line, and along it as it fills
            let over = -away.signum() * dip_slope(away.abs()) * held;
            let along = deep * (up * other - down * one) * half * DIP_STEEPEST / 6.0;
            let fall = if flat { (along, over) } else { (over, along) };
            let keep = 1.0 - deep * held;
            slope = (slope.0 * keep + fall.0 * left, slope.1 * keep + fall.1 * left);
            left *= keep;
        }
    }
    if width > 0.0 {
        let most = slope.0.hypot(slope.1).max(1.0);
        out.slope = (slope.0 / most, slope.1 / most);
        out.seam = 1.0 - left;
    }
    out
}

/// A box of `rect` in device pixels, snapped the way every other box is.
fn snap(rect: Rect, factor: f64) -> Quad {
    let (x, y) = (rect.origin.x * factor, rect.origin.y * factor);
    let (w, h) = (rect.size.width * factor, rect.size.height * factor);
    #[expect(clippy::cast_possible_truncation, reason = "device pixels")]
    let near = |value: f64| value.round() as i64;
    (near(x), near(y), near(x + w), near(y + h))
}

/// The plane cut at every edge of some boxes, each cell in or out.
struct Grid {
    xs: Vec<i64>,
    ys: Vec<i64>,
    solid: Vec<bool>,
}

impl Grid {
    fn of(boxes: &[Quad]) -> Grid {
        let lines = |pick: fn(&Quad) -> [i64; 2]| {
            let mut all: Vec<i64> = boxes.iter().flat_map(pick).collect();
            all.sort_unstable();
            all.dedup();
            all
        };
        let (xs, ys) = (lines(|b| [b.0, b.2]), lines(|b| [b.1, b.3]));
        let mut grid = Grid { solid: vec![false; (xs.len() - 1) * (ys.len() - 1)], xs, ys };
        for row in 0..grid.rows() {
            for column in 0..grid.columns() {
                let (x, y) = (grid.xs[column], grid.ys[row]);
                let inside = boxes.iter().any(|b| b.0 <= x && x < b.2 && b.1 <= y && y < b.3);
                let at = grid.at(column, row);
                grid.solid[at] = inside;
            }
        }
        grid
    }

    fn columns(&self) -> usize {
        self.xs.len() - 1
    }

    fn rows(&self) -> usize {
        self.ys.len() - 1
    }

    fn at(&self, column: usize, row: usize) -> usize {
        row * self.columns() + column
    }

    fn is_solid(&self, column: i64, row: i64) -> bool {
        let (Ok(column), Ok(row)) = (usize::try_from(column), usize::try_from(row)) else {
            return false;
        };
        column < self.columns() && row < self.rows() && self.solid[self.at(column, row)]
    }

    /// Fills every gap of at most `near` between two solid cells of one
    /// row or one column, until none is left. Going on until nothing
    /// changes is what closes the pinhole where gaps cross.
    fn bridge(&mut self, near: i64) {
        loop {
            let mut grew = false;
            for flat in [true, false] {
                let (lanes, cells) =
                    if flat { (self.rows(), self.columns()) } else { (self.columns(), self.rows()) };
                for lane in 0..lanes {
                    let mut last: Option<usize> = None;
                    for cell in 0..cells {
                        let at = if flat { self.at(cell, lane) } else { self.at(lane, cell) };
                        if !self.solid[at] {
                            continue;
                        }
                        if let Some(last) = last.filter(|last| last + 1 < cell) {
                            let lines = if flat { &self.xs } else { &self.ys };
                            if lines[cell] - lines[last + 1] <= near {
                                for between in last + 1..cell {
                                    let at = if flat {
                                        self.at(between, lane)
                                    } else {
                                        self.at(lane, between)
                                    };
                                    self.solid[at] = true;
                                }
                                grew = true;
                            }
                        }
                        last = Some(cell);
                    }
                }
            }
            if !grew {
                return;
            }
        }
    }

    /// The solid cells as boxes that never overlap: each row's runs,
    /// joined with the row above when they span the same columns.
    fn boxes(&self) -> Vec<Quad> {
        let mut done: Vec<Quad> = Vec::new();
        let mut open: Vec<Quad> = Vec::new();
        for row in 0..self.rows() {
            let (y0, y1) = (self.ys[row], self.ys[row + 1]);
            let mut runs: Vec<Quad> = Vec::new();
            for column in 0..self.columns() {
                if !self.solid[self.at(column, row)] {
                    continue;
                }
                let (x0, x1) = (self.xs[column], self.xs[column + 1]);
                match runs.last_mut() {
                    Some(run) if run.2 == x0 => run.2 = x1,
                    _ => runs.push((x0, y0, x1, y1)),
                }
            }
            for run in &mut runs {
                if let Some(at) = open.iter().position(|b| (b.0, b.2, b.3) == (run.0, run.2, y0)) {
                    run.1 = open.swap_remove(at).1;
                }
            }
            done.append(&mut open);
            open = runs;
        }
        done.append(&mut open);
        done.sort_unstable_by_key(|b| (b.1, b.0));
        done
    }

    /// The loops around the solid cells, as corners in order, the glass
    /// to the right of the way they run. Two cells that share only a
    /// corner stay two pieces there.
    fn loops(&self) -> Vec<Vec<(i64, i64)>> {
        // where each boundary edge leads, by the grid point it leaves and
        // its direction: right, down, left, up
        const WAYS: [(i64, i64); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];
        let (wide, tall) = (self.xs.len(), self.ys.len());
        let mut edges = vec![[false; 4]; wide * tall];
        for row in 0..self.rows() {
            for column in 0..self.columns() {
                if !self.solid[self.at(column, row)] {
                    continue;
                }
                #[expect(clippy::cast_possible_wrap, reason = "a small grid")]
                let (c, r) = (column as i64, row as i64);
                for (way, open, from) in [
                    (0, !self.is_solid(c, r - 1), (column, row)),
                    (1, !self.is_solid(c + 1, r), (column + 1, row)),
                    (2, !self.is_solid(c, r + 1), (column + 1, row + 1)),
                    (3, !self.is_solid(c - 1, r), (column, row + 1)),
                ] {
                    if open {
                        edges[from.1 * wide + from.0][way] = true;
                    }
                }
            }
        }
        let mut loops = Vec::new();
        for start in 0..wide * tall {
            for first in 0..4 {
                if !edges[start][first] {
                    continue;
                }
                let (mut at, mut way) = (start, first);
                let mut corners: Vec<(i64, i64)> = Vec::new();
                loop {
                    edges[at][way] = false;
                    #[expect(clippy::cast_possible_wrap, clippy::cast_sign_loss, clippy::cast_possible_truncation, reason = "a small grid")]
                    let next = (at as i64 + WAYS[way].0 + WAYS[way].1 * wide as i64) as usize;
                    at = next;
                    // a right turn hugs the cell the edge belongs to, which
                    // is what keeps two cells that share a corner apart
                    let turned = [(way + 1) % 4, way, (way + 3) % 4]
                        .into_iter()
                        .find(|turn| edges[at][*turn]);
                    // back where it began: nothing left to follow, or the
                    // hug itself is the edge the loop opened with
                    let closing = at == start && (turned.is_none() || (way + 1) % 4 == first);
                    let next_way = if closing { first } else { turned.unwrap_or(first) };
                    if next_way != way {
                        corners.push((self.xs[at % wide], self.ys[at / wide]));
                    }
                    if closing || turned.is_none() {
                        break;
                    }
                    way = next_way;
                }
                loops.push(corners);
            }
        }
        loops
    }
}

/// A corner of the outline: where, whether the glass bends around the
/// outside there, and its radius.
#[derive(Clone, Copy)]
struct Corner {
    at: (i64, i64),
    concave: bool,
    radius: f64,
}

/// A seam between two panes before it is a stroke.
#[derive(Clone, Copy)]
struct Seam {
    /// Runs across: its line is a y.
    flat: bool,
    line: f64,
    from: i64,
    to: i64,
    /// The pane past the line is the later one.
    past_is_higher: bool,
}

impl GlassSlab {
    /// The same slab, moved.
    #[must_use]
    pub fn shifted(&self, dx: Px, dy: Px) -> GlassSlab {
        self.mapped(
            |rect| Rect {
                origin: crate::layout::Point { x: rect.origin.x + dx, y: rect.origin.y + dy },
                size: rect.size,
            },
            |corners| corners,
        )
    }

    /// The same slab with every pane's box and corners put through a map.
    #[must_use]
    pub fn mapped(&self, rect: impl Fn(Rect) -> Rect, corners: impl Fn(Corners) -> Corners) -> GlassSlab {
        GlassSlab {
            panes: self
                .panes
                .iter()
                .map(|pane| SlabPane { rect: rect(pane.rect), corners: corners(pane.corners) })
                .collect(),
            join: self.join,
        }
    }

    /// The box around the panes, in the units they are in.
    pub fn bounds(&self) -> Rect {
        let mut low = (f64::INFINITY, f64::INFINITY);
        let mut high = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for pane in &self.panes {
            let Rect { origin, size } = pane.rect;
            low = (low.0.min(origin.x), low.1.min(origin.y));
            high = (high.0.max(origin.x + size.width), high.1.max(origin.y + size.height));
        }
        Rect {
            origin: crate::layout::Point { x: low.0, y: low.1 },
            size: crate::layout::Size { width: high.0 - low.0, height: high.1 - low.1 },
        }
    }

    /// The piece at `factor` device px to the logical one. `None` when it
    /// is nothing, or more intricate than [`MAX_STROKES`] can say: the
    /// panes are then painted one by one, as they are out of a container.
    pub fn cut(&self, factor: f64) -> Option<Cut> {
        let panes: Vec<(Quad, Corners)> = self
            .panes
            .iter()
            .map(|pane| (snap(pane.rect, factor), pane.corners * factor))
            .filter(|(b, _)| b.2 > b.0 && b.3 > b.1)
            .map(|(b, corners)| {
                #[expect(clippy::cast_precision_loss, reason = "device pixels")]
                let own = corners.clamped((b.2 - b.0) as f64, (b.3 - b.1) as f64);
                (b, own)
            })
            .collect();
        if panes.is_empty() {
            return None;
        }
        // the snap may widen a gap by a pixel, and a pane that was found
        // to join in logical px still joins
        #[expect(clippy::cast_possible_truncation, reason = "device pixels")]
        let near = (self.join.spacing.max(0.0) * factor).ceil() as i64 + 1;
        let boxes: Vec<Quad> = panes.iter().map(|(b, _)| *b).collect();
        let mut grid = Grid::of(&boxes);
        grid.bridge(near);

        let mut strokes = Vec::new();
        let mut fillets = Vec::new();
        let mut hollows = Vec::new();
        for corners in grid.loops() {
            let corners = self.rounded(&corners, &panes, factor);
            outline(&corners, &mut strokes);
            for corner in corners.iter().filter(|corner| corner.concave) {
                hollows.push((corner.at, corner.radius));
            }
            fillets.extend(filled(&corners));
        }
        if self.join.seam.kind != SeamKind::Smooth && self.join.seam.width > 0.0 {
            seams(&boxes, near, &hollows, self.join.seam.kind, &mut strokes);
        }
        if strokes.len() > MAX_STROKES {
            return None;
        }
        // the concave corners add glass past the boxes: cut again with
        // them in, so that no two quads cover one pixel
        let mut covered = grid.boxes();
        covered.extend(fillets);
        let quads = Grid::of(&covered).boxes();
        let bounds = quads.iter().fold(quads[0], |all, b| {
            (all.0.min(b.0), all.1.min(b.1), all.2.max(b.2), all.3.max(b.3))
        });
        Some(Cut { strokes, quads, bounds })
    }

    /// The corners of one loop with their radii: a pane's own where the
    /// outline turns at that pane's corner, the fillet where it turns
    /// inward, and each cut down until its two edges hold it.
    fn rounded(&self, points: &[(i64, i64)], panes: &[(Quad, Corners)], factor: f64) -> Vec<Corner> {
        let count = points.len();
        let mut corners: Vec<Corner> = (0..count)
            .map(|index| {
                let (before, at, after) =
                    (points[(index + count - 1) % count], points[index], points[(index + 1) % count]);
                let turn = (at.0 - before.0) * (after.1 - at.1) - (at.1 - before.1) * (after.0 - at.0);
                // the glass is on the right, so a right turn goes around it
                let concave = turn < 0;
                let radius = if concave {
                    self.join.fillet.max(0.0) * factor
                } else {
                    panes
                        .iter()
                        .filter_map(|(b, own)| match at {
                            _ if at == (b.0, b.1) => Some(own.top_left),
                            _ if at == (b.2, b.1) => Some(own.top_right),
                            _ if at == (b.2, b.3) => Some(own.bottom_right),
                            _ if at == (b.0, b.3) => Some(own.bottom_left),
                            _ => None,
                        })
                        .fold(0.0, f64::max)
                };
                Corner { at, concave, radius }
            })
            .collect();
        let mut held = vec![1.0f64; count];
        for index in 0..count {
            let next = (index + 1) % count;
            let (a, b) = (corners[index], corners[next]);
            #[expect(clippy::cast_precision_loss, reason = "device pixels")]
            let length = ((a.at.0 - b.at.0).abs() + (a.at.1 - b.at.1).abs()) as f64;
            let asked = a.radius + b.radius;
            if asked > length {
                let share = length / asked;
                held[index] = held[index].min(share);
                held[next] = held[next].min(share);
            }
        }
        for (corner, share) in corners.iter_mut().zip(held) {
            corner.radius *= share;
        }
        corners
    }
}

/// The strokes of one loop: every edge between its corners' arcs, and
/// every arc.
#[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "device pixels")]
fn outline(corners: &[Corner], strokes: &mut Vec<Stroke>) {
    let count = corners.len();
    for index in 0..count {
        let (a, b) = (corners[index], corners[(index + 1) % count]);
        let way = ((b.at.0 - a.at.0).signum(), (b.at.1 - a.at.1).signum());
        let flat = way.1 == 0;
        // the outside is on the left of the way the loop runs
        let side = match way {
            (1, _) => 3,
            (-1, _) => 2,
            (_, 1) => 0,
            _ => 1,
        };
        let (line, start, end, ahead) = if flat {
            (a.at.1, a.at.0 as f64, b.at.0 as f64, way.0 as f64)
        } else {
            (a.at.0, a.at.1 as f64, b.at.1 as f64, way.1 as f64)
        };
        let (start, end) = (start + a.radius * ahead, end - b.radius * ahead);
        if (end - start) * ahead > 1e-3 {
            strokes.push([
                line as f32,
                start.min(end) as f32,
                start.max(end) as f32,
                (CODE_EDGE + side) as f32,
            ]);
        }
        // the arc at `b`, from this edge to the next
        let after = corners[(index + 2) % count];
        let turn = ((after.at.0 - b.at.0).signum(), (after.at.1 - b.at.1).signum());
        // the centre is one radius back along this edge and one along the
        // next, for a convex corner inside the glass and for a concave
        // one outside it
        let centre = (
            b.at.0 as f64 + (turn.0 - way.0) as f64 * b.radius,
            b.at.1 as f64 + (turn.1 - way.1) as f64 * b.radius,
        );
        let left = u32::from(way.0 - turn.0 < 0);
        let above = u32::from(way.1 - turn.1 < 0);
        let base = if b.concave { CODE_CONCAVE } else { CODE_CONVEX };
        strokes.push([
            centre.0 as f32,
            centre.1 as f32,
            b.radius as f32,
            (base + left + 2 * above) as f32,
        ]);
    }
}

/// The boxes the concave corners of one loop fill.
#[expect(clippy::cast_possible_truncation, reason = "device pixels")]
fn filled(corners: &[Corner]) -> impl Iterator<Item = Quad> {
    let count = corners.len();
    (0..count).filter_map(move |index| {
        let corner = corners[index];
        let reach = corner.radius.ceil() as i64;
        if !corner.concave || reach == 0 {
            return None;
        }
        let (before, after) = (corners[(index + count - 1) % count].at, corners[(index + 1) % count].at);
        let (x, y) = corner.at;
        let dx = (before.0 - x).signum() + (after.0 - x).signum();
        let dy = (before.1 - y).signum() + (after.1 - y).signum();
        let (x1, y1) = (x + dx * reach, y + dy * reach);
        Some((x.min(x1), y.min(y1), x.max(x1), y.max(y1)))
    })
}

/// The strokes of the seams: one along the middle of every gap that was
/// joined and every edge two panes share.
#[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "device pixels")]
fn seams(boxes: &[Quad], near: i64, hollows: &[((i64, i64), f64)], kind: SeamKind, strokes: &mut Vec<Stroke>) {
    let mut found: Vec<Seam> = Vec::new();
    // the box with x and y in the order the seam's own axes take
    let turned = |b: Quad, flat: bool| if flat { (b.1, b.0, b.3, b.2) } else { b };
    for flat in [true, false] {
        for (first, a) in boxes.iter().enumerate() {
            for (second, b) in boxes.iter().enumerate() {
                let (a, b) = (turned(*a, flat), turned(*b, flat));
                let (from, to) = (a.1.max(b.1), a.3.min(b.3));
                if first == second || to <= from || b.0 < a.2 || b.0 - a.2 > near {
                    continue;
                }
                // another pane standing in the gap has seams of its own
                let blocked = boxes.iter().any(|c| {
                    let c = turned(*c, flat);
                    c.0 < b.0 && c.2 > a.2 && c.1 < to && c.3 > from
                });
                if blocked {
                    continue;
                }
                found.push(Seam {
                    flat,
                    line: (a.2 + b.0) as f64 / 2.0,
                    from,
                    to,
                    past_is_higher: second > first,
                });
            }
        }
    }
    // seams that go on in one line are one seam
    found.sort_by(|a, b| {
        (a.flat, a.from).cmp(&(b.flat, b.from)).then(a.line.total_cmp(&b.line))
    });
    let mut whole: Vec<Seam> = Vec::new();
    for seam in found {
        let goes_on = whole.iter_mut().find(|kept| {
            kept.flat == seam.flat
                && (kept.line - seam.line).abs() <= 1.0
                && seam.from - kept.to <= near
                && (kind == SeamKind::Chamfer || kept.past_is_higher == seam.past_is_higher)
        });
        match goes_on {
            Some(kept) => kept.to = kept.to.max(seam.to),
            None => whole.push(seam),
        }
    }
    let base = if kind == SeamKind::Step { CODE_STEP } else { CODE_GROOVE };
    for seam in &whole {
        // an end that stops short of another seam by the gap they share
        // runs on to it
        let meets = |end: i64| {
            whole.iter().find(|other| {
                other.flat != seam.flat
                    && (other.line - end as f64).abs() <= near as f64
                    && (other.from - near) as f64 <= seam.line
                    && seam.line <= (other.to + near) as f64
            })
        };
        // an end at a concave corner runs on past it, to where the arc
        // has become the straight edge the seam was the line of: on the
        // way the seam fills and the edge of the piece takes over
        let out = |end: i64| {
            let found = hollows.iter().find(|(hollow, _)| {
                let (across, along) = if seam.flat { (hollow.1, hollow.0) } else { *hollow };
                (along - end).abs() <= near && (across as f64 - seam.line).abs() <= near as f64
            });
            found.filter(|_| meets(end).is_none()).map(|(_, radius)| *radius)
        };
        let reach = |end: i64, way: f64| match meets(end) {
            Some(other) if way < 0.0 => other.line.min(end as f64),
            Some(other) => other.line.max(end as f64),
            None => end as f64 + way * out(end).unwrap_or(0.0),
        };
        let (from, to) = (reach(seam.from, -1.0), reach(seam.to, 1.0));
        let mut code = base + u32::from(seam.flat);
        code += 2 * u32::from(out(seam.from).is_some()) + 4 * u32::from(out(seam.to).is_some());
        if kind == SeamKind::Step {
            code += 8 * u32::from(seam.past_is_higher);
            code += 64 * u32::from(meets(seam.from).is_some()) + 128 * u32::from(meets(seam.to).is_some());
        }
        strokes.push([seam.line as f32, from as f32, to as f32, code as f32]);
    }
}

#[cfg(test)]
#[path = "slab_tests.rs"]
mod tests;
