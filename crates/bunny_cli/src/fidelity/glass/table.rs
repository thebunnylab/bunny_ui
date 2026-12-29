//! The glass ratchet: three numbers per zone per pair of pictures per
//! case, kept in `fidelity/glass/baseline.tsv`. A sweep fails when any
//! number grows; `--bless` writes the numbers that shrank.

use std::collections::BTreeMap;
use std::fmt::Write;

use super::zones::Zone;
use crate::fidelity::baseline::{Score, Verdict};

/// The pairs a case is compared in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Pair {
    /// Is bunny's glass, as its window shows it, the system's?
    AB,
    /// Does bunny's window show what its rasterizer computes?
    BC,
}

impl Pair {
    pub const ALL: [Self; 2] = [Self::AB, Self::BC];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AB => "AxB",
            Self::BC => "BxC",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|pair| pair.name() == name)
    }
}

/// What a zone keeps: the pixels that differ, the largest channel
/// difference, and the mean one in thousandths of a level.
pub const COLUMNS: [&str; 3] = ["differing", "max", "mean_milli"];

pub type Key = (String, Pair, Zone);

/// The table: what it was measured on, and a score per case, pair and
/// zone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    /// `(key, value)` lines of the header: the system, the screen.
    pub about: Vec<(String, String)>,
    pub scores: BTreeMap<Key, Score>,
}

impl Table {
    /// Reads the table.
    ///
    /// # Errors
    ///
    /// A line that is not six tab-separated columns, an unknown pair or
    /// zone, or a number that is not one, by line.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut table = Self::default();
        for (number, line) in text.lines().enumerate() {
            if let Some(about) = line.strip_prefix("# ") {
                if let Some((key, value)) = about.split_once('\t') {
                    table.about.push((key.to_owned(), value.to_owned()));
                }
                continue;
            }
            if line.trim().is_empty() || line.starts_with('#') || line.starts_with("case\t") {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let [case, pair, zone, a, b, c] = fields[..] else {
                return Err(format!("line {}: six columns, separated by tabs", number + 1));
            };
            let pair = Pair::named(pair).ok_or_else(|| format!("line {}: `{pair}` is not AxB or BxC", number + 1))?;
            let zone = Zone::named(zone).ok_or_else(|| format!("line {}: `{zone}` is not a zone", number + 1))?;
            let count = |field: &str| field.parse::<usize>().map_err(|_| format!("line {}: `{field}` is not a number", number + 1));
            table.scores.insert((case.to_owned(), pair, zone), [count(a)?, count(b)?, count(c)?]);
        }
        Ok(table)
    }

    #[must_use]
    pub fn write(&self) -> String {
        let mut out = String::from(
            "# The glass ratchet: `bunny fidelity glass` fails when a number grows,\n\
             # and `bunny fidelity glass --bless` writes the numbers that shrank.\n\
             # The reference is the system's own glass, so the numbers belong to\n\
             # the system and the screen named here.\n",
        );
        for (key, value) in &self.about {
            let _ = writeln!(out, "# {key}\t{value}");
        }
        let _ = writeln!(out, "case\tpair\tzone\t{}", COLUMNS.join("\t"));
        for ((case, pair, zone), score) in &self.scores {
            let _ = writeln!(out, "{case}\t{}\t{}\t{}\t{}\t{}", pair.name(), zone.name(), score[0], score[1], score[2]);
        }
        out
    }

    #[must_use]
    pub fn about(&self, key: &str) -> Option<&str> {
        self.about.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
    }
}

/// A measured zone against the kept one, by its mean.
///
/// The page harness fails when any number grows, because its numbers are
/// counts that only ever shrink. A material is not like that: a better
/// one moves every pixel, and the largest difference of one of them may
/// grow while the picture as a whole comes nearer. So here the mean
/// decides, and the count and the largest difference are kept to be
/// read. The system's own glass is a few pixels off by a level from one
/// capture to the next, so a mean within three thousandths and half a
/// percent of the kept one is the same.
#[must_use]
pub fn judge(kept: Option<Score>, measured: Score) -> Verdict {
    let Some(kept) = kept else { return Verdict::New };
    let slack = 3 + kept[2] / 200;
    if measured[2] > kept[2] + slack {
        Verdict::Worse
    } else if measured[2] + slack < kept[2] {
        Verdict::Better
    } else {
        Verdict::Same
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_round_trips() {
        let mut table = Table { about: vec![("macos".to_owned(), "Version 27.0".to_owned())], ..Table::default() };
        table.scores.insert(("shapes/grid/regular/light@2x".to_owned(), Pair::AB, Zone::Rim), [900, 120, 14500]);
        table.scores.insert(("shapes/grid/regular/light@2x".to_owned(), Pair::AB, Zone::Far), [0, 0, 0]);
        let text = table.write();
        assert!(text.contains("case\tpair\tzone\tdiffering\tmax\tmean_milli\n"));
        assert!(text.contains("shapes/grid/regular/light@2x\tAxB\trim\t900\t120\t14500\n"), "{text}");
        assert_eq!(Table::parse(&text).unwrap(), table);
        assert_eq!(table.about("macos"), Some("Version 27.0"));
        assert!(Table::parse("a\tAxQ\tface\t1\t2\t3").is_err());
        assert!(Table::parse("a\tAxB\tlid\t1\t2\t3").is_err());
        assert!(Table::parse("a\tAxB\tface\t1\t2").is_err());
    }

    /// The mean decides, with room for the reference's own noise; the
    /// count and the largest difference do not.
    #[test]
    fn a_zone_is_judged_by_its_mean() {
        assert_eq!(judge(None, [5, 9, 100]), Verdict::New);
        assert_eq!(judge(Some([500, 80, 10_000]), [900, 140, 4000]), Verdict::Better, "nearer, though one pixel is farther");
        assert_eq!(judge(Some([500, 80, 10_000]), [100, 10, 10_060]), Verdict::Worse);
        assert_eq!(judge(Some([500, 80, 10_000]), [520, 81, 10_050]), Verdict::Same, "within half a percent");
        assert_eq!(judge(Some([0, 0, 0]), [9, 1, 3]), Verdict::Same, "a few pixels a level off");
        assert_eq!(judge(Some([0, 0, 0]), [90, 1, 4]), Verdict::Worse);
    }
}
