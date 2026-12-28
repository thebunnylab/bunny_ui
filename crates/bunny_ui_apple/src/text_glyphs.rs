//! A line's glyphs, each drawn once as Chrome on macOS draws them.
//!
//! CoreText shapes the line and says which glyph of which font stands
//! where; that is what measures and carets come from too, so nothing here
//! moves a letter by more than its snap. Each glyph is then drawn on its
//! own, black on white with font smoothing, at the nearest quarter of a
//! pixel, as `SkScalerContext_Mac` has it: Skia undoes CoreText's
//! smoothing gamma and corrects the coverage for the text's luminance
//! ([`Tone`]). What is left is a mask any colour of that tone is laid in.
//!
//! iOS smooths no fonts: its glyphs keep CoreText's plain coverage, and one
//! mask serves every colour.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use bunny_ui::glyph::{Coverage, Glyph, Ink, TextGlyphs, Tone};
use bunny_ui::image_engine::ImageRaster;
use bunny_ui::layout::Color;
use bunny_ui::text_engine::{FontSpec, TextEngine};

use crate::ffi::{CGPoint, CGRect, CGSize};

use super::geometry::OwnedLine;
use super::{
    ALPHA_PREMULTIPLIED_LAST, CFArrayGetCount, CFArrayGetValueAtIndex, CFRange, CFRelease,
    CGBitmapContextCreate, CGColorSpaceCreateDeviceRGB, CGColorSpaceRelease, CGContextRef,
    CGContextRelease, CGContextScaleCTM, CGContextSetRGBFillColor, CGContextTranslateCTM,
    CTFontRef, CTLineGetTypographicBounds, CTLineRef, CoreTextEngine, kCTFontAttributeName,
    make_line,
};

/// `kCGImageAlphaNoneSkipFirst | kCGBitmapByteOrder32Host`: opaque pixels,
/// the only ones CoreGraphics smooths fonts on.
const OPAQUE_HOST: u32 = 6 | (2 << 12);
/// `kCTFontTraitColorGlyphs`.
const COLOR_GLYPHS: u32 = 1 << 13;

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTLineGetGlyphRuns(line: CTLineRef) -> *const c_void;
    fn CTRunGetGlyphCount(run: *const c_void) -> isize;
    fn CTRunGetGlyphs(run: *const c_void, range: CFRange, glyphs: *mut u16);
    fn CTRunGetPositions(run: *const c_void, range: CFRange, positions: *mut CGPoint);
    fn CTRunGetAttributes(run: *const c_void) -> *const c_void;
    fn CTFontGetSymbolicTraits(font: CTFontRef) -> u32;
    fn CTFontGetBoundingRectsForGlyphs(
        font: CTFontRef,
        orientation: u32,
        glyphs: *const u16,
        rects: *mut CGRect,
        count: isize,
    ) -> CGRect;
    fn CTFontDrawGlyphs(
        font: CTFontRef,
        glyphs: *const u16,
        positions: *const CGPoint,
        count: usize,
        context: CGContextRef,
    );
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(dictionary: *const c_void, key: *const c_void) -> *const c_void;
    fn CFRetain(value: *const c_void) -> *const c_void;
    fn CFEqual(one: *const c_void, other: *const c_void) -> u8;
    fn CFHash(value: *const c_void) -> usize;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGContextFillRect(context: CGContextRef, rect: CGRect);
    fn CGContextSetShouldAntialias(context: CGContextRef, on: bool);
    fn CGContextSetAllowsFontSmoothing(context: CGContextRef, on: bool);
    fn CGContextSetShouldSmoothFonts(context: CGContextRef, on: bool);
    fn CGContextSetAllowsFontSubpixelPositioning(context: CGContextRef, on: bool);
    fn CGContextSetShouldSubpixelPositionFonts(context: CGContextRef, on: bool);
    fn CGContextSetAllowsFontSubpixelQuantization(context: CGContextRef, on: bool);
    fn CGContextSetShouldSubpixelQuantizeFonts(context: CGContextRef, on: bool);
}

const PEN: CGPoint = CGPoint { x: 0.0, y: 0.0 };
const NOWHERE: CGRect = CGRect { origin: PEN, size: CGSize { width: 0.0, height: 0.0 } };

const SMOOTHED: bool = cfg!(target_os = "macos");

/// Glyphs kept past which they are all let go: the lines shown hold theirs.
const KEPT: usize = 8192;
/// The most pixels one side of a glyph is drawn in.
const MOST: f64 = 8192.0;

pub(super) fn shade(color: Color) -> Color {
    let gray = if SMOOTHED { Tone::of([color.r, color.g, color.b]).gray() } else { 0 };
    Color::rgb(gray, gray, gray)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    font: usize,
    glyph: u16,
    /// Quarters of a pixel the pen stands past the whole one.
    offset: u8,
    gray: u8,
    scale: u32,
}

/// A glyph's ink, `left` and `top` pixels from the pen on the baseline.
#[derive(Clone)]
struct Drawn {
    left: i32,
    top: i32,
    ink: Ink,
}

/// A font a line was shaped in, held for as long as its glyphs may be
/// asked for.
struct Face {
    font: CTFontRef,
    colored: bool,
}

/// The glyphs the engine has drawn, `None` for one without ink. A font is
/// its place among `faces`: CoreText may answer another object for the
/// same fallback at every line.
#[derive(Default)]
pub(super) struct GlyphStore {
    faces: RefCell<Vec<Face>>,
    places: RefCell<HashMap<usize, Vec<usize>>>,
    last: Cell<Option<(CTFontRef, usize)>>,
    kept: RefCell<HashMap<GlyphKey, Option<Drawn>>>,
}

impl Drop for GlyphStore {
    fn drop(&mut self) {
        for face in self.faces.borrow().iter() {
            // SAFETY: each face owns the reference `place` took.
            unsafe { CFRelease(face.font) };
        }
    }
}

impl GlyphStore {
    /// The place of `font`, and whether it draws in colours of its own.
    fn place(&self, font: CTFontRef) -> (usize, bool) {
        let mut faces = self.faces.borrow_mut();
        // the pointer is only trusted for a font this store holds
        if let Some((held, place)) = self.last.get()
            && held == font
        {
            return (place, faces[place].colored);
        }
        let mut places = self.places.borrow_mut();
        // SAFETY: `font` is a live CTFont of the run being read.
        let bucket = places.entry(unsafe { CFHash(font) }).or_default();
        let found = bucket.iter().copied().find(|place| unsafe { CFEqual(faces[*place].font, font) != 0 });
        let place = found.unwrap_or_else(|| {
            // SAFETY: as above; the reference taken is given back on drop.
            let face = unsafe {
                CFRetain(font);
                Face { font, colored: CTFontGetSymbolicTraits(font) & COLOR_GLYPHS != 0 }
            };
            faces.push(face);
            bucket.push(faces.len() - 1);
            faces.len() - 1
        });
        self.last.set(Some((faces[place].font, place)));
        (place, faces[place].colored)
    }

    fn drawn(&self, key: GlyphKey, colored: bool) -> Option<Drawn> {
        if let Some(drawn) = self.kept.borrow().get(&key) {
            return drawn.clone();
        }
        let font = self.faces.borrow()[key.font].font;
        let drawn = draw(font, key, colored);
        let mut kept = self.kept.borrow_mut();
        if kept.len() >= KEPT {
            kept.clear();
        }
        kept.insert(key, drawn.clone());
        drawn
    }
}

/// A bitmap `width` by `height` whose origin is the pen: `left` pixels in,
/// `below` up from the bottom.
unsafe fn canvas(
    pixels: &mut [u8],
    (width, height): (usize, usize),
    (left, below): (f64, f64),
    layout: u32,
) -> Option<CGContextRef> {
    unsafe {
        let space = CGColorSpaceCreateDeviceRGB();
        let context = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            space,
            layout,
        );
        CGColorSpaceRelease(space);
        if context.is_null() {
            return None;
        }
        CGContextSetShouldAntialias(context, true);
        CGContextSetAllowsFontSmoothing(context, SMOOTHED);
        CGContextSetShouldSmoothFonts(context, SMOOTHED);
        CGContextSetAllowsFontSubpixelPositioning(context, true);
        CGContextSetShouldSubpixelPositionFonts(context, true);
        CGContextSetAllowsFontSubpixelQuantization(context, false);
        CGContextSetShouldSubpixelQuantizeFonts(context, false);
        if layout == OPAQUE_HOST {
            CGContextSetRGBFillColor(context, 1.0, 1.0, 1.0, 1.0);
            let size = CGSize { width: width as f64, height: height as f64 };
            CGContextFillRect(context, CGRect { origin: PEN, size });
        }
        CGContextSetRGBFillColor(context, 0.0, 0.0, 0.0, 1.0);
        CGContextTranslateCTM(context, left, below);
        Some(context)
    }
}

fn draw(font: CTFontRef, key: GlyphKey, colored: bool) -> Option<Drawn> {
    let scale = f64::from(key.scale);
    let offset = f64::from(key.offset) / 4.0;
    let mut bounds = NOWHERE;
    // SAFETY: the store holds `font`; one glyph in, one rectangle out.
    unsafe { CTFontGetBoundingRectsForGlyphs(font, 0, &raw const key.glyph, &raw mut bounds, 1) };
    // a pixel all round for the smoothing, which draws past the outline
    let left = (bounds.origin.x * scale + offset).floor() - 1.0;
    let right = ((bounds.origin.x + bounds.size.width) * scale + offset).ceil() + 1.0;
    let below = 1.0 - (bounds.origin.y * scale).floor();
    let above = ((bounds.origin.y + bounds.size.height) * scale).ceil() + 1.0;
    let (across, down) = (right - left, above + below);
    let drawable = |side: f64| (1.0..=MOST).contains(&side);
    if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 || !drawable(across) || !drawable(down) {
        return None;
    }
    let (width, height) = (across as usize, down as usize);
    let mut pixels = vec![0u8; width * height * 4];
    let layout = if colored { ALPHA_PREMULTIPLIED_LAST } else { OPAQUE_HOST };
    // SAFETY: the context draws into `pixels`, which outlives it.
    unsafe {
        let context = canvas(&mut pixels, (width, height), (offset - left, below), layout)?;
        CGContextScaleCTM(context, scale, scale);
        CTFontDrawGlyphs(font, &raw const key.glyph, &PEN, 1, context);
        CGContextRelease(context);
    }
    let texels = pixels.as_chunks_mut::<4>().0;
    let ink = if colored {
        for pixel in texels {
            let alpha = u32::from(pixel[3]);
            if alpha > 0 && alpha < 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        Ink::Picture(Arc::new(ImageRaster { width, height, rgba: pixels }))
    } else {
        let table = SMOOTHED.then(|| Tone::of([key.gray; 3]).table());
        let level = |pixel: &[u8; 4]| {
            let coverage = 255 - pixel[1];
            table.map_or(coverage, |table| table[usize::from(coverage)])
        };
        let alpha = texels.iter().map(level).collect();
        Ink::Mask(Arc::new(Coverage { width, height, alpha }))
    };
    let whole = Drawn { left: left as i32, top: -(above as i32), ink };
    let (from, to) = inked(&whole.ink)?;
    Some(cut(&whole, from, to))
}

/// The box of the texels that show, corner and far corner; `None` when
/// none does.
fn inked(ink: &Ink) -> Option<((usize, usize), (usize, usize))> {
    let (width, height) = ink.size();
    let shows = |x: usize, y: usize| match ink {
        Ink::Mask(mask) => mask.alpha[y * width + x] > 0,
        Ink::Picture(picture) => picture.rgba[(y * width + x) * 4 + 3] > 0,
    };
    let row = |y: &usize| (0..width).any(|x| shows(x, *y));
    let column = |x: &usize| (0..height).any(|y| shows(*x, y));
    let from = ((0..width).find(column)?, (0..height).find(row)?);
    let to = ((0..width).rfind(column)? + 1, (0..height).rfind(row)? + 1);
    Some((from, to))
}

/// The part of `whole` from the texel `from` up to `to`.
fn cut(whole: &Drawn, from: (usize, usize), to: (usize, usize)) -> Drawn {
    let (across, _) = whole.ink.size();
    let (width, height) = (to.0 - from.0, to.1 - from.1);
    if (width, height) == whole.ink.size() {
        return whole.clone();
    }
    let rows = |texels: &[u8], size: usize| -> Vec<u8> {
        (from.1..to.1)
            .flat_map(|y| &texels[(y * across + from.0) * size..(y * across + to.0) * size])
            .copied()
            .collect()
    };
    let ink = match &whole.ink {
        Ink::Mask(mask) => {
            Ink::Mask(Arc::new(Coverage { width, height, alpha: rows(&mask.alpha, 1) }))
        }
        Ink::Picture(picture) => {
            Ink::Picture(Arc::new(ImageRaster { width, height, rgba: rows(&picture.rgba, 4) }))
        }
    };
    Drawn { left: whole.left + from.0 as i32, top: whole.top + from.1 as i32, ink }
}

pub(super) fn line_glyphs(
    engine: &CoreTextEngine,
    text: &str,
    font: &FontSpec,
    shade: Color,
    scale: usize,
) -> Option<TextGlyphs> {
    if text.is_empty() {
        return None;
    }
    let metrics = engine.measure_line("", font);
    // SAFETY: the engine holds the font; the line is owned here.
    let line = unsafe { make_line(text, engine.font(font), font) };
    if line.is_null() {
        return None;
    }
    let line = OwnedLine(line);
    let none = std::ptr::null_mut;
    // SAFETY: a live line, and no metric asked back but its width.
    let advance = unsafe { CTLineGetTypographicBounds(line.0, none(), none(), none()) };
    let factor = scale as f64;
    let width = (advance * factor).ceil() as usize;
    // the glyphs stand on a WHOLE row: the compositor snaps the line's
    // baseline, once, where it knows the origin
    let baseline = (metrics.ascent * factor).ceil() as usize;
    let height = baseline + (metrics.descent * factor).ceil() as usize;
    if width == 0 || height == 0 {
        return None;
    }

    let mut placed = Vec::new();
    let (mut ids, mut positions) = (Vec::new(), Vec::new());
    // SAFETY: the runs, their attributes and their fonts belong to the
    // line, which outlives the loop; each buffer holds the run's own count.
    let runs = unsafe { CTLineGetGlyphRuns(line.0) };
    for index in 0..unsafe { CFArrayGetCount(runs) } {
        let run_font = unsafe {
            let run = CFArrayGetValueAtIndex(runs, index);
            let count = CTRunGetGlyphCount(run).max(0) as usize;
            ids.resize(count, 0u16);
            positions.resize(count, PEN);
            let whole = CFRange { location: 0, length: 0 };
            CTRunGetGlyphs(run, whole, ids.as_mut_ptr());
            CTRunGetPositions(run, whole, positions.as_mut_ptr());
            CFDictionaryGetValue(CTRunGetAttributes(run), kCTFontAttributeName)
        };
        if run_font.is_null() {
            continue;
        }
        let (face, colored) = engine.glyphs.place(run_font);
        for (glyph, position) in ids.iter().zip(&positions) {
            let pen = position.x * factor;
            let quarters = (pen * 4.0).round() as i64;
            // a picture keeps to whole pixels
            let (x, offset) = if colored {
                (pen.round() as i64, 0)
            } else {
                (quarters.div_euclid(4), quarters.rem_euclid(4) as u8)
            };
            let gray = if colored { 0 } else { shade.r };
            let key = GlyphKey { font: face, glyph: *glyph, offset, gray, scale: scale as u32 };
            let Some(drawn) = engine.glyphs.drawn(key, colored) else { continue };
            let at = (
                x + i64::from(drawn.left),
                baseline as i64 - (position.y * factor).round() as i64 + i64::from(drawn.top),
            );
            placed.extend(within(&drawn, at, (width as i64, height as i64)));
        }
    }
    Some(TextGlyphs { width, height, baseline, ascent: metrics.ascent, glyphs: placed })
}

/// `drawn` at `at`, cut a pixel past the line's box: bounds are worked out
/// from a line's measure, and a letter that reached further would leave
/// ink no repaint clears.
fn within(drawn: &Drawn, at: (i64, i64), size: (i64, i64)) -> Option<Glyph> {
    let (width, height) = drawn.ink.size();
    let span = |at: i64, side: usize, room: i64| {
        let from = (-1 - at).clamp(0, side as i64) as usize;
        let to = (room + 1 - at).clamp(0, side as i64) as usize;
        (from < to).then_some((from, to))
    };
    let (left, right) = span(at.0, width, size.0)?;
    let (top, bottom) = span(at.1, height, size.1)?;
    let ink = cut(drawn, (left, top), (right, bottom)).ink;
    Some(Glyph { at: ((at.0 + left as i64) as i32, (at.1 + top as i64) as i32), ink })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORDS: &str = "A quick fox — ação";

    fn line(engine: &CoreTextEngine, text: &str, color: Color, scale: usize) -> TextGlyphs {
        line_glyphs(engine, text, &FontSpec::DEFAULT, shade(color), scale).expect("the line paints")
    }

    fn identities(line: &TextGlyphs) -> Vec<usize> {
        line.glyphs.iter().map(|glyph| glyph.ink.identity()).collect()
    }

    #[test]
    fn colours_of_one_tone_share_every_letter() {
        let engine = CoreTextEngine::new();
        let black = line(&engine, WORDS, Color::rgb(0, 0, 0), 2);
        let navy = line(&engine, WORDS, Color::rgb(10, 20, 60), 2);
        assert_eq!(identities(&black), identities(&navy));
        assert!(black.glyphs.iter().all(|glyph| matches!(glyph.ink, Ink::Mask(_))));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn light_text_is_drawn_in_its_own_tone() {
        let engine = CoreTextEngine::new();
        let level = |color| {
            let line = line(&engine, WORDS, color, 2);
            let masks = line.glyphs.iter().filter_map(|glyph| match &glyph.ink {
                Ink::Mask(mask) => Some(mask.alpha.iter().map(|level| u64::from(*level)).sum::<u64>()),
                Ink::Picture(_) => None,
            });
            masks.sum::<u64>()
        };
        assert!(level(Color::WHITE) > level(Color::rgb(0, 0, 0)), "Skia thickens white text's mask");
    }

    #[test]
    fn an_emoji_is_a_picture_and_the_words_around_it_are_not() {
        let engine = CoreTextEngine::new();
        let mixed = line(&engine, "a🐰b", Color::BLACK, 2);
        let pictures: Vec<bool> =
            mixed.glyphs.iter().map(|glyph| matches!(glyph.ink, Ink::Picture(_))).collect();
        assert_eq!(pictures, [false, true, false]);
    }

    #[test]
    fn a_fallback_font_met_again_is_the_same_face() {
        let engine = CoreTextEngine::new();
        let first = line(&engine, "漢字 עברית 🙂", Color::BLACK, 1);
        let faces = engine.glyphs.faces.borrow().len();
        let again = line(&engine, "漢字 עברית 🙂", Color::BLACK, 1);
        assert_eq!(engine.glyphs.faces.borrow().len(), faces);
        assert_eq!(identities(&first), identities(&again));
    }

    #[test]
    fn no_letter_reaches_more_than_a_pixel_past_its_line() {
        let engine = CoreTextEngine::new();
        let font = FontSpec { size: 40.0, ..FontSpec::DEFAULT.family("Zapfino") };
        for text in ["fjord", "Qgy", "ÅÇ̣"] {
            let Some(line) = line_glyphs(&engine, text, &font, Color::BLACK, 1) else { continue };
            for glyph in &line.glyphs {
                let (width, height) = glyph.ink.size();
                assert!(glyph.at.0 >= -1 && glyph.at.1 >= -1, "{text}: {:?}", glyph.at);
                assert!(glyph.at.0 + width as i32 <= line.width as i32 + 1, "{text}");
                assert!(glyph.at.1 + height as i32 <= line.height as i32 + 1, "{text}");
            }
        }
    }
}
