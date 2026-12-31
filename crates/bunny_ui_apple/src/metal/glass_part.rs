//! The glass of a window, in textures that hold what its panes read.
//!
//! A pane reads its neighbourhood, and the passes that blur it write no
//! more ([`glass::level_windows`]). The scene they read and the pyramid
//! they write were textures of the whole window all the same, and the
//! frame was copied from one of them onto the drawable. Here they have the
//! size of the window and memory only where a pass writes or reads: sparse
//! textures, so that every texel lies where it did, a sampler answers the
//! same, and the picture is the same byte for byte.
//!
//! Each batch of panes has a pyramid of its own, kept from frame to frame
//! with a sum of all that was painted beneath it. A batch over a scene
//! that did not change reads what it has. Where all do, the frame is one
//! pass onto the drawable, the panes among the rest; where one does not,
//! what lies under it is drawn into the scene first, and blurred.

use super::*;
use std::hash::{Hash, Hasher};

/// The most batches that have a pyramid each. A list of cards, each of
/// glass, builds one after the other in the textures of the window's size.
const MOST: usize = 4;
const LEVELS: usize = GLASS_MAX_LEVEL as usize + 1;
/// Bytes of a tile, the grain memory is given to a sparse texture by.
const TILE_BYTES: usize = 16 << 10;
/// Tiles more on each side when what the panes read grew: a panel that
/// opens moves for many frames.
const MORE: i64 = 2;
/// Frames that read less than half of what is held before it goes.
const LOOSE: u32 = 60;
/// A device that has sparse textures: Apple's seventh family and later.
const FAMILY: u64 = 1007;
const HEAP_SPARSE: u64 = 2;
const HAZARDS_TRACKED: u64 = 2;

/// `[x0, y0, x1, y1)`, in tiles of a level, or in device px.
type Span = (i64, i64, i64, i64);
const NOWHERE: Span = (0, 0, 0, 0);

fn is_empty(span: Span) -> bool {
    span.2 <= span.0 || span.3 <= span.1
}

fn joined(a: Span, b: Span) -> Span {
    match (is_empty(a), is_empty(b)) {
        (true, _) => b,
        (_, true) => a,
        _ => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
    }
}

fn holds(outer: Span, inner: Span) -> bool {
    is_empty(inner)
        || (outer.0 <= inner.0 && outer.1 <= inner.1 && inner.2 <= outer.2 && inner.3 <= outer.3)
}

fn count(span: Span) -> usize {
    if is_empty(span) { 0 } else { ((span.2 - span.0) * (span.3 - span.1)) as usize }
}

/// The tiles over `texels`, and `more` around them, within a level.
fn tiles_over(texels: Span, more: i64, size: (usize, usize), tile: (i64, i64)) -> Span {
    if is_empty(texels) {
        return NOWHERE;
    }
    let most = ((size.0 as i64 + tile.0 - 1) / tile.0, (size.1 as i64 + tile.1 - 1) / tile.1);
    (
        (texels.0.div_euclid(tile.0) - more).max(0),
        (texels.1.div_euclid(tile.1) - more).max(0),
        ((texels.2 + tile.0 - 1).div_euclid(tile.0) + more).min(most.0),
        ((texels.3 + tile.1 - 1).div_euclid(tile.1) + more).min(most.1),
    )
}

/// Where the textures of a frame's glass need memory, in tiles.
#[derive(Clone, PartialEq)]
struct Need {
    scene: Span,
    pong: [Span; LEVELS],
    pings: Vec<[Span; LEVELS]>,
}

impl Need {
    fn count(&self) -> usize {
        count(self.scene) + self.pong.iter().chain(self.pings.iter().flatten()).map(|&span| count(span)).sum::<usize>()
    }

    fn holds(&self, other: &Need) -> bool {
        self.pings.len() >= other.pings.len()
            && holds(self.scene, other.scene)
            && self.pong.iter().zip(&other.pong).all(|(a, b)| holds(*a, *b))
            && self.pings.iter().flatten().zip(other.pings.iter().flatten()).all(|(a, b)| holds(*a, *b))
    }

    fn joined(mut self, other: &Need) -> Need {
        self.scene = joined(self.scene, other.scene);
        for (a, b) in self.pong.iter_mut().zip(&other.pong) {
            *a = joined(*a, *b);
        }
        for (at, b) in other.pings.iter().enumerate() {
            match self.pings.get_mut(at) {
                Some(a) => a.iter_mut().zip(b).for_each(|(a, b)| *a = joined(*a, *b)),
                None => self.pings.push(*b),
            }
        }
        self
    }
}

/// The device px of the scene that a batch's first pass reads: nine taps
/// at up to 7.25 texels of twice their size, and a bilinear footprint.
fn under(run: &DrawRun, size: (usize, usize)) -> Span {
    let Some(first) = glass::level_windows(run.reads, size.0, size.1, run.levels as usize).next() else {
        return NOWHERE;
    };
    let wide = first.wide;
    if is_empty(wide) {
        return NOWHERE;
    }
    (
        (2 * wide.0 - 18).max(0),
        (2 * wide.1 - 18).max(0),
        (2 * wide.2 + 18).min(size.0 as i64),
        (2 * wide.3 + 18).min(size.1 as i64),
    )
}

/// The textures of a window's glass and what its pyramids hold.
pub(super) struct GlassPart {
    heap: Id,
    scene: Id,
    pong: Id,
    pings: Vec<Id>,
    size: (usize, usize),
    held: Need,
    /// Of each pyramid the sum of what it was built over; `None` where it
    /// has to be built.
    built: Vec<Option<u64>>,
    /// Frames in a row that needed less than half of what is held.
    loose: u32,
    /// How many pyramids the last frame built.
    #[cfg(test)]
    pub(super) stale: usize,
}

impl Drop for GlassPart {
    fn drop(&mut self) {
        for held in self.pings.iter().chain([&self.scene, &self.pong, &self.heap]) {
            if !held.is_null() {
                unsafe { msg_void(*held, sel("release")) };
            }
        }
    }
}

/// What a frame encodes of it.
pub(super) struct PartFrame {
    pub(super) scene: Id,
    pub(super) pong: Id,
    /// By run: the pyramid a batch of panes reads, null for another run.
    pub(super) panes: Vec<Id>,
    /// The runs whose pyramid is built anew, in order.
    pub(super) stale: Vec<usize>,
    /// The device px of the scene that they read.
    pub(super) within: Span,
}

impl GlassPart {
    /// The glass of the frame just walked, in `slot`, whose textures are
    /// made or grown as it needs. `None`, and nothing kept, where the
    /// device has no such textures or they would save too little.
    pub(super) unsafe fn plan(
        slot: &mut Option<GlassPart>,
        stack: &MetalStack,
        ground: &MetalGround,
        batches: &FrameBatches,
        size: (usize, usize),
        canvas: Color,
    ) -> Option<PartFrame> {
        unsafe {
            let part = Self::fitted(slot, stack, batches, size);
            if part.is_none() {
                *slot = None;
                return None;
            }
            let part = slot.as_mut()?;
            let mut frame = PartFrame {
                scene: part.scene,
                pong: part.pong,
                panes: vec![null_mut(); batches.runs.len()],
                stale: Vec::new(),
                within: NOWHERE,
            };
            let mut keys: Vec<Option<u64>> = Vec::new();
            for (at, run) in batches.runs.iter().enumerate() {
                if run.kind != RunKind::Glass {
                    continue;
                }
                if !run.reuse {
                    let area = under(run, size);
                    let key = beneath(batches, ground, at, area, &keys, size, canvas);
                    let batch = keys.len();
                    if key.is_none() || part.built[batch] != key {
                        frame.stale.push(at);
                        frame.within = joined(frame.within, area);
                    }
                    part.built[batch] = key;
                    keys.push(key);
                }
                frame.panes[at] = part.pings[keys.len().saturating_sub(1)];
            }
            #[cfg(test)]
            {
                part.stale = frame.stale.len();
            }
            Some(frame)
        }
    }

    /// What the textures hold, in bytes.
    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.held.count() * TILE_BYTES
    }

    /// Nothing of the pyramids holds: a frame that was to build one failed.
    pub(super) fn forget(&mut self) {
        self.built.fill(None);
    }

    unsafe fn fitted(
        slot: &mut Option<GlassPart>,
        stack: &MetalStack,
        batches: &FrameBatches,
        size: (usize, usize),
    ) -> Option<()> {
        unsafe {
            let panes = || batches.runs.iter().filter(|run| run.kind == RunKind::Glass && !run.reuse);
            // on a phone nothing of this was seen to draw yet
            let has_sparse = cfg!(target_os = "macos")
                && msg_u64_u64(stack.device, sel("supportsFamily:"), FAMILY) & 0xff != 0;
            if size.0 == 0 || size.1 == 0 || panes().count() > MOST || !has_sparse {
                return None;
            }
            let tile = |format| {
                let tile = msg_size_u64x3(stack.device, sel("sparseTileSizeWithTextureType:pixelFormat:sampleCount:"), 2, format, 1);
                (tile.width.max(1) as i64, tile.height.max(1) as i64)
            };
            let (of_scene, of_level) = (tile(stack.format), tile(PIXEL_FORMAT_RGBA8_SRGB));
            let needed = |more: i64| {
                let mut need = Need { scene: NOWHERE, pong: [NOWHERE; LEVELS], pings: Vec::new() };
                for run in panes() {
                    need.scene = joined(need.scene, tiles_over(under(run, size), more, size, of_scene));
                    let mut ping = [NOWHERE; LEVELS];
                    for windows in glass::level_windows(run.reads, size.0, size.1, run.levels as usize) {
                        let pong = &mut need.pong[windows.level];
                        *pong = joined(*pong, tiles_over(windows.wide, more, windows.size, of_level));
                        ping[windows.level] = tiles_over(windows.window, more, windows.size, of_level);
                    }
                    need.pings.push(ping);
                }
                need
            };
            let need = needed(0);
            // the window's own size: the scene, and two pyramids of a
            // quarter of its texels and a third more
            let whole = size.0 * size.1 * 4 * 5 / 3;
            if need.count() * TILE_BYTES * 4 > whole * 3 {
                return None;
            }
            let mut make = None;
            match slot {
                Some(part) if part.size == size && part.held.holds(&need) => {
                    part.loose = if need.count() * 2 < part.held.count() { part.loose + 1 } else { 0 };
                    if part.loose > LOOSE {
                        make = Some(need);
                    }
                }
                Some(part) if part.size == size => {
                    let grown = needed(MORE).joined(&part.held);
                    make = Some(if grown.count() * TILE_BYTES * 4 > whole * 3 { need } else { grown });
                }
                _ => make = Some(need),
            }
            if let Some(held) = make {
                *slot = None;
                *slot = Self::new(stack, size, held);
            }
            slot.as_ref().map(|_| ())
        }
    }

    unsafe fn new(stack: &MetalStack, size: (usize, usize), held: Need) -> Option<GlassPart> {
        unsafe {
            let descriptor = msg_id(msg_id(class("MTLHeapDescriptor"), sel("alloc")), sel("init"));
            msg_void_u64(descriptor, sel("setType:"), HEAP_SPARSE);
            msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_PRIVATE);
            // the passes of a frame, and the frames, follow one another
            msg_void_u64(descriptor, sel("setHazardTrackingMode:"), HAZARDS_TRACKED);
            // the smallest levels of a texture lie in one tile together
            let tiles = held.count() + 2 + held.pings.len();
            msg_void_u64(descriptor, sel("setSize:"), (tiles * TILE_BYTES) as u64);
            let heap = msg_id_arg(stack.device, sel("newHeapWithDescriptor:"), descriptor);
            msg_void(descriptor, sel("release"));
            if heap.is_null() {
                return None;
            }
            let half = (size.0.div_ceil(2).max(1), size.1.div_ceil(2).max(1));
            let part = GlassPart {
                heap,
                scene: make_texture(heap, stack.format, size, 1),
                pong: make_texture(heap, PIXEL_FORMAT_RGBA8_SRGB, half, LEVELS as u32),
                pings: held.pings.iter().map(|_| make_texture(heap, PIXEL_FORMAT_RGBA8_SRGB, half, LEVELS as u32)).collect(),
                size,
                built: vec![None; held.pings.len()],
                held,
                loose: 0,
                #[cfg(test)]
                stale: 0,
            };
            crate::trace::mark("X", format_args!("what=glass bytes={}", tiles * TILE_BYTES));
            if part.scene.is_null() || part.pong.is_null() || part.pings.iter().any(|ping| ping.is_null()) {
                return None;
            }
            let command = msg_id(stack.queue, stack.sels.command_buffer);
            let encoder = msg_id(command, sel("resourceStateCommandEncoder"));
            if encoder.is_null() {
                return None;
            }
            part.map(encoder, part.scene, &[part.held.scene]);
            part.map(encoder, part.pong, &part.held.pong);
            for (ping, spans) in part.pings.iter().zip(&part.held.pings) {
                part.map(encoder, *ping, spans);
            }
            msg_void(encoder, stack.sels.end_encoding);
            msg_void(command, stack.sels.commit);
            msg_void(command, stack.sels.wait_completed);
            (msg_u64(command, stack.sels.status) == STATUS_COMPLETED).then_some(part)
        }
    }

    unsafe fn map(&self, encoder: Id, texture: Id, spans: &[Span]) {
        unsafe {
            let tail = msg_u64(texture, sel("firstMipmapInTail"));
            for (level, &span) in spans.iter().enumerate() {
                if is_empty(span) {
                    continue;
                }
                let (level, span) = if level as u64 >= tail { (tail, (0, 0, 1, 1)) } else { (level as u64, span) };
                let region = MTLRegion {
                    origin: MTLOrigin { x: span.0 as u64, y: span.1 as u64, z: 0 },
                    size: MTLSize { width: (span.2 - span.0) as u64, height: (span.3 - span.1) as u64, depth: 1 },
                };
                msg_void_map(encoder, sel("updateTextureMapping:mode:region:mipLevel:slice:"), texture, 0, region, level, 0);
                if level == tail {
                    break;
                }
            }
        }
    }
}

/// A sum of all that is painted in `area` of the scene before run `at`:
/// the instances that reach it, and what their pictures hold. `None` where
/// that cannot be told, of a world or of a picture another program draws.
fn beneath(
    batches: &FrameBatches,
    ground: &MetalGround,
    at: usize,
    area: Span,
    panes: &[Option<u64>],
    size: (usize, usize),
    canvas: Color,
) -> Option<u64> {
    let mut sum = std::hash::DefaultHasher::new();
    let run = &batches.runs[at];
    (size, area, run.reads, run.levels, [canvas.r, canvas.g, canvas.b, canvas.a]).hash(&mut sum);
    let reaches = |low: [f32; 2], high: [f32; 2]| {
        (low[0] as f64) < area.2 as f64
            && (low[1] as f64) < area.3 as f64
            && high[0] as f64 > area.0 as f64
            && high[1] as f64 > area.1 as f64
    };
    let cut = |a: &[f32; 4], b: &[f32; 4]| reaches([a[0].max(b[0]), a[1].max(b[1])], [a[2].min(b[2]), a[3].min(b[3])]);
    let mut pane = 0;
    for run in &batches.runs[..at] {
        let batch = if run.kind == RunKind::Glass {
            pane += usize::from(!run.reuse);
            pane.saturating_sub(1)
        } else {
            0
        };
        let bounds = run.bounds;
        if !reaches([bounds.0 as f32, bounds.1 as f32], [bounds.2 as f32, bounds.3 as f32]) {
            continue;
        }
        let picture = |sum: &mut std::hash::DefaultHasher, index: u16| {
            let id = *batches.textures.get(index as usize)?;
            (id, ground.fed.get(&id)).hash(sum);
            (!ground.native.contains_key(&id)).then_some(())
        };
        let (kind, atlas) = match run.kind {
            RunKind::Rects => (0u8, false),
            RunKind::Knockout => (1, false),
            RunKind::Glass => (2, false),
            RunKind::Sprites => (3, true),
            RunKind::Texture(_) => (4, false),
            RunKind::Live(_) => (5, false),
            RunKind::Premultiplied => (6, true),
            RunKind::PremultipliedTexture(_) => (7, false),
            RunKind::Turned => (8, true),
            RunKind::TurnedTexture(_) => (9, false),
            RunKind::World(_) => return None,
        };
        kind.hash(&mut sum);
        if let RunKind::Texture(index) | RunKind::Live(index) | RunKind::PremultipliedTexture(index) | RunKind::TurnedTexture(index) = run.kind {
            picture(&mut sum, index)?;
        }
        if atlas {
            ground.uploads.hash(&mut sum);
        }
        sum.write(as_bytes(std::slice::from_ref(&batches.rounds[run.round as usize])));
        let range = run.base as usize..(run.base + run.count) as usize;
        match run.kind {
            RunKind::Rects | RunKind::Knockout => {
                let mut shape = false;
                for rect in &batches.rects[range] {
                    // the instance after a box's shadow is its shape
                    let is_shape = std::mem::take(&mut shape);
                    if is_shape || cut(&rect.rect, &rect.clip) {
                        sum.write(as_bytes(std::slice::from_ref(rect)));
                        shape = !is_shape && rect.params[2] == bunny_ui::gpu::walk::KIND_BOX_SHADOW;
                    }
                }
            }
            RunKind::Glass => {
                sum.write(as_bytes(&batches.glass[range]));
                (*panes.get(batch)?)?.hash(&mut sum);
            }
            RunKind::Turned | RunKind::TurnedTexture(_) => sum.write(as_bytes(&batches.turned[range])),
            _ => {
                for sprite in batches.sprites[range].iter().filter(|sprite| cut(&sprite.dest, &sprite.clip)) {
                    sum.write(as_bytes(std::slice::from_ref(sprite)));
                }
            }
        }
    }
    Some(sum.finish())
}
