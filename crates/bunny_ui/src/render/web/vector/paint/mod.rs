mod gradient;
mod pattern;

use crate::render::web::vector::color::{Color, Premultiplied};
use crate::render::web::vector::composite::Rgba;
use crate::render::web::vector::transform::Transform;

pub use gradient::{Gradient, GradientError, GradientKind, Spread, Stop};
pub use pattern::{Filter, Pattern, Repeat};

pub(crate) use pattern::{Edge, Image};

/// What fills a shape. Gradients and patterns carry the transform from their own space to the
/// device, which Canvas takes from the current matrix when filling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Paint<'a> {
    Solid(Color),
    Gradient(&'a Gradient, Transform),
    Pattern(Pattern<'a>),
}

/// Colors for a run of pixels, premultiplied, sampled at pixel centers.
pub(crate) trait Shader {
    fn shade(&self, x: i32, y: i32, out: &mut [Rgba]);

    /// The color of every pixel, when it never changes.
    fn constant(&self) -> Option<Rgba> {
        None
    }

    /// Whether Chrome dithers what the shader paints, as it does every gradient.
    fn dithers(&self) -> bool {
        false
    }

    /// Premultiplied bytes for a run, when the shader makes them without floats; `false` when
    /// it cannot, and `out` is then left as it was.
    fn shade_bytes(&self, _x: i32, _y: i32, _out: &mut [Premultiplied]) -> bool {
        false
    }
}

pub(crate) trait ShaderVisitor {
    type Output;

    fn visit<S: Shader>(self, shader: &S) -> Self::Output;
}

pub(crate) struct Solid(pub(crate) Rgba);

impl Shader for Solid {
    fn shade(&self, _x: i32, _y: i32, out: &mut [Rgba]) {
        out.fill(self.0);
    }

    fn constant(&self) -> Option<Rgba> {
        Some(self.0)
    }
}

impl Paint<'_> {
    pub(crate) fn dispatch<V: ShaderVisitor>(&self, visitor: V) -> V::Output {
        match self {
            Self::Solid(color) => visitor.visit(&Solid(color.premultiplied())),
            Self::Gradient(gradient, transform) => gradient.dispatch(*transform, visitor),
            Self::Pattern(pattern) => match Image::pattern(pattern) {
                Some(image) => visitor.visit(&image),
                None => visitor.visit(&Solid([0.0; 4])),
            },
        }
    }
}
