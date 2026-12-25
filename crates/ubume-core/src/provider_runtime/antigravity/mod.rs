//! The Google runtime, backed by the Antigravity CLI (`agy`). It keeps the tool's native
//! model selectors and reasoning metadata, checks that the configured executable is `agy`,
//! adapts its streamed output and owns cancellation of every process it starts.

mod models;
mod run;
mod runtime;

pub use models::{
    ANTIGRAVITY_DEFAULT_MODEL_ID, ANTIGRAVITY_DEFAULT_REASONING, AgyPermissionMode,
    GOOGLE_DEFAULT_MODEL_ID, MigratedModelId, agy_effort_metadata, agy_permission_mode,
    antigravity_model_label, apply_agy_effort_metadata, get_agy_model_selector,
    migrate_antigravity_legacy_model_id, parse_agy_models_output,
};
pub use run::{
    AgyLauncher, AgyProcess, AgyRunOptions, agy_process_launcher, run_antigravity_with_runner,
};
pub use runtime::{
    ANTIGRAVITY_ROUTE_SETUP_MESSAGE, ANTIGRAVITY_VALIDATION_TIMEOUT_MS, AgyProbeOptions,
    AntigravityRuntime, DiscoverAgyOptions, ValidateAgyOptions, resolve_agy_reasoning_capability,
};
