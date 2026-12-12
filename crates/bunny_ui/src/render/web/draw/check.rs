//! Executors chosen at run time, one of them checking the lowering against the CPU reference
//! on every stream it draws.

use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::render::web::draw::backend::{Backend, Cpu, Lowering, difference};
use crate::render::web::draw::command::Stream;
use crate::render::web::draw::lowered::{Lowered, lower};
use crate::render::web::draw::pixmap::Pixmap;

/// What a checking executor found over the streams it drew.
#[derive(Debug)]
pub struct Tally {
    streams: AtomicUsize,
    lowered: AtomicUsize,
    words: AtomicUsize,
    mismatched: AtomicUsize,
    accelerated: AtomicUsize,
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
            kept: Mutex::new(Vec::new()),
        }
    }

    pub fn mismatched(&self) -> usize {
        self.mismatched.load(Ordering::Relaxed)
    }

    pub fn accelerated(&self) -> usize {
        self.accelerated.load(Ordering::Relaxed)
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
            "bunny-web: {} streams, {} lowered in {} words, {} mismatched, {} accelerated",
            self.streams.load(Ordering::Relaxed),
            self.lowered.load(Ordering::Relaxed),
            self.words.load(Ordering::Relaxed),
            self.mismatched(),
            self.accelerated(),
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
}

impl Backend for Executor {
    fn execute(&mut self, stream: &Stream) -> Pixmap {
        match self {
            Self::Cpu(cpu) => cpu.execute(stream),
            Self::Lowering(lowering) => lowering.execute(stream),
            Self::Checked(cpu, tally) => checked(*cpu, tally, stream),
            Self::Accelerated { cpu, draw, audit } => accelerated(*cpu, *draw, *audit, stream),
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
    let candidate = lower(stream).ok().and_then(|lowered| draw(&lowered));
    let Some(tally) = audit else {
        return candidate.unwrap_or_else(|| cpu.execute(stream));
    };
    tally.streams.fetch_add(1, Ordering::Relaxed);
    let expected = cpu.execute(stream);
    let Some(candidate) = candidate else {
        return expected;
    };
    tally.accelerated.fetch_add(1, Ordering::Relaxed);
    if let Err(pixel) = difference(&expected, &candidate) {
        tally.mismatched.fetch_add(1, Ordering::Relaxed);
        eprintln!("bunny-web: GPU mismatch at {pixel:?}; using CPU pixels");
        return expected;
    }
    candidate
}
