//! The pairs file, the checkout of each commit and the firmware builds.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::count::{Delta, delta, flash_image};

/// Cargo jobs of one firmware build: the build PCs are shared.
const JOBS: &str = "2";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The firmware's own sources change, the lock file does not.
    Code,
    /// Sources and dependencies change together.
    Both,
    /// Only dependencies change.
    Deps,
    /// Only the build info changes: the commit, its time.
    Info,
}

impl Kind {
    pub(crate) const ALL: [Kind; 4] = [Kind::Code, Kind::Both, Kind::Deps, Kind::Info];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Code => "code",
            Kind::Both => "both",
            Kind::Deps => "deps",
            Kind::Info => "info",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Profile {
    Release,
    Dev,
}

impl Profile {
    pub(crate) const ALL: [Profile; 2] = [Profile::Release, Profile::Dev];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Profile::Release => "release",
            Profile::Dev => "debug",
        }
    }
}

/// One build: a commit and the seconds added to its commit time, the only build time the firmware sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Side {
    pub(crate) commit: String,
    pub(crate) later: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pair {
    pub(crate) kind: Kind,
    pub(crate) from: Side,
    pub(crate) to: Side,
}

/// `commit` or `commit+seconds`.
fn parse_side(text: &str) -> Result<Side, String> {
    let (commit, later) = match text.split_once('+') {
        Some((commit, later)) => (commit, later.parse().map_err(|e| format!("{text}: {e}"))?),
        None => (text, 0),
    };
    if commit.len() < 7 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{text}: not a commit hash"));
    }
    Ok(Side {
        commit: commit.to_string(),
        later,
    })
}

/// Lines of `kind from to`; empty lines and `#` comments are skipped.
pub(crate) fn parse_pairs(text: &str) -> Result<Vec<Pair>, String> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let [kind, from, to] = words.as_slice() else {
            return Err(format!("{line}: expected `kind from to`"));
        };
        let kind = Kind::ALL
            .into_iter()
            .find(|k| k.name() == *kind)
            .ok_or_else(|| format!("{line}: unknown kind"))?;
        out.push(Pair {
            kind,
            from: parse_side(from)?,
            to: parse_side(to)?,
        });
    }
    Ok(out)
}

/// Date and subject of a commit.
#[derive(Clone, Debug)]
pub(crate) struct About {
    pub(crate) date: String,
    pub(crate) subject: String,
}

pub(crate) struct Builder {
    tree: PathBuf,
    work: PathBuf,
}

fn output(command: &mut Command) -> Result<String, String> {
    let out = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = err.lines().filter(|l| l.contains("error")).take(3).collect();
        return Err(format!("{}: {}", out.status, lines.join(" / ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl Builder {
    /// Refuses a tree with a branch checked out: the checkouts must not move one.
    pub(crate) fn new(tree: &Path, work: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(work).map_err(|e| format!("{}: {e}", work.display()))?;
        let this = Self {
            tree: tree.to_path_buf(),
            work: work.canonicalize().map_err(|e| format!("{}: {e}", work.display()))?,
        };
        let head = output(this.git().args(["rev-parse", "--abbrev-ref", "HEAD"]))?;
        if head != "HEAD" {
            return Err(format!(
                "{}: {head} is checked out, expected a detached worktree",
                tree.display()
            ));
        }
        Ok(this)
    }

    fn git(&self) -> Command {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.tree);
        command
    }

    pub(crate) fn about(&self, commit: &str) -> Result<About, String> {
        let line = output(
            self.git()
                .args(["log", "-1", "--date=format:%d %b %Y", "--format=%cd%x09%s", commit]),
        )?;
        let (date, subject) = line.split_once('\t').ok_or_else(|| format!("{commit}: no date"))?;
        Ok(About {
            date: date.to_string(),
            subject: subject.to_string(),
        })
    }

    /// The ELF of one build, from `work` when it is already there.
    fn elf(&self, side: &Side, profile: Profile) -> Result<PathBuf, String> {
        let kept = self
            .work
            .join(format!("{}+{}-{}.elf", side.commit, side.later, profile.name()));
        if kept.exists() {
            return Ok(kept);
        }
        output(self.git().args(["checkout", "--quiet", "--detach", &side.commit]))?;
        let time: u64 = output(self.git().args(["log", "-1", "--format=%ct"]))?
            .parse()
            .map_err(|e| format!("{}: commit time: {e}", side.commit))?;
        let target = self.work.join("target");
        let mut cargo = Command::new("cargo");
        cargo
            .current_dir(self.tree.join("firmware"))
            .args(["build", "--locked", "--quiet"])
            .env_remove("RUSTUP_TOOLCHAIN")
            .env("CARGO_BUILD_JOBS", JOBS)
            .env("CARGO_NET_GIT_FETCH_WITH_CLI", "true")
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_BUILD_BUILD_DIR", &target)
            .env("SOURCE_DATE_EPOCH", (time + u64::from(side.later)).to_string());
        let dir = match profile {
            Profile::Release => {
                cargo.arg("--release");
                "release"
            }
            Profile::Dev => "debug",
        };
        output(&mut cargo)?;
        let built = target.join("thumbv6m-none-eabi").join(dir).join("cannify_micro");
        std::fs::copy(&built, &kept).map_err(|e| format!("{}: {e}", built.display()))?;
        Ok(kept)
    }

    fn image(&self, side: &Side, profile: Profile) -> Result<Vec<u8>, String> {
        let path = self.elf(side, profile)?;
        let elf = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        flash_image(&elf).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub(crate) fn measure(&self, pair: &Pair, profile: Profile) -> Result<Delta, String> {
        let old = self.image(&pair.from, profile)?;
        let new = self.image(&pair.to, profile)?;
        Ok(delta(&old, &new))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_with_comments_and_a_later_build() {
        let pairs = parse_pairs("# a\n\ncode 1234567 89abcde\ninfo 1234567 1234567+60\n").unwrap();
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs.last().map(|p| (p.kind, p.to.later)), Some((Kind::Info, 60)));
    }

    #[test]
    fn garbage_lines_are_errors() {
        for bad in [
            "code 1234567",
            "nope 1234567 1234567",
            "code xyz 1234567",
            "code 1234567 1234567+x",
            "code -rf 1234567",
        ] {
            assert!(parse_pairs(bad).is_err(), "{bad}");
        }
    }
}
