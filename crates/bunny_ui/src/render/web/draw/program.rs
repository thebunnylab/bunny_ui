use super::canvas::shadow_paint;
use super::lowered::surface_frame;
use super::{Lowered, Op, Rgba};
use crate::render::web::vector::SkiaBlit;

const TILE: u32 = 16;
const MAX_PAINTS: usize = 65_536;
const MAX_REFERENCES: usize = 1_048_576;

/// Bounded integer work for a web GPU. Unsupported operations retain CPU semantics.
pub struct Program {
    words: Vec<u32>,
    width: u32,
    height: u32,
}

impl Program {
    pub fn new(drawing: &Lowered) -> Option<Self> {
        let frame = surface_frame(drawing.surface());
        let (width, height) = (frame.width(), frame.height());
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 4_194_304 {
            return None;
        }
        let mut builder = Builder {
            paints: Vec::new(),
            width,
            height,
        };
        let shift = (i64::from(frame.left), i64::from(frame.top));
        for op in drawing.ops() {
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
                            (0, 0),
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
                _ => return None,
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
        let commands = 4 + tiles.len() * 2;
        let indices = commands + builder.paints.len() * 7;
        let mut words = vec![width, height, across, TILE];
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
        Some(Self {
            words,
            width,
            height,
        })
    }

    pub fn words(&self) -> &[u32] {
        &self.words
    }
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

struct Builder {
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
        let rect = [x(left)?, y(top)?, x(right)?, y(bottom)?];
        if coverage == 0 || color.a == 0 || rect[0] >= rect[2] || rect[1] >= rect[3] {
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
