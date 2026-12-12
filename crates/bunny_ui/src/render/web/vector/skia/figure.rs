use super::{SkiaMatrix, SkiaPath, SkiaShape};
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
        }
    }

    /// The figure drawn `dx`, `dy` device pixels further, as a canvas whose origin moved draws
    /// it: the matrix takes the move, and a device path moves point by point.
    #[must_use]
    pub fn moved(&self, dx: f32, dy: f32) -> Self {
        let path = |path: &SkiaPath| path.transformed(SkiaMatrix::translate(dx, dy));
        match self {
            Self::Path(device) => Self::Path(path(device)),
            Self::Hair(device, cap) => Self::Hair(path(device), *cap),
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
}
