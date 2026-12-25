//! Makes the folder a workspace's local sessions are kept in and names the session scratch
//! folder, which is only named, and created once a tool actually targets it. The harness's
//! profile, which the TypeScript app writes into the same folder, is not needed here.

use std::fs;
use std::path::Path;

use ubume_json::Value;

use super::config::{HARNESS_VERSION, resolve_harness_sandbox_mode};
use crate::clock::Clock;
use crate::config::atomic_file::create_private_dir_all;
use crate::config::runtime_types::ResolvedSandboxMode;
use crate::host::Host;
use crate::node_error::path_error_message;
use crate::perf::{Channel, trace};
use crate::provider_runtime::types::ProviderChatRequest;
use crate::workspace::app_data::{
    resolve_legacy_codexa_data_dir, resolve_ubume_chat_workspace_dir,
    resolve_ubume_workspace_data_dir, workspace_storage_key,
};
use crate::workspace::scratch_dir::{describe_session_scratch_dir, prune_stale_scratch_dirs};

/// The scratch note for a writable session: names the folder without creating it, and on a
/// fresh session prunes stale folders of other sessions. `None` for read-only sessions, or
/// when the folder cannot be named (which is only traced).
pub fn prepare_session_scratch(
    request: &ProviderChatRequest,
    session_id: &str,
    resumed: bool,
    host: &Host,
    clock: &dyn Clock,
) -> Option<String> {
    if resolve_harness_sandbox_mode(request) == ResolvedSandboxMode::ReadOnly {
        return None;
    }
    let flavor = host.flavor();
    match describe_session_scratch_dir(&request.workspace_root, session_id, flavor) {
        Ok(scratch) => {
            if !resumed {
                prune_stale_scratch_dirs(
                    &request.workspace_root,
                    Some(session_id),
                    None,
                    clock.now_ms(),
                    flavor,
                );
            }
            Some(format!(
                "Scratch directory for this session: {}/ (put every temporary test, debug, or probe file there, not in the project).",
                scratch.relative_path
            ))
        }
        Err(error) => {
            trace(Channel::LocalStream, "harness.scratch.unavailable", || {
                let mut fields = ubume_json::Object::new();
                fields.insert("sessionId".into(), Value::from(session_id));
                fields.insert("error".into(), Value::from(error.as_str()));
                fields
            });
            None
        }
    }
}

/// Copies the folder `from` to `to`, which must not exist yet, with everything in it.
fn copy_tree(from: &str, to: &str, host: &Host) -> Result<(), String> {
    let flavor = host.flavor();
    let metadata =
        fs::symlink_metadata(from).map_err(|error| path_error_message(&error, "lstat", from))?;
    if metadata.is_dir() {
        if fs::symlink_metadata(to).is_ok() {
            return Err(format!("EEXIST: file already exists, mkdir '{to}'"));
        }
        fs::create_dir(to).map_err(|error| path_error_message(&error, "mkdir", to))?;
        let entries =
            fs::read_dir(from).map_err(|error| path_error_message(&error, "opendir", from))?;
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            copy_tree(
                &flavor.join(&[from, &name]),
                &flavor.join(&[to, &name]),
                host,
            )?;
        }
        return Ok(());
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(format!(
            "EEXIST: file already exists, copyfile '{from}' -> '{to}'"
        ));
    }
    fs::copy(from, to).map_err(|error| path_error_message(&error, "copyfile", from))?;
    Ok(())
}

/// The harness home of a workspace: `local-harness/v-<version>` in its chat folder.
pub fn harness_home(workspace_root: &str, host: &Host) -> String {
    host.join(&[
        &resolve_ubume_chat_workspace_dir(host, workspace_root),
        "local-harness",
        &format!("v-{HARNESS_VERSION}"),
    ])
}

/// Creates (or reuses) the harness home Ubume owns for `workspace_root`. A home left under an
/// earlier data folder is copied over first. Returns the home.
pub fn ensure_harness_home(workspace_root: &str, host: &Host) -> Result<String, String> {
    let home = harness_home(workspace_root, host);
    let version_dir = format!("v-{HARNESS_VERSION}");
    let legacy = [
        resolve_ubume_workspace_data_dir(host, workspace_root, true),
        host.join(&[
            &resolve_legacy_codexa_data_dir(host),
            "workspaces",
            &workspace_storage_key(workspace_root),
        ]),
    ]
    .into_iter()
    .map(|root| host.join(&[&root, "local-harness", &version_dir]))
    .find(|candidate| Path::new(candidate).exists());
    if !Path::new(&home).exists()
        && let Some(legacy) = legacy
    {
        let temporary = format!("{home}.migration-{}", uuid::Uuid::new_v4());
        let parent = host.flavor().dirname(&home).to_string();
        create_private_dir_all(Path::new(&parent))
            .map_err(|error| path_error_message(&error, "mkdir", &parent))?;
        let copied = copy_tree(&legacy, &temporary, host).and_then(|()| {
            fs::rename(&temporary, &home)
                .map_err(|error| path_error_message(&error, "rename", &temporary))
        });
        let _ = fs::remove_dir_all(&temporary);
        copied?;
    }
    create_private_dir_all(Path::new(&home))
        .map_err(|error| path_error_message(&error, "mkdir", &home))?;
    Ok(home)
}
