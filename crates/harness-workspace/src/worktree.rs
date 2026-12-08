use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use chrono::{Duration, Utc};
use harness_core::{
    GitSha, HarnessError, LeaseId, ProjectId, Result, Role, RunId, SafePathPattern, ScopeLease,
    TicketId,
};
use harness_store::SqliteStore;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AcquireWorktreeRequest<'a> {
    pub project_id: &'a ProjectId,
    pub run_id: &'a RunId,
    pub ticket_id: &'a TicketId,
    pub role: Role,
    pub attempt_no: u32,
    pub base_sha: &'a GitSha,
    pub write_paths: Vec<SafePathPattern>,
}

#[derive(Debug, Clone)]
pub struct WorktreeHandle {
    pub ticket_id: TicketId,
    pub branch_name: String,
    pub worktree_path: PathBuf,
    pub base_sha: GitSha,
    pub lease: ScopeLease,
}

/// Manages per-ticket isolated Git worktrees, branches, and exclusive write-scope leases.
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    repo_root: PathBuf,
    state_root: PathBuf,
    store: SqliteStore,
}

impl WorktreeManager {
    pub fn new(
        repo_root: impl AsRef<Path>,
        state_root: impl AsRef<Path>,
        store: SqliteStore,
    ) -> Result<Self> {
        let repo_root = fs::canonicalize(repo_root.as_ref()).map_err(|e| {
            HarnessError::Io(format!(
                "canonicalize repo root {}: {e}",
                repo_root.as_ref().display()
            ))
        })?;
        let state_root = state_root.as_ref().to_path_buf();
        fs::create_dir_all(&state_root)
            .map_err(|e| HarnessError::Io(format!("create state_root: {e}")))?;
        Ok(Self {
            repo_root,
            state_root,
            store,
        })
    }

    pub fn head_sha(&self) -> Result<GitSha> {
        let out = run_git(&self.repo_root, &["rev-parse", "HEAD"])?;
        GitSha::new(out.trim())
    }

    pub fn sanitized_branch_name(ticket_id: &TicketId, attempt_no: u32) -> String {
        let safe_id: String = ticket_id
            .as_str()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        format!("harness/{safe_id}/attempt-{attempt_no}")
    }

    pub fn acquire_worktree(&self, req: AcquireWorktreeRequest<'_>) -> Result<WorktreeHandle> {
        let project_id = req.project_id;
        let run_id = req.run_id;
        let ticket_id = req.ticket_id;
        let role = req.role;
        let attempt_no = req.attempt_no;
        let base_sha = req.base_sha;
        let write_paths = req.write_paths;

        self.acquire_lease_checked(project_id, run_id, ticket_id, role, &write_paths)?;
        let lease = ScopeLease {
            id: LeaseId::new(format!("lease-{}", Uuid::new_v4().simple()))?,
            project_id: project_id.clone(),
            run_id: run_id.clone(),
            ticket_id: ticket_id.clone(),
            role,
            write_paths,
            acquired_at: Utc::now(),
            expires_at: Utc::now() + Duration::hours(2),
            released_at: None,
        };
        self.store.insert_lease(&lease)?;

        let branch_name = Self::sanitized_branch_name(ticket_id, attempt_no);
        let worktree_path = self
            .state_root
            .join("projects")
            .join(project_id.as_str())
            .join("worktrees")
            .join(format!("{}-attempt-{attempt_no}", ticket_id.as_str()));

        if let Some(parent) = worktree_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| HarnessError::Io(format!("create worktree parent: {e}")))?;
        }
        if worktree_path.exists() {
            let _ = run_git(
                &self.repo_root,
                &[
                    "worktree",
                    "remove",
                    "--force",
                    worktree_path.to_string_lossy().as_ref(),
                ],
            );
        }

        let wt_str = worktree_path.to_string_lossy().to_string();
        if let Err(err) = run_git(
            &self.repo_root,
            &[
                "worktree",
                "add",
                "-B",
                &branch_name,
                &wt_str,
                base_sha.as_str(),
            ],
        ) {
            let _ = self.store.release_lease(project_id, &lease.id);
            return Err(err);
        }

        Ok(WorktreeHandle {
            ticket_id: ticket_id.clone(),
            branch_name,
            worktree_path,
            base_sha: base_sha.clone(),
            lease,
        })
    }

    pub fn release_worktree(&self, handle: &WorktreeHandle) -> Result<()> {
        let wt_str = handle.worktree_path.to_string_lossy().to_string();
        let _ = run_git(&self.repo_root, &["worktree", "remove", "--force", &wt_str]);
        let _ = run_git(&self.repo_root, &["worktree", "prune"]);
        self.store
            .release_lease(&handle.lease.project_id, &handle.lease.id)
    }

    fn acquire_lease_checked(
        &self,
        project_id: &ProjectId,
        _run_id: &RunId,
        ticket_id: &TicketId,
        _role: Role,
        write_paths: &[SafePathPattern],
    ) -> Result<()> {
        let now = Utc::now();
        let active = self.store.list_active_leases(project_id)?;
        for existing in active {
            if existing.expires_at < now {
                continue;
            }
            if existing.ticket_id == *ticket_id {
                return Err(HarnessError::StateConflict(format!(
                    "ticket {ticket_id} already holds an active lease ({})",
                    existing.id
                )));
            }
            for a in write_paths {
                for b in &existing.write_paths {
                    if patterns_overlap(a, b) {
                        return Err(HarnessError::StateConflict(format!(
                            "write scope '{a}' conflicts with active lease {} for {} ('{b}')",
                            existing.id, existing.ticket_id
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Checks whether two safe glob/path patterns could match a common relative file.
pub fn patterns_overlap(a: &SafePathPattern, b: &SafePathPattern) -> bool {
    let ap = a.as_str().trim_end_matches("/**").trim_end_matches("/*");
    let bp = b.as_str().trim_end_matches("/**").trim_end_matches("/*");
    ap == bp
        || ap.starts_with(&format!("{bp}/"))
        || bp.starts_with(&format!("{ap}/"))
        || a.matches(bp)
        || b.matches(ap)
}

/// Resolves a relative path safely inside `root`, blocking traversal, symlinks, reparse points,
/// and hardlinked files (nlink > 1 on Unix).
pub fn resolve_confined_path(root: &Path, relative: &str) -> Result<PathBuf> {
    if relative.is_empty()
        || relative.contains('\0')
        || relative.contains(':')
        || relative.contains('\\')
        || relative.starts_with('/')
    {
        return Err(HarnessError::PolicyDenied(format!(
            "invalid relative path '{relative}'"
        )));
    }

    let canon_root = fs::canonicalize(root).map_err(|e| {
        HarnessError::Io(format!(
            "canonicalize worktree root {}: {e}",
            root.display()
        ))
    })?;

    let rel_path = Path::new(relative);
    let mut current = canon_root.clone();

    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => {
                current.push(part);
                if let Ok(meta) = fs::symlink_metadata(&current) {
                    if meta.file_type().is_symlink() {
                        return Err(HarnessError::PolicyDenied(format!(
                            "symlink traversal rejected at {}",
                            current.display()
                        )));
                    }
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                            return Err(HarnessError::PolicyDenied(format!(
                                "reparse point/junction rejected at {}",
                                current.display()
                            )));
                        }
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if meta.is_file() && meta.nlink() > 1 {
                            return Err(HarnessError::PolicyDenied(format!(
                                "hardlinked file rejected at {}",
                                current.display()
                            )));
                        }
                    }
                    let canon_cur = fs::canonicalize(&current).map_err(|e| {
                        HarnessError::PolicyDenied(format!(
                            "cannot canonicalize {}: {e}",
                            current.display()
                        ))
                    })?;
                    if !canon_cur.starts_with(&canon_root) {
                        return Err(HarnessError::PolicyDenied(format!(
                            "path escape outside worktree root: {}",
                            canon_cur.display()
                        )));
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HarnessError::PolicyDenied(format!(
                    "path traversal or root component rejected in '{relative}'"
                )));
            }
        }
    }

    Ok(current)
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
