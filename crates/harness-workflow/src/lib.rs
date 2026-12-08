//! PM intake/generation, DAG scheduler, specialist execution, QA verification, and recovery.

pub mod intake;

pub use intake::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, IntakeFileDisposition, IntakeFileRecord, IntakeInventoryPreview,
    IntakeSourceKind, init_to_create_workspace, inspect_to_create, planned_pm_output_filenames,
};
