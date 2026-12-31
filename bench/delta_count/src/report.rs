//! The markdown tables of the results.

use std::fmt::Write as _;

use crate::build::{About, Kind, Pair, Profile};
use crate::count::Delta;

/// Typical page erase of the STM32G0B1 (DS13560), in microseconds.
const ERASE_US: u64 = 22_000;
/// Typical programming of one 2 KB page (DS13560), in microseconds.
const PROGRAM_US: u64 = 21_800;

pub(crate) struct Row {
    pub(crate) profile: Profile,
    pub(crate) pair: Pair,
    pub(crate) about: About,
    pub(crate) measured: Result<Delta, String>,
}

/// Seconds to erase and program `pages`, with one decimal.
fn seconds(pages: usize) -> String {
    let us = u64::try_from(pages)
        .unwrap_or(u64::MAX)
        .saturating_mul(ERASE_US + PROGRAM_US);
    let tenths = us.saturating_add(50_000) / 100_000;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// The middle value, the lower of the two for an even count.
fn median(mut values: Vec<usize>) -> usize {
    values.sort_unstable();
    values.get(values.len().saturating_sub(1) / 2).copied().unwrap_or(0)
}

fn side(commit: &str, later: u32) -> String {
    if later == 0 {
        commit.to_string()
    } else {
        format!("{commit} (+{later} s)")
    }
}

/// One table per profile and the medians of each kind of pair.
pub(crate) fn markdown(rows: &[Row]) -> String {
    let mut out = String::new();
    for profile in Profile::ALL {
        let _ = writeln!(out, "## {}\n", profile.name());
        out.push_str(
            "| date | kind | from | to | subject of `to` | pages | changed pages | changed 1 KB chunks \
             | bytes in place | bytes with COPY (A/B) | full s | delta s | saved s |\n",
        );
        out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
        for row in rows.iter().filter(|r| r.profile == profile) {
            let _ = write!(
                out,
                "| {} | {} | {} | {} | {} |",
                row.about.date,
                row.pair.kind.name(),
                side(&row.pair.from.commit, row.pair.from.later),
                side(&row.pair.to.commit, row.pair.to.later),
                row.about.subject.replace('|', "/"),
            );
            let _ = match &row.measured {
                Ok(d) => writeln!(
                    out,
                    " {} | {} | {} | {} | {} | {} | {} | {} |",
                    d.pages,
                    d.pages_changed,
                    d.chunks_changed,
                    d.bytes_in_place,
                    d.bytes_with_copy,
                    seconds(d.pages),
                    seconds(d.pages_changed),
                    seconds(d.pages.saturating_sub(d.pages_changed)),
                ),
                Err(e) => writeln!(out, " not built: {} |", e.replace('|', "/")),
            };
        }
        out.push_str("\n| median | pairs | pages | changed pages | bytes in place | full s | delta s | saved s |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- |\n");
        for kind in Kind::ALL {
            let got: Vec<Delta> = rows
                .iter()
                .filter(|r| r.profile == profile && r.pair.kind == kind)
                .filter_map(|r| r.measured.as_ref().ok().copied())
                .collect();
            if got.is_empty() {
                continue;
            }
            let of = |f: fn(&Delta) -> usize| median(got.iter().map(f).collect());
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {} |",
                kind.name(),
                got.len(),
                of(|d| d.pages),
                of(|d| d.pages_changed),
                of(|d| d.bytes_in_place),
                seconds(of(|d| d.pages)),
                seconds(of(|d| d.pages_changed)),
                seconds(of(|d| d.pages.saturating_sub(d.pages_changed))),
            );
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_and_median() {
        assert_eq!(seconds(103), "4.5");
        assert_eq!(seconds(0), "0.0");
        assert_eq!(median(vec![5, 1, 9, 3]), 3);
        assert_eq!(median(Vec::new()), 0);
    }
}
