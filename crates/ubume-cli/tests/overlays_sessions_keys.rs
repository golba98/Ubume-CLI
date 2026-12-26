//! What the keys of the saved-session overlays do in the application: the screen they lead to,
//! the notices, and which conversation is held afterwards.

#![cfg(unix)]

mod app_overlays;
mod app_support;
mod overlays_sessions;

use app_overlays::{Step, call, notices, run_script};
use overlays_sessions::{keyed, keys_host, opening, send, settle, shows};
use ubume_core::session::types::Screen;

const DOWN: &str = "\x1b[B";
const ENTER: &str = "\r";
const ESCAPE: &str = "\x1b";

fn run(keys: &[&str]) -> app_overlays::Ran {
    let (_sandbox, host) = keys_host();
    run_script(&host, 100, 30, keyed(keys))
}

#[test]
fn the_picker_lists_the_chats_of_the_folder_and_the_sessions_of_the_other_tools() {
    let ran = run(&[]);
    assert_eq!(ran.screen, Screen::ResumePicker);
    assert!(ran.pictures.is_empty());
    let ran = run(&["x"]);
    let picture = &ran.pictures[0];
    for title in [
        "Fix the failing parser test",
        "Explain the render pipeline",
        "Rename the helper to buildRow",
        "Add a settings page",
    ] {
        assert!(
            shows(picture, title),
            "{title}\n{}",
            picture.text().join("\n")
        );
    }
    assert!(shows(picture, "This folder"));
}

#[test]
fn escape_closes_the_picker() {
    let ran = run(&[ESCAPE]);
    assert_eq!(ran.screen, Screen::Main);
}

#[test]
fn enter_on_a_chat_of_this_folder_resumes_it() {
    let ran = run(&[ENTER]);
    assert_eq!(ran.screen, Screen::Main);
    let active = ran
        .app
        .state
        .active_conversation
        .as_ref()
        .map(|conversation| conversation.metadata.id.clone());
    assert!(
        matches!(active.as_deref(), Some("chat_a" | "chat_b")),
        "{active:?} {:?}",
        notices(&ran.app)
    );
}

#[test]
fn the_picker_remembers_where_it_was_when_it_opens_again() {
    let ran = run(&[DOWN, DOWN, ESCAPE]);
    let position = ran
        .app
        .state
        .resume_picker_position
        .clone()
        .expect("the position was reported");
    assert!(position.selected_id.is_some());
    let (_sandbox, host) = keys_host();
    let mut script = keyed(&[DOWN, ESCAPE]);
    script.push(call(|app, _| app.state.screen.set(Screen::ResumePicker)));
    script.extend(settle());
    script.push(Step::Snap);
    let again = run_script(&host, 100, 30, script);
    let last = again.pictures.last().expect("a picture");
    let marked: Vec<_> = last
        .text()
        .into_iter()
        .filter(|row| row.contains("│ > "))
        .collect();
    assert_eq!(marked.len(), 1, "{marked:?}");
    assert!(
        marked[0].contains("Rename the helper to buildRow"),
        "{marked:?}"
    );
}

#[test]
fn enter_on_a_session_of_another_tool_opens_it_for_reading() {
    // `a` shows every project: the Claude Code session of /work/app is among them.
    let mut keys = vec!["a", "/"];
    let search: Vec<String> = overlays_sessions::typed("failing build");
    keys.extend(search.iter().map(String::as_str));
    keys.extend([ENTER, ENTER]);
    let ran = run(&keys);
    assert_eq!(ran.screen, Screen::ExternalSessionViewer);
    let picture = ran.pictures.last().expect("a picture");
    assert!(
        shows(picture, "Fix the failing build"),
        "{}",
        picture.text().join("\n")
    );
    assert!(
        shows(picture, "Added the semicolon"),
        "{}",
        picture.text().join("\n")
    );
    assert_eq!(
        ran.app
            .state
            .external_viewer_session
            .get()
            .as_ref()
            .map(|session| session.id.clone())
            .as_deref(),
        Some("claude-2")
    );
}

#[test]
fn enter_on_a_chat_whose_folder_is_gone_opens_it_for_reading() {
    let mut keys = vec!["a", "/"];
    let search = overlays_sessions::typed("config loader");
    keys.extend(search.iter().map(String::as_str));
    keys.extend([ENTER, ENTER]);
    let ran = run(&keys);
    assert_eq!(ran.screen, Screen::SavedSessionViewer);
    let picture = ran.pictures.last().expect("a picture");
    assert!(
        shows(picture, "Move the config loader"),
        "{}",
        picture.text().join("\n")
    );
    assert!(shows(picture, "Split the config loader in two."));
    assert!(shows(picture, "Original workspace: /ubume-gone/project."));
}

#[test]
fn a_picker_that_is_restoring_a_session_only_listens_to_escape() {
    let (_sandbox, host) = keys_host();
    let mut script = opening();
    script.push(call(|app, _| app.state.resume_loading.set(true)));
    script.extend(settle());
    script.push(send(ENTER));
    script.extend(settle());
    script.push(Step::Snap);
    script.push(send(ESCAPE));
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::Main);
    assert!(
        shows(&ran.pictures[0], "Restoring"),
        "{}",
        ran.pictures[0].text().join("\n")
    );
}

/// The keys that open the viewer of the Claude Code session of this folder.
fn open_claude_here() -> Vec<String> {
    let mut keys = vec!["/".to_string()];
    keys.extend(overlays_sessions::typed("buildRow"));
    keys.extend([ENTER.to_string(), ENTER.to_string()]);
    keys
}

/// The keys that open the viewer of the chat saved in a folder that is gone.
fn open_saved_chat() -> Vec<String> {
    let mut keys = vec!["a".to_string(), "/".to_string()];
    keys.extend(overlays_sessions::typed("config loader"));
    keys.extend([ENTER.to_string(), ENTER.to_string()]);
    keys
}

fn run_owned(keys: &[String]) -> app_overlays::Ran {
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    run(&keys)
}

fn then(mut keys: Vec<String>, more: &[&str]) -> Vec<String> {
    keys.extend(more.iter().map(|key| key.to_string()));
    keys
}

#[test]
fn escape_in_a_viewer_goes_back_to_the_picker_and_forgets_the_session() {
    let ran = run_owned(&then(open_claude_here(), &[ESCAPE]));
    assert_eq!(ran.screen, Screen::ResumePicker);
    assert!(ran.app.state.external_viewer_session.get().is_none());
    let ran = run_owned(&then(open_saved_chat(), &[ESCAPE]));
    assert_eq!(ran.screen, Screen::ResumePicker);
    assert!(ran.app.state.saved_viewer_session.get().is_none());
}

#[test]
fn c_in_the_viewer_of_another_tools_session_continues_it_here() {
    let ran = run_owned(&then(open_claude_here(), &["c"]));
    assert_eq!(ran.screen, Screen::Main, "{:?}", notices(&ran.app));
    let imported = ran
        .app
        .state
        .active_conversation
        .as_ref()
        .and_then(|conversation| conversation.metadata.imported_from.clone());
    assert_eq!(
        imported.map(|from| (from.source, from.session_id)),
        Some(("claude".to_string(), "claude-1".to_string())),
        "{:?}",
        notices(&ran.app)
    );
}

#[test]
fn o_in_the_viewer_leaves_the_viewer_and_reports_a_tool_that_is_missing() {
    let ran = run_owned(&then(open_claude_here(), &["o"]));
    assert_eq!(ran.screen, Screen::Main);
    assert!(ran.app.state.external_viewer_session.get().is_none());
    let said = notices(&ran.app);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].0.starts_with("Claude"), "{said:?}");
}

#[test]
fn c_in_the_saved_viewer_asks_where_the_folder_is() {
    let ran = run_owned(&then(open_saved_chat(), &["c"]));
    assert_eq!(ran.screen, Screen::ResumeWorkspace);
    let picture = ran.pictures.last().expect("a picture");
    let shown = picture.text().join("\n");
    assert!(shows(picture, "Locate Workspace"), "{shown}");
    assert!(shows(picture, "/ubume-gone/project"), "{shown}");
    assert!(shows(picture, "Esc back · Enter locate"), "{shown}");
}

#[test]
fn a_folder_that_is_not_there_is_reported_in_the_prompt() {
    let mut keys = then(open_saved_chat(), &["c"]);
    keys.extend(overlays_sessions::typed("/ubume-nowhere/x"));
    keys.push(ENTER.to_string());
    let ran = run_owned(&keys);
    assert_eq!(ran.screen, Screen::ResumeWorkspace);
    let picture = ran.pictures.last().expect("a picture");
    assert!(
        shows(
            picture,
            "ENOENT: no such file or directory, lstat '/ubume-nowhere/x'"
        ),
        "{}",
        picture.text().join("\n")
    );
    // The words typed stay where they are.
    assert!(shows(picture, "/ubume-nowhere/x"));
}

#[test]
fn naming_a_folder_asks_for_the_word_and_starts_the_prompt_over() {
    let (_sandbox, host) = keys_host();
    let folder = host.cwd.clone();
    let mut keys = then(open_saved_chat(), &["c"]);
    keys.extend(overlays_sessions::typed(&folder));
    keys.push(ENTER.to_string());
    let mut script = opening();
    for key in &keys {
        script.push(send(key));
        script.extend(settle());
    }
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::ResumeWorkspace);
    assert_eq!(
        ran.app.state.relocation_target.get().as_deref(),
        Some(folder.as_str())
    );
    let picture = &ran.pictures[0];
    let shown = picture.text().join("\n");
    assert!(shows(picture, "Confirm Workspace"), "{shown}");
    assert!(shows(picture, "Relocation"), "{shown}");
    assert!(shows(picture, "Type RELOCATE to confirm."), "{shown}");
    // The placeholder shows only while the input is empty: the path typed before is gone.
    assert!(shows(picture, "Confirm: RELOCATE"), "{shown}");
}

#[test]
fn another_word_is_refused_and_escape_returns_to_the_viewer() {
    let (_sandbox, host) = keys_host();
    let folder = host.cwd.clone();
    let mut keys = then(open_saved_chat(), &["c"]);
    keys.extend(overlays_sessions::typed(&folder));
    keys.push(ENTER.to_string());
    keys.extend(overlays_sessions::typed("nope"));
    keys.push(ENTER.to_string());
    let mut script = opening();
    for key in &keys {
        script.push(send(key));
        script.extend(settle());
    }
    script.push(Step::Snap);
    script.push(send(ESCAPE));
    let ran = run_script(&host, 100, 30, script);
    let picture = &ran.pictures[0];
    assert!(
        shows(picture, "Type RELOCATE to confirm, or Escape to cancel."),
        "{}",
        picture.text().join("\n")
    );
    assert_eq!(ran.screen, Screen::SavedSessionViewer);
    assert!(ran.app.state.relocation_target.get().is_none());
    assert!(ran.app.state.relocation_error.get().is_none());
}

#[test]
fn the_word_copies_the_chat_to_the_folder_and_resumes_the_copy() {
    let (_sandbox, host) = keys_host();
    let folder = host.cwd.clone();
    let mut keys = then(open_saved_chat(), &["c"]);
    keys.extend(overlays_sessions::typed(&folder));
    keys.push(ENTER.to_string());
    keys.extend(overlays_sessions::typed("RELOCATE"));
    keys.push(ENTER.to_string());
    let mut script = opening();
    for key in &keys {
        script.push(send(key));
        script.extend(settle());
    }
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::Main, "{:?}", notices(&ran.app));
    let active = ran
        .app
        .state
        .active_conversation
        .as_ref()
        .expect("a conversation");
    assert_eq!(active.metadata.title, "Move the config loader");
    assert_ne!(active.metadata.id, "chat_c");
}

#[test]
fn the_prompt_of_a_saved_chat_that_is_gone_shows_nothing() {
    let (_sandbox, host) = keys_host();
    let script = vec![
        call(|app, _| app.state.screen.set(Screen::ResumeWorkspace)),
        Step::Snap,
    ];
    let ran = run_script(&host, 100, 30, script);
    assert!(
        !shows(&ran.pictures[0], "Locate Workspace"),
        "{}",
        ran.pictures[0].text().join("\n")
    );
    assert!(ubume_cli::app::overlays::overlay_panels::mounted(&ran.app).is_empty());
}

#[test]
fn the_viewers_of_a_session_that_is_gone_show_nothing() {
    let (_sandbox, host) = keys_host();
    let script = vec![
        call(|app, _| app.state.screen.set(Screen::SavedSessionViewer)),
        Step::Snap,
        call(|app, _| app.state.screen.set(Screen::ExternalSessionViewer)),
        Step::Snap,
    ];
    let ran = run_script(&host, 100, 30, script);
    for picture in &ran.pictures {
        assert!(
            !shows(picture, "Loading transcript"),
            "{}",
            picture.text().join("\n")
        );
    }
    assert!(ubume_cli::app::overlays::overlay_panels::mounted(&ran.app).is_empty());
}

// ─── Answers that come late ──────────────────────────────────────────────────────────────

use std::sync::Arc;

use ubume_cli::runtime::later::Later;
use ubume_core::session::session_catalog::{
    SessionCatalogOptions, SessionCatalogResult, SessionScope, list_session_catalog,
};
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_ui::panels::resume_picker_rows::ExternalListScope;

type Pending = Later<ubume_cli::app::App, Arc<SessionCatalogResult>>;

/// The catalog of the folder as the application lists it, and a copy whose first session is
/// called STALE.
fn catalogs(host: &ubume_core::Host) -> (SessionCatalogResult, SessionCatalogResult) {
    let real = list_session_catalog(
        host,
        &resolve_workspace_root(host),
        SessionScope::Workspace,
        &SessionCatalogOptions::default(),
    );
    let mut stale = real.clone();
    stale.sessions.truncate(1);
    stale.sessions[0].title = "STALE".to_string();
    (real, stale)
}

/// A step that makes the picker's list of this folder wait for `pending`.
fn waits_for(pending: &Pending, open: bool) -> Step {
    let pending = pending.clone();
    call(move |app, _| {
        app.state
            .catalog_lists
            .insert(ExternalListScope::Workspace, pending);
        if open {
            app.state.screen.set(Screen::ResumePicker);
        }
    })
}

fn settles(pending: &Pending, result: &SessionCatalogResult) -> Step {
    let pending = pending.clone();
    let result = Arc::new(result.clone());
    call(move |_, cx| pending.settle(cx, result))
}

#[test]
fn the_list_arrives_and_shows() {
    let (_sandbox, host) = keys_host();
    let (real, _) = catalogs(&host);
    let pending: Pending = Later::new();
    let mut script = vec![waits_for(&pending, true)];
    script.extend(settle());
    script.push(Step::Snap);
    script.push(settles(&pending, &real));
    script.extend(settle());
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    assert!(
        !shows(&ran.pictures[0], "Rename the helper to buildRow"),
        "{}",
        ran.pictures[0].text().join("\n")
    );
    assert!(
        shows(&ran.pictures[1], "Rename the helper to buildRow"),
        "{}",
        ran.pictures[1].text().join("\n")
    );
}

#[test]
fn a_list_that_arrives_after_the_picker_closed_changes_nothing() {
    let (_sandbox, host) = keys_host();
    let (real, _) = catalogs(&host);
    let pending: Pending = Later::new();
    let mut script = vec![waits_for(&pending, true)];
    script.extend(settle());
    script.push(send(ESCAPE));
    script.extend(settle());
    script.push(settles(&pending, &real));
    script.extend(settle());
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::Main);
    assert!(
        !shows(&ran.pictures[0], "Resume"),
        "{}",
        ran.pictures[0].text().join("\n")
    );
}

#[test]
fn a_list_asked_for_by_an_earlier_picker_does_not_reach_the_next_one() {
    let (_sandbox, host) = keys_host();
    let (real, stale) = catalogs(&host);
    let first: Pending = Later::new();
    let second: Pending = Later::new();
    let mut script = vec![waits_for(&first, true)];
    script.extend(settle());
    script.push(send(ESCAPE));
    script.extend(settle());
    script.push(waits_for(&second, true));
    script.extend(settle());
    script.push(settles(&first, &stale));
    script.extend(settle());
    script.push(Step::Snap);
    script.push(settles(&second, &real));
    script.extend(settle());
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    let before = ran.pictures[0].text().join("\n");
    assert!(!before.contains("STALE"), "{before}");
    let after = ran.pictures[1].text().join("\n");
    assert!(!after.contains("STALE"), "{after}");
    assert!(after.contains("Rename the helper to buildRow"), "{after}");
}

#[test]
fn a_transcript_that_arrives_after_the_viewer_closed_changes_nothing() {
    let (_sandbox, host) = keys_host();
    // Both viewers are opened through the picker, as a person opens them.
    let mut keys = open_claude_here();
    keys.truncate(keys.len() - 1);
    let mut script = opening();
    for key in &keys {
        script.push(send(key));
        script.extend(settle());
    }
    script.push(call(|app, cx| {
        // Enter opens the viewer; the transcript is read on another thread. Close the screen
        // in the batch that follows the first drawing, before the answer is handled.
        ubume_cli::app::overlays::overlay_panels::input(
            app,
            cx,
            &ubume_term::input::parse_input(ENTER),
        );
        cx.next_turn(|app, _| app.state.screen.set(Screen::Main));
    }));
    script.extend(settle());
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::Main);
    assert!(
        !shows(&ran.pictures[0], "Rename the helper"),
        "{}",
        ran.pictures[0].text().join("\n")
    );
}

#[test]
fn choosing_another_session_in_the_viewer_reads_that_one() {
    let keys = open_claude_here();
    let (_sandbox, host) = keys_host();
    let mut script = opening();
    for key in &keys {
        script.push(send(key));
        script.extend(settle());
    }
    script.push(Step::Snap);
    script.push(call(|app, _| {
        let mut other = app
            .state
            .external_viewer_session
            .get()
            .clone()
            .expect("a session");
        other.id = "claude-2".to_string();
        other.title = "Another session".to_string();
        other.file_path = other
            .file_path
            .map(|path| path.replace("claude-1", "claude-2"));
        other.cwd = Some("/work/app".to_string());
        app.state.external_viewer_session.replace(Some(other));
    }));
    script.extend(settle());
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    assert!(
        shows(&ran.pictures[0], "Renamed it everywhere."),
        "{}",
        ran.pictures[0].text().join("\n")
    );
    let after = ran.pictures[1].text().join("\n");
    assert!(after.contains("Another session"), "{after}");
}

#[test]
fn escape_clears_a_search_and_the_next_escape_closes_the_picker() {
    let ran = run(&["/", "z", ESCAPE, ESCAPE]);
    assert_eq!(ran.screen, Screen::Main);
    assert!(shows(&ran.pictures[1], "Search: z"));
    assert!(!shows(&ran.pictures[2], "Search"));
    assert!(shows(&ran.pictures[2], "Resume"));
}
