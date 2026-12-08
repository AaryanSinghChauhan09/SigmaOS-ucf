// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! ucf — update configuration files via three-way merge.
//!
//! Given the installed file (`old`), the maintainer's new version
//! (`new`), and optionally the package's pristine dist file
//! (`dist`), decide the action: keep, install-new, merge, or force.

use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Installed file unchanged from dist → install new version.
    InstallNew,
    /// New version identical to installed → nothing to do.
    NoAction,
    /// Installed file was locally modified → keep or merge.
    KeepModified,
    /// Both modified → merge possible.
    Merge,
    /// Force: overwrite regardless.
    Force,
}

#[derive(Debug)]
pub enum UcfError {
    Io(io::Error),
    Missing(String),
}

impl std::fmt::Display for UcfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UcfError::Io(e) => write!(f, "{e}"),
            UcfError::Missing(p) => write!(f, "missing file: {p}"),
        }
    }
}
impl std::error::Error for UcfError {}
impl From<io::Error> for UcfError {
    fn from(e: io::Error) -> Self {
        UcfError::Io(e)
    }
}

/// Decide the action for a conffile update.
///
/// * `installed` — current file on disk (None = not installed)
/// * `new` — incoming maintainer version
/// * `dist` — pristine dist version installed was based on
///   (None = unknown baseline, treated as modified)
pub fn decide(installed: Option<&str>, new: &str, dist: Option<&str>) -> Action {
    match installed {
        None => Action::InstallNew,
        Some(i) if i == new => Action::NoAction,
        Some(i) => match dist {
            Some(d) if i == d => Action::InstallNew, // unmodified → take new
            Some(d) if d == new => Action::KeepModified, // only local mods differ
            Some(_) => Action::Merge,                // both sides changed
            None => Action::KeepModified,            // unknown baseline, be safe
        },
    }
}

/// A single edit: replace `old[os..oe]` with `rep`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edit {
    os: usize,
    oe: usize,
    rep: Vec<String>,
}

/// Diff `old`→`new` via LCS; returns replace/insert/delete edits in
/// ascending order. Conffiles are small; O(n·m) is fine.
fn diff_lines(old: &[&str], new: &[&str]) -> Vec<Edit> {
    let (n, m) = (old.len(), new.len());
    // LCS lengths table
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if old[i] == new[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    // backtrack to edits
    let mut edits = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old[i] == new[j] {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            // delete old[i]
            edits.push(Edit {
                os: i,
                oe: i + 1,
                rep: vec![],
            });
            i += 1;
        } else {
            edits.push(Edit {
                os: i,
                oe: i,
                rep: vec![new[j].to_string()],
            });
            j += 1;
        }
    }
    while i < n {
        edits.push(Edit {
            os: i,
            oe: i + 1,
            rep: vec![],
        });
        i += 1;
    }
    while j < m {
        edits.push(Edit {
            os: i,
            oe: i,
            rep: vec![new[j].to_string()],
        });
        j += 1;
    }
    // coalesce adjacent edits into ranges
    let mut merged: Vec<Edit> = Vec::new();
    for e in edits {
        if let Some(last) = merged.last_mut() {
            if last.oe == e.os && last.os == last.oe
                || (last.oe == e.os && !last.rep.is_empty() && e.rep.is_empty()
                    || last.rep.is_empty() && !e.rep.is_empty())
            {
                // adjacent delete+insert or insert+delete → merge
                if last.oe == e.os {
                    last.oe = e.oe;
                    last.rep.extend(e.rep);
                    continue;
                }
            }
        }
        merged.push(e);
    }
    merged
}

/// Three-way line merge via LCS diffs. Clean merge when both sides'
/// edits touch disjoint regions of `old`; otherwise conflict markers.
pub fn merge3(old: &str, ours: &str, theirs: &str) -> Option<String> {
    if ours == old {
        return Some(theirs.to_string());
    }
    if theirs == old {
        return Some(ours.to_string());
    }
    let o: Vec<&str> = old.lines().collect();
    let a: Vec<&str> = ours.lines().collect();
    let b: Vec<&str> = theirs.lines().collect();
    let ea = diff_lines(&o, &a);
    let eb = diff_lines(&o, &b);
    // check overlap in old coordinates
    for x in &ea {
        for y in &eb {
            let overlap = x.os < y.oe.max(y.os + 1)
                && y.os < x.oe.max(x.os + 1)
                && !(x.os == x.oe && y.os == y.oe && x.os != y.os);
            // pure inserts at same point also conflict
            if overlap {
                return conflict_merge(&o, &a, &b, old, ours, theirs);
            }
        }
    }
    // apply both edit sets to old lines
    let mut out: Vec<String> = Vec::new();
    let mut pos = 0usize;
    // collect all edits sorted by os; inserts (os==oe) sort before deletes at same pos
    let mut all: Vec<&Edit> = ea.iter().chain(eb.iter()).collect();
    all.sort_by_key(|e| (e.os, e.oe));
    for e in all {
        while pos < e.os {
            out.push(o[pos].to_string());
            pos += 1;
        }
        out.extend(e.rep.iter().cloned());
        pos = e.oe.max(pos);
    }
    while pos < o.len() {
        out.push(o[pos].to_string());
        pos += 1;
    }
    Some(out.join("\n") + "\n")
}

fn conflict_merge(
    _o: &[&str],
    a: &[&str],
    b: &[&str],
    _old: &str,
    _ours: &str,
    _theirs: &str,
) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    out.push("<<<<<<< installed".into());
    out.extend(a.iter().map(|s| s.to_string()));
    out.push("||||||| dist".into());
    out.extend(_o.iter().map(|s| s.to_string()));
    out.push("=======".into());
    out.extend(b.iter().map(|s| s.to_string()));
    out.push(">>>>>>> new".into());
    Some(out.join("\n") + "\n")
}

/// Run the ucf decision for a conffile path. `new_path` holds the
/// incoming version; `dist_path` optional pristine copy.
/// Returns (action, merged_or_new_content).
pub fn process(
    installed_path: &Path,
    new_path: &Path,
    dist_path: Option<&Path>,
    force: bool,
) -> Result<(Action, Option<String>), UcfError> {
    let new = fs::read_to_string(new_path)
        .map_err(|_| UcfError::Missing(new_path.display().to_string()))?;
    let installed = fs::read_to_string(installed_path).ok();
    let dist = dist_path.and_then(|p| fs::read_to_string(p).ok());

    if force {
        return Ok((Action::Force, Some(new)));
    }
    match decide(installed.as_deref(), &new, dist.as_deref()) {
        Action::InstallNew => Ok((Action::InstallNew, Some(new))),
        Action::NoAction => Ok((Action::NoAction, None)),
        Action::KeepModified => Ok((Action::KeepModified, None)),
        Action::Merge => {
            // ours=installed, theirs=new, old=dist (or installed as base)
            let base = dist.unwrap_or_else(|| installed.clone().unwrap_or_default());
            let ours = installed.unwrap_or_default();
            match merge3(&base, &ours, &new) {
                Some(m) if !m.contains("<<<<<<<") => Ok((Action::Merge, Some(m))),
                _ => Ok((Action::KeepModified, None)), // conflict → keep local
            }
        }
        Action::Force => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_matrix_aaa() {
        assert_eq!(decide(None, "new", Some("old")), Action::InstallNew);
        assert_eq!(decide(Some("same"), "same", Some("old")), Action::NoAction);
        assert_eq!(decide(Some("old"), "new", Some("old")), Action::InstallNew);
        assert_eq!(decide(Some("mod"), "new", Some("old")), Action::Merge);
        assert_eq!(
            decide(Some("mod"), "old", Some("old")),
            Action::KeepModified
        );
        assert_eq!(decide(Some("mod"), "new", None), Action::KeepModified);
    }

    #[test]
    fn merge3_clean_aaa() {
        let old = "a\nb\nc\n";
        let ours = "a\nB\nc\n"; // local change line2
        let theirs = "a\nb\nC\n"; // upstream change line3
        let m = merge3(old, ours, theirs).unwrap();
        assert!(m.contains('B'));
        assert!(m.contains('C'));
        assert!(!m.contains("<<<<<<<"));
    }

    #[test]
    fn merge3_conflict_aaa() {
        let old = "a\nb\nc\n";
        let ours = "a\nX\nc\n";
        let theirs = "a\nY\nc\n";
        let m = merge3(old, ours, theirs).unwrap();
        assert!(m.contains("<<<<<<< installed"));
        assert!(m.contains("X"));
        assert!(m.contains("Y"));
    }

    #[test]
    fn merge3_one_side_aaa() {
        let old = "a\nb\n";
        assert_eq!(merge3(old, old, "a\nb\nc\n").unwrap(), "a\nb\nc\n");
        assert_eq!(merge3(old, "a\nX\nb\n", old).unwrap(), "a\nX\nb\n");
    }
}
