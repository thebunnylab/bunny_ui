use std::marker::PhantomData;

/// Canvas `globalCompositeOperation`: the Porter-Duff operators and the blend modes of
/// Compositing and Blending Level 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Composite {
    #[default]
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

const NAMES: [(Composite, &str); 26] = [
    (Composite::SourceOver, "source-over"),
    (Composite::SourceIn, "source-in"),
    (Composite::SourceOut, "source-out"),
    (Composite::SourceAtop, "source-atop"),
    (Composite::DestinationOver, "destination-over"),
    (Composite::DestinationIn, "destination-in"),
    (Composite::DestinationOut, "destination-out"),
    (Composite::DestinationAtop, "destination-atop"),
    (Composite::Lighter, "lighter"),
    (Composite::Copy, "copy"),
    (Composite::Xor, "xor"),
    (Composite::Multiply, "multiply"),
    (Composite::Screen, "screen"),
    (Composite::Overlay, "overlay"),
    (Composite::Darken, "darken"),
    (Composite::Lighten, "lighten"),
    (Composite::ColorDodge, "color-dodge"),
    (Composite::ColorBurn, "color-burn"),
    (Composite::HardLight, "hard-light"),
    (Composite::SoftLight, "soft-light"),
    (Composite::Difference, "difference"),
    (Composite::Exclusion, "exclusion"),
    (Composite::Hue, "hue"),
    (Composite::Saturation, "saturation"),
    (Composite::Color, "color"),
    (Composite::Luminosity, "luminosity"),
];

impl Composite {
    pub const ALL: [Self; 26] = {
        let mut all = [Self::SourceOver; 26];
        let mut index = 0;
        while index < 26 {
            all[index] = NAMES[index].0;
            index += 1;
        }
        all
    };

    /// Parses the Canvas keyword, such as `"source-over"` or `"color-dodge"`.
    pub fn from_name(name: &str) -> Option<Self> {
        NAMES
            .iter()
            .find(|(_, keyword)| *keyword == name)
            .map(|(composite, _)| *composite)
    }

    pub fn name(self) -> &'static str {
        NAMES
            .iter()
            .find(|(composite, _)| *composite == self)
            .map_or("source-over", |(_, name)| name)
    }

    /// Whether a transparent source leaves the destination alone. The others clear what lies
    /// outside the shape, so they must visit the whole clip region.
    pub const fn is_bounded(self) -> bool {
        !matches!(
            self,
            Self::SourceIn
                | Self::SourceOut
                | Self::DestinationIn
                | Self::DestinationAtop
                | Self::Copy
        )
    }

    pub(crate) fn dispatch<V: BlendVisitor>(self, visitor: V) -> V::Output {
        match self {
            Self::SourceOver => visitor.visit::<SourceOver>(),
            Self::SourceIn => visitor.visit::<SourceIn>(),
            Self::SourceOut => visitor.visit::<SourceOut>(),
            Self::SourceAtop => visitor.visit::<SourceAtop>(),
            Self::DestinationOver => visitor.visit::<DestinationOver>(),
            Self::DestinationIn => visitor.visit::<DestinationIn>(),
            Self::DestinationOut => visitor.visit::<DestinationOut>(),
            Self::DestinationAtop => visitor.visit::<DestinationAtop>(),
            Self::Lighter => visitor.visit::<Lighter>(),
            Self::Copy => visitor.visit::<Copy>(),
            Self::Xor => visitor.visit::<Xor>(),
            Self::Multiply => visitor.visit::<Separable<Multiply>>(),
            Self::Screen => visitor.visit::<Separable<Screen>>(),
            Self::Overlay => visitor.visit::<Separable<Overlay>>(),
            Self::Darken => visitor.visit::<Separable<Darken>>(),
            Self::Lighten => visitor.visit::<Separable<Lighten>>(),
            Self::ColorDodge => visitor.visit::<Separable<ColorDodge>>(),
            Self::ColorBurn => visitor.visit::<Separable<ColorBurn>>(),
            Self::HardLight => visitor.visit::<Separable<HardLight>>(),
            Self::SoftLight => visitor.visit::<Separable<SoftLight>>(),
            Self::Difference => visitor.visit::<Separable<Difference>>(),
            Self::Exclusion => visitor.visit::<Separable<Exclusion>>(),
            Self::Hue => visitor.visit::<NonSeparable<Hue>>(),
            Self::Saturation => visitor.visit::<NonSeparable<Saturation>>(),
            Self::Color => visitor.visit::<NonSeparable<ColorMode>>(),
            Self::Luminosity => visitor.visit::<NonSeparable<Luminosity>>(),
        }
    }
}

/// Premultiplied RGBA in `0..=1`.
pub(crate) type Rgba = [f32; 4];

/// A compositing operator on premultiplied colors: `source` painted onto `backdrop`.
pub(crate) trait Blend {
    const BOUNDED: bool;

    fn blend(source: Rgba, backdrop: Rgba) -> Rgba;
}

pub(crate) trait BlendVisitor {
    type Output;

    fn visit<B: Blend>(self) -> Self::Output;
}

fn porter_duff(source: Rgba, backdrop: Rgba, source_factor: f32, backdrop_factor: f32) -> Rgba {
    std::array::from_fn(|channel| {
        source[channel] * source_factor + backdrop[channel] * backdrop_factor
    })
}

macro_rules! porter_duff {
    ($name:ident, $bounded:expr, |$source:ident, $backdrop:ident| ($fa:expr, $fb:expr)) => {
        pub(crate) struct $name;

        impl Blend for $name {
            const BOUNDED: bool = $bounded;

            fn blend($source: Rgba, $backdrop: Rgba) -> Rgba {
                porter_duff($source, $backdrop, $fa, $fb)
            }
        }
    };
}

porter_duff!(SourceOver, true, |source, backdrop| (1.0, 1.0 - source[3]));
porter_duff!(SourceIn, false, |source, backdrop| (backdrop[3], 0.0));
porter_duff!(SourceOut, false, |source, backdrop| (
    1.0 - backdrop[3],
    0.0
));
porter_duff!(SourceAtop, true, |source, backdrop| (
    backdrop[3],
    1.0 - source[3]
));
porter_duff!(DestinationOver, true, |source, backdrop| (
    1.0 - backdrop[3],
    1.0
));
porter_duff!(DestinationIn, false, |source, backdrop| (0.0, source[3]));
porter_duff!(DestinationOut, true, |source, backdrop| (
    0.0,
    1.0 - source[3]
));
porter_duff!(DestinationAtop, false, |source, backdrop| (
    1.0 - backdrop[3],
    source[3]
));
porter_duff!(Copy, false, |source, backdrop| (1.0, 0.0));
porter_duff!(Xor, true, |source, backdrop| (
    1.0 - backdrop[3],
    1.0 - source[3]
));

pub(crate) struct Lighter;

impl Blend for Lighter {
    const BOUNDED: bool = true;

    fn blend(source: Rgba, backdrop: Rgba) -> Rgba {
        std::array::from_fn(|channel| (source[channel] + backdrop[channel]).min(1.0))
    }
}

fn unpremultiply(color: Rgba) -> [f32; 3] {
    if color[3] <= 0.0 {
        return [0.0; 3];
    }
    std::array::from_fn(|channel| (color[channel] / color[3]).min(1.0))
}

/// Mixes straight colors, then composites the result source-over:
/// `cs × (1 − ab) + cb × (1 − as) + as × ab × B(Cb, Cs)`.
fn mixed(source: Rgba, backdrop: Rgba, mixed: [f32; 3]) -> Rgba {
    let (source_alpha, backdrop_alpha) = (source[3], backdrop[3]);
    let both = source_alpha * backdrop_alpha;
    let mut out = [0.0; 4];
    for channel in 0..3 {
        out[channel] = source[channel] * (1.0 - backdrop_alpha)
            + backdrop[channel] * (1.0 - source_alpha)
            + both * mixed[channel];
    }
    out[3] = source_alpha + backdrop_alpha - both;
    out
}

/// A blend function applied to each channel on its own.
pub(crate) trait Mix {
    fn mix(backdrop: f32, source: f32) -> f32;
}

pub(crate) struct Separable<M>(PhantomData<M>);

impl<M: Mix> Blend for Separable<M> {
    const BOUNDED: bool = true;

    fn blend(source: Rgba, backdrop: Rgba) -> Rgba {
        if source[3] <= 0.0 {
            return backdrop;
        }
        let (straight_source, straight_backdrop) = (unpremultiply(source), unpremultiply(backdrop));
        let blended = std::array::from_fn(|channel| {
            M::mix(straight_backdrop[channel], straight_source[channel])
        });
        mixed(source, backdrop, blended)
    }
}

pub(crate) struct Multiply;
pub(crate) struct Screen;
pub(crate) struct Overlay;
pub(crate) struct Darken;
pub(crate) struct Lighten;
pub(crate) struct ColorDodge;
pub(crate) struct ColorBurn;
pub(crate) struct HardLight;
pub(crate) struct SoftLight;
pub(crate) struct Difference;
pub(crate) struct Exclusion;

fn multiply(backdrop: f32, source: f32) -> f32 {
    backdrop * source
}

fn screen(backdrop: f32, source: f32) -> f32 {
    backdrop + source - backdrop * source
}

fn hard_light(backdrop: f32, source: f32) -> f32 {
    if source <= 0.5 {
        multiply(backdrop, 2.0 * source)
    } else {
        screen(backdrop, 2.0 * source - 1.0)
    }
}

impl Mix for Multiply {
    fn mix(backdrop: f32, source: f32) -> f32 {
        multiply(backdrop, source)
    }
}

impl Mix for Screen {
    fn mix(backdrop: f32, source: f32) -> f32 {
        screen(backdrop, source)
    }
}

impl Mix for Overlay {
    fn mix(backdrop: f32, source: f32) -> f32 {
        hard_light(source, backdrop)
    }
}

impl Mix for Darken {
    fn mix(backdrop: f32, source: f32) -> f32 {
        backdrop.min(source)
    }
}

impl Mix for Lighten {
    fn mix(backdrop: f32, source: f32) -> f32 {
        backdrop.max(source)
    }
}

impl Mix for ColorDodge {
    fn mix(backdrop: f32, source: f32) -> f32 {
        if backdrop <= 0.0 {
            0.0
        } else if source >= 1.0 {
            1.0
        } else {
            (backdrop / (1.0 - source)).min(1.0)
        }
    }
}

impl Mix for ColorBurn {
    fn mix(backdrop: f32, source: f32) -> f32 {
        if backdrop >= 1.0 {
            1.0
        } else if source <= 0.0 {
            0.0
        } else {
            1.0 - ((1.0 - backdrop) / source).min(1.0)
        }
    }
}

impl Mix for HardLight {
    fn mix(backdrop: f32, source: f32) -> f32 {
        hard_light(backdrop, source)
    }
}

impl Mix for SoftLight {
    fn mix(backdrop: f32, source: f32) -> f32 {
        if source <= 0.5 {
            backdrop - (1.0 - 2.0 * source) * backdrop * (1.0 - backdrop)
        } else {
            let lifted = if backdrop <= 0.25 {
                ((16.0 * backdrop - 12.0) * backdrop + 4.0) * backdrop
            } else {
                backdrop.sqrt()
            };
            backdrop + (2.0 * source - 1.0) * (lifted - backdrop)
        }
    }
}

impl Mix for Difference {
    fn mix(backdrop: f32, source: f32) -> f32 {
        (backdrop - source).abs()
    }
}

impl Mix for Exclusion {
    fn mix(backdrop: f32, source: f32) -> f32 {
        backdrop + source - 2.0 * backdrop * source
    }
}

/// A blend function over whole straight colors.
pub(crate) trait MixColor {
    fn mix(backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3];
}

pub(crate) struct NonSeparable<M>(PhantomData<M>);

impl<M: MixColor> Blend for NonSeparable<M> {
    const BOUNDED: bool = true;

    fn blend(source: Rgba, backdrop: Rgba) -> Rgba {
        if source[3] <= 0.0 {
            return backdrop;
        }
        mixed(
            source,
            backdrop,
            M::mix(unpremultiply(backdrop), unpremultiply(source)),
        )
    }
}

pub(crate) struct Hue;
pub(crate) struct Saturation;
pub(crate) struct ColorMode;
pub(crate) struct Luminosity;

fn luminance([red, green, blue]: [f32; 3]) -> f32 {
    0.3 * red + 0.59 * green + 0.11 * blue
}

fn clip_color(color: [f32; 3]) -> [f32; 3] {
    let luminance = luminance(color);
    let low = color[0].min(color[1]).min(color[2]);
    let high = color[0].max(color[1]).max(color[2]);
    color.map(|mut channel| {
        if low < 0.0 && luminance - low > 0.0 {
            channel = luminance + (channel - luminance) * luminance / (luminance - low);
        }
        if high > 1.0 && high - luminance > 0.0 {
            channel = luminance + (channel - luminance) * (1.0 - luminance) / (high - luminance);
        }
        channel.clamp(0.0, 1.0)
    })
}

fn set_luminance(color: [f32; 3], target: f32) -> [f32; 3] {
    let shift = target - luminance(color);
    clip_color(color.map(|channel| channel + shift))
}

fn saturation(color: [f32; 3]) -> f32 {
    color[0].max(color[1]).max(color[2]) - color[0].min(color[1]).min(color[2])
}

fn set_saturation(color: [f32; 3], target: f32) -> [f32; 3] {
    let low = color[0].min(color[1]).min(color[2]);
    let high = color[0].max(color[1]).max(color[2]);
    if high <= low {
        return [0.0; 3];
    }
    color.map(|channel| (channel - low) * target / (high - low))
}

impl MixColor for Hue {
    fn mix(backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
        set_luminance(
            set_saturation(source, saturation(backdrop)),
            luminance(backdrop),
        )
    }
}

impl MixColor for Saturation {
    fn mix(backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
        set_luminance(
            set_saturation(backdrop, saturation(source)),
            luminance(backdrop),
        )
    }
}

impl MixColor for ColorMode {
    fn mix(backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
        set_luminance(source, luminance(backdrop))
    }
}

impl MixColor for Luminosity {
    fn mix(backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
        set_luminance(backdrop, luminance(source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Apply(Rgba, Rgba);

    impl BlendVisitor for Apply {
        type Output = (Rgba, bool);

        fn visit<B: Blend>(self) -> (Rgba, bool) {
            (B::blend(self.0, self.1), B::BOUNDED)
        }
    }

    fn apply(composite: Composite, source: Rgba, backdrop: Rgba) -> Rgba {
        composite.dispatch(Apply(source, backdrop)).0
    }

    fn close(a: Rgba, b: Rgba) -> bool {
        a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    const RED_HALF: Rgba = [0.5, 0.0, 0.0, 0.5];
    const BLUE: Rgba = [0.0, 0.0, 1.0, 1.0];

    #[test]
    fn names_round_trip() {
        for composite in Composite::ALL {
            assert_eq!(Composite::from_name(composite.name()), Some(composite));
        }
        assert_eq!(Composite::from_name("plus-lighter"), None);
        assert_eq!(Composite::default().name(), "source-over");
    }

    #[test]
    fn porter_duff_operators_match_their_factors() {
        let cases = [
            (Composite::SourceOver, [0.5, 0.0, 0.5, 1.0]),
            (Composite::SourceIn, RED_HALF),
            (Composite::SourceOut, [0.0; 4]),
            (Composite::SourceAtop, [0.5, 0.0, 0.5, 1.0]),
            (Composite::DestinationOver, BLUE),
            (Composite::DestinationIn, [0.0, 0.0, 0.5, 0.5]),
            (Composite::DestinationOut, [0.0, 0.0, 0.5, 0.5]),
            (Composite::DestinationAtop, [0.0, 0.0, 0.5, 0.5]),
            (Composite::Lighter, [0.5, 0.0, 1.0, 1.0]),
            (Composite::Copy, RED_HALF),
            (Composite::Xor, [0.0, 0.0, 0.5, 0.5]),
        ];
        for (composite, expected) in cases {
            let got = apply(composite, RED_HALF, BLUE);
            assert!(close(got, expected), "{composite:?}: {got:?}");
        }
    }

    #[test]
    fn boundedness_follows_a_transparent_source() {
        for composite in Composite::ALL {
            let (out, bounded) = composite.dispatch(Apply([0.0; 4], [0.2, 0.3, 0.4, 0.6]));
            assert_eq!(bounded, composite.is_bounded(), "{composite:?}");
            assert_eq!(
                close(out, [0.2, 0.3, 0.4, 0.6]),
                bounded,
                "{composite:?}: {out:?}"
            );
        }
    }

    #[test]
    fn separable_modes_follow_the_compositing_spec() {
        let backdrop = [0.6, 0.3, 0.2, 1.0];
        let source = [0.2, 0.8, 0.5, 1.0];
        let expect = |composite: Composite, expected: [f32; 3]| {
            let got = apply(composite, source, backdrop);
            assert!(
                close(got, [expected[0], expected[1], expected[2], 1.0]),
                "{composite:?}: {got:?}"
            );
        };
        expect(Composite::Multiply, [0.12, 0.24, 0.1]);
        expect(Composite::Screen, [0.68, 0.86, 0.6]);
        expect(Composite::Overlay, [0.36, 0.48, 0.2]);
        expect(Composite::Darken, [0.2, 0.3, 0.2]);
        expect(Composite::Lighten, [0.6, 0.8, 0.5]);
        expect(Composite::ColorDodge, [0.75, 1.0, 0.4]);
        expect(Composite::ColorBurn, [0.0, 0.125, 0.0]);
        expect(Composite::HardLight, [0.24, 0.72, 0.2]);
        expect(Composite::Difference, [0.4, 0.5, 0.3]);
        expect(Composite::Exclusion, [0.56, 0.62, 0.5]);
        let soft = apply(Composite::SoftLight, source, backdrop);
        let lifted = 0.3_f32.sqrt();
        assert!((soft[0] - (0.6 - 0.6 * 0.6 * 0.4)).abs() < 1e-5);
        assert!((soft[1] - (0.3 + 0.6 * (lifted - 0.3))).abs() < 1e-5);
    }

    #[test]
    fn blend_modes_keep_the_backdrop_where_the_source_is_transparent_in_part() {
        let backdrop = [0.3, 0.1, 0.0, 0.5];
        let source = [0.0, 0.25, 0.25, 0.5];
        let got = apply(Composite::Multiply, source, backdrop);
        let straight = [0.6 * 0.0, 0.2 * 0.5, 0.0];
        let expected: Rgba = std::array::from_fn(|channel| {
            if channel == 3 {
                0.75
            } else {
                source[channel] * 0.5 + backdrop[channel] * 0.5 + 0.25 * straight[channel]
            }
        });
        assert!(close(got, expected), "{got:?} vs {expected:?}");
    }

    #[test]
    fn non_separable_modes_swap_hue_saturation_and_luminance() {
        let backdrop = [0.8, 0.2, 0.2, 1.0];
        let source = [0.2, 0.2, 0.8, 1.0];
        let luminosity = apply(Composite::Luminosity, source, backdrop);
        assert!(
            (luminance([luminosity[0], luminosity[1], luminosity[2]]) - luminance([0.2, 0.2, 0.8]))
                .abs()
                < 1e-5
        );
        let color = apply(Composite::Color, source, backdrop);
        assert!(
            (luminance([color[0], color[1], color[2]]) - luminance([0.8, 0.2, 0.2])).abs() < 1e-5
        );
        assert!(
            color[2] > color[0],
            "keeps the source's blue hue: {color:?}"
        );
        let hue = apply(Composite::Hue, source, backdrop);
        assert!(hue[2] > hue[0] && hue[2] > hue[1]);
        let gray = apply(Composite::Saturation, [0.5, 0.5, 0.5, 1.0], backdrop);
        assert!((gray[0] - gray[1]).abs() < 1e-5 && (gray[1] - gray[2]).abs() < 1e-5);
    }
}
