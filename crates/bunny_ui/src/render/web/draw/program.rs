use super::canvas::shadow_paint;
use super::lowered::surface_frame;
use super::{Lowered, Op, Pixmap, Rgba};
use crate::render::web::vector::SkiaBlit;
use std::sync::Arc;

// Must match the pixel stack in web.metal. Deeper groups become separate passes.
pub(super) const STACK_DEPTH: usize = 16;
const TILE: u32 = 16;
// Bound both geometry and texture storage before building Metal buffers.
const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
const MAX_PAINTS: usize = 1_048_576;
const MAX_REFERENCES: usize = 8_388_608;

/// The most words a picture sampled from an arena may take: a 32 MB arena.
pub const PICTURE_WORDS: usize = 8 << 20;

/// Bounded integer work for a web GPU. Unsupported operations retain CPU semantics.
pub struct Program {
    words: Vec<u32>,
    width: u32,
    height: u32,
    pictures: Vec<Arc<Pixmap>>,
    slots: Vec<(usize, usize)>,
}

impl Program {
    pub fn new(drawing: &Lowered) -> Option<Self> {
        let frame = surface_frame(drawing.surface());
        let (width, height) = (frame.width(), frame.height());
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 33_554_432 {
            return None;
        }
        let mut builder = Builder {
            paints: Vec::new(),
            data: Vec::new(),
            pictures: Vec::new(),
            slots: Vec::new(),
            clip: [0, 0, width, height],
            width,
            height,
        };
        let shift = (i64::from(frame.left), i64::from(frame.top));
        let mut frames = vec![frame];
        for op in drawing.ops() {
            let active = *frames.last()?;
            let bounds = [active.left, active.top, active.right, active.bottom].map(i64::from);
            builder.clip = [
                u32::try_from(active.left - frame.left).ok()?,
                u32::try_from(active.top - frame.top).ok()?,
                u32::try_from(active.right - frame.left).ok()?,
                u32::try_from(active.bottom - frame.top).ok()?,
            ];
            match op {
                Op::Solid { rows, color } => {
                    builder.push(rows.map(i64::from), shift, *color, 255, 0)?;
                }
                Op::Runs { color, runs } => {
                    for run in runs.iter() {
                        let (x, y) = (i64::from(run.x), i64::from(run.y));
                        let mode = match run.blit {
                            SkiaBlit::Run => 0,
                            SkiaBlit::Pair => 1,
                            SkiaBlit::Mask => 2,
                        };
                        builder.push(
                            [x, y, x + i64::from(run.len), y + 1],
                            (
                                shift.0 - i64::from(active.left),
                                shift.1 - i64::from(active.top),
                            ),
                            *color,
                            run.coverage,
                            mode,
                        )?;
                    }
                }
                Op::Mask {
                    mask,
                    origin,
                    rect,
                    color,
                } => {
                    builder.mask(mask, *origin, *rect, shift, *color, 2)?;
                }
                Op::Shadow {
                    color,
                    origin,
                    mask,
                } => {
                    let origin = (i64::from(origin.0), i64::from(origin.1));
                    let ([r, g, b], a) = shadow_paint(*color);
                    let color = Rgba::new(
                        r.try_into().ok()?,
                        g.try_into().ok()?,
                        b.try_into().ok()?,
                        a.try_into().ok()?,
                    );
                    builder.mask(
                        mask,
                        origin,
                        [
                            shift.0,
                            shift.1,
                            i64::from(frame.right),
                            i64::from(frame.bottom),
                        ],
                        shift,
                        color,
                        3,
                    )?;
                }
                Op::PushLayer(layer) => {
                    if frames.len() > STACK_DEPTH {
                        return None;
                    }
                    frames.push(*layer);
                    builder.push(
                        [layer.left, layer.top, layer.right, layer.bottom].map(i64::from),
                        shift,
                        Rgba::WHITE,
                        255,
                        4,
                    )?;
                }
                Op::PopLayer(alpha) => {
                    frames.pop()?;
                    builder.push(bounds, shift, Rgba::WHITE, *alpha, 5)?;
                }
                Op::Picture {
                    image,
                    origin,
                    rect,
                }
                | Op::Pixels {
                    image,
                    origin,
                    rect,
                    ..
                } => {
                    let (mode, alpha) = match op {
                        Op::Pixels { alpha, .. } => (7, *alpha),
                        _ => (6, 255),
                    };
                    builder.texture(rect.map(i64::from), shift, *origin, image, mode, alpha)?;
                }
                Op::Image(samples) => builder.sampled(samples, shift)?,
                Op::Convolve {
                    image,
                    weights,
                    bias,
                    factor,
                    vertical,
                } => {
                    if image.width != width
                        || image.height != height
                        || image.pixels.len() != width as usize * height as usize
                    {
                        return None;
                    }
                    if builder.data.len() + 4 + weights.len() + image.pixels.len() > MAX_PAYLOAD {
                        return None;
                    }
                    let payload = u32::try_from(builder.data.len()).ok()?;
                    builder.data.extend([
                        u32::try_from(weights.len()).ok()?,
                        *bias,
                        *factor,
                        u32::from(*vertical),
                    ]);
                    builder.data.extend_from_slice(weights);
                    builder.data.extend(
                        image
                            .pixels
                            .iter()
                            .map(|p| u32::from_le_bytes(super::color::bytes(*p))),
                    );
                    builder.push(bounds, shift, Rgba::WHITE, 255, 10)?;
                    builder.paints.last_mut()?[4] = payload;
                }
                Op::Prepared { image, replace } => builder.texture(
                    bounds,
                    shift,
                    (bounds[0], bounds[1]),
                    image,
                    if *replace { 11 } else { 9 },
                    255,
                )?,
            }
        }
        let across = width.div_ceil(TILE);
        let mut tiles = vec![Vec::new(); (across * height.div_ceil(TILE)) as usize];
        let mut references = 0;
        for (index, paint) in builder.paints.iter().enumerate() {
            for y in paint[1] / TILE..paint[3].div_ceil(TILE) {
                for x in paint[0] / TILE..paint[2].div_ceil(TILE) {
                    references += 1;
                    if references > MAX_REFERENCES {
                        return None;
                    }
                    tiles[(y * across + x) as usize].push(u32::try_from(index).ok()?);
                }
            }
        }
        let commands = 6 + tiles.len() * 2;
        let indices = commands + builder.paints.len() * 7;
        let mut words = vec![
            width,
            height,
            across,
            TILE,
            u32::try_from(indices + references).ok()?,
            u32::from(drawing.raw),
        ];
        let mut offset = indices;
        for tile in &tiles {
            words.extend([u32::try_from(offset).ok()?, u32::try_from(tile.len()).ok()?]);
            offset += tile.len();
        }
        for paint in builder.paints {
            words.extend(paint);
        }
        for tile in tiles {
            for index in tile {
                words.push(u32::try_from(commands).ok()? + index * 7);
            }
        }
        let base = words.len();
        words.extend(builder.data);
        Some(Self {
            words,
            width,
            height,
            pictures: builder.pictures,
            slots: builder
                .slots
                .into_iter()
                .map(|(at, picture)| (base + at, picture))
                .collect(),
        })
    }

    pub fn words(&self) -> &[u32] {
        &self.words
    }
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The pictures sampled ops read from an arena, each once.
    pub fn pictures(&self) -> &[Arc<Pixmap>] {
        &self.pictures
    }

    /// Where the words hold a picture's place in the arena, and which picture: the
    /// executor writes there the word its premultiplied pixels start at.
    pub fn slots(&self) -> &[(usize, usize)] {
        &self.slots
    }

    /// A picture's words as the arena holds them: premultiplied, a row after another.
    pub fn picture_words(picture: &Pixmap, into: &mut [u32]) {
        for (word, pixel) in into.iter_mut().zip(&picture.pixels) {
            *word = u32::from_le_bytes(pixel.premultiplied());
        }
    }
}

struct Builder {
    clip: [u32; 4],
    data: Vec<u32>,
    pictures: Vec<Arc<Pixmap>>,
    slots: Vec<(usize, usize)>,
    paints: Vec<[u32; 7]>,
    width: u32,
    height: u32,
}

impl Builder {
    fn push(
        &mut self,
        rect: [i64; 4],
        shift: (i64, i64),
        color: Rgba,
        coverage: u8,
        mode: u32,
    ) -> Option<()> {
        let [left, top, right, bottom] = rect;
        let x = |value: i64| {
            u32::try_from(
                value
                    .saturating_sub(shift.0)
                    .clamp(0, i64::from(self.width)),
            )
            .ok()
        };
        let y = |value: i64| {
            u32::try_from(
                value
                    .saturating_sub(shift.1)
                    .clamp(0, i64::from(self.height)),
            )
            .ok()
        };
        let rect = [
            x(left)?.max(self.clip[0]),
            y(top)?.max(self.clip[1]),
            x(right)?.min(self.clip[2]),
            y(bottom)?.min(self.clip[3]),
        ];
        if (coverage == 0 && mode != 5) || color.a == 0 || rect[0] >= rect[2] || rect[1] >= rect[3]
        {
            return Some(());
        }
        if self.paints.len() == MAX_PAINTS {
            return None;
        }
        let pixel = if mode == 3 {
            [color.r, color.g, color.b, color.a]
        } else {
            color.premultiplied()
        };
        self.paints.push([
            rect[0],
            rect[1],
            rect[2],
            rect[3],
            u32::from_le_bytes(pixel),
            u32::from(coverage),
            mode,
        ]);
        Some(())
    }

    // Texture offsets are relative to the payload following the tile lists.
    fn texture(
        &mut self,
        rect: [i64; 4],
        shift: (i64, i64),
        origin: (i64, i64),
        image: &super::Pixmap,
        mode: u32,
        alpha: u8,
    ) -> Option<()> {
        let before = self.paints.len();
        self.push(rect, shift, Rgba::WHITE, alpha, mode)?;
        if before == self.paints.len() {
            return Some(());
        }
        let paint = &mut self.paints[before];
        paint[4] = u32::try_from(self.data.len()).ok()?;
        let x = u32::try_from(i64::from(paint[0]) + shift.0 - origin.0).ok()?;
        let y = u32::try_from(i64::from(paint[1]) + shift.1 - origin.1).ok()?;
        let width = paint[2] - paint[0];
        let height = paint[3] - paint[1];
        if x.checked_add(width)? > image.width || y.checked_add(height)? > image.height {
            return None;
        }
        if self.data.len() + width as usize * height as usize > MAX_PAYLOAD {
            return None;
        }
        for row in y..y + height {
            let start = row as usize * image.width as usize + x as usize;
            self.data.extend(
                image
                    .pixels
                    .get(start..start + width as usize)?
                    .iter()
                    .map(|p| {
                        u32::from_le_bytes(if mode <= 7 {
                            p.premultiplied()
                        } else {
                            super::color::bytes(*p)
                        })
                    }),
            );
        }
        Some(())
    }

    // Resolve the fixed point tile restarts once per axis. Metal does the four-tap filtering.
    fn sampled(&mut self, samples: &super::Sampled, shift: (i64, i64)) -> Option<()> {
        let before = self.paints.len();
        self.push(samples.rect.map(i64::from), shift, Rgba::WHITE, 255, 8)?;
        if self.paints.len() == before {
            return Some(());
        }
        let paint = &mut self.paints[before];
        paint[4] = u32::try_from(self.data.len()).ok()?;
        let level = &samples.level;
        let [left, top, right, bottom] = samples.rect;
        let dx = u32::try_from(shift.0 + i64::from(paint[0])).ok()? - left;
        let dy = u32::try_from(shift.1 + i64::from(paint[1])).ok()? - top;
        if level.pixels.len() != level.width as usize * level.height as usize
            || level.pixels.len() > PICTURE_WORDS
            || self.data.len() + 6 + 3 * ((right - left) as usize + (bottom - top) as usize)
                > MAX_PAYLOAD
        {
            return None;
        }
        let picture = match self
            .pictures
            .iter()
            .position(|kept| Arc::ptr_eq(kept, level))
        {
            Some(index) => index,
            None => {
                self.pictures.push(Arc::clone(level));
                self.pictures.len() - 1
            }
        };
        self.slots.push((self.data.len() + 5, picture));
        self.data
            .extend([level.width, right - left, dx, dy, bottom - top, 0]);
        let mut axes = |pos, size, corner| {
            let t = samples.held(super::resample::tap(pos, i64::from(size) - 1), corner);
            self.data.extend([t.near, t.far, t.sixteenths]);
        };
        let mut starts = samples.columns.iter().peekable();
        let mut pos = 0i64;
        for x in left..right {
            if starts.peek().is_some_and(|v| v.0 == x) {
                pos = starts.next()?.1;
            }
            axes(pos, samples.size.0, samples.corner.0);
            pos = pos.wrapping_add(samples.step);
        }
        if samples.rows.len() != (bottom - top) as usize || level.width == 0 || level.height == 0 {
            return None;
        }
        for &row in samples.rows.iter() {
            axes(row, samples.size.1, samples.corner.1);
        }
        Some(())
    }

    fn mask(
        &mut self,
        mask: &super::Coverage,
        origin: (i64, i64),
        rect: [i64; 4],
        shift: (i64, i64),
        color: Rgba,
        mode: u32,
    ) -> Option<()> {
        if mask.width == 0 {
            return Some(());
        }
        for (row, alpha) in mask.alpha.chunks_exact(mask.width).enumerate() {
            let y = origin.1.checked_add(i64::try_from(row).ok()?)?;
            if y < rect[1] || y >= rect[3] {
                continue;
            }
            let mut start = 0;
            while start < alpha.len() {
                let value = alpha[start];
                let mut end = start + 1;
                while end < alpha.len() && alpha[end] == value {
                    end += 1;
                }
                let left = origin
                    .0
                    .checked_add(i64::try_from(start).ok()?)?
                    .max(rect[0]);
                let right = origin.0.checked_add(i64::try_from(end).ok()?)?.min(rect[2]);
                self.push([left, y, right, y + 1], shift, color, value, mode)?;
                start = end;
            }
        }
        Some(())
    }
}
