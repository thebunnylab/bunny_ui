//! `bunny fidelity sweep`: every case of the fidelity corpus captured
//! three ways in one headless Chrome and compared — see `fidelity/README.md`.
//!
//! `bunny fidelity glass`: bunny's glass against the system's, in two
//! windows over one picture — see `fidelity/glass/README.md`.

use crate::args::{HELP, Matches, Opt};
use crate::error::{Error, Result};
use crate::fidelity::{self, Options, glass};

pub const SUMMARY: &str = "Compare bunny against what it is measured by: pages in Chrome, glass on the system";

pub const USAGE: &str = "bunny fidelity sweep [OPTIONS]\n       bunny fidelity glass [fit] [OPTIONS]";

pub const ABOUT: &str = "\
`sweep` captures every case of fidelity/cases three ways in one headless
Chrome — the hand-written case.html (A), the bunny view on elements (B) and on
WebGL (C) — and compares A×B, A×C and B×C: the named boxes first, then the
pixels, with the pixels under text in a bucket of their own. The numbers are
checked against fidelity/baseline.tsv: the sweep fails when one grows. Pictures
and a report land in target/fidelity/.

`glass` shows one picture in two windows — the system's glass over it in one
(A), bunny's in the other (B) — captures both with one camera, draws bunny's
frame once more with no window (C), and compares A×B and B×C by zone: the face
of each pane, its rim, its halo, and the picture far from any pane, which must
not differ at all. The numbers are checked against fidelity/glass/baseline.tsv.
Pictures and a report land in target/fidelity/glass/. `glass fit` searches
bunny's knobs for the material nearest the system's, one variant and one
appearance at a time. macOS only.";

pub const OPTIONS: &[Opt] = &[
    Opt::value("only", "NAME", "Capture this case (sweep) or scene (glass) alone (may repeat)"),
    Opt::flag("bless", "Write the numbers that shrank, and new cases, into the baseline"),
    Opt::flag("check-determinism", "Capture everything twice and require the same bytes"),
    Opt::value("chrome", "PATH", "sweep: the browser to capture with (default: BUNNY_CHROME, then gitignore/chrome, then the system's)"),
    Opt::value("background", "NAME", "glass: the picture behind the panes — edges, dots, grid, flat, clouds (may repeat)"),
    Opt::value("variant", "NAME", "glass: the material — regular, clear, or none for the scene without panes (may repeat)"),
    Opt::value("scheme", "NAME", "glass: the appearance — light, dark (may repeat)"),
    Opt::value("accept", "CASE", "glass: with --bless, write this case's zones that grew too (may repeat)"),
    Opt::value("knobs", "LIST", "glass: knobs laid over bunny's material, as blur=12,refraction=16/24"),
    Opt::value("pane", "NAME", "glass fit: count this pane alone (may repeat)"),
    Opt::value("rounds", "N", "glass fit: how many times the search goes over the knobs (default 4)"),
    Opt::value("move", "KNOB", "glass fit: move this knob alone and hold the others (may repeat)"),
    Opt::flag("recapture", "glass: capture the system's glass again where its picture is kept (takes the focus)"),
    HELP,
];

/// Runs `bunny fidelity sweep` or `bunny fidelity glass`.
///
/// # Errors
///
/// A command line it cannot read, a sweep that could not run, or one
/// that found a regression.
pub fn run(matches: &Matches) -> Result<()> {
    let words: Vec<&str> = matches.positionals.iter().map(String::as_str).collect();
    let owned = |name: &str| matches.values(name).into_iter().map(str::to_owned).collect::<Vec<String>>();
    match words[..] {
        ["sweep"] => {
            let options = Options {
                only: owned("only"),
                bless: matches.flag("bless"),
                check_determinism: matches.flag("check-determinism"),
                chrome: matches.value("chrome").map(str::to_owned),
            };
            if fidelity::sweep(&options)? {
                Ok(())
            } else {
                Err(Error::new("the sweep found a regression").hint("target/fidelity/report.md says where"))
            }
        }
        ["glass"] => {
            let options = glass::Options {
                only: owned("only"),
                backgrounds: owned("background"),
                variants: owned("variant"),
                schemes: owned("scheme"),
                knobs: matches.value("knobs").unwrap_or_default().to_owned(),
                bless: matches.flag("bless"),
                accept: owned("accept"),
                check_determinism: matches.flag("check-determinism"),
                recapture: matches.flag("recapture"),
            };
            if !options.accept.is_empty() && !options.bless {
                return Err(Error::usage("--accept goes with --bless: it names the cases whose grown zones a bless writes"));
            }
            if glass::sweep(&options)? {
                Ok(())
            } else {
                Err(Error::new("the glass sweep found a regression, or a gate did not hold").hint("target/fidelity/glass/report.md says where"))
            }
        }
        ["glass", "fit"] => {
            let rounds = match matches.value("rounds") {
                Some(rounds) => rounds.parse::<usize>().map_err(|_| Error::usage(format!("--rounds wants a number, not `{rounds}`")))?,
                None => 4,
            };
            let one = |name: &str, default: &str| matches.value(name).unwrap_or(default).to_owned();
            glass::fit::run(&glass::fit::Options {
                only: owned("only"),
                backgrounds: owned("background"),
                variant: one("variant", "regular"),
                scheme: one("scheme", "light"),
                panes: owned("pane"),
                knobs: one("knobs", ""),
                rounds,
                moves: owned("move"),
            })
        }
        [other, ..] => Err(Error::usage(format!("unknown fidelity command `{other}`")).hint("bunny fidelity sweep, or bunny fidelity glass")),
        [] => Err(Error::usage("bunny fidelity sweep, or bunny fidelity glass").hint("bunny help fidelity")),
    }
}
