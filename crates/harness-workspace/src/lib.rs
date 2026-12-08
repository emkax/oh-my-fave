//! Git worktree isolation, scope leases, OS/container probes, and scoped fs/command broker.

pub mod broker;
pub mod fixture;
pub mod isolation;
pub mod platform_isolation;
pub mod worktree;

pub use broker::{
    CommandBroker, CommandOutput, CommandProfile, ExecutionBoundary, FsBroker, SessionIdentity,
};
pub use fixture::TempGitFixture;
pub use isolation::{
    DockerIsolationBackend, FixtureSandboxBackend, IsolationKind, IsolationProbe, IsolationStatus,
    NetworkPolicy, SandboxSpec,
};
pub use platform_isolation::{
    HardenedCommandSpec, MacOsSeatbeltBackend, WindowsNativeHardenedBackend,
};
pub use worktree::{
    AcquireWorktreeRequest, WorktreeHandle, WorktreeManager, patterns_overlap,
    resolve_confined_path,
};
