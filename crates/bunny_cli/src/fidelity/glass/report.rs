//! What a glass sweep says: the table on the terminal, and the report
//! with every zone of every case.

use std::fmt::Write as _;

use super::native::Screen;
use super::table::Pair;
use super::zones::{self, Tally, Zone};
use super::{Judged, Measured};
use crate::fidelity::baseline::Verdict;

/// A zone in three numbers: the share of its pixels that differ, the
/// mean channel difference in levels, and the largest.
fn cell(tally: Tally) -> String {
    if tally.pixels == 0 {
        return String::from("—");
    }
    let share = tally.differing as f64 * 100.0 / tally.pixels as f64;
    format!("{share:.0}% {:.1} {}", tally.mean_milli() as f64 / 1000.0, tally.max)
}

/// The worst verdict of a case's zones in a pair: what its mark is.
fn verdict(verdicts: &[Judged], case: &str, pair: Pair) -> Verdict {
    let of_case = || verdicts.iter().filter(|((name, at, _), _, _)| name == case && *at == pair).map(|(_, verdict, _)| *verdict);
    if of_case().any(|verdict| verdict == Verdict::Worse) {
        Verdict::Worse
    } else if of_case().any(|verdict| verdict == Verdict::Better) {
        Verdict::Better
    } else if of_case().any(|verdict| verdict == Verdict::New) {
        Verdict::New
    } else {
        Verdict::Same
    }
}

const fn word(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::New => "new",
        Verdict::Same => "same",
        Verdict::Better => "better",
        Verdict::Worse => "WORSE",
    }
}

/// The table a sweep prints: A×B by zone, and the worst B×C says.
pub fn print_table(measured: &[Measured], verdicts: &[Judged]) {
    let width = measured.iter().map(|one| one.name.len()).max().unwrap_or(4).max(4);
    println!(
        "\n{:width$}  {:>15}  {:>15}  {:>15}  {:>8}  {:>9}",
        "case", "A×B face", "A×B rim", "A×B halo", "A×B far", "B×C worst"
    );
    println!("{:width$}  {:>15}  {:>15}  {:>15}  {:>8}  {:>9}", "", "differ mean max", "differ mean max", "differ mean max", "pixels", "channel");
    for one in measured {
        let ab = &one.pairs[0].1;
        let bc = &one.pairs[1].1;
        let mark = match verdict(verdicts, &one.name, Pair::AB) {
            Verdict::Worse => "!",
            Verdict::Better => "↓",
            _ => " ",
        };
        let inside = [Zone::Face, Zone::Rim, Zone::Halo, Zone::Far].map(|zone| bc.zone(zone).max).into_iter().max().unwrap_or(0);
        println!(
            "{:width$}  {:>15}  {:>15}  {:>15}  {:>8}  {:>9}{mark}",
            one.name,
            cell(ab.zone(Zone::Face)),
            cell(ab.zone(Zone::Rim)),
            cell(ab.zone(Zone::Halo)),
            ab.zone(Zone::Far).differing,
            inside,
        );
    }
    println!();
}

/// The sweep in Markdown: what it ran on, the table, then each case.
#[must_use]
pub fn markdown(screen: &Screen, measured: &[Measured], verdicts: &[Judged], knobs: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Glass sweep\n");
    let _ = writeln!(
        out,
        "{}; {} at {}×, colour space {}.\n",
        screen.about("macos").unwrap_or("?"),
        screen.about("screen").unwrap_or("?"),
        screen.scale,
        screen.about("space").unwrap_or("?"),
    );
    if !knobs.is_empty() {
        let _ = writeln!(out, "bunny's material was moved for this run: `--knobs {knobs}`.\n");
    }
    let _ = writeln!(
        out,
        "A is the system's glass, B bunny's window, C bunny's rasterizer. Zones, in points from a pane's outline: \
         face deeper than {} inside, rim the {} inside the edge, halo the {} outside, far beyond it; the content's \
         outer {} are the edge. Each cell: the share of the zone's pixels that differ, the mean channel difference \
         in levels of 255, the largest.\n",
        zones::RIM,
        zones::RIM,
        zones::HALO,
        zones::EDGE,
    );
    let _ = writeln!(out, "| case | A×B face | A×B rim | A×B halo | A×B far | verdict |\n|---|---|---|---|---|---|");
    for one in measured {
        let ab = &one.pairs[0].1;
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} |",
            one.name,
            cell(ab.zone(Zone::Face)),
            cell(ab.zone(Zone::Rim)),
            cell(ab.zone(Zone::Halo)),
            ab.zone(Zone::Far).differing,
            word(verdict(verdicts, &one.name, Pair::AB)),
        );
    }
    for one in measured {
        let _ = writeln!(out, "\n## {}\n\nPictures: `cases/{}/`.\n", one.name, one.case.folder());
        for note in &one.notes {
            let _ = writeln!(out, "- {}{note}", if one.failed { "**gate** — " } else { "" });
        }
        let _ = writeln!(
            out,
            "- A's far zone against the picture's file: {} of {} pixels differ.",
            one.against_file.differing, one.against_file.pixels
        );
        let _ = writeln!(out, "\n| pair | zone | pixels | differ | max | mean |\n|---|---|---|---|---|---|");
        for (pair, comparison) in &one.pairs {
            for zone in Zone::ALL {
                let tally = comparison.zone(zone);
                if tally.pixels == 0 {
                    continue;
                }
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {:.3} |",
                    pair.name(),
                    zone.name(),
                    tally.pixels,
                    tally.differing,
                    tally.max,
                    tally.mean_milli() as f64 / 1000.0,
                );
            }
        }
        let ab = &one.pairs[0].1;
        if !ab.panes.is_empty() {
            let _ = writeln!(out, "\nA×B by pane (differ, mean, max):\n\n| pane | face | rim | halo | picture |\n|---|---|---|---|---|");
            for (name, tallies) in one.panes.iter().zip(&ab.panes) {
                let _ = writeln!(
                    out,
                    "| {name} | {} | {} | {} | `rim-{name}.png` |",
                    cell(tallies[0]),
                    cell(tallies[1]),
                    cell(tallies[2]),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zone_is_said_in_three_numbers() {
        assert_eq!(cell(Tally { pixels: 200, differing: 50, max: 12, sum: 1500 }), "25% 2.5 12");
        assert_eq!(cell(Tally::default()), "—");
    }

    /// One zone that grew makes the case worse, whatever shrank beside it.
    #[test]
    fn a_case_is_as_bad_as_its_worst_zone() {
        let key = |zone| (String::from("c"), Pair::AB, zone);
        let verdicts = vec![(key(Zone::Face), Verdict::Better, [0, 0, 0]), (key(Zone::Rim), Verdict::Worse, [1, 1, 1])];
        assert_eq!(verdict(&verdicts, "c", Pair::AB), Verdict::Worse);
        assert_eq!(verdict(&verdicts[..1], "c", Pair::AB), Verdict::Better);
        assert_eq!(verdict(&verdicts, "c", Pair::BC), Verdict::Same);
    }
}
