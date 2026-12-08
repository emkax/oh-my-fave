use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use harness_core::{
    ActionKind, ApprovalRecord, Capability, HarnessError, PolicyDecision, PolicyEngine,
    PolicyRequest, ProjectId, Result, Role, RunId, SafePathPattern, SessionId, Sha256Digest,
    TicketId,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::isolation::{FixtureSandboxBackend, IsolationProbe};
use crate::worktree::resolve_confined_path;

#[derive(Debug, Clone)]
pub struct SessionIdentity {
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub session_id: SessionId,
    pub role: Role,
    pub ticket_id: Option<TicketId>,
    pub policy_revision: u32,
}

/// Policy-enforced, worktree-confined filesystem broker.
pub struct FsBroker<'a, E: PolicyEngine> {
    worktree_root: PathBuf,
    policy: &'a E,
    identity: SessionIdentity,
    max_read_bytes: usize,
    max_write_bytes: usize,
}

impl<'a, E: PolicyEngine> FsBroker<'a, E> {
    pub fn new(worktree_root: impl AsRef<Path>, policy: &'a E, identity: SessionIdentity) -> Self {
        Self {
            worktree_root: worktree_root.as_ref().to_path_buf(),
            policy,
            identity,
            max_read_bytes: 1024 * 1024,
            max_write_bytes: 512 * 1024,
        }
    }

    fn authorize(
        &self,
        cap: Capability,
        action: ActionKind,
        approval: Option<&ApprovalRecord>,
    ) -> Result<()> {
        let arg_digest =
            Sha256Digest::from_bytes(serde_json::to_vec(&action).unwrap_or_default().as_slice());
        let req = PolicyRequest {
            project_id: self.identity.project_id.clone(),
            run_id: self.identity.run_id.clone(),
            session_id: self.identity.session_id.clone(),
            role: self.identity.role,
            ticket_id: self.identity.ticket_id.clone(),
            policy_revision: self.identity.policy_revision,
            required_capability: cap,
            action,
            arg_digest,
            approval_id: approval.map(|a| a.id.clone()),
        };
        match self.policy.evaluate(&req, approval)? {
            PolicyDecision::Allow { .. } => Ok(()),
            PolicyDecision::Deny {
                reason_code,
                reason,
            } => Err(HarnessError::PolicyDenied(format!(
                "{reason_code}: {reason}"
            ))),
            PolicyDecision::NeedsApproval {
                reason_code,
                reason,
                ..
            } => Err(HarnessError::ApprovalRequired(format!(
                "{reason_code}: {reason}"
            ))),
        }
    }

    pub fn read_file(&self, rel_path: &str) -> Result<String> {
        let safe = SafePathPattern::new(rel_path)?;
        self.authorize(
            Capability::ReadProjectSource,
            ActionKind::ReadPath { path: safe },
            None,
        )?;
        let abs = resolve_confined_path(&self.worktree_root, rel_path)?;
        let bytes =
            fs::read(&abs).map_err(|e| HarnessError::Io(format!("read {}: {e}", abs.display())))?;
        if bytes.len() > self.max_read_bytes {
            return Err(HarnessError::Validation(format!(
                "file '{rel_path}' exceeds max_read_bytes ({} > {})",
                bytes.len(),
                self.max_read_bytes
            )));
        }
        String::from_utf8(bytes)
            .map_err(|e| HarnessError::Validation(format!("non-UTF-8 file '{rel_path}': {e}")))
    }

    pub fn write_file(
        &self,
        cap: Capability,
        rel_path: &str,
        content: &str,
        approval: Option<&ApprovalRecord>,
    ) -> Result<()> {
        if content.len() > self.max_write_bytes {
            return Err(HarnessError::Validation(format!(
                "write payload exceeds max_write_bytes ({} > {})",
                content.len(),
                self.max_write_bytes
            )));
        }
        let safe = SafePathPattern::new(rel_path)?;
        self.authorize(cap, ActionKind::WritePath { path: safe }, approval)?;
        let abs = resolve_confined_path(&self.worktree_root, rel_path)?;
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| HarnessError::Io(format!("mkdir {}: {e}", parent.display())))?;
        }
        // Re-check confinement after directory creation to guard against TOCTOU.
        let verified = resolve_confined_path(&self.worktree_root, rel_path)?;
        fs::write(&verified, content.as_bytes())
            .map_err(|e| HarnessError::Io(format!("write {}: {e}", verified.display())))
    }

    pub fn patch_file(
        &self,
        cap: Capability,
        rel_path: &str,
        target: &str,
        replacement: &str,
        approval: Option<&ApprovalRecord>,
    ) -> Result<()> {
        let existing = self.read_file(rel_path)?;
        let count = existing.matches(target).count();
        if count != 1 {
            return Err(HarnessError::Validation(format!(
                "patch_file requires exactly 1 match in '{rel_path}', found {count}"
            )));
        }
        let updated = existing.replacen(target, replacement, 1);
        self.write_file(cap, rel_path, &updated, approval)
    }

    pub fn list_dir(&self, rel_path: &str) -> Result<Vec<String>> {
        let safe = if rel_path == "." || rel_path.is_empty() {
            SafePathPattern::new(".")?
        } else {
            SafePathPattern::new(rel_path)?
        };
        self.authorize(
            Capability::ReadProjectSource,
            ActionKind::ReadPath { path: safe },
            None,
        )?;
        let abs = if rel_path == "." || rel_path.is_empty() {
            fs::canonicalize(&self.worktree_root)
                .map_err(|e| HarnessError::Io(format!("canonicalize root: {e}")))?
        } else {
            resolve_confined_path(&self.worktree_root, rel_path)?
        };
        let mut entries = Vec::new();
        for entry in fs::read_dir(&abs).map_err(|e| HarnessError::Io(format!("read_dir: {e}")))? {
            let entry = entry.map_err(|e| HarnessError::Io(format!("dir entry: {e}")))?;
            if let Some(name) = entry.file_name().to_str()
                && name != ".git"
            {
                entries.push(name.to_string());
            }
        }
        entries.sort();
        Ok(entries)
    }
}

/// Operator-configured trusted command profile executed strictly via argv (no shell interpolation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandProfile {
    pub name: String,
    pub program: String,
    pub fixed_args: Vec<String>,
    pub allow_extra_args: bool,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutput {
    pub profile: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub truncated: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub enum ExecutionBoundary {
    VerifiedHostOrContainer,
    TestFixtureOnly(FixtureSandboxBackend),
}

/// Trusted argv-only command broker enforcing policy, environment sanitization, timeouts, and caps.
pub struct CommandBroker<'a, E: PolicyEngine> {
    worktree_root: PathBuf,
    policy: &'a E,
    identity: SessionIdentity,
    profiles: BTreeMap<String, CommandProfile>,
    boundary: ExecutionBoundary,
}

impl<'a, E: PolicyEngine> CommandBroker<'a, E> {
    pub fn new(
        worktree_root: impl AsRef<Path>,
        policy: &'a E,
        identity: SessionIdentity,
        profiles: Vec<CommandProfile>,
        boundary: ExecutionBoundary,
    ) -> Result<Self> {
        let mut map = BTreeMap::new();
        for p in profiles {
            validate_profile(&p)?;
            map.insert(p.name.clone(), p);
        }
        Ok(Self {
            worktree_root: worktree_root.as_ref().to_path_buf(),
            policy,
            identity,
            profiles: map,
            boundary,
        })
    }

    pub fn run_profile(
        &self,
        profile_name: &str,
        extra_args: &[String],
        extra_env_allow: &[(String, String)],
    ) -> Result<CommandOutput> {
        match &self.boundary {
            ExecutionBoundary::VerifiedHostOrContainer => {
                IsolationProbe::require_verified_backend()?;
            }
            ExecutionBoundary::TestFixtureOnly(_) => {}
        }

        let profile = self.profiles.get(profile_name).ok_or_else(|| {
            HarnessError::PolicyDenied(format!("unknown command profile '{profile_name}'"))
        })?;

        if !extra_args.is_empty() && !profile.allow_extra_args {
            return Err(HarnessError::PolicyDenied(format!(
                "profile '{profile_name}' forbids extra arguments"
            )));
        }
        for arg in extra_args {
            validate_extra_arg(&profile.program, arg)?;
        }

        let action = ActionKind::RunCommandProfile {
            profile: profile_name.to_string(),
        };
        let arg_digest = Sha256Digest::from_bytes(
            serde_json::to_vec(&json!({"profile": profile_name, "extra_args": extra_args}))
                .unwrap_or_default()
                .as_slice(),
        );
        let req = PolicyRequest {
            project_id: self.identity.project_id.clone(),
            run_id: self.identity.run_id.clone(),
            session_id: self.identity.session_id.clone(),
            role: self.identity.role,
            ticket_id: self.identity.ticket_id.clone(),
            policy_revision: self.identity.policy_revision,
            required_capability: Capability::RunScopedCommand,
            action,
            arg_digest,
            approval_id: None,
        };
        match self.policy.evaluate(&req, None)? {
            PolicyDecision::Allow { .. } => {}
            PolicyDecision::Deny {
                reason_code,
                reason,
            } => {
                return Err(HarnessError::PolicyDenied(format!(
                    "{reason_code}: {reason}"
                )));
            }
            PolicyDecision::NeedsApproval {
                reason_code,
                reason,
                ..
            } => {
                return Err(HarnessError::ApprovalRequired(format!(
                    "{reason_code}: {reason}"
                )));
            }
        }

        let mut cmd = Command::new(&profile.program);
        cmd.args(&profile.fixed_args)
            .args(extra_args)
            .current_dir(&self.worktree_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Clear all ambient host environment variables (prevents secret/credential leakage).
        cmd.env_clear();
        for key in ["PATH", "SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        let allowed_custom: BTreeSet<&str> = ["DEMO_INJECT_DEFECT", "CI", "NODE_ENV"]
            .into_iter()
            .collect();
        for (k, v) in extra_env_allow {
            if !allowed_custom.contains(k.as_str()) {
                return Err(HarnessError::PolicyDenied(format!(
                    "disallowed environment variable injection '{k}'"
                )));
            }
            cmd.env(k, v);
        }

        let start = Instant::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| HarnessError::Runtime(format!("spawn '{}': {e}", profile.program)))?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let max_bytes = profile.max_output_bytes;

        let out_handle = thread::spawn(move || read_capped(stdout_pipe, max_bytes));
        let err_handle = thread::spawn(move || read_capped(stderr_pipe, max_bytes));

        let deadline = Duration::from_millis(profile.timeout_ms);
        let mut timed_out = false;
        let status = loop {
            if let Some(st) = child
                .try_wait()
                .map_err(|e| HarnessError::Runtime(format!("wait child: {e}")))?
            {
                break Some(st);
            }
            if start.elapsed() >= deadline {
                timed_out = true;
                let _ = child.kill();
                let st = child.wait().ok();
                break st;
            }
            thread::sleep(Duration::from_millis(10));
        };

        let (out_bytes, out_trunc) = out_handle.join().unwrap_or_default();
        let (err_bytes, err_trunc) = err_handle.join().unwrap_or_default();

        Ok(CommandOutput {
            profile: profile.name.clone(),
            exit_code: status.and_then(|s| s.code()).unwrap_or(-1),
            timed_out,
            truncated: out_trunc || err_trunc,
            stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }
}

fn validate_profile(p: &CommandProfile) -> Result<()> {
    let prog = p.program.to_ascii_lowercase();
    let base = prog.rsplit(['/', '\\']).next().unwrap_or(&prog);
    let banned_shells = [
        "sh",
        "bash",
        "zsh",
        "cmd",
        "cmd.exe",
        "powershell",
        "pwsh",
        "powershell.exe",
        "pwsh.exe",
    ];
    if banned_shells.contains(&base) {
        return Err(HarnessError::PolicyDenied(format!(
            "arbitrary shell program '{}' is forbidden in command profiles",
            p.program
        )));
    }
    if base == "git" || base == "git.exe" {
        for arg in &p.fixed_args {
            if matches!(
                arg.as_str(),
                "push" | "reset" | "clean" | "remote" | "rebase" | "--force" | "-f"
            ) {
                return Err(HarnessError::PolicyDenied(format!(
                    "destructive git argument '{arg}' forbidden in profile '{}'",
                    p.name
                )));
            }
        }
    }
    Ok(())
}

fn validate_extra_arg(program: &str, arg: &str) -> Result<()> {
    let forbidden_chars = [';', '&', '|', '`', '$', '>', '<', '\n', '\r', '\0'];
    if arg.chars().any(|c| forbidden_chars.contains(&c)) {
        return Err(HarnessError::PolicyDenied(format!(
            "shell metacharacters forbidden in extra arg: {arg:?}"
        )));
    }
    if arg.contains("..") {
        return Err(HarnessError::PolicyDenied(format!(
            "path traversal forbidden in extra arg: {arg:?}"
        )));
    }
    let prog = program.to_ascii_lowercase();
    if (prog.ends_with("git") || prog.ends_with("git.exe"))
        && matches!(
            arg,
            "push" | "reset" | "clean" | "remote" | "--force" | "-f" | "-D"
        )
    {
        return Err(HarnessError::PolicyDenied(format!(
            "destructive git extra arg forbidden: {arg:?}"
        )));
    }
    Ok(())
}

fn read_capped<R: Read>(reader: Option<R>, max_bytes: usize) -> (Vec<u8>, bool) {
    let Some(mut r) = reader else {
        return (Vec::new(), false);
    };
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut truncated = false;
    loop {
        match r.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(buf.len());
                if remaining == 0 {
                    truncated = true;
                } else if n <= remaining {
                    buf.extend_from_slice(&chunk[..n]);
                } else {
                    buf.extend_from_slice(&chunk[..remaining]);
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (buf, truncated)
}
