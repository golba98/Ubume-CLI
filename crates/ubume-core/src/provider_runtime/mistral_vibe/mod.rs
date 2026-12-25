//! Mistral Vibe: discovers its configuration and models, resolves and launches the CLI, finds
//! its native sessions, and adapts its output into the shared run contract.

mod models;
mod run;
mod runtime;
mod sessions;
mod stream;

pub use models::{
    VIBE_DEFAULT_MODEL_LABEL, VibeConfigModelEntry, VibeConfiguredModels, VibeEffectiveModels,
    VibeModelDetection, VibeModelSource, detect_vibe_active_model, discover_mistral_vibe_models,
    list_vibe_configured_models, merge_mistral_vibe_models, parse_vibe_effective_models,
    parse_vibe_model_entries,
};
pub use run::{
    FindVibeSessionFn, MistralVibeDeps, ResolveVibeFn, VIBE_PLAN_TODO_INSTRUCTION,
    VIBE_READ_ONLY_TOOLS, VIBE_READ_ONLY_UNSUPPORTED_MESSAGE, VibeAgent, VibeProcess, VibeRunner,
    build_vibe_agent_args, build_vibe_spawn_env, compose_vibe_plan, is_vibe_auth_failure,
    is_vibe_read_only_turn, run_mistral_vibe, vibe_agent_for,
};
pub use runtime::{
    MISTRAL_VIBE_AUTH_MESSAGE, MISTRAL_VIBE_MISSING_MESSAGE, MistralVibeRuntime, ResolveVibeRef,
    launch_mistral_vibe_cli, validate_mistral_vibe_route,
};
pub use sessions::{FindVibeSessionOptions, extract_vibe_text, find_latest_vibe_session};
pub use stream::{VibeStreamOptions, VibeStreamParser};
