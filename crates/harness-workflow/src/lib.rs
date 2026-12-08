//! PM intake/generation, DAG scheduler, specialist execution, QA verification, and recovery.

pub mod intake;
pub mod pm;

pub use intake::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, IntakeFileDisposition, IntakeFileRecord, IntakeInventoryPreview,
    IntakeSourceKind, init_to_create_workspace, inspect_to_create, planned_pm_output_filenames,
};
pub use pm::{
    DeterministicFixturePmGenerator, GeneratedManifest, PmDraftGenerator, PmDraftPayload,
    RenderedPlanArtifacts, generate_validated_pm_payload, parse_and_validate_pm_payload,
    render_pm_artifacts,
};
