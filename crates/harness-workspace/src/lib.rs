//! Git worktree isolation, scope leases, OS/container probes, and scoped fs/command broker.

pub mod fixture;
pub mod isolation;
pub mod worktree;

pub use fixture::TempGitFixture;
pub use isolation::{
    DockerIsolationBackend, FixtureSandboxBackend, IsolationKind, IsolationProbe, IsolationStatus,
    NetworkPolicy, SandboxSpec,
};
pub use worktree::{
    AcquireWorktreeRequest, WorktreeHandle, WorktreeManager, patterns_overlap,
    resolve_confined_path,
};
