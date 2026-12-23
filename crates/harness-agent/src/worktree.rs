//! Temporary git worktrees: a separate checkout of a commit next to the
//! workspace, removed when dropped. Used to run tests on the unchanged code
//! (verification baseline) and to give parallel workers their own tree.
//!
//! `git worktree add --detach` only adds metadata under `.git/worktrees/`;
//! it does not touch the main working tree, the index or any branch.

use std::path::{Path, PathBuf};
use std::process::Stdio;

pub struct Worktree {
    pub path: PathBuf,
    repo: PathBuf,
}

fn git(repo: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("git");
    c.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
    ])
    .current_dir(repo)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .env("GIT_TERMINAL_PROMPT", "0");
    c
}

/// Whether `dir` is inside a git work tree.
pub fn is_repo(dir: &Path) -> bool {
    git(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
}

/// The top folder of the work tree that contains `dir`.
pub fn toplevel(dir: &Path) -> Option<PathBuf> {
    let o = git(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
}

impl Worktree {
    /// Checks out `rev` (default HEAD) in a new folder under `parent`.
    pub fn create(repo: &Path, rev: Option<&str>, parent: &Path) -> Result<Worktree, String> {
        let rev = rev.unwrap_or("HEAD");
        if rev.starts_with('-') {
            return Err(format!("invalid revision '{rev}'"));
        }
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        let path = parent.join(format!("ohmyfave-wt-{}", uuid::Uuid::new_v4().simple()));
        let o = git(repo)
            .args(["worktree", "add", "--detach", "--quiet"])
            .arg(&path)
            .arg(rev)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if !o.status.success() {
            return Err(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&o.stderr)
                    .lines()
                    .next()
                    .unwrap_or("")
            ));
        }
        Ok(Worktree {
            path: crate::tools::strip_verbatim_prefix(std::fs::canonicalize(&path).unwrap_or(path)),
            repo: repo.to_path_buf(),
        })
    }

    /// Files changed in the worktree relative to its base commit, with
    /// untracked files (for merging a worker's results).
    pub fn changed_files(&self) -> Vec<String> {
        let Ok(o) = git(&self.path)
            .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            .output()
        else {
            return Vec::new();
        };
        parse_porcelain_z(&String::from_utf8_lossy(&o.stdout))
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let _ = git(&self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .output();
        let _ = std::fs::remove_dir_all(&self.path);
        let _ = git(&self.repo).args(["worktree", "prune"]).output();
    }
}

/// Content of `rel` (relative to the top folder of `repo`) at HEAD;
/// `None` when HEAD has no such file.
pub fn head_blob(repo: &Path, rel: &str) -> Option<Vec<u8>> {
    let o = git(repo)
        .args(["cat-file", "blob"])
        .arg(format!("HEAD:{rel}"))
        .output()
        .ok()?;
    o.status.success().then_some(o.stdout)
}

/// Paths from `git status --porcelain=v1 -z` (renames give the new path).
pub fn parse_porcelain_z(out: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut it = out.split('\0').filter(|s| !s.is_empty());
    while let Some(rec) = it.next() {
        if rec.len() < 4 {
            continue;
        }
        let (code, path) = rec.split_at(3);
        v.push(path.to_string());
        if code.starts_with('R') || code.starts_with('C') {
            // The original path follows.
            it.next();
        }
    }
    v
}

/// Changed and untracked files of the work tree at `dir`, relative to the
/// work tree's top folder. `None` when `dir` is not in a git repository.
pub async fn dirty_files(dir: &Path) -> Option<Vec<String>> {
    let o = tokio::process::Command::new("git")
        .args([
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .await
        .ok()?;
    o.status
        .success()
        .then(|| parse_porcelain_z(&String::from_utf8_lossy(&o.stdout)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_parsing() {
        assert_eq!(
            parse_porcelain_z(" M src/a.rs\0?? new.txt\0R  b.rs\0old.rs\0A  c d.rs\0"),
            ["src/a.rs", "new.txt", "b.rs", "c d.rs"]
        );
    }

    #[test]
    fn creates_and_removes_a_worktree() {
        if crate::lsp::which("git").is_none() {
            return;
        }
        let base = std::env::temp_dir().join(format!(
            "ohmyfave-wt-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@x")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@x")
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "{args:?}");
        };
        run(&["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "committed\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "c"]);
        std::fs::write(repo.join("a.txt"), "changed in the main tree\n").unwrap();
        assert!(is_repo(&repo));
        let wt = Worktree::create(&repo, None, &base.join("wts")).unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.path.join("a.txt")).unwrap(),
            "committed\n",
            "HEAD, not the dirty tree"
        );
        std::fs::write(wt.path.join("b.txt"), "x").unwrap();
        assert_eq!(wt.changed_files(), ["b.txt"]);
        assert_eq!(
            head_blob(&repo, "a.txt").as_deref(),
            Some(&b"committed\n"[..])
        );
        assert_eq!(head_blob(&repo, "b.txt"), None);
        let p = wt.path.clone();
        drop(wt);
        assert!(!p.exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "changed in the main tree\n",
            "main tree untouched"
        );
        assert!(Worktree::create(&repo, Some("--bad"), &base).is_err());
        let _ = std::fs::remove_dir_all(base);
    }
}
