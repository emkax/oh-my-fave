use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use harness_core::{GitSha, HarnessError, Result};
use uuid::Uuid;

/// Isolated temporary Git repository populated from `fixtures/demo-app` for offline tests.
pub struct TempGitFixture {
    root: PathBuf,
    initial_sha: GitSha,
}

impl TempGitFixture {
    pub fn from_dir(source_dir: &Path) -> Result<Self> {
        let root = std::env::temp_dir().join(format!("harness-fixture-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)
            .map_err(|e| HarnessError::Io(format!("create temp fixture dir: {e}")))?;

        copy_dir_recursive(source_dir, &root)?;

        run_git(&root, &["init", "-b", "main"])?;
        run_git(&root, &["config", "user.name", "Harness Fixture"])?;
        run_git(&root, &["config", "user.email", "fixture@harness.local"])?;
        run_git(&root, &["add", "."])?;
        run_git(&root, &["commit", "-m", "fixture: initial demo app"])?;

        let sha_raw = run_git(&root, &["rev-parse", "HEAD"])?;
        let initial_sha = GitSha::new(sha_raw.trim())?;

        Ok(Self { root, initial_sha })
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn initial_sha(&self) -> &GitSha {
        &self.initial_sha
    }
}

impl Drop for TempGitFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    for entry in fs::read_dir(src)
        .map_err(|e| HarnessError::Io(format!("read_dir {}: {e}", src.display())))?
    {
        let entry = entry.map_err(|e| HarnessError::Io(format!("dir entry error: {e}")))?;
        let file_type = entry
            .file_type()
            .map_err(|e| HarnessError::Io(format!("file_type error: {e}")))?;
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            fs::create_dir_all(&dst_path)
                .map_err(|e| HarnessError::Io(format!("mkdir {}: {e}", dst_path.display())))?;
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &dst_path)
                .map_err(|e| HarnessError::Io(format!("copy {}: {e}", dst_path.display())))?;
        }
    }
    Ok(())
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| HarnessError::Runtime(format!("spawn git {args:?}: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(HarnessError::Runtime(format!(
            "git {args:?} failed ({}): {stderr}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
