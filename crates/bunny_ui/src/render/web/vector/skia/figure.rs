use super::{SkiaMatrix, SkiaPath, SkiaPoint, SkiaShape};
use crate::render::web::vector::stroke::LineCap;

/// A [`SkiaShape`] that owns its path: one draw call kept to be drawn later, wherever the
/// canvas then stands.
#[derive(Debug, Clone, PartialEq)]
pub enum SkiaFigure {
    Path(SkiaPath),
    Rect([f32; 4], SkiaMatrix),
    Oval([f32; 4], SkiaMatrix),
    Crisp([f32; 4], SkiaMatrix),
    Hair(SkiaPath, LineCap),
    Frame([f32; 4], f32, SkiaMatrix),
    /// A [`SkiaFigure::Path`] moved `by` device pixels: its points stay as recorded and the
    /// moves add up, to be mapped through once.
    MovedPath(SkiaPath, SkiaPoint),
    /// A [`SkiaFigure::Hair`] moved `by` device pixels, its points mapped through once.
    MovedHair(SkiaPath, LineCap, SkiaPoint),
}

impl SkiaShape<'_> {
    pub fn to_figure(&self) -> SkiaFigure {
        match *self {
            Self::Path(path) => SkiaFigure::Path(path.clone()),
            Self::Rect(rect, matrix) => SkiaFigure::Rect(rect, matrix),
            Self::Oval(rect, matrix) => SkiaFigure::Oval(rect, matrix),
            Self::Crisp(rect, matrix) => SkiaFigure::Crisp(rect, matrix),
            Self::Hair(path, cap) => SkiaFigure::Hair(path.clone(), cap),
            Self::Frame(rect, width, matrix) => SkiaFigure::Frame(rect, width, matrix),
            Self::MovedPath(path, by) => SkiaFigure::MovedPath(path.clone(), by),
            Self::MovedHair(path, cap, by) => SkiaFigure::MovedHair(path.clone(), cap, by),
        }
    }
}

impl SkiaFigure {
    pub const fn shape(&self) -> SkiaShape<'_> {
        match self {
            Self::Path(path) => SkiaShape::Path(path),
            Self::Rect(rect, matrix) => SkiaShape::Rect(*rect, *matrix),
            Self::Oval(rect, matrix) => SkiaShape::Oval(*rect, *matrix),
            Self::Crisp(rect, matrix) => SkiaShape::Crisp(*rect, *matrix),
            Self::Hair(path, cap) => SkiaShape::Hair(path, *cap),
            Self::Frame(rect, width, matrix) => SkiaShape::Frame(*rect, *width, *matrix),
            Self::MovedPath(path, by) => SkiaShape::MovedPath(path, *by),
            Self::MovedHair(path, cap, by) => SkiaShape::MovedHair(path, *cap, *by),
        }
    }

    /// The figure drawn `dx`, `dy` device pixels further, as a canvas whose origin moved draws
    /// it: the matrix takes the move. A path keeps its points and gathers the moves, so that it
    /// is mapped once through their sum, as Skia plays a recorded `drawPath` back through the
    /// one matrix the canvas's translations concatenate to; moving the points at each step
    /// would round them twice.
    #[must_use]
    pub fn moved(&self, dx: f32, dy: f32) -> Self {
        let step = SkiaPoint::new(dx, dy);
        match self {
            Self::Path(path) => Self::MovedPath(path.clone(), step),
            Self::Hair(path, cap) => Self::MovedHair(path.clone(), *cap, step),
            Self::MovedPath(path, by) => Self::MovedPath(path.clone(), *by + step),
            Self::MovedHair(path, cap, by) => Self::MovedHair(path.clone(), *cap, *by + step),
            Self::Rect(rect, matrix) => Self::Rect(*rect, matrix.then_translate(dx, dy)),
            Self::Oval(rect, matrix) => Self::Oval(*rect, matrix.then_translate(dx, dy)),
            Self::Crisp(rect, matrix) => Self::Crisp(*rect, matrix.then_translate(dx, dy)),
            Self::Frame(rect, width, matrix) => {
                Self::Frame(*rect, *width, matrix.then_translate(dx, dy))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::web::vector::raster::{FillRule, IntRect, Span, SpanSink};
    use crate::render::web::vector::skia::{SkiaPoint, SkiaVerb};

    #[derive(Default)]
    struct Spans(Vec<(i32, i32, u32, u8)>);

    impl SpanSink for Spans {
        fn span(&mut self, span: Span) {
            self.0.push((span.x, span.y, span.len, span.coverage));
        }
    }

    fn figures() -> Vec<SkiaFigure> {
        let mut star = SkiaPath::new(FillRule::EvenOdd);
        star.push(SkiaVerb::Move(SkiaPoint::new(5.25, 1.125)));
        star.push(SkiaVerb::Line(SkiaPoint::new(9.125, 12.75)));
        star.push(SkiaVerb::Quad(
            SkiaPoint::new(4.0, 8.0),
            SkiaPoint::new(0.625, 4.375),
        ));
        star.push(SkiaVerb::Conic(
            SkiaPoint::new(3.0, 1.0),
            SkiaPoint::new(8.0, 3.0),
            0.7,
        ));
        star.push(SkiaVerb::Cubic(
            SkiaPoint::new(9.0, 6.0),
            SkiaPoint::new(2.0, 9.0),
            SkiaPoint::new(5.25, 1.125),
        ));
        star.push(SkiaVerb::Close);
        let matrix = SkiaMatrix {
            sx: 1.5,
            kx: 0.25,
            tx: 2.5,
            ky: -0.5,
            sy: 2.0,
            ty: 3.25,
        };
        vec![
            SkiaFigure::Path(star.clone()),
            SkiaFigure::Path(SkiaPath::rect(1.0, 2.0, 7.5, 9.25, 0)),
            SkiaFigure::Hair(star.clone(), LineCap::Butt),
            SkiaFigure::Hair(star, LineCap::Round),
            SkiaFigure::Rect([1.25, 2.0, 6.0, 5.5], matrix),
            SkiaFigure::Oval([1.25, 2.0, 6.0, 5.5], matrix),
            SkiaFigure::Crisp([1.25, 2.0, 6.0, 5.5], SkiaMatrix::translate(0.5, 0.25)),
            SkiaFigure::Frame([2.0, 2.0, 9.0, 7.0], 1.5, SkiaMatrix::translate(0.5, 0.25)),
        ]
    }

    #[test]
    fn moved_figures_draw_the_same_coverage_whole_pixels_further() {
        let clip = IntRect::new(-40, -40, 80, 80);
        for figure in figures() {
            let (mut here, mut there) = (Spans::default(), Spans::default());
            figure.shape().draw(clip, &mut here);
            figure.moved(7.0, 3.0).shape().draw(clip, &mut there);
            let shifted: Vec<_> = here
                .0
                .iter()
                .map(|&(x, y, n, c)| (x + 7, y + 3, n, c))
                .collect();
            assert_ne!(here.0.len(), 0);
            assert_eq!(there.0, shifted, "{figure:?}");
        }
    }

    /// GitHub's history octicon, its arcs as Chrome's `SkPathBuilder::arcTo` builds them.
    fn octicon() -> SkiaPath {
        let p = SkiaPoint::new;
        let arc = |path: &mut SkiaPath, from, radius, flags, to| {
            path.svg_arc(from, p(radius, radius), 0.0, flags, to);
        };
        let mut path = SkiaPath::new(FillRule::NonZero);
        path.push(SkiaVerb::Move(p(0.427, 1.927)));
        path.push(SkiaVerb::Line(p(1.642, 3.1420002)));
        arc(
            &mut path,
            p(1.642, 3.1420002),
            8.002,
            (true, true),
            p(0.041999936, 8.827),
        );
        arc(
            &mut path,
            p(0.041999936, 8.827),
            0.75,
            (true, true),
            p(1.535, 8.672999),
        );
        arc(
            &mut path,
            p(1.535, 8.672999),
            6.5,
            (true, false),
            p(2.715, 4.214999),
        );
        path.push(SkiaVerb::Line(p(4.073, 5.572999)));
        arc(
            &mut path,
            p(4.073, 5.572999),
            0.25,
            (false, true),
            p(3.896, 6.0),
        );
        path.push(SkiaVerb::Line(p(0.25, 6.0)));
        arc(&mut path, p(0.25, 6.0), 0.25, (false, true), p(0.0, 5.75));
        path.push(SkiaVerb::Line(p(0.0, 2.104)));
        arc(
            &mut path,
            p(0.0, 2.104),
            0.25,
            (false, true),
            p(0.427, 1.927),
        );
        path.push(SkiaVerb::Close);
        path.push(SkiaVerb::Move(p(7.75, 4.0)));
        arc(&mut path, p(7.75, 4.0), 0.75, (false, true), p(8.5, 4.75));
        path.push(SkiaVerb::Line(p(8.5, 7.742)));
        path.push(SkiaVerb::Line(p(10.528, 8.554)));
        arc(
            &mut path,
            p(10.528, 8.554),
            0.75,
            (false, true),
            p(9.971, 9.946),
        );
        path.push(SkiaVerb::Line(p(7.4709997, 8.946)));
        arc(
            &mut path,
            p(7.4709997, 8.946),
            0.751,
            (false, true),
            p(7.0, 8.25),
        );
        path.push(SkiaVerb::Line(p(7.0, 4.75)));
        arc(&mut path, p(7.0, 4.75), 0.75, (false, true), p(7.75, 4.0));
        path.push(SkiaVerb::Close);
        path.resolve_convexity();
        path
    }

    #[test]
    fn a_path_moved_onto_the_page_and_into_its_tile_is_mapped_once() {
        // the octicon of an inline svg at 674, 312, in the tile from 508, 254: Chrome maps its
        // points through 166, 58 once, and a path moved there in two steps rounds differently
        let tiles = crate::render::web::vector::skia::ChromeTiles::SOFTWARE;
        let (ox, oy) = (tiles.origin(674), tiles.origin(312));
        let figure = SkiaFigure::Path(octicon()).moved(674.0, 312.0);
        let figure = figure.moved(-ox as f32, -oy as f32);
        let mut spans = Spans::default();
        figure
            .shape()
            .draw(IntRect::new(0, 0, 256, 256), &mut spans);
        let mut coverage = [[0u8; 16]; 16];
        for (x, y, len, c) in spans.0 {
            for x in x..x + len as i32 {
                coverage[(y + oy - 312) as usize][(x + ox - 674) as usize] = c;
            }
        }
        // Chrome's pixels, read back to coverage; 254 there may be 255, which blend alike
        let chrome: [[u8; 16]; 16] = [
            [0, 0, 0, 0, 56, 143, 201, 241, 241, 203, 144, 60, 0, 0, 0, 0],
            [
                19, 0, 12, 159, 254, 254, 216, 150, 146, 194, 242, 254, 164, 13, 0, 0,
            ],
            [
                212, 21, 182, 254, 163, 26, 0, 0, 0, 0, 1, 147, 254, 183, 3, 0,
            ],
            [254, 240, 254, 136, 0, 0, 0, 0, 0, 0, 0, 0, 116, 254, 133, 0],
            [
                254, 254, 237, 31, 0, 0, 0, 211, 89, 0, 0, 0, 0, 167, 250, 37,
            ],
            [
                254, 254, 254, 230, 8, 0, 0, 254, 128, 0, 0, 0, 0, 44, 254, 135,
            ],
            [0, 0, 0, 0, 0, 0, 0, 254, 128, 0, 0, 0, 0, 0, 177, 210],
            [0, 0, 0, 0, 0, 0, 0, 254, 149, 1, 0, 0, 0, 0, 127, 238],
            [
                208, 95, 0, 0, 0, 0, 0, 229, 254, 223, 105, 0, 0, 0, 153, 240,
            ],
            [
                202, 198, 0, 0, 0, 0, 0, 13, 107, 209, 199, 0, 0, 0, 183, 204,
            ],
            [137, 254, 28, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 250, 150],
            [27, 253, 113, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 159, 254, 43],
            [0, 143, 241, 86, 0, 0, 0, 0, 0, 0, 0, 4, 138, 254, 146, 0],
            [0, 6, 196, 254, 159, 30, 0, 0, 0, 0, 28, 198, 254, 163, 2, 0],
            [
                0, 0, 5, 132, 249, 253, 187, 141, 128, 161, 247, 252, 128, 0, 0, 0,
            ],
            [0, 0, 0, 0, 19, 124, 199, 254, 254, 245, 165, 39, 0, 0, 0, 0],
        ];
        let ink = crate::render::web::vector::skia::SkiaColor::new(31, 35, 40, 255);
        let blend = |c| {
            ink.blend(
                [255; 4],
                c,
                crate::render::web::vector::skia::SkiaBlit::Mask,
            )
        };
        for (y, (ours, chrome)) in coverage.iter().zip(chrome).enumerate() {
            for (x, (&ours, chrome)) in ours.iter().zip(chrome).enumerate() {
                assert_eq!(blend(ours), blend(chrome), "pixel {}, {}", 674 + x, 312 + y);
            }
        }
    }
}
