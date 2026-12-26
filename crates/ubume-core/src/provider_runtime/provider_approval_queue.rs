//! Bridges a native tool's permission requests to the app's shared approval prompt: checks
//! against the workspace boundary, exact-signature keys, and a queue that asks one request
//! at a time, ignores duplicates, and supports withdrawal and disposal.
//!
//! Approvals are never broadened. "Allow for this run" covers only a later request with a
//! byte-identical signature, and is never offered for a path outside the workspace.

use std::collections::{HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use ubume_json::Value;

use crate::cancel::CancelToken;
use crate::host::Host;
use crate::node_error::path_error_message;
use crate::providers::tool_approval::{selected_tool_approval_action, tool_approval_actions};
use crate::providers::types::{
    ProviderEventKind, SharedRunHandlers, ToolApprovalAction, ToolApprovalDecision,
    ToolApprovalRequest, ToolApprovalResult,
};

/// JSON with object keys sorted, so equal inputs give equal approval signatures. Keys sort
/// by UTF-16 code units, as JavaScript's default sort does.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Object(record) => {
            let mut keys: Vec<&String> = record.keys().collect();
            keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
            let entries: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        ubume_json::stringify(&Value::String(key.clone())),
                        canonical_json(&record[key.as_str()])
                    )
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        other => ubume_json::stringify(other),
    }
}

/// How many symbolic links one resolution follows before it gives up.
const MAX_SYMLINK_DEPTH: usize = 40;

/// Resolves symbolic links component by component with `lstat` and `readlink`, dangling links
/// included, so a path that does not exist yet still resolves. A loop, too many links or an
/// unreadable component is an error, and the caller treats it as outside the workspace.
fn realpath_lenient(input_path: &str, host: &Host) -> Result<String, String> {
    let flavor = host.flavor();
    let mut current = flavor.resolve(&host.cwd, &[input_path]);
    for _ in 0..MAX_SYMLINK_DEPTH {
        let root = flavor.parse(&current).root.to_string();
        let segments: Vec<String> = current[root.len()..]
            .split(flavor.sep())
            .filter(|segment| !segment.is_empty())
            .map(str::to_string)
            .collect();
        let mut built = root;
        let mut redirected = false;
        for (index, segment) in segments.iter().enumerate() {
            built = flavor.join(&[&built, segment]);
            let metadata = match std::fs::symlink_metadata(&built) {
                Ok(metadata) => metadata,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    let mut parts: Vec<&str> = vec![&built];
                    parts.extend(segments[index + 1..].iter().map(String::as_str));
                    return Ok(flavor.join(&parts));
                }
                Err(error) => return Err(path_error_message(&error, "lstat", &built)),
            };
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(&built)
                    .map_err(|error| path_error_message(&error, "readlink", &built))?;
                let target = target.to_string_lossy();
                let resolved_target = flavor.resolve(&host.cwd, &[flavor.dirname(&built), &target]);
                let mut parts: Vec<&str> = vec![&resolved_target];
                parts.extend(segments[index + 1..].iter().map(String::as_str));
                current = flavor.join(&parts);
                redirected = true;
                break;
            }
        }
        if !redirected {
            return Ok(built);
        }
    }
    Err(format!("Exceeded symlink depth resolving {input_path}"))
}

/// Whether `path`, relative to the workspace or absolute, resolves outside the workspace,
/// following symbolic links. Any error while resolving counts as outside.
pub fn is_outside_workspace(path: &str, workspace_root: &str, host: &Host) -> bool {
    let flavor = host.flavor();
    let resolve = || -> Result<(String, String), String> {
        let root = realpath_lenient(&flavor.resolve(&host.cwd, &[workspace_root]), host)?;
        let target = realpath_lenient(&flavor.resolve(&host.cwd, &[workspace_root, path]), host)?;
        Ok((root, target))
    };
    let Ok((root, target)) = resolve() else {
        return true;
    };
    let relative = flavor.relative(&host.cwd, &root, &target);
    relative == ".."
        || relative.starts_with("../")
        || relative.starts_with("..\\")
        || flavor.is_absolute(&relative)
}

/// How a path is shown: relative to the workspace when inside it, absolute otherwise.
pub fn display_workspace_path(path: &str, workspace_root: &str, host: &Host) -> String {
    let flavor = host.flavor();
    let absolute = flavor.resolve(&host.cwd, &[workspace_root, path]);
    let relative = flavor.relative(
        &host.cwd,
        &flavor.resolve(&host.cwd, &[workspace_root]),
        &absolute,
    );
    if !relative.is_empty() && !relative.starts_with("..") && !flavor.is_absolute(&relative) {
        relative
    } else {
        absolute
    }
}

crate::string_enum! {
    /// How the provider is answered for one request.
    pub enum ProviderApprovalOutcome {
        Allow = "allow",
        Deny = "deny",
        Unavailable = "unavailable",
    }
}

crate::string_enum! {
    /// What was decided for a request: the user's decision, or `cached` when an earlier
    /// "allow for this run" covered it.
    pub enum ProviderApprovalDecision {
        AllowOnce = "allow-once",
        AllowForRun = "allow-for-run",
        Deny = "deny",
        Cached = "cached",
    }
}

impl From<ToolApprovalDecision> for ProviderApprovalDecision {
    fn from(decision: ToolApprovalDecision) -> ProviderApprovalDecision {
        match decision {
            ToolApprovalDecision::AllowOnce => ProviderApprovalDecision::AllowOnce,
            ToolApprovalDecision::AllowForRun => ProviderApprovalDecision::AllowForRun,
            ToolApprovalDecision::Deny => ProviderApprovalDecision::Deny,
        }
    }
}

/// Turns a native request into the shared prompt; an error answers it `unavailable`.
pub type ToApproval<T> = Box<dyn Fn(&T) -> Result<ToolApprovalRequest, String> + Send + Sync>;
/// Answers the provider. Never called after disposal or for a withdrawn request.
pub type Respond<T> =
    Box<dyn Fn(&T, ProviderApprovalOutcome, Option<&ToolApprovalAction>) + Send + Sync>;
/// Told whether the app is waiting on the user, so quiet-provider notices pause.
pub type OnAwaitingUser = Box<dyn Fn(bool) + Send + Sync>;
/// Told what was decided for each request that reached a decision.
pub type OnDecision = Box<dyn Fn(&ToolApprovalRequest, ProviderApprovalDecision) + Send + Sync>;

/// How a [`ProviderApprovalQueue`] reaches the user and the provider.
pub struct ProviderApprovalQueueOptions<T> {
    /// Where approval prompts go. Without handlers that answer approvals, every request is
    /// answered `unavailable`.
    pub handlers: Option<SharedRunHandlers>,
    pub to_approval: ToApproval<T>,
    pub respond: Respond<T>,
    pub on_awaiting_user: Option<OnAwaitingUser>,
    pub on_decision: Option<OnDecision>,
}

struct State<T> {
    queue: VecDeque<(String, T)>,
    seen: HashSet<String>,
    allowed_for_run: HashSet<String>,
    current: Option<(String, CancelToken)>,
    disposed: bool,
    /// Set while one thread works through the queue, so requests are taken in order.
    pumping: bool,
}

struct Inner<T> {
    options: ProviderApprovalQueueOptions<T>,
    state: Mutex<State<T>>,
}

/// Answers a native tool's permission requests one at a time, keyed by the provider's
/// request id. Duplicate ids are ignored, [`ProviderApprovalQueue::withdraw`] takes back a
/// queued or visible request, and [`ProviderApprovalQueue::dispose`] (the process exited or
/// the run was cancelled) withdraws everything without answering. Clones share one queue.
///
/// The prompt is shown on a thread of its own, so a withdrawn request never waits on a
/// prompt that ignores its withdrawal.
pub struct ProviderApprovalQueue<T> {
    inner: Arc<Inner<T>>,
}

impl<T> Clone for ProviderApprovalQueue<T> {
    fn clone(&self) -> Self {
        ProviderApprovalQueue {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T: Send + 'static> ProviderApprovalQueue<T> {
    /// An empty queue.
    pub fn new(options: ProviderApprovalQueueOptions<T>) -> ProviderApprovalQueue<T> {
        ProviderApprovalQueue {
            inner: Arc::new(Inner {
                options,
                state: Mutex::new(State {
                    queue: VecDeque::new(),
                    seen: HashSet::new(),
                    allowed_for_run: HashSet::new(),
                    current: None,
                    disposed: false,
                    pumping: false,
                }),
            }),
        }
    }

    /// Queues a request; ignored after disposal or when the id was seen before. The item is
    /// owned from here on, so what is shown and what is answered are the same input.
    pub fn enqueue(&self, id: &str, item: T) {
        {
            let mut state = self.inner.state();
            if state.disposed || state.seen.contains(id) {
                return;
            }
            state.seen.insert(id.to_string());
            state.queue.push_back((id.to_string(), item));
        }
        Inner::pump(&self.inner);
    }

    /// Takes back a queued or visible request without answering it.
    pub fn withdraw(&self, id: &str) {
        let token = {
            let mut state = self.inner.state();
            state.queue.retain(|(queued, _)| queued != id);
            state
                .current
                .as_ref()
                .filter(|(current, _)| current == id)
                .map(|(_, token)| token.clone())
        };
        if let Some(token) = token {
            token.cancel();
        }
    }

    /// How many requests are queued or shown.
    pub fn pending(&self) -> usize {
        let state = self.inner.state();
        state.queue.len() + usize::from(state.current.is_some())
    }

    /// Whether the queue was disposed.
    pub fn disposed(&self) -> bool {
        self.inner.state().disposed
    }

    /// Withdraws everything without answering and ignores later requests.
    pub fn dispose(&self) {
        let token = {
            let mut state = self.inner.state();
            if state.disposed {
                return;
            }
            state.disposed = true;
            state.queue.clear();
            state.current.as_ref().map(|(_, token)| token.clone())
        };
        if let Some(token) = token {
            token.cancel();
        }
    }
}

/// What a shown request is waiting for.
struct Shown<T> {
    item: T,
    approval: ToolApprovalRequest,
    withdrawn: CancelToken,
}

impl<T: Send + 'static> Inner<T> {
    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn respond(
        &self,
        item: &T,
        outcome: ProviderApprovalOutcome,
        action: Option<&ToolApprovalAction>,
    ) {
        if !self.state().disposed {
            (self.options.respond)(item, outcome, action);
        }
    }

    fn decide(&self, approval: &ToolApprovalRequest, decision: ProviderApprovalDecision) {
        if let Some(on_decision) = &self.options.on_decision {
            on_decision(approval, decision);
        }
    }

    fn awaiting_user(&self, waiting: bool) {
        if let Some(on_awaiting_user) = &self.options.on_awaiting_user {
            on_awaiting_user(waiting);
        }
    }

    /// Starts working through the queue unless another thread already is.
    fn pump(inner: &Arc<Inner<T>>) {
        {
            let mut state = inner.state();
            if state.pumping {
                return;
            }
            state.pumping = true;
        }
        Inner::pump_loop(inner);
    }

    /// Works through the queue until it is empty, disposed or waiting on the user. The
    /// caller holds the pumping flag.
    fn pump_loop(inner: &Arc<Inner<T>>) {
        loop {
            let (id, item) = {
                let mut state = inner.state();
                let next = if state.current.is_some() || state.disposed {
                    None
                } else {
                    state.queue.pop_front()
                };
                match next {
                    Some(next) => next,
                    None => {
                        state.pumping = false;
                        return;
                    }
                }
            };
            let normalized = match (inner.options.to_approval)(&item) {
                Ok(normalized) => normalized,
                Err(_) => {
                    inner.respond(&item, ProviderApprovalOutcome::Unavailable, None);
                    continue;
                }
            };
            let actions = tool_approval_actions(&normalized);
            let approval = ToolApprovalRequest {
                request_id: Some(uuid::Uuid::new_v4().to_string()),
                actions: Some(actions.clone()),
                ..normalized
            };
            if actions.is_empty() {
                inner.respond(&item, ProviderApprovalOutcome::Unavailable, None);
                continue;
            }
            let run_grant = actions
                .iter()
                .any(|action| action.decision == ToolApprovalDecision::AllowForRun)
                && inner.state().allowed_for_run.contains(&approval.signature);
            if run_grant {
                inner.decide(&approval, ProviderApprovalDecision::Cached);
                inner.respond(&item, ProviderApprovalOutcome::Allow, None);
                continue;
            }
            let handlers = inner
                .options
                .handlers
                .clone()
                .filter(|handlers| handlers.handles(ProviderEventKind::ToolApproval));
            let Some(handlers) = handlers else {
                inner.decide(&approval, ProviderApprovalDecision::Deny);
                inner.respond(&item, ProviderApprovalOutcome::Unavailable, None);
                continue;
            };
            let withdrawn = CancelToken::new();
            {
                let mut state = inner.state();
                state.current = Some((id, withdrawn.clone()));
                state.pumping = false;
            }
            inner.awaiting_user(true);
            let shown = Shown {
                item,
                approval,
                withdrawn,
            };
            let waiting = Arc::clone(inner);
            thread::spawn(move || Inner::await_answer(&waiting, shown, handlers));
            return;
        }
    }

    /// Shows one request and waits for its answer or its withdrawal, then answers the
    /// provider and goes on with the queue.
    fn await_answer(inner: &Arc<Inner<T>>, shown: Shown<T>, handlers: SharedRunHandlers) {
        let (sender, receiver) = mpsc::channel::<Option<ToolApprovalResult>>();
        let on_withdrawn = sender.clone();
        shown.withdrawn.on_cancel(move || {
            let _ = on_withdrawn.send(None);
        });
        let request = shown.approval.clone();
        let withdrawn = shown.withdrawn.clone();
        thread::spawn(move || {
            let answer = catch_unwind(AssertUnwindSafe(|| {
                handlers.tool_approval(request, &withdrawn)
            }))
            // A prompt that fails denies.
            .unwrap_or(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
            let _ = sender.send(Some(answer));
        });
        let answer = receiver.recv().ok().flatten();
        {
            let mut state = inner.state();
            state.current = None;
            state.pumping = true;
        }
        inner.awaiting_user(false);
        if !shown.withdrawn.is_cancelled() {
            let result = answer.unwrap_or(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
            let action = selected_tool_approval_action(&shown.approval, &result);
            let decision = action
                .as_ref()
                .map_or(ToolApprovalDecision::Deny, |action| action.decision);
            inner.decide(&shown.approval, decision.into());
            if decision == ToolApprovalDecision::AllowForRun
                && shown.approval.allow_for_run != Some(false)
            {
                inner
                    .state()
                    .allowed_for_run
                    .insert(shown.approval.signature.clone());
            }
            let outcome = if decision == ToolApprovalDecision::Deny {
                ProviderApprovalOutcome::Deny
            } else {
                ProviderApprovalOutcome::Allow
            };
            inner.respond(&shown.item, outcome, action.as_ref());
        }
        Inner::pump_loop(inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_keys_by_utf16_units() {
        let value =
            ubume_json::json!({"b": [1, {"z": null, "a": "x"}], "a": true, "\u{FF5E}": 1, "😀": 2});
        assert_eq!(
            canonical_json(&value),
            r#"{"a":true,"b":[1,{"a":"x","z":null}],"😀":2,"～":1}"#
        );
    }

    #[test]
    fn workspace_paths_are_shown_relative_inside_and_absolute_outside() {
        let host = Host::new(
            crate::env::Platform::Linux,
            crate::env::Env::new(crate::env::Platform::Linux),
            "/home/me",
            "/work",
        );
        assert_eq!(display_workspace_path("src/a.rs", "/ws", &host), "src/a.rs");
        assert_eq!(display_workspace_path("../b", "/ws", &host), "/b");
        assert_eq!(display_workspace_path(".", "/ws", &host), "/ws");
        assert_eq!(display_workspace_path("/ws/x", "/ws", &host), "x");
    }

    #[cfg(unix)]
    fn real_host(cwd: &str) -> Host {
        Host::new(
            crate::env::Platform::Linux,
            crate::env::Env::new(crate::env::Platform::Linux),
            "/home/me",
            cwd,
        )
    }

    #[cfg(unix)]
    #[test]
    fn is_outside_workspace_catches_dangling_symlinks_and_symlink_loops_fail_closed() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let workspace = root.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let outside_target = root.join("outside").join("secret.txt");
        symlink(&outside_target, workspace.join("dangling.txt")).unwrap();
        symlink(root.join("outside"), workspace.join("dangling-dir")).unwrap();
        symlink(workspace.join("loop-b"), workspace.join("loop-a")).unwrap();
        symlink(workspace.join("loop-a"), workspace.join("loop-b")).unwrap();
        // A link to the parent folder, and a link back to the workspace itself.
        symlink(root, workspace.join("up")).unwrap();
        symlink(&workspace, workspace.join("self")).unwrap();
        let ws = workspace.to_str().unwrap();
        let host = real_host(ws);
        assert!(is_outside_workspace("dangling.txt", ws, &host));
        assert!(is_outside_workspace("dangling-dir/nested.txt", ws, &host));
        assert!(is_outside_workspace("loop-a", ws, &host));
        assert!(is_outside_workspace("up/x", ws, &host));
        assert!(!is_outside_workspace("inside/new.txt", ws, &host));
        assert!(!is_outside_workspace("self/inside/new.txt", ws, &host));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_swapped_for_a_folder_is_followed_at_each_check() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let workspace = root.join("ws");
        std::fs::create_dir_all(workspace.join("nested")).unwrap();
        let ws = workspace.to_str().unwrap();
        let host = real_host(ws);
        assert!(!is_outside_workspace("nested/two.txt", ws, &host));
        std::fs::remove_dir(workspace.join("nested")).unwrap();
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        symlink(root.join("elsewhere"), workspace.join("nested")).unwrap();
        assert!(is_outside_workspace("nested/two.txt", ws, &host));
    }

    #[cfg(unix)]
    #[test]
    fn a_workspace_reached_through_a_symlinked_ancestor_still_counts_as_inside() {
        use std::os::unix::fs::symlink;
        // The same shape as macOS, where the temporary folder lives under `/var` -> `/private/var`.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir_all(root.join("real").join("ws")).unwrap();
        symlink(root.join("real"), root.join("alias")).unwrap();
        let via_alias = root.join("alias").join("ws");
        let ws = via_alias.to_str().unwrap();
        let host = real_host(ws);
        assert!(!is_outside_workspace("a/b.txt", ws, &host));
        let canonical = root.join("real").join("ws").join("a.txt");
        assert!(!is_outside_workspace(
            canonical.to_str().unwrap(),
            ws,
            &host
        ));
    }

    #[cfg(unix)]
    #[test]
    fn too_many_chained_links_count_as_outside() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(workspace.join("real")).unwrap();
        symlink(workspace.join("real"), workspace.join("l0")).unwrap();
        for index in 1..=45 {
            symlink(
                workspace.join(format!("l{}", index - 1)),
                workspace.join(format!("l{index}")),
            )
            .unwrap();
        }
        let ws = workspace.to_str().unwrap();
        let host = real_host(ws);
        assert!(!is_outside_workspace("l5/x", ws, &host));
        assert!(is_outside_workspace("l45/x", ws, &host));
    }
}
