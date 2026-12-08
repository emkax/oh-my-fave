use std::path::Path;
use std::process::Command;

use harness_core::{HarnessError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationKind {
    DockerContainer,
    LinuxBubblewrap,
    MacOsSandboxExec,
    WindowsNativeHardened,
    Unavailable,
    TestFixtureOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationStatus {
    pub kind: IsolationKind,
    pub verified: bool,
    pub detail: String,
}

impl IsolationStatus {
    pub fn is_production_ready(&self) -> bool {
        self.verified
            && matches!(
                self.kind,
                IsolationKind::DockerContainer
                    | IsolationKind::LinuxBubblewrap
                    | IsolationKind::MacOsSandboxExec
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    None,
    AllowProviderEgressOnly,
}

#[derive(Debug, Clone)]
pub struct SandboxSpec {
    pub worktree_path: std::path::PathBuf,
    pub image: String,
    pub program: String,
    pub args: Vec<String>,
    pub network: NetworkPolicy,
}

/// Verifies host OS/container isolation readiness. Fails closed if unavailable.
pub struct IsolationProbe;

impl IsolationProbe {
    pub fn probe() -> IsolationStatus {
        if let Ok(out) = Command::new("docker")
            .args(["info", "--format", "{{.ServerVersion}}"])
            .output()
            && out.status.success()
        {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return IsolationStatus {
                kind: IsolationKind::DockerContainer,
                verified: true,
                detail: format!("Docker daemon ready (server {ver})"),
            };
        }

        #[cfg(target_os = "linux")]
        if let Ok(out) = Command::new("bwrap").arg("--version").output()
            && out.status.success()
        {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return IsolationStatus {
                kind: IsolationKind::LinuxBubblewrap,
                verified: true,
                detail: format!("bubblewrap ready ({ver})"),
            };
        }

        #[cfg(target_os = "macos")]
        if Path::new("/usr/bin/sandbox-exec").is_file() {
            return IsolationStatus {
                kind: IsolationKind::MacOsSandboxExec,
                verified: true,
                detail: "macOS Seatbelt /usr/bin/sandbox-exec available".into(),
            };
        }

        IsolationStatus {
            kind: IsolationKind::Unavailable,
            verified: false,
            detail: "No verified container/sandbox runtime available (Docker daemon not running and Linux bwrap/macOS sandbox-exec unavailable on host)".into(),
        }
    }

    /// Fails closed unless a real verified OS/container sandbox backend is available.
    pub fn require_verified_backend() -> Result<IsolationStatus> {
        let status = Self::probe();
        if status.is_production_ready() {
            Ok(status)
        } else {
            Err(HarnessError::IsolationUnavailable(status.detail))
        }
    }
}

/// Hardened Docker container invocation builder (never mounts Docker socket or host home).
pub struct DockerIsolationBackend;

impl DockerIsolationBackend {
    pub fn build_command_args(spec: &SandboxSpec) -> Result<Vec<String>> {
        let wt = spec.worktree_path.to_string_lossy().to_string();
        if wt.contains("docker.sock") {
            return Err(HarnessError::PolicyDenied(
                "refusing invalid worktree mount".into(),
            ));
        }

        let net_flag = match spec.network {
            NetworkPolicy::None => "none",
            NetworkPolicy::AllowProviderEgressOnly => "bridge",
        };

        let mut argv = vec![
            "run".into(),
            "--rm".into(),
            "--init".into(),
            format!("--network={net_flag}"),
            "--cap-drop=ALL".into(),
            "--security-opt=no-new-privileges".into(),
            "--read-only".into(),
            "--tmpfs".into(),
            "/tmp:rw,noexec,nosuid".into(),
            "-v".into(),
            format!("{wt}:/workspace:rw"),
            "-w".into(),
            "/workspace".into(),
            "-e".into(),
            "HOME=/tmp".into(),
            "-e".into(),
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into(),
            spec.image.clone(),
            spec.program.clone(),
        ];
        argv.extend(spec.args.iter().cloned());
        Ok(argv)
    }

    pub fn verify_mount_boundary(mount_args: &[String]) -> Result<()> {
        for arg in mount_args {
            if arg.contains("docker.sock") || arg.contains("/root/.ssh") || arg.contains("/home/") {
                return Err(HarnessError::PolicyDenied(format!(
                    "forbidden host mount detected: {arg}"
                )));
            }
        }
        Ok(())
    }
}

/// Explicit TEST-FIXTURE-ONLY sandbox marker; NEVER returned by `IsolationProbe::require_verified_backend()`.
#[derive(Debug, Clone)]
pub struct FixtureSandboxBackend {
    worktree_root: std::path::PathBuf,
}

impl FixtureSandboxBackend {
    /// Constructs a test-only fixture sandbox scoped to a temporary worktree directory.
    pub fn new_for_tests_only(worktree_root: &Path) -> Self {
        Self {
            worktree_root: worktree_root.to_path_buf(),
        }
    }

    pub fn status(&self) -> IsolationStatus {
        IsolationStatus {
            kind: IsolationKind::TestFixtureOnly,
            verified: false,
            detail: format!(
                "mock/test-fixture sandbox confined to {}",
                self.worktree_root.display()
            ),
        }
    }
}
