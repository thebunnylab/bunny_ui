//! The search over bunny's knobs for the material nearest the system's.
//!
//! A sweep says how far bunny's glass is from the system's; this says
//! which knobs bring it nearer. It holds the reference's pictures still
//! and moves one knob at a time — first the ones the face answers to,
//! then the rim's — keeping a move when the pictures come closer, with a
//! step that halves each round. The frames it reads are drawn by Metal
//! with no window, so a search opens nothing on the screen once the
//! reference is kept.
//!
//! What it finds is a suggestion: a sweep with the same `--knobs` is what
//! measures it, through the window.

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::thread;

use super::zones::{self, Map, Picture, Tally};
use super::{Case, Ground, native};
use crate::error::{self, Error, Result};
use crate::term;

/// What a search was asked.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The scenes to fit over; empty for every scene.
    pub only: Vec<String>,
    /// The pictures behind the panes; empty for every one.
    pub backgrounds: Vec<String>,
    /// `regular` or `clear`.
    pub variant: String,
    /// `light` or `dark`.
    pub scheme: String,
    /// The panes whose pixels count; empty for every pane.
    pub panes: Vec<String>,
    /// Where the search starts, laid over the variant's own numbers.
    pub knobs: String,
    /// How many times it goes over the knobs.
    pub rounds: usize,
    /// The knobs the search may move, by the names `--knobs` spells them
    /// with; empty for every knob. The others stay where they start, which
    /// is how one material is fitted to share its lens with another.
    pub moves: Vec<String>,
}

/// The names a `--move` may give.
pub const MOVABLE: [&str; 7] = ["blur", "tint", "saturation", "brightness", "refraction", "chromatic", "highlight"];

/// One number of the material, and how far a first step moves it.
struct Knob {
    name: &'static str,
    low: f64,
    high: f64,
    step: f64,
}

/// The knobs in the order they are moved: the face's, then the rim's.
const KNOBS: [Knob; 10] = [
    Knob { name: "blur", low: 0.0, high: 48.0, step: 4.0 },
    Knob { name: "tint level", low: 0.0, high: 255.0, step: 32.0 },
    Knob { name: "tint alpha", low: 0.0, high: 255.0, step: 24.0 },
    Knob { name: "saturation", low: 0.0, high: 3.0, step: 0.25 },
    Knob { name: "brightness", low: 0.5, high: 1.6, step: 0.1 },
    Knob { name: "refraction band", low: 1.0, high: 48.0, step: 4.0 },
    Knob { name: "refraction amount", low: 0.0, high: 96.0, step: 8.0 },
    Knob { name: "chromatic", low: 0.0, high: 0.4, step: 0.05 },
    Knob { name: "highlight band", low: 0.5, high: 8.0, step: 1.0 },
    Knob { name: "highlight intensity", low: 0.0, high: 2.0, step: 0.2 },
];

type Values = [f64; 10];

/// The numbers a variant starts from: `Glass::regular()` and
/// `Glass::clear()` as they stand in `bunny_ui::layout`. The regular
/// material's wash is the one number that follows the scheme.
fn start(variant: &str, scheme: &str) -> Values {
    match (variant, scheme) {
        ("clear", _) => [1.25, 255.0, 32.0, 1.1, 1.08, 27.0, 31.0, 0.0, 1.5, 1.45],
        (_, "dark") => [13.0, 72.0, 125.0, 2.2, 1.0, 18.0, 16.0, 0.0, 0.5, 0.6],
        _ => [13.0, 255.0, 135.0, 2.2, 1.0, 18.0, 16.0, 0.0, 0.5, 0.6],
    }
}

/// The values as `glass-bunny --knobs` reads them.
fn spell(values: &Values) -> String {
    let byte = |value: f64| value.round().clamp(0.0, 255.0) as u8;
    let (level, alpha) = (byte(values[1]), byte(values[2]));
    format!(
        "blur={:.3},tint={level:02x}{level:02x}{level:02x}{alpha:02x},saturation={:.3},brightness={:.3},refraction={:.3}/{:.3},chromatic={:.3},highlight=ffffffff/{:.3}/{:.3}",
        values[0], values[3], values[4], values[5], values[6], values[7], values[8], values[9]
    )
}

/// Lays a `--knobs` list over `values`: the same spelling [`spell`]
/// writes, any part of it.
fn lay(values: &mut Values, knobs: &str) -> Result<()> {
    for knob in knobs.split(',').filter(|knob| !knob.is_empty()) {
        let bad = || Error::usage(format!("cannot read the knob `{knob}`"));
        let (name, value) = knob.split_once('=').ok_or_else(bad)?;
        let parts: Vec<&str> = value.split('/').collect();
        let real = |text: &str| text.parse::<f64>().map_err(|_| bad());
        match (name, parts.as_slice()) {
            ("blur", [sigma]) => values[0] = real(sigma)?,
            ("tint", [tint]) if tint.len() == 8 => {
                let packed = u32::from_str_radix(tint, 16).map_err(|_| bad())?;
                values[1] = f64::from(packed >> 24);
                values[2] = f64::from(packed & 0xff);
            }
            ("saturation", [amount]) => values[3] = real(amount)?,
            ("brightness", [amount]) => values[4] = real(amount)?,
            ("refraction", [band, amount]) => (values[5], values[6]) = (real(band)?, real(amount)?),
            ("chromatic", [amount]) => values[7] = real(amount)?,
            ("highlight", [_, band, intensity]) => (values[8], values[9]) = (real(band)?, real(intensity)?),
            _ => return Err(bad()),
        }
    }
    Ok(())
}

/// One case held still: the reference's picture, and what bunny is told
/// to draw the same scene.
struct Target {
    label: String,
    args: Vec<String>,
    reference: Picture,
    map: Map,
    /// Which panes count.
    counted: Vec<bool>,
    frame: PathBuf,
}

/// How far bunny is from the reference over the counted panes: the face
/// and the rim.
#[derive(Clone, Copy, Debug, Default)]
struct Distance {
    face: Tally,
    rim: Tally,
}

fn mean(tally: &Tally) -> f64 {
    if tally.pixels == 0 { 0.0 } else { tally.sum as f64 / (tally.pixels as f64 * 3.0) }
}

impl Distance {
    /// The number the search brings down: the face's mean error and the
    /// rim's, each for half. By area the face would drown the rim, and
    /// the rim is where the lens is.
    fn cost(&self) -> f64 {
        f64::midpoint(mean(&self.face), mean(&self.rim))
    }

    fn add(&mut self, other: &Distance) {
        for (into, from) in [(&mut self.face, &other.face), (&mut self.rim, &other.rim)] {
            into.pixels += from.pixels;
            into.differing += from.differing;
            into.max = into.max.max(from.max);
            into.sum += from.sum;
        }
    }
}

/// Draws every target with `knobs` — at once, a frame each — and measures.
fn measure(ground: &Ground, targets: &[Target], knobs: &str) -> Result<Vec<Distance>> {
    let scale = ground.screen.scale;
    thread::scope(|scope| {
        let drawn: Vec<_> = targets
            .iter()
            .map(|target| {
                scope.spawn(move || -> Result<Distance> {
                    let mut args = target.args.clone();
                    args.extend([String::from("--knobs"), knobs.to_owned()]);
                    let frame = native::offscreen(&ground.tools, &args, "gpu", scale, &target.frame)?;
                    let compared = zones::compare(&target.reference, &frame, &target.map);
                    let mut distance = Distance::default();
                    for (pane, _) in compared.panes.iter().zip(&target.counted).filter(|(_, counted)| **counted) {
                        distance.add(&Distance { face: pane[0], rim: pane[1] });
                    }
                    Ok(distance)
                })
            })
            .collect();
        drawn.into_iter().map(|one| one.join().map_err(|_| Error::new("a frame's thread died"))?).collect()
    })
}

fn total(distances: &[Distance]) -> Distance {
    let mut all = Distance::default();
    for distance in distances {
        all.add(distance);
    }
    all
}

/// Searches, prints what it found, and leaves it in
/// `target/fidelity/glass/fit-<variant>-<scheme>.txt`.
///
/// # Errors
///
/// A sweep's own, a pane no scene has, or a frame that would not draw.
pub fn run(options: &Options) -> Result<()> {
    let ground = super::ground(&options.only)?;
    let or = |asked: &[String], all: &[&str]| -> Vec<String> {
        if asked.is_empty() { all.iter().map(|name| (*name).to_owned()).collect() } else { asked.to_vec() }
    };
    let pictures = or(&options.backgrounds, &super::backgrounds::NAMES);
    let frames = ground.out.join("fit");
    fs::create_dir_all(&frames).map_err(error::at(&frames))?;
    let mut targets = Vec::new();
    for scene in &ground.scenes {
        if let Some(missing) = options.panes.iter().find(|name| !scene.panes.iter().any(|pane| pane.name == **name)) {
            return Err(Error::usage(format!("the scene `{}` has no pane `{missing}`", scene.name)));
        }
        for background in &pictures {
            let case = Case {
                scene: scene.name.clone(),
                background: background.clone(),
                variant: options.variant.clone(),
                scheme: options.scheme.clone(),
            };
            let (file, source) = ground.background(scene, background)?;
            let args = native::arguments(scene, &file, &case.variant, &case.scheme);
            let (shot, _) = super::reference(&ground, scene, &case, &args, &source, false)?;
            targets.push(Target {
                label: format!("{}/{background}", scene.name),
                args,
                reference: shot.picture,
                map: Map::of(scene, ground.screen.scale, true),
                counted: scene.panes.iter().map(|pane| options.panes.is_empty() || options.panes.contains(&pane.name)).collect(),
                frame: frames.join(format!("{}.bnyr", case.folder())),
            });
        }
    }
    if targets.is_empty() {
        return Err(Error::new("nothing to fit over"));
    }

    if let Some(unknown) = options.moves.iter().find(|name| !MOVABLE.contains(&name.as_str())) {
        return Err(Error::usage(format!("there is no knob `{unknown}`: the knobs are {}", MOVABLE.join(", "))));
    }
    let free = |knob: &Knob| options.moves.is_empty() || options.moves.iter().any(|name| knob.name.starts_with(name.as_str()));
    let mut values = start(&options.variant, &options.scheme);
    lay(&mut values, &options.knobs)?;
    let first = measure(&ground, &targets, &spell(&values))?;
    let mut best = total(&first).cost();
    println!(
        "{} {}/{} over {} — {}",
        term::bold("Fitting"),
        options.variant,
        options.scheme,
        targets.iter().map(|target| target.label.as_str()).collect::<Vec<_>>().join(", "),
        if options.panes.is_empty() { String::from("every pane") } else { format!("the panes {}", options.panes.join(", ")) },
    );
    println!("  start                     {best:7.3}   {}", term::dim(&spell(&values)));
    for round in 0..options.rounds.max(1) {
        for (index, knob) in KNOBS.iter().enumerate().filter(|(_, knob)| free(knob)) {
            let step = knob.step / f64::from(1u32 << round.min(16));
            'directions: for direction in [1.0, -1.0] {
                let mut moved = false;
                loop {
                    let mut candidate = values;
                    candidate[index] = (values[index] + direction * step).clamp(knob.low, knob.high);
                    if (candidate[index] - values[index]).abs() < f64::EPSILON {
                        break;
                    }
                    let cost = total(&measure(&ground, &targets, &spell(&candidate))?).cost();
                    if cost + 1e-4 >= best {
                        break;
                    }
                    (values, best, moved) = (candidate, cost, true);
                }
                if moved {
                    break 'directions;
                }
            }
            println!("  round {} {:<19} {best:7.3}   {} = {:.3}", round + 1, knob.name, knob.name, values[index]);
        }
    }

    let last = measure(&ground, &targets, &spell(&values))?;
    let mut text = String::new();
    let _ = writeln!(text, "fit of {}/{} — mean error of a channel, in levels of 255 (and the pixels that differ)\n", options.variant, options.scheme);
    let _ = writeln!(text, "{:<16} {:>22} {:>22}", "", "face: was → is", "rim: was → is");
    let share = |tally: &Tally| if tally.pixels == 0 { 0.0 } else { tally.differing as f64 * 100.0 / tally.pixels as f64 };
    let mut row = |label: &str, was: &Distance, is: &Distance| {
        let _ = writeln!(
            text,
            "{label:<16} {:>7.2} → {:<5.2} ({:>3.0}% → {:>3.0}%) {:>7.2} → {:<5.2} ({:>3.0}% → {:>3.0}%)",
            mean(&was.face),
            mean(&is.face),
            share(&was.face),
            share(&is.face),
            mean(&was.rim),
            mean(&is.rim),
            share(&was.rim),
            share(&is.rim),
        );
    };
    for ((target, was), is) in targets.iter().zip(&first).zip(&last) {
        row(&target.label, was, is);
    }
    row("all", &total(&first), &total(&last));
    let _ = writeln!(text, "\nknobs: {}", spell(&values));
    print!("\n{text}");
    let panes = if options.panes.is_empty() { String::new() } else { format!("-{}", options.panes.join("+")) };
    let path = ground.out.join(format!("fit-{}-{}{panes}.txt", options.variant, options.scheme));
    fs::write(&path, &text).map_err(error::at(&path))?;
    println!("{} {}", term::dim("kept:"), path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the search writes is what it reads back, and what the app
    /// reads.
    #[test]
    fn the_knobs_are_spelled_as_they_are_read() {
        let regular = start("regular", "light");
        assert_eq!(
            spell(&regular),
            "blur=13.000,tint=ffffff87,saturation=2.200,brightness=1.000,refraction=18.000/16.000,chromatic=0.000,highlight=ffffffff/0.500/0.600"
        );
        assert!(spell(&start("regular", "dark")).contains("tint=4848487d"), "the wash follows the scheme");
        assert_eq!(start("clear", "light"), start("clear", "dark"), "clear glass is one material in both");
        let mut values = start("clear", "light");
        assert_eq!((values[0], values[2]), (1.25, 32.0));
        lay(&mut values, &spell(&regular)).unwrap();
        assert_eq!(values, regular);
        lay(&mut values, "blur=20,tint=1c1c1e99").unwrap();
        assert_eq!((values[0], values[1], values[2]), (20.0, 28.0, 153.0));
        assert!(lay(&mut values, "frost=2").is_err());
        assert!(lay(&mut values, "blur").is_err());
    }

    /// The face and the rim weigh the same, whatever their sizes.
    #[test]
    fn the_cost_is_half_the_face_and_half_the_rim() {
        let distance = Distance {
            face: Tally { pixels: 1000, differing: 1000, max: 4, sum: 6000 },
            rim: Tally { pixels: 10, differing: 10, max: 30, sum: 300 },
        };
        assert!((distance.cost() - 6.0).abs() < 1e-9, "(2 + 10) / 2");
        let mut twice = distance;
        twice.add(&distance);
        assert_eq!((twice.face.pixels, twice.rim.sum, twice.rim.max), (2000, 600, 30));
        assert!((twice.cost() - 6.0).abs() < 1e-9);
    }
}
