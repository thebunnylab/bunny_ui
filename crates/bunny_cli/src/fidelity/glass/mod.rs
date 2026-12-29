//! The glass harness: bunny's glass against the system's, pixel by
//! pixel.
//!
//! The page harness holds bunny against Chrome because Chrome is what a
//! page is measured by. For glass the measure is the system's own
//! material, so this harness shows the same picture in two windows — one
//! laying the system's glass over it, one bunny's — captures both with
//! one camera and compares them where the panes are.
//!
//! Three pictures per case: the reference's window (A), bunny's window
//! (B) and bunny's frame drawn by the rasterizer with no window at all
//! (C). A×B is the number that matters. B×C says the window shows what
//! the rasterizer computes, so a difference in A×B is the material's and
//! not the screen's.

pub mod backgrounds;
pub mod fit;
pub mod native;
pub mod report;
pub mod scene;
pub mod table;
pub mod zones;

use std::fs;
use std::path::{Path, PathBuf};

use native::{Focus, Screen, Shot, Tools};
use scene::Scene;
use table::{Pair, Table};
use zones::{Comparison, Map, Picture, Tally, Zone};

use super::baseline::{self, Verdict};
use crate::error::{self, Error, Result};
use crate::formats::png;
use crate::term;

/// The system's two materials, and bunny's two of the same names.
pub const VARIANTS: [&str; 2] = ["regular", "clear"];
/// The two appearances the system's glass has.
pub const SCHEMES: [&str; 2] = ["light", "dark"];

/// What a sweep was asked.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The scenes to capture; empty for every scene.
    pub only: Vec<String>,
    /// The pictures behind the panes; empty for every one.
    pub backgrounds: Vec<String>,
    /// `regular`, `clear`; empty for both, and the scene without its
    /// panes once as the control.
    pub variants: Vec<String>,
    /// `light`, `dark`; empty for both.
    pub schemes: Vec<String>,
    /// Knobs laid over bunny's material for this run — see
    /// `fidelity/glass/README.md`. A run with knobs measures a material
    /// that is not the one in the code, so it is never blessed.
    pub knobs: String,
    /// Write the numbers that shrank into the baseline.
    pub bless: bool,
    /// Cases, by the names a sweep prints, whose zones that grew a bless
    /// writes too. A material fitted again trades one zone for others,
    /// and the trade is somebody's decision: it is made by naming the
    /// case here, never by the sweep.
    pub accept: Vec<String>,
    /// Capture both windows twice and require the same bytes.
    pub check_determinism: bool,
    /// Capture the reference again where a picture of it is kept.
    pub recapture: bool,
}

/// One cell of the sweep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    pub scene: String,
    pub background: String,
    pub variant: String,
    pub scheme: String,
}

impl Case {
    /// The case's name in the table: `shapes/grid/regular/light@2x`.
    #[must_use]
    pub fn name(&self, scale: u32) -> String {
        format!("{}/{}/{}/{}@{scale}x", self.scene, self.background, self.variant, self.scheme)
    }

    /// The folder its pictures land in.
    #[must_use]
    pub fn folder(&self) -> String {
        format!("{}-{}-{}-{}", self.scene, self.background, self.variant, self.scheme)
    }
}

/// A case, captured and compared.
pub struct Measured {
    pub case: Case,
    pub name: String,
    /// What the gates said, a line each.
    pub notes: Vec<String>,
    /// A gate that fails the sweep did not hold.
    pub failed: bool,
    pub pairs: [(Pair, Comparison); 2],
    /// The reference's far zone against the picture's own file.
    pub against_file: Tally,
    pub panes: Vec<String>,
    /// A is the picture kept from an earlier sweep.
    pub kept: bool,
}

/// Everything a sweep stands on once the programs are built.
pub struct Ground {
    pub root: PathBuf,
    pub out: PathBuf,
    pub tools: Tools,
    pub screen: Screen,
    pub scenes: Vec<Scene>,
}

/// Builds the programs, asks what the screen is and reads the scenes.
///
/// # Errors
///
/// Not a Mac, a build that failed, or a setting that turns the system's
/// glass into something else.
pub fn ground(only: &[String]) -> Result<Ground> {
    if !cfg!(target_os = "macos") {
        return Err(Error::new("the glass harness compares against the system's glass, which only macOS has"));
    }
    let root = super::find_root()?;
    let out = root.join("target/fidelity/glass");
    fs::create_dir_all(&out).map_err(error::at(&out))?;
    println!("{} the reference, the camera and bunny's app", term::bold("Building"));
    let tools = native::build(&root, &out)?;
    let screen = native::probe(&tools)?;
    for (setting, name) in [("reduce_transparency", "Reduce Transparency"), ("increase_contrast", "Increase Contrast")] {
        if screen.about(setting) == Some("true") {
            return Err(Error::new(format!("{name} is on: the system draws another material in place of its glass"))
                .hint("System Settings → Accessibility → Display turns it off"));
        }
    }
    let only: Vec<&str> = only.iter().map(String::as_str).collect();
    let scenes = scene::all(&root.join("fidelity/glass/scenes"), &only)?;
    Ok(Ground { root, out, tools, screen, scenes })
}

impl Ground {
    /// The picture `name` for `scene` at the screen's scale: its pixels,
    /// and the file both apps read.
    ///
    /// # Errors
    ///
    /// No picture of that name, or a file that would not write.
    pub fn background(&self, scene: &Scene, name: &str) -> Result<(PathBuf, Picture)> {
        let rgba = backgrounds::paint(name, scene.width, scene.height, self.screen.scale)
            .ok_or_else(|| Error::new(format!("no picture `{name}`")).hint(format!("the pictures are {}", backgrounds::NAMES.join(", "))))?;
        let (width, height) = scene.pixels(self.screen.scale);
        let dir = self.out.join("backgrounds");
        fs::create_dir_all(&dir).map_err(error::at(&dir))?;
        let path = dir.join(format!("{}-{name}@{}x.png", scene.name, self.screen.scale));
        fs::write(&path, png::encode_srgb(width, height, &rgba)?).map_err(error::at(&path))?;
        Ok((path, Picture { width, height, rgba }))
    }
}

/// The cases a sweep takes: every scene over every picture in every
/// material and appearance asked for, and — when no material was named —
/// each scene once without its panes, the control.
fn cases(scenes: &[Scene], options: &Options) -> Vec<Case> {
    let or = |asked: &[String], all: &[&str]| -> Vec<String> {
        if asked.is_empty() { all.iter().map(|name| (*name).to_owned()).collect() } else { asked.to_vec() }
    };
    let pictures = or(&options.backgrounds, &backgrounds::NAMES);
    let variants = or(&options.variants, &VARIANTS);
    let schemes = or(&options.schemes, &SCHEMES);
    let mut cases = Vec::new();
    for scene in scenes {
        if options.variants.is_empty() {
            cases.push(Case {
                scene: scene.name.clone(),
                background: pictures[0].clone(),
                variant: String::from("none"),
                scheme: schemes[0].clone(),
            });
        }
        for background in &pictures {
            for variant in &variants {
                for scheme in &schemes {
                    cases.push(Case {
                        scene: scene.name.clone(),
                        background: background.clone(),
                        variant: variant.clone(),
                        scheme: scheme.clone(),
                    });
                }
            }
        }
    }
    cases
}

fn write_picture(path: &Path, picture: &Picture) -> Result<()> {
    fs::write(path, png::encode(picture.width, picture.height, &picture.rgba)?).map_err(error::at(path))
}

/// The pixels two captures of one window disagree on, and by how much at
/// most.
fn disagreement(first: &Picture, second: &Picture) -> (usize, u8) {
    let mut differ = 0;
    let mut worst = 0;
    for (a, b) in first.rgba.as_chunks::<4>().0.iter().zip(second.rgba.as_chunks::<4>().0) {
        let delta = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        if delta > 0 {
            differ += 1;
            worst = worst.max(delta);
        }
    }
    (differ, worst)
}

/// FNV-1a: the name a kept picture goes by is a hash of everything it
/// shows.
fn hash(parts: &[&[u8]]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for part in parts {
        for byte in part.iter().chain(&[0xff]) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

/// The reference's picture of a case, and whether it was kept from an
/// earlier sweep.
///
/// The system's glass does not change between two sweeps on one system,
/// and capturing it takes the focus from whoever is at the keyboard. So a
/// picture is kept beside the key of everything it shows — the system,
/// the scene, the picture behind, the material, the reference's own
/// source — and captured again only when the key has moved or `fresh`
/// asks.
fn reference(ground: &Ground, scene: &Scene, case: &Case, args: &[String], background: &Picture, fresh: bool) -> Result<(Shot, bool)> {
    let scale = ground.screen.scale;
    let dir = ground.out.join("reference");
    fs::create_dir_all(&dir).map_err(error::at(&dir))?;
    let source = ground.root.join("fidelity/glass/reference/GlassReference.swift");
    let key = format!(
        "{:016x}",
        hash(&[
            ground.screen.about("macos").unwrap_or("?").as_bytes(),
            &fs::read(&source).map_err(error::at(&source))?,
            &fs::read(&scene.path).map_err(error::at(&scene.path))?,
            &background.rgba,
            case.variant.as_bytes(),
            case.scheme.as_bytes(),
            scale.to_string().as_bytes(),
        ])
    );
    let kept = dir.join(format!("{}@{scale}x.png", case.folder()));
    let kept_key = kept.with_extension("key");
    if !fresh
        && fs::read_to_string(&kept_key).is_ok_and(|was| was.trim() == key)
        && let Ok(bytes) = fs::read(&kept)
        && let Ok((width, height, rgba)) = png::decode(&bytes)
        && (width, height) == scene.pixels(scale)
    {
        return Ok((Shot { picture: Picture { width, height, rgba }, settled: true, noise: 0, frames: 0 }, true));
    }
    let window = dir.join("window.png");
    let shot = native::window(&ground.tools, &ground.tools.reference, args, scene.pixels(scale), &window, Focus::Held)?;
    let _ = fs::remove_file(&window);
    if shot.settled {
        write_picture(&kept, &shot.picture)?;
        fs::write(&kept_key, &key).map_err(error::at(&kept_key))?;
    }
    Ok((shot, false))
}

/// Captures one case three ways and compares.
fn measure(ground: &Ground, scene: &Scene, case: &Case, options: &Options) -> Result<Measured> {
    let scale = ground.screen.scale;
    let content = scene.pixels(scale);
    let dir = ground.out.join("cases").join(case.folder());
    fs::create_dir_all(&dir).map_err(error::at(&dir))?;
    let (file, source) = ground.background(scene, &case.background)?;
    let args = native::arguments(scene, &file, &case.variant, &case.scheme);
    let mut bunny_args = args.clone();
    if !options.knobs.is_empty() {
        bunny_args.extend([String::from("--knobs"), options.knobs.clone()]);
    }
    let window = dir.join("window.png");
    let (a, kept) = reference(ground, scene, case, &args, &source, options.recapture)?;
    let b = native::window(&ground.tools, &ground.tools.bunny, &bunny_args, content, &window, Focus::Any)?;
    let raw = dir.join("frame.bnyr");
    let c = native::offscreen(&ground.tools, &bunny_args, "cpu", scale, &raw)?;

    let mut notes = Vec::new();
    let mut failed = false;
    if !a.settled {
        notes.push(format!("A never held still: two frames in a row differ by up to {} in a channel — that much of A×B is the reference's own", a.noise));
    }
    if !b.settled {
        failed = true;
        notes.push(format!("B never held still: two frames in a row differ by up to {}", b.noise));
    }
    if options.check_determinism {
        let (again_a, _) = reference(ground, scene, case, &args, &source, true)?;
        let again_b = native::window(&ground.tools, &ground.tools.bunny, &bunny_args, content, &window, Focus::Any)?;
        // the system's glass is a few pixels off by a level from one run
        // to the next; more than that and it was another material
        let (differ, worst) = disagreement(&a.picture, &again_a.picture);
        if differ > a.picture.rgba.len() / 4 / 2000 || worst > 2 {
            failed = true;
            notes.push(format!("A is another picture the second time: {differ} pixels differ, by up to {worst}"));
        } else if differ > 0 {
            notes.push(format!("A is not the same picture twice: {differ} pixels differ, by up to {worst} — the reference's own noise"));
        }
        let (differ, worst) = disagreement(&b.picture, &again_b.picture);
        if differ > 0 {
            failed = true;
            notes.push(format!("B is not the same picture twice: {differ} pixels differ, by up to {worst}"));
        }
    }
    let _ = fs::remove_file(&window);
    let _ = fs::remove_file(&raw);

    let map = Map::of(scene, scale, case.variant != "none");
    let against_file = zones::compare(&source, &a.picture, &map).zone(Zone::Far);
    if against_file.differing > 0 {
        notes.push(format!(
            "the capture changes the picture: {} far pixels of A are not the file's, by up to {}",
            against_file.differing, against_file.max
        ));
    }
    let ab = zones::compare(&a.picture, &b.picture, &map);
    let bc = zones::compare(&b.picture, &c, &map);
    let far = ab.zone(Zone::Far);
    if far.differing > 0 {
        failed = true;
        notes.push(format!(
            "calibration: A and B differ in {} far pixels, by up to {} — the two apps do not show the same picture, so no number of this case is the material's",
            far.differing, far.max
        ));
    }

    write_picture(&dir.join("A.png"), &a.picture)?;
    write_picture(&dir.join("B.png"), &b.picture)?;
    write_picture(&dir.join("C.png"), &c)?;
    write_picture(&dir.join("diff-AxB.png"), &ab.diff)?;
    write_picture(&dir.join("delta-AxB.png"), &ab.delta)?;
    write_picture(&dir.join("diff-BxC.png"), &bc.diff)?;
    if case.variant != "none" {
        for pane in &scene.panes {
            // the pane's top left corner, where the lens turns
            let ratio = f64::from(scale);
            let device = |points: f64| (points.max(0.0) * ratio).round() as u32;
            let (x, y, side) = (device(pane.x - 12.0), device(pane.y - 12.0), device(72.0));
            let zoom = (8 / scale).max(1);
            let strip = zones::side_by_side(&[
                a.picture.magnified(x, y, side, side, zoom),
                b.picture.magnified(x, y, side, side, zoom),
                ab.delta.magnified(x, y, side, side, zoom),
            ]);
            write_picture(&dir.join(format!("rim-{}.png", pane.name)), &strip)?;
        }
    }
    Ok(Measured {
        case: case.clone(),
        name: case.name(scale),
        notes,
        failed,
        pairs: [(Pair::AB, ab), (Pair::BC, bc)],
        against_file,
        panes: scene.panes.iter().map(|pane| pane.name.clone()).collect(),
        kept,
    })
}

/// A measured score against the table.
pub type Judged = (table::Key, Verdict, baseline::Score);

/// Whether a bless writes a zone: one that shrank or is new always, one
/// that grew only where its case was named to `--accept`, one that held
/// never — written again each time, the slack of the rule would let it
/// creep.
fn written(verdict: Verdict, case: &str, accept: &[String]) -> bool {
    match verdict {
        Verdict::Better | Verdict::New => true,
        Verdict::Worse => accept.iter().any(|name| name == case),
        Verdict::Same => false,
    }
}

/// Captures every case, compares, reports, and holds the numbers against
/// the baseline. `Ok(false)` when a number grew or a gate did not hold.
///
/// # Errors
///
/// Not a Mac, a program that did not build, a window that never came up,
/// or a camera with no permission to look.
pub fn sweep(options: &Options) -> Result<bool> {
    let ground = ground(&options.only)?;
    let scale = ground.screen.scale;
    let cases = cases(&ground.scenes, options);
    println!(
        "{} {} case{} on {} at {scale}×",
        term::bold("Capturing"),
        cases.len(),
        if cases.len() == 1 { "" } else { "s" },
        ground.screen.about("screen").unwrap_or("the main screen"),
    );
    let mut measured = Vec::new();
    for case in &cases {
        let scene = ground.scenes.iter().find(|scene| scene.name == case.scene).ok_or_else(|| Error::new("a case of no scene"))?;
        let one = measure(&ground, scene, case, options).map_err(|why| Error { message: format!("{}: {}", case.name(scale), why.message), ..why })?;
        print!("{}", if one.failed { term::red("!") } else { term::dim(".") });
        let _ = std::io::Write::flush(&mut std::io::stdout());
        measured.push(one);
    }
    println!();
    let kept = measured.iter().filter(|one| one.kept).count();
    if kept > 0 {
        println!("{} {kept} of {} pictures of the system's glass are kept from an earlier sweep: `--recapture` takes them again", term::dim("reference:"), measured.len());
    }

    let path = ground.root.join("fidelity/glass/baseline.tsv");
    let kept = match fs::read_to_string(&path) {
        Ok(text) => Table::parse(&text).map_err(|why| Error::new(format!("{}: {why}", path.display())))?,
        Err(_) => Table::default(),
    };
    let about = vec![
        ("macos".to_owned(), ground.screen.about("macos").unwrap_or("?").to_owned()),
        ("screen".to_owned(), format!("{} at {scale}×", ground.screen.about("screen").unwrap_or("?"))),
    ];
    if let Some(was) = kept.about("macos")
        && was != about[0].1
    {
        println!("{} the baseline was measured on {was}, this sweep on {}: the reference may have moved", term::yellow("warning:"), about[0].1);
    }
    let mut verdicts: Vec<Judged> = Vec::new();
    for one in &measured {
        for (pair, comparison) in &one.pairs {
            for zone in Zone::ALL {
                let key = (one.name.clone(), *pair, zone);
                let score = comparison.zone(zone).score();
                verdicts.push((key.clone(), table::judge(kept.scores.get(&key).copied(), score), score));
            }
        }
    }
    let text = report::markdown(&ground.screen, &measured, &verdicts, &options.knobs);
    let report_path = ground.out.join("report.md");
    fs::write(&report_path, text).map_err(error::at(&report_path))?;
    report::print_table(&measured, &verdicts);

    for one in measured.iter().filter(|one| !one.notes.is_empty()) {
        for note in &one.notes {
            let mark = if one.failed { term::red("gate:") } else { term::yellow("note:") };
            println!("{mark} {} — {note}", one.name);
        }
    }
    let gates_hold = measured.iter().all(|one| !one.failed);
    let worse: Vec<&Judged> = verdicts.iter().filter(|(_, verdict, _)| *verdict == Verdict::Worse).collect();
    for ((case, pair, zone), _, score) in &worse {
        let was = kept.scores.get(&(case.clone(), *pair, *zone)).copied().unwrap_or_default();
        println!("{} {case} {} {}: {was:?} → {score:?} ({})", term::red("worse:"), pair.name(), zone.name(), table::COLUMNS.join(", "));
    }
    let moved = verdicts.iter().any(|(_, verdict, _)| matches!(verdict, Verdict::Better | Verdict::New));
    let grew = |name: &str| worse.iter().any(|((case, _, _), _, _)| case == name);
    let refused = worse.iter().filter(|((case, _, _), _, _)| !options.accept.contains(case)).count();
    let mut blessed = false;
    if options.bless {
        if !options.knobs.is_empty() {
            println!("{} a run with --knobs measures a material that is not the one in the code", term::red("refused:"));
        } else if !gates_hold {
            println!("{} a gate did not hold: nothing is blessed until the two apps show the same picture", term::red("refused:"));
        } else if let Some(idle) = options.accept.iter().find(|name| !grew(name)) {
            println!("{} nothing of `{idle}` grew: --accept names only the cases a bless would refuse", term::red("refused:"));
        } else if refused == 0 {
            let mut next = kept;
            next.about = about;
            for (key, verdict, score) in &verdicts {
                if written(*verdict, &key.0, &options.accept) {
                    next.scores.insert(key.clone(), *score);
                }
            }
            fs::write(&path, next.write()).map_err(error::at(&path))?;
            if !worse.is_empty() {
                println!("{} {} zone{} that grew, in the cases named to --accept", term::yellow("accepted:"), worse.len(), if worse.len() == 1 { "" } else { "s" });
            }
            println!("{} {}", term::green("blessed:"), path.display());
            blessed = true;
        } else {
            println!(
                "{} a number grew: nothing is blessed until it shrinks back, or its case is named to --accept",
                term::red("refused:")
            );
        }
    } else if moved && worse.is_empty() && gates_hold && options.knobs.is_empty() {
        println!("{} numbers shrank or cases are new: `bunny fidelity glass --bless` records them", term::green("better:"));
    }
    println!("{} {}", term::dim("report:"), report_path.display());
    Ok(gates_hold && (worse.is_empty() || blessed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(name: &str) -> Scene {
        scene::parse(name, Path::new("s.tsv"), "window\t200\t160\npane\tcard\t60\t50\t80\t60\t10\trect\n").unwrap()
    }

    /// A bless writes what shrank and what is new; what grew only for a
    /// case somebody named; what held, never.
    #[test]
    fn a_bless_writes_a_grown_zone_only_for_a_case_that_was_named() {
        let named = vec![String::from("shapes/dots/clear/light@2x")];
        assert!(written(Verdict::Better, "shapes/grid/clear/light@2x", &[]));
        assert!(written(Verdict::New, "shapes/grid/clear/light@2x", &[]));
        assert!(!written(Verdict::Same, "shapes/dots/clear/light@2x", &named));
        assert!(!written(Verdict::Worse, "shapes/dots/clear/light@2x", &[]));
        assert!(written(Verdict::Worse, "shapes/dots/clear/light@2x", &named));
        assert!(!written(Verdict::Worse, "shapes/dots/clear/dark@2x", &named), "the name is the whole case");
    }

    /// With nothing asked, a scene is taken over every picture in both
    /// materials and both appearances, and once more without its panes.
    #[test]
    fn a_sweep_takes_every_cell_and_the_control() {
        let all = cases(&[stage("shapes")], &Options::default());
        assert_eq!(all.len(), 1 + backgrounds::NAMES.len() * 2 * 2);
        assert_eq!(all[0].variant, "none");
        assert_eq!(all[1].name(2), "shapes/edges/regular/light@2x");
        assert_eq!(all[1].folder(), "shapes-edges-regular-light");
        // a material named is the only one taken, and the control goes
        let asked = Options {
            backgrounds: vec!["grid".to_owned()],
            variants: vec!["clear".to_owned()],
            schemes: vec!["dark".to_owned()],
            ..Options::default()
        };
        let one = cases(&[stage("shapes")], &asked);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].name(1), "shapes/grid/clear/dark@1x");
    }
}
