//! `delta-count <pairs> <tree> <work> <out.md>`: builds both commits of every pair with the firmware's own lock file,
//! release and dev, and writes what an update from the first to the second has to write.
//!
//! `tree` is a detached git worktree of the firmware repository; it is checked out commit by commit. ELF files are
//! kept in `work` and not built again.

mod build;
mod count;
mod report;

use std::path::PathBuf;
use std::process::ExitCode;

fn run() -> Result<(), String> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [pairs, tree, work, out] = args.as_slice() else {
        return Err("usage: delta-count <pairs> <tree> <work> <out.md>".into());
    };
    let text = std::fs::read_to_string(pairs).map_err(|e| format!("{}: {e}", pairs.display()))?;
    let pairs = build::parse_pairs(&text)?;
    let builder = build::Builder::new(tree, work)?;
    let mut rows = Vec::new();
    for profile in build::Profile::ALL {
        for pair in &pairs {
            eprintln!(
                "{} {} {}..{}",
                profile.name(),
                pair.kind.name(),
                pair.from.commit,
                pair.to.commit
            );
            let measured = builder.measure(pair, profile);
            if let Err(e) = &measured {
                eprintln!("  failed: {e}");
            }
            rows.push(report::Row {
                profile,
                pair: pair.clone(),
                about: builder.about(&pair.to.commit)?,
                measured,
            });
        }
    }
    std::fs::write(out, report::markdown(&rows)).map_err(|e| format!("{}: {e}", out.display()))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
