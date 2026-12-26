//! Port of `src/app/conversation/useStartupNotices.ts`: the notices shown once after startup.
//! A provider migration notice from the workspace configuration, and the result of loading
//! project instructions (`AGENTS.md` and friends).

use ubume_core::perf::{Channel, trace};
use ubume_core::provider_launcher::registry::find_provider;
use ubume_core::session::event_ids::create_provider_migration_notice_event;
use ubume_core::workspace::project_instructions::ProjectInstructionsLoadResult;
use ubume_json::{Object, Value};

use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

/// What the migration notice effect depends on: the provider list and the saved configuration
/// it is worked out from.
type NoticeKey = (String, u64, u64);

/// What only this module remembers: what its effects last ran for.
#[derive(Default)]
pub struct StartupNoticesHook {
    migration: Effect<NoticeKey>,
    instructions: Effect<()>,
}

impl StartupNoticesHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, _cx: &mut Cx<App>) {
    let key = (
        app.derived.runtime().model.clone(),
        app.state.provider_workspace_config.version(),
        app.state.registry_nonce.version(),
    );
    if app.hooks.startup_notices.migration.due(key) {
        show_migration_notice(app);
    }
    if app.hooks.startup_notices.instructions.due(()) {
        report_project_instructions(app);
    }
}

/// Usually already seeded into the first frame; this covers a migration detected after
/// startup.
fn show_migration_notice(app: &mut App) {
    let Some(notice) = app
        .state
        .provider_workspace_config
        .get()
        .migration_notice
        .clone()
    else {
        return;
    };
    if app.state.provider_migration_notice_shown {
        return;
    }
    let label = find_provider(&app.derived.providers, notice.reverted_provider_id)
        .map_or("OpenAI", |provider| provider.display_name.as_str());
    let event = create_provider_migration_notice_event(
        Some(&notice),
        Some(label),
        &app.services.ids,
        &*app.services.clock,
    );
    let Some(event) = event else {
        return;
    };
    app.state.provider_migration_notice_shown = true;
    app.append_static_event(event);
}

fn report_project_instructions(app: &mut App) {
    match &app.services.project_instructions {
        ProjectInstructionsLoadResult::Loaded { instructions } => {
            trace(Channel::Input, "project_instructions_loaded", || {
                let mut fields = Object::new();
                fields.insert("path".into(), Value::from(instructions.path.as_str()));
                fields.insert("content".into(), Value::from(instructions.content.as_str()));
                fields
            });
        }
        ProjectInstructionsLoadResult::Error { path, message } => {
            let content = format!("Could not read {path}: {message}");
            app.append_event(Notice::Error, "Project instructions", &content);
        }
        ProjectInstructionsLoadResult::Missing => {}
    }
}
