//! PM intake/generation, DAG scheduler, specialist execution, QA verification, and recovery.

pub mod completion;
pub mod documents;
pub mod god_mode;
pub mod intake;
pub mod integration;
pub mod native;
pub mod plan;
pub mod pm;
pub mod recovery;
pub mod report;
pub mod scheduler;
pub mod specialists;
pub mod templates;
pub mod verification;

pub use completion::{
    CompletionEvalInput, CompletionGate, CompletionProposal, CompletionVerdict, GateRepairTracker,
    StructuredRoleHandoff,
};
pub use documents::{
    ParsedDocument, ParsedPdf, ParsedSheet, ParsedSpreadsheet, build_minimal_pdf_bytes,
    parse_docx_bytes, parse_pdf_bytes, parse_xlsx_bytes, write_docx_bytes, write_xlsx_bytes,
};
pub use god_mode::{GodModeCoordinator, GodModeDecision, GodModeProposal};
pub use intake::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, IntakeFileDisposition, IntakeFileRecord, IntakeInventoryPreview,
    IntakeSourceKind, init_to_create_workspace, inspect_to_create, planned_pm_output_filenames,
};
pub use integration::{
    DraftPrPreview, DraftPrTarget, IntegrationCoordinator, IntegrationOutcome, IntegrationRequest,
    ReviewPackage,
};
pub use native::{
    CONTROL_SLASH_COMMANDS, MutationClass, NativeWorkflowEngine, PI_BUILTIN_COMMANDS,
    ResolvedWorkflowEntry, ReviewFinding, StageCondition, StageExecutionRecord, StageKind,
    StageOperation, StageStatus, WORKFLOW_SCHEMA_VERSION, WorkflowCatalog, WorkflowDefinition,
    WorkflowEvent, WorkflowOutcomeVerdict, WorkflowPriority, WorkflowRunRecord, WorkflowRunState,
    WorkflowStageSpec, capture_workspace_fingerprint, scan_workspace_review_findings,
    validate_workflow_args,
};
pub use plan::{
    ValidatedPlanGraph, approve_plan_revision, ensure_plan_executable,
    invalidate_on_plan_revision_change, store_validated_draft_plan, validate_plan_graph,
};
pub use pm::{
    DeterministicFixturePmGenerator, GeneratedManifest, PmDraftGenerator, PmDraftPayload,
    RenderedPlanArtifacts, generate_validated_pm_payload, parse_and_validate_pm_payload,
    render_pm_artifacts,
};
pub use recovery::{
    CrashRecoveryReport, MAX_REPAIR_ATTEMPTS, RepairDecision, RepairLoopTracker,
    reconcile_after_crash, validate_resume_approval,
};
pub use report::{
    CompletionLabel, ExecutionMode, GateEvidenceSummary, PolicySummary, RunReport, RunReportParams,
    TraceabilityEntry,
};
pub use scheduler::{DEFAULT_MAX_CONCURRENCY, DagScheduler, ReadyBatch};
pub use specialists::{
    BackendRunner, FrontendEvidence, FrontendRunner, RoleAgentExecutor, ScreenshotEvidenceClaim,
    SpecialistContext, SpecialistProposal, SpecialistRunOutcome, SpecialistToolkit,
    UiStateChecklist,
};
pub use templates::{
    MAX_TEMPLATE_CONCURRENCY, TemplateRegistry, TemplateStage, WorkflowTemplate,
    instantiate_plan_from_template,
};
pub use verification::{
    AcceptanceVerificationRecord, GateVerdict, TestingRunner, TrustedVerificationConfig,
    TrustedVerificationRunner, verify_folder_structure_gate,
};
