//! Executors chosen at run time, one of them checking the lowering against the CPU reference
//! on every stream it draws.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::render::web::draw::backend::{Backend, Cpu, Lowering, difference};
use crate::render::web::draw::command::Stream;
use crate::render::web::draw::lowered::passes::{Route, render};
use crate::render::web::draw::lowered::{Lowered, lower, most_work};
use crate::render::web::draw::pixmap::Pixmap;

/// What a checking executor found over the streams it drew.
#[derive(Debug)]
pub struct Tally {
    streams: AtomicUsize,
    lowered: AtomicUsize,
    words: AtomicUsize,
    mismatched: AtomicUsize,
    accelerated: AtomicUsize,
    routed: AtomicUsize,
    kept: Mutex<Vec<(&'static str, usize)>>,
}

impl Tally {
    pub const fn new() -> Self {
        Self {
            streams: AtomicUsize::new(0),
            lowered: AtomicUsize::new(0),
            words: AtomicUsize::new(0),
            mismatched: AtomicUsize::new(0),
            accelerated: AtomicUsize::new(0),
            routed: AtomicUsize::new(0),
            kept: Mutex::new(Vec::new()),
        }
    }

    pub fn mismatched(&self) -> usize {
        self.mismatched.load(Ordering::Relaxed)
    }

    pub fn accelerated(&self) -> usize {
        self.accelerated.load(Ordering::Relaxed)
    }

    /// Streams an accelerated executor left to the CPU, too little work in them.
    pub fn routed(&self) -> usize {
        self.routed.load(Ordering::Relaxed)
    }

    fn keep(&self, kind: &'static str) {
        let Ok(mut kept) = self.kept.lock() else {
            return;
        };
        match kept.iter_mut().find(|(name, _)| *name == kind) {
            Some((_, count)) => *count += 1,
            None => kept.push((kind, 1)),
        }
    }

    /// One line: the streams drawn, how many were lowered and in how many words, how many
    /// drew other bytes lowered, and what kept the others on the CPU.
    pub fn report(&self) -> String {
        let mut line = format!(
            "bunny-web: {} streams, {} lowered in {} words, {} mismatched, {} accelerated, {} \
             routed to the CPU",
            self.streams.load(Ordering::Relaxed),
            self.lowered.load(Ordering::Relaxed),
            self.words.load(Ordering::Relaxed),
            self.mismatched(),
            self.accelerated(),
            self.routed(),
        );
        if let Ok(mut kept) = self.kept.lock() {
            kept.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            for (kind, count) in kept.iter() {
                let _ = write!(line, ", {kind} {count}");
            }
        }
        line
    }
}

impl Default for Tally {
    fn default() -> Self {
        Self::new()
    }
}

/// How much work, in samples and taps, a draw needs before it goes to an accelerator: about
/// what the CPU samples in the time a draw waits for its round trip.
const WORTH: u64 = 100_000;

static WORTH_SET: AtomicU64 = AtomicU64::new(WORTH);
static WORTH_CHOSEN: AtomicBool = AtomicBool::new(false);

/// Draws with less work than `work` go to the CPU; 0 sends every draw to the accelerator.
pub fn route_below(work: u64) {
    WORTH_SET.store(work, Ordering::Relaxed);
    WORTH_CHOSEN.store(true, Ordering::Release);
}

/// The line set by [`route_below`], else `BUNNY_WEB_WORTH`, else [`WORTH`].
fn worth() -> u64 {
    static FROM_ENV: OnceLock<u64> = OnceLock::new();
    if WORTH_CHOSEN.load(Ordering::Acquire) {
        return WORTH_SET.load(Ordering::Relaxed);
    }
    *FROM_ENV.get_or_init(|| {
        std::env::var("BUNNY_WEB_WORTH")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(WORTH)
    })
}

/// An executor picked at run time.
#[derive(Debug, Clone, Copy)]
pub enum Executor {
    Cpu(Cpu),
    Lowering(Lowering),
    /// The CPU reference, each stream also lowered and drawn from integers, the two compared
    /// byte for byte into the tally.
    Checked(Cpu, &'static Tally),
    Accelerated {
        cpu: Cpu,
        draw: fn(&Lowered) -> Option<Pixmap>,
        audit: Option<&'static Tally>,
    },
    /// Each stream drawn whole by `draw` as a GPU raster draws it, where it can; by the CPU
    /// reference otherwise.
    Gpu {
        cpu: Cpu,
        draw: fn(&Stream) -> Option<Pixmap>,
    },
}

impl Backend for Executor {
    fn execute(&mut self, stream: &Stream) -> Pixmap {
        match self {
            Self::Cpu(cpu) => cpu.execute(stream),
            Self::Lowering(lowering) => lowering.execute(stream),
            Self::Checked(cpu, tally) => checked(*cpu, tally, stream),
            Self::Accelerated { cpu, draw, audit } => accelerated(*cpu, *draw, *audit, stream),
            Self::Gpu { cpu, draw } => draw(stream).unwrap_or_else(|| cpu.execute(stream)),
        }
    }
}

fn checked(mut cpu: Cpu, tally: &Tally, stream: &Stream) -> Pixmap {
    let expected = cpu.execute(stream);
    tally.streams.fetch_add(1, Ordering::Relaxed);
    match lower(stream) {
        Ok(lowered) => {
            tally.lowered.fetch_add(1, Ordering::Relaxed);
            tally.words.fetch_add(lowered.words(), Ordering::Relaxed);
            let drawn = cpu.draw_lowered(&lowered);
            if let Err(pixel) = difference(&expected, &drawn) {
                tally.mismatched.fetch_add(1, Ordering::Relaxed);
                eprintln!("bunny-web: a lowered stream draws other bytes, first at {pixel:?}");
            }
        }
        Err(kept) => tally.keep(kept.kind),
    }
    expected
}

fn accelerated(
    mut cpu: Cpu,
    draw: fn(&Lowered) -> Option<Pixmap>,
    audit: Option<&Tally>,
    stream: &Stream,
) -> Pixmap {
    let route = Route {
        cpu,
        draw,
        worth: worth(),
        sent: std::cell::Cell::new(0),
    };
    // A stream that cannot hold work enough is not even lowered.
    if most_work(stream) < route.worth {
        if let Some(tally) = audit {
            tally.streams.fetch_add(1, Ordering::Relaxed);
            tally.routed.fetch_add(1, Ordering::Relaxed);
        }
        return cpu.execute(stream);
    }
    let candidate = render(cpu, stream, &route);
    let Some(tally) = audit else {
        return candidate.unwrap_or_else(|| cpu.execute(stream));
    };
    tally.streams.fetch_add(1, Ordering::Relaxed);
    let expected = cpu.execute(stream);
    let Some(candidate) = candidate else {
        return expected;
    };
    let counter = if route.sent.get() == 0 {
        &tally.routed
    } else {
        &tally.accelerated
    };
    counter.fetch_add(1, Ordering::Relaxed);
    if let Err(pixel) = difference(&expected, &candidate) {
        tally.mismatched.fetch_add(1, Ordering::Relaxed);
        eprintln!("bunny-web: GPU mismatch at {pixel:?}; using CPU pixels");
        return expected;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::render::web::draw::area::Area;
    use crate::render::web::draw::color::Rgba;
    use crate::render::web::draw::command::{Command, Recorder, Sampling, Surface};
    use crate::render::web::draw::resample::Tiling;
    use crate::render::web::draw::shapes::Rounded;
    use crate::render::web::vector::{ChromeTiles, IntRect};

    const PAGE: Area = Area {
        left: 0.0,
        top: 0.0,
        right: 500.0,
        bottom: 400.0,
    };

    fn stream(image: bool) -> Stream {
        let mut recorder = Recorder::new(Surface::Page {
            width: 500,
            height: 400,
            tiles: ChromeTiles::SOFTWARE,
        });
        recorder.push(Command::Fill {
            area: PAGE,
            color: Rgba::WHITE,
        });
        recorder.push(Command::FillRounded {
            shape: Rounded::new(
                Area {
                    left: 10.5,
                    top: 20.25,
                    right: 300.0,
                    bottom: 90.75,
                },
                [(8.0, 8.0); 4],
            ),
            color: Rgba::new(20, 90, 200, 170),
        });
        if image {
            let mut pixels = Pixmap::new(400, 300);
            for (i, pixel) in pixels.pixels.iter_mut().enumerate() {
                let [a, b, ..] = i.to_le_bytes();
                *pixel = Rgba::new(a, b, a ^ b, 255);
            }
            recorder.push(Command::Image {
                image: Arc::new(pixels),
                area: PAGE,
                sampling: Sampling::Mipmap(Tiling::PAGE),
            });
        }
        recorder.finish()
    }

    #[test]
    fn streams_without_work_for_the_accelerator_stay_on_the_cpu() {
        static TEXT: Tally = Tally::new();
        static PICTURE: Tally = Tally::new();
        route_below(WORTH);
        let text = stream(false);
        assert_eq!(lower(&text).map(|lowered| lowered.work()), Ok(0));
        assert_eq!(most_work(&text), 0);
        let mut wrong = Executor::Accelerated {
            cpu: Cpu::alone(),
            draw: |_| Some(Pixmap::new(1, 1)),
            audit: Some(&TEXT),
        };
        assert_eq!(wrong.execute(&text), Cpu::alone().execute(&text));
        assert_eq!(
            (TEXT.routed(), TEXT.accelerated(), TEXT.mismatched()),
            (1, 0, 0)
        );

        let picture = stream(true);
        let work = lower(&picture).map(|lowered| lowered.work());
        assert_eq!(work, Ok(500 * 400));
        assert_eq!(most_work(&picture), 500 * 400);
        let mut drawn = Executor::Accelerated {
            cpu: Cpu::alone(),
            draw: |lowered| Some(Cpu::alone().draw_lowered(lowered)),
            audit: Some(&PICTURE),
        };
        assert_eq!(drawn.execute(&picture), Cpu::alone().execute(&picture));
        assert_eq!(
            (
                PICTURE.routed(),
                PICTURE.accelerated(),
                PICTURE.mismatched()
            ),
            (0, 1, 0)
        );
    }

    #[test]
    fn a_part_of_a_picture_draws_what_the_whole_one_draws() {
        use crate::render::web::draw::{Part, mipmap, mipmap_level};
        let mut whole = Pixmap::new(731, 517);
        for (i, pixel) in whole.pixels.iter_mut().enumerate() {
            let [a, b, c, ..] = (i.wrapping_mul(2_654_435_761) >> 7).to_le_bytes();
            *pixel = Rgba::new(a, b, c, if i % 5 == 0 { a } else { 255 });
        }
        let whole = Arc::new(whole);
        let source = (whole.width, whole.height);
        let window = IntRect::new(256, 512, 512, 768);
        let layer = IntRect::new(0, 0, 1200, 1200);
        let area = |left: f64, top: f64, width: f64, height: f64| Area {
            left,
            top,
            right: left + width,
            bottom: top + height,
        };
        let tiles = ChromeTiles::SOFTWARE;
        let tiling = Tiling::page(tiles);
        for at in [
            area(-20.0, -300.0, 731.0, 517.0),
            area(3.0, -100.0, 1000.0, 700.0),
            area(3.0, -100.0, 365.0, 258.0),
            area(-3.0, 20.0, 200.0, 141.0),
            area(40.0, 100.0, 61.0, 90.0),
            area(-900.0, -900.0, 4000.0, 3000.0),
        ] {
            let shown = (at.right - at.left, at.bottom - at.top);
            let level = mipmap_level(source, shown);
            let held = mipmap(&whole, level);
            let size = (held.width, held.height);
            let cut = [100.25, 80.5, 600.75, 401.0];
            let shifted = area(at.left + 0.375, at.top + 0.25, shown.0, shown.1);
            for (at, sampling) in [
                (at, Sampling::Mipmap(tiling)),
                (shifted, Sampling::Placed(tiling)),
                (at, Sampling::Cut(tiling, cut)),
            ] {
                let mut recorders = [0, 1].map(|_| Recorder::new(Surface::Window { window, layer, tiles }));
                let clip = recorders[0].clip();
                let read = match sampling {
                    Sampling::Cut(_, source) if shown.0 >= 501.0 && shown.1 >= 321.0 => {
                        Part::read_cut(size, source, at, clip)
                    }
                    Sampling::Cut(..) => continue,
                    _ => Part::read(size, at, clip),
                };
                let Some([left, top, right, bottom]) = read else { continue };
                let pixels = (top..bottom)
                    .flat_map(|y| (left..right).map(move |x| (x, y)))
                    .filter_map(|(x, y)| held.pixel(x, y))
                    .collect();
                let part = Part {
                    source,
                    level,
                    size,
                    corner: (left, top),
                    pixels: Arc::new(Pixmap { width: right - left, height: bottom - top, pixels }),
                };
                if matches!(sampling, Sampling::Cut(..)) && level > 0 {
                    continue;
                }
                let [ours, theirs] = &mut recorders;
                ours.push(Command::Part { part: Arc::new(part), area: at, sampling });
                theirs.push(Command::Image { image: Arc::clone(&whole), area: at, sampling });
                let [ours, theirs] = recorders.map(Recorder::finish);
                let (part, whole) = (Cpu::alone().execute(&ours), Cpu::alone().execute(&theirs));
                assert!(part == whole, "{at:?} {sampling:?} level {level}");
                if let (Ok(ours), Ok(theirs)) = (lower(&ours), lower(&theirs)) {
                    assert!(Cpu::alone().draw_lowered(&ours) == Cpu::alone().draw_lowered(&theirs));
                }
            }
        }
    }
}
