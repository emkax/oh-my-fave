use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use harness_core::{HarnessError, Result};

use crate::isolation::{IsolationKind, IsolationStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardenedCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub status: IsolationStatus,
}

/// Generates strict default-deny macOS Seatbelt (SBPL) profiles for `sandbox-exec`.
pub struct MacOsSeatbeltBackend;

impl MacOsSeatbeltBackend {
    /// Generates an SBPL profile allowing read/write only inside `worktree` and `/tmp`
    /// while denying `~/.ssh`, `~/.aws`, `~/.config`, and all network egress unless explicitly allowed.
    pub fn generate_seatbelt_profile(worktree: &Path, allow_network: bool) -> Result<String> {
        let wt_str = worktree.to_string_lossy();
        validate_sbpl_safe_path(&wt_str)?;

        let net_rule = if allow_network {
            "(allow network-outbound)"
        } else {
            "(deny network*)"
        };

        Ok(format!(
            "(version 1)\n\
             (deny default)\n\
             (import \"system.sb\")\n\
             (allow process*)\n\
             (allow sysctl-read)\n\
             {net_rule}\n\
             (deny file-read* file-write*\n\
               (subpath \"/Users\"))\n\
             (deny file-read* file-write*\n\
               (regex #\"/\\.ssh(/|$)\")\n\
               (regex #\"/\\.aws(/|$)\")\n\
               (regex #\"/\\.config(/|$)\"))\n\
             (allow file-read* file-write*\n\
               (subpath \"{wt_str}\")\n\
               (subpath \"/tmp\")\n\
               (subpath \"/private/tmp\"))\n"
        ))
    }

    pub fn build_command(
        worktree: &Path,
        profile_path: &Path,
        program: &str,
        args: &[String],
    ) -> Result<HardenedCommandSpec> {
        validate_sbpl_safe_path(&worktree.to_string_lossy())?;
        validate_sbpl_safe_path(&profile_path.to_string_lossy())?;
        let mut cmd_args = vec![
            "-f".to_string(),
            profile_path.to_string_lossy().into_owned(),
            program.to_string(),
        ];
        cmd_args.extend(args.iter().cloned());

        Ok(HardenedCommandSpec {
            program: "/usr/bin/sandbox-exec".into(),
            args: cmd_args,
            cwd: worktree.to_path_buf(),
            env: BTreeMap::from([("NO_COLOR".into(), "1".into())]),
            status: IsolationStatus {
                kind: IsolationKind::MacOsSandboxExec,
                verified: true,
                detail: "macOS Seatbelt SBPL confinement".into(),
            },
        })
    }
}

/// Defense-in-depth Windows command preparation (rejects UNC/home escapes & strips secret env vars).
/// Reports `verified = false` so `IsolationProbe::require_verified_backend()` NEVER silently
/// downgrades from real container isolation to native Windows host execution.
pub struct WindowsNativeHardenedBackend;

impl WindowsNativeHardenedBackend {
    pub fn status() -> IsolationStatus {
        IsolationStatus {
            kind: IsolationKind::WindowsNativeHardened,
            verified: false,
            detail: "Windows native defense-in-depth only (no full kernel sandbox; does not satisfy production container requirement)".into(),
        }
    }

    pub fn prepare_command(
        worktree: &Path,
        program: &str,
        args: &[String],
        extra_env: &[(String, String)],
    ) -> Result<HardenedCommandSpec> {
        validate_windows_safe_path(&worktree.to_string_lossy(), "worktree")?;
        validate_windows_safe_path(program, "program")?;
        for arg in args {
            validate_windows_safe_path(arg, "arg")?;
        }

        let mut env = BTreeMap::new();
        for (k, v) in extra_env {
            if is_sensitive_env_var(k) {
                return Err(HarnessError::PolicyDenied(format!(
                    "secret environment variable '{k}' blocked from native Windows subprocess"
                )));
            }
            env.insert(k.clone(), v.clone());
        }
        env.entry("NO_COLOR".into()).or_insert_with(|| "1".into());

        Ok(HardenedCommandSpec {
            program: program.to_string(),
            args: args.to_vec(),
            cwd: worktree.to_path_buf(),
            env,
            status: Self::status(),
        })
    }
}

fn validate_sbpl_safe_path(raw: &str) -> Result<()> {
    if raw.trim().is_empty()
        || raw
            .bytes()
            .any(|b| matches!(b, b'"' | b'(' | b')' | b'\n' | b'\r' | b'\0'))
    {
        return Err(HarnessError::PolicyDenied(format!(
            "unsafe path rejected for macOS Seatbelt SBPL profile: '{raw}'"
        )));
    }
    Ok(())
}

fn validate_windows_safe_path(raw: &str, label: &str) -> Result<()> {
    let lower = raw.to_ascii_lowercase();
    if raw.starts_with(r"\\")
        || raw.starts_with("//")
        || lower.starts_with(r"\\?\")
        || lower.starts_with(r"\??\")
        || lower.contains(r"\.ssh")
        || lower.contains("/.ssh")
        || lower.contains(r"\.aws")
        || lower.contains("/.aws")
        || lower.contains("..")
    {
        return Err(HarnessError::PolicyDenied(format!(
            "unsafe Windows {label} rejected (UNC, extended-length, traversal, or secret dir): '{raw}'"
        )));
    }
    Ok(())
}

fn is_sensitive_env_var(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper == "GITHUB_TOKEN"
        || upper == "GH_TOKEN"
        || upper == "ANTHROPIC_API_KEY"
        || upper == "OPENAI_API_KEY"
        || upper == "GEMINI_API_KEY"
        || upper == "NPM_TOKEN"
        || upper.starts_with("AWS_")
        || upper.contains("SECRET")
}
