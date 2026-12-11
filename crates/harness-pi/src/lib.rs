//! Pinned Pi 0.85.1 RPC transport, child supervisor, warm session pool, and role session factory.

pub mod factory;
pub mod pool;
pub mod protocol;
pub mod rpc;
pub mod runtime_hooks;

pub use factory::{
    BridgeToolDescriptor, GatewayHttpServer, GuardedSessionMaterialization, ReportedInventory,
    ReportedToolInfo, RoleSessionFactory, RuntimeGatewayHooks, WorkflowGatewayHooks,
};
pub use pool::{PoolMetrics, WarmSessionKey, WarmSessionPool};
pub use protocol::{
    RUNTIME_PROTOCOL_VERSION, RpcUiRequest, RpcUiResponse, RuntimeErrorKind, RuntimeEventEnvelope,
    RuntimeEventKind, RuntimeEventNormalizer, RuntimePhase, RuntimeSessionMetadata,
    validate_resume_compatibility,
};
pub use rpc::{
    DEFAULT_MAX_LINE_BYTES, PINNED_PI_VERSION, PiLaunchConfig, PiRpcClient, PiStreamEvent,
    RpcResponse, SettledTurnOutput,
};
pub use runtime_hooks::{
    LiveRuntimeHooks, ToolActivationRecord, ToolUsageTelemetry, catalog_from_mcp_registry,
};
