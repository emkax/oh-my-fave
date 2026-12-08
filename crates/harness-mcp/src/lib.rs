//! MCP registry, schema validation, and authenticated per-session policy gateway.

pub mod connectors;
pub mod gateway;
pub mod mock;
pub mod registry;

pub use connectors::{
    ConnectorTransport, DocUpdatePreview, DocUpdateResult, DocumentDesignConnector,
    FetchedExternalResource, MockConnectorTransport, compute_preview_digest,
};

pub use gateway::{
    BatchToolCall, GatewayCallResult, McpBackend, McpGateway, TrustedSessionIdentity,
};
pub use mock::{MockMcpServer, MockMcpTool};
pub use registry::{
    McpRegistry, McpServerConfig, McpToolConfig, McpTransport, RegisteredServer, RegisteredTool,
    RiskLevel, canonical_schema_hash, validate_egress_url,
};
