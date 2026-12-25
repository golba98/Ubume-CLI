//! Where the app keeps its own data: caches, plans, chats, attachments and logs live in the
//! platform's app-data folder, never in the user's project.
//!
//! Most functions only name paths. Naming a workspace's data folder may also resume the
//! import of data left under the app's previous name, unless the read-only form is used.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use sha2::{Digest, Sha256};
use ubume_text::js;

use crate::host::Host;
use crate::workspace::legacy_data_migration::import_legacy_data;

fn data_dir(host: &Host, name: &str) -> String {
    let env = &host.env;
    if host.platform.is_windows() {
        let base = env
            .get_trimmed("LOCALAPPDATA")
            .or_else(|| env.get_trimmed("APPDATA"))
            .map_or_else(
                || host.join(&[&host.home, "AppData", "Local"]),
                str::to_string,
            );
        host.join(&[&base, name])
    } else if host.platform.is_macos() {
        host.join(&[&host.home, "Library", "Application Support", name])
    } else {
        let base = env.get_trimmed("XDG_DATA_HOME").map_or_else(
            || host.join(&[&host.home, ".local", "share"]),
            str::to_string,
        );
        host.join(&[&base, &name.to_lowercase()])
    }
}

/// The data folder of the app under its previous name, which is only ever read.
pub fn resolve_legacy_codexa_data_dir(host: &Host) -> String {
    host.env
        .get_trimmed("CODEXA_DATA_DIR")
        .map_or_else(|| data_dir(host, "Codexa"), str::to_string)
}

/// The app's data folder: `UBUME_DATA_DIR` when set, else the platform's usual place.
pub fn resolve_ubume_data_dir(host: &Host) -> String {
    host.env
        .get_trimmed("UBUME_DATA_DIR")
        .map_or_else(|| data_dir(host, "Ubume"), str::to_string)
}

static MIGRATED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Imports data left under the previous app name that is still missing. A failed attempt is
/// tried again on the next call; a finished source and destination pair is remembered for
/// the life of the process.
pub fn maybe_migrate_legacy_data(host: &Host) {
    let ubume_dir = resolve_ubume_data_dir(host);
    let mut sources = vec![(resolve_legacy_codexa_data_dir(host), ubume_dir.clone())];
    // A customized plan folder from before the rename is data to import, not a place to write.
    if let Some(legacy_plans) = host.env.get_trimmed("CODEXA_PLAN_DIR") {
        let plans = host
            .env
            .get_trimmed("UBUME_PLAN_DIR")
            .map_or_else(|| host.join(&[&ubume_dir, "plans"]), str::to_string);
        sources.push((legacy_plans.to_string(), plans));
    }
    let mut migrated = MIGRATED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (source, destination) in sources {
        let pair = ubume_json::stringify(&ubume_json::json!([source, destination]));
        if !migrated.contains(&pair) && import_legacy_data(&source, &destination) {
            migrated.insert(pair);
        }
    }
}

/// Forgets which imports finished, so a test can run another.
pub fn reset_data_migration_for_tests() {
    MIGRATED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

/// A stable 16-character key for a workspace root, used to name its folders. Callers pass
/// the normalized root.
pub fn workspace_storage_key(workspace_root: &str) -> String {
    Sha256::digest(workspace_root.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The data folder of a workspace. Unless `read_only`, missing data from the previous app
/// name is imported first; `read_only` instead points at the previous folder when only that
/// one exists.
pub fn resolve_ubume_workspace_data_dir(
    host: &Host,
    workspace_root: &str,
    read_only: bool,
) -> String {
    if !read_only {
        maybe_migrate_legacy_data(host);
    }
    let current = resolve_ubume_data_dir(host);
    let legacy = resolve_legacy_codexa_data_dir(host);
    let root = if read_only && !Path::new(&current).exists() && Path::new(&legacy).exists() {
        legacy
    } else {
        current
    };
    host.join(&[&root, "workspaces", &workspace_storage_key(workspace_root)])
}

/// The folder holding a workspace's chats. Chats are user data, never files in the project.
pub fn resolve_ubume_chat_workspace_dir(host: &Host, workspace_root: &str) -> String {
    host.join(&[
        &resolve_ubume_data_dir(host),
        "chats",
        &workspace_storage_key(workspace_root),
    ])
}

/// The folder holding a workspace's stored conversations.
pub fn resolve_ubume_conversation_dir(host: &Host, workspace_root: &str) -> String {
    host.join(&[
        &resolve_ubume_chat_workspace_dir(host, workspace_root),
        "conversations",
    ])
}

/// Where conversations were stored before chats had their own folder. Never imports.
pub fn resolve_legacy_conversation_dir(host: &Host, workspace_root: &str) -> String {
    host.join(&[
        &resolve_ubume_workspace_data_dir(host, workspace_root, true),
        "conversations",
    ])
}

static LEADING_APP_DIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\.(?:ubume|codexa)/?").expect("a valid pattern"));
static LEADING_PARENTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\.\.([/\\]|$))+").expect("a valid pattern"));

/// The attachment folder for a configured value: an absolute path is used as it is; a
/// relative one is placed under the workspace's data folder and can never climb out of it.
pub fn resolve_ubume_attachment_dir(
    host: &Host,
    workspace_root: &str,
    configured_dir: &str,
) -> String {
    let flavor = host.flavor();
    if flavor.is_absolute(configured_dir) {
        return configured_dir.to_string();
    }
    let slashed = js::trim(configured_dir).replace('\\', "/");
    let named = LEADING_APP_DIR.replace(&slashed, "");
    let named = if named.is_empty() {
        "attachments"
    } else {
        named.as_ref()
    };
    let normalized = flavor.normalize(named);
    let safe = LEADING_PARENTS.replace(&normalized, "");
    let safe = if safe.is_empty() {
        "attachments"
    } else {
        safe.as_ref()
    };
    host.join(&[
        &resolve_ubume_workspace_data_dir(host, workspace_root, false),
        safe,
    ])
}

/// The shared render diagnostic log.
pub fn resolve_ubume_debug_log_path(host: &Host) -> String {
    host.join(&[&resolve_ubume_data_dir(host), "debug", "render-status.log"])
}
