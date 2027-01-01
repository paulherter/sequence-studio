//! The name of one build: `<branch>-<sha>`, so an artifact says which branch and commit it came from. Release builds
//! (`--release`, or HEAD exactly on the tag `v<version>`) keep the clean version-only name.
//! Sources: git, else the files scripts/sq-remote writes into a pushed tree (`.sq-branch`, `.sq-commit`), else `SQ_BUILD_LABEL`.

use std::path::Path;
use std::process::Command;

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// `rs/wave3` -> `wave3`; characters outside letters, digits, `.` and `_` become `-`.
pub fn short_branch(branch: &str) -> String {
    clean(branch.rsplit('/').next().unwrap_or(branch))
}

/// `<branch>-<9 hex of the sha>`; `None` when there is no sha. A detached HEAD or an empty branch gives the sha alone.
pub fn label(branch: &str, sha: &str) -> Option<String> {
    let sha: String = sha.trim().chars().take(9).collect();
    if sha.is_empty() {
        return None;
    }
    let b = short_branch(branch.trim());
    Some(if b.is_empty() || b == "HEAD" { sha } else { format!("{b}-{sha}") })
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git").arg("-C").arg(root).args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

fn file(root: &Path, name: &str) -> Option<String> {
    Some(std::fs::read_to_string(root.join(name)).ok()?.trim().to_string()).filter(|s| !s.is_empty())
}

/// True when HEAD is exactly the tag `v<version>`.
fn on_release_tag(root: &Path, version: &str) -> bool {
    git(root, &["describe", "--exact-match", "--tags", "HEAD"]).is_some_and(|t| t == format!("v{version}"))
}

/// The label of this build, or `None` for a release (clean name) or when nothing is known (the caller keeps the date stamp).
pub fn build_label(root: &Path, version: &str, release_flag: bool) -> Option<String> {
    if release_flag || on_release_tag(root, version) {
        return None;
    }
    if let Some(l) = std::env::var("SQ_BUILD_LABEL").ok().filter(|l| !l.is_empty()) {
        return Some(clean(&l));
    }
    let sha = git(root, &["rev-parse", "HEAD"]).or_else(|| file(root, ".sq-commit"))?;
    let branch =
        git(root, &["rev-parse", "--abbrev-ref", "HEAD"]).or_else(|| file(root, ".sq-branch")).unwrap_or_default();
    label(&branch, &sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_is_the_short_branch_and_nine_sha_characters() {
        assert_eq!(label("rs/wave3", "a3e7d8b11c0ffee").as_deref(), Some("wave3-a3e7d8b11"));
        assert_eq!(label("fix/pkg", "817fcbf977102febcf35cd90c31071ef900a6979").as_deref(), Some("pkg-817fcbf97"));
        assert_eq!(label("feature/a b?", "abc").as_deref(), Some("a-b-abc"));
    }

    #[test]
    fn a_detached_or_unknown_branch_gives_the_sha_and_no_sha_gives_nothing() {
        assert_eq!(label("HEAD", "a3e7d8b11c").as_deref(), Some("a3e7d8b11"));
        assert_eq!(label("", "a3e7d8b11c").as_deref(), Some("a3e7d8b11"));
        assert_eq!(label("main", ""), None);
    }

    #[test]
    fn a_release_keeps_the_clean_name() {
        assert_eq!(build_label(Path::new("."), "0.2.1", true), None);
    }
}
