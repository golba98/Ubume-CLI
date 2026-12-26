//! The folder a user names for a chat whose own folder is gone, against the reference's
//! answers: the resolved folder, or the words of the failure.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

mod app_support;
mod gaps_conversation;

use std::fs;

use app_support::{app, prepared, run_app};
use gaps_conversation::{seed_in, workspace};
use serde::Deserialize;
use ubume_cli::app::conversation::use_resume_flows::locate_saved_workspace;
use ubume_core::session::session_catalog::{
    SessionCatalogOptions, SessionScope, list_session_catalog,
};
use ubume_core::session::types::Screen;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Entry {
    Dir { path: String },
    File { path: String, text: String },
    Link { path: String, target: String },
    Sealed { path: String },
}

#[derive(Deserialize)]
struct Case {
    value: String,
    outcome: String,
    text: String,
}

#[derive(Deserialize)]
struct Golden {
    tree: Vec<Entry>,
    cases: Vec<Case>,
}

/// Gives a sealed folder its permissions back, so the sandbox can be removed.
struct Unseal(std::path::PathBuf);

impl Drop for Unseal {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }
}

#[cfg(unix)]
#[test]
fn the_named_folder_is_resolved_or_refused_as_the_reference_does() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let golden: Golden = load_golden("cli", "gaps_conversation_locate.json");
    let (sandbox, host) = prepared();
    let base = fs::canonicalize(sandbox.root())
        .expect("resolved")
        .to_string_lossy()
        .into_owned();
    fs::create_dir_all(workspace(&host)).expect("created");
    let place = |text: &str| text.replace("<base>", &base);
    let mut unseal = None;
    let mut sealed = false;
    for entry in &golden.tree {
        match entry {
            Entry::Dir { path } => fs::create_dir_all(format!("{base}/{path}")).expect("dir"),
            Entry::File { path, text } => {
                let path = format!("{base}/{path}");
                fs::create_dir_all(std::path::Path::new(&path).parent().expect("parent"))
                    .expect("dir");
                fs::write(path, text).expect("file");
            }
            Entry::Link { path, target } => {
                let path = format!("{base}/{path}");
                fs::create_dir_all(std::path::Path::new(&path).parent().expect("parent"))
                    .expect("dir");
                symlink(place(target), path).expect("link");
            }
            Entry::Sealed { path } => {
                let path = std::path::PathBuf::from(format!("{base}/{path}"));
                fs::create_dir_all(path.join("inside")).expect("dir");
                fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("sealed");
                unseal = Some(Unseal(path.clone()));
                // A privileged user can still look inside: the reference's answers do not hold.
                sealed = fs::read_dir(&path).is_err();
            }
        }
    }
    let _unseal = unseal;

    // A chat whose own folder is gone, so that naming any folder asks for confirmation.
    let gone = format!("{base}/gone-chat-folder");
    fs::create_dir_all(&gone).expect("created");
    seed_in(&host, &gone, "m");
    let catalog = list_session_catalog(
        &host,
        &workspace(&host),
        SessionScope::All,
        &SessionCatalogOptions {
            sources: Some(Vec::new()),
            ..SessionCatalogOptions::default()
        },
    );
    let session = catalog
        .sessions
        .into_iter()
        .find(|entry| entry.title == "TITLE_M")
        .expect("listed");
    fs::remove_dir_all(&gone).expect("removed");

    let mut report = Report::default();
    for case in &golden.cases {
        if !sealed && case.value.contains("sealed") {
            ubume_testkit::skip("the superuser may read every folder");
            continue;
        }
        let mut app = app(&host, &[]);
        let (saved, asked) = (session.clone(), place(&case.value));
        run_app(&mut app, move |app, cx| {
            app.state.saved_viewer_session.replace(Some(saved));
            app.state.screen.set(Screen::SavedSessionViewer);
            cx.next_turn(move |app, cx| locate_saved_workspace(app, cx, &asked));
        });
        // DIVERGENCES 51: Bun opens a folder to resolve its name and fails on one without any
        // permissions. The system call Rust uses does not open it, so the folder is accepted.
        let (outcome, want) = if case.value == "<base>/tree/sealed" {
            assert_eq!(case.outcome, "error", "the reference refuses this folder");
            ("folder", place(&case.value))
        } else {
            (case.outcome.as_str(), place(&case.text))
        };
        let (got_folder, got_error) = (
            app.state.relocation_target.get().clone(),
            app.state.relocation_error.get().clone(),
        );
        match outcome {
            "folder" => {
                report.check(
                    || format!("{:?} folder", case.value),
                    got_folder,
                    Some(want),
                );
                report.check(|| format!("{:?} no error", case.value), got_error, None);
            }
            _ => {
                report.check(|| format!("{:?} error", case.value), got_error, Some(want));
                report.check(|| format!("{:?} no folder", case.value), got_folder, None);
            }
        }
    }
    report.finish("gaps_conversation_locate");
}
