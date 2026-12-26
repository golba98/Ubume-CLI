//! The overlays of saved conversations: the session picker, the two transcript viewers and the
//! search for a workspace that moved.
//!
//! The picker and the viewers ask for their lists and transcripts from their effects; the
//! answers come back through [`answer`] with the number of the mounting that asked, so that a
//! panel that has left the screen never receives one.

use std::sync::Arc;

use ubume_core::session::session_catalog::read_owned_conversation;
use ubume_core::session::types::Screen;
use ubume_core::time::Zone;
use ubume_core::version::channel::is_local_dev_channel;
use ubume_layout::{BoxNode, Element};
use ubume_term::input::KeyInput;
use ubume_ui::chrome::app_shell::PanelContexts;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::panels::external_session_viewer::{
    TranscriptContent, TranscriptViewerAction, TranscriptViewerProps, TranscriptViewerState,
    external_session_props, saved_session_props, saved_session_transcript, view as viewer_view,
};
use ubume_ui::panels::resume_picker::{
    ResumePickerAction, ResumePickerProps, ResumePickerState, view as picker_view,
};
use ubume_ui::panels::resume_picker_rows::RowEnv;
use ubume_ui::panels::text_entry_panel::{
    TextEntryPanelAction, TextEntryPanelProps, TextEntryPanelState, view as entry_view,
};

use super::overlay_panels::{answer, next_mount};
use super::panel::Panel;
use crate::app::App;
use crate::app::conversation::use_resume_flows::{
    cancel_relocation, cancel_resume, continue_external_session, load_external_transcript,
    load_resume_sessions, locate_saved_workspace, open_external_session, resume_conversation,
    resume_external_session_native, return_to_resume_picker, select_resume_session,
};
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// The key the component of `screen` is given, when the screen is one of this file's and its
/// component has one. The key of a component whose subject has gone differs from the key it
/// had, so that the component is dropped.
pub fn key(app: &App, screen: Screen) -> Option<String> {
    let present = |held: bool| if held { "session" } else { "absent" }.to_string();
    match screen {
        Screen::SavedSessionViewer => Some(present(app.state.saved_viewer_session.get().is_some())),
        Screen::ExternalSessionViewer => {
            Some(present(app.state.external_viewer_session.get().is_some()))
        }
        Screen::ResumeWorkspace => Some(
            if app.state.saved_viewer_session.get().is_none() {
                "absent"
            } else if app.state.relocation_target.get().is_some() {
                "relocation-confirm"
            } else {
                "relocation-path"
            }
            .to_string(),
        ),
        _ => None,
    }
}

/// The panel `screen` shows, when it is one of this file's.
pub fn open(app: &App, screen: Screen) -> Option<Box<dyn Panel>> {
    let mount = next_mount(app);
    match screen {
        Screen::ResumePicker => {
            let state = ResumePickerState::new(app.state.resume_picker_position.as_ref());
            Some(Box::new(Picker {
                drawn: state.clone(),
                state,
                mount,
            }))
        }
        Screen::SavedSessionViewer if app.state.saved_viewer_session.get().is_some() => {
            Some(Box::new(Viewer::new(ViewerKind::Saved, mount)))
        }
        Screen::ExternalSessionViewer if app.state.external_viewer_session.get().is_some() => {
            Some(Box::new(Viewer::new(ViewerKind::External, mount)))
        }
        Screen::ResumeWorkspace if app.state.saved_viewer_session.get().is_some() => {
            let state = TextEntryPanelState::new("");
            Some(Box::new(Locate {
                drawn: state.clone(),
                state,
            }))
        }
        _ => None,
    }
}

// ─── The picker ──────────────────────────────────────────────────────────────────────────

/// The session picker: its state now, as last drawn, and the mounting it is.
struct Picker {
    state: ResumePickerState,
    drawn: ResumePickerState,
    mount: u64,
}

/// Runs `call` with the picker's props, built from the application as last drawn.
fn with_picker_props<R>(app: &App, call: impl FnOnce(&ResumePickerProps<'_>) -> R) -> R {
    let host = &*app.services.host;
    let props = ResumePickerProps {
        loading: *app.state.resume_loading.get(),
        conversations: app.state.resume_conversations.get(),
        host,
        can_load: true,
        has_select_session: true,
        has_open_external: true,
        has_resume_external_native: true,
        has_continue_external: true,
        has_position_change: true,
        local_dev_channel: is_local_dev_channel(&host.env),
        row_env: RowEnv {
            now: app.services.clock.now_ms(),
            zone: Zone::Local,
            flavor: host.flavor(),
        },
        focused: app.is_focused(FocusTargetId::ResumePicker),
    };
    call(&props)
}

impl Picker {
    fn run(&self, app: &mut App, cx: &mut Cx<App>, action: ResumePickerAction) {
        match action {
            ResumePickerAction::Load(scope) => {
                let mount = self.mount;
                let later = load_resume_sessions(app, cx, scope);
                later.then(cx, move |app, cx, result| {
                    answer::<Picker>(app, cx, mount, |panel, _, _| {
                        panel.state.loaded(scope, Ok((*result).clone()));
                    });
                });
            }
            ResumePickerAction::SelectSession(session) => select_resume_session(app, cx, *session),
            ResumePickerAction::Select(id) => {
                let _ = resume_conversation(app, cx, &id);
            }
            ResumePickerAction::OpenExternal(summary) => open_external_session(app, cx, *summary),
            ResumePickerAction::ResumeExternalNative(summary) => {
                resume_external_session_native(app, cx, *summary);
            }
            ResumePickerAction::ContinueExternal(summary) => {
                let _ = continue_external_session(app, cx, *summary);
            }
            ResumePickerAction::Cancel => cancel_resume(app, cx),
            ResumePickerAction::PositionChange(position) => {
                app.state.resume_picker_position = Some(position);
            }
        }
    }
}

impl Panel for Picker {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::ResumePicker.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        with_picker_props(app, |props| {
            picker_view(
                props,
                &self.state,
                &app.derived.theme,
                Some(&room.panel_layout),
            )
        })
    }

    fn drawn(&mut self, app: &mut App, cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        let before = self.state.clone();
        let layout = room.map(|room| &room.panel_layout);
        let actions = with_picker_props(app, |props| self.state.props_changed(props, layout));
        if self.state != before {
            app.redraw();
            self.drawn = self.state.clone();
        } else {
            self.drawn = before;
        }
        for action in actions {
            self.run(app, cx, action);
        }
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let layout = room.map(|room| &room.panel_layout);
        let actions = with_picker_props(app, |props| {
            self.state
                .input(&self.drawn, &key.input, &key.key, props, layout)
        });
        for action in actions {
            self.run(app, cx, action);
        }
    }

    fn unmount(&mut self, _app: &mut App, _cx: &mut Cx<App>) {
        self.state.unmount();
    }
}

// ─── The two transcript viewers ──────────────────────────────────────────────────────────

/// Which screen a viewer is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewerKind {
    Saved,
    External,
}

/// A transcript viewer: its state now, as last drawn, and the mounting it is.
struct Viewer {
    kind: ViewerKind,
    state: TranscriptViewerState,
    drawn: TranscriptViewerState,
    mount: u64,
}

impl Viewer {
    fn new(kind: ViewerKind, mount: u64) -> Viewer {
        let state = TranscriptViewerState::new();
        Viewer {
            kind,
            drawn: state.clone(),
            state,
            mount,
        }
    }

    /// Runs `call` with the viewer's props, built from the application as last drawn; it is
    /// not run when the session the viewer shows is gone.
    fn with_props<R>(
        kind: ViewerKind,
        app: &App,
        call: impl FnOnce(&TranscriptViewerProps<'_>) -> R,
    ) -> Option<R> {
        let focused = app.is_focused(FocusTargetId::ExternalSessionViewer);
        match kind {
            ViewerKind::Saved => {
                let session = app.state.saved_viewer_session.get().as_ref()?;
                let version = app.state.saved_viewer_session.version();
                Some(call(&saved_session_props(
                    session,
                    version,
                    Zone::Local,
                    focused,
                )))
            }
            ViewerKind::External => {
                let session = app.state.external_viewer_session.get().as_ref()?;
                let version = app.state.external_viewer_session.version();
                Some(call(&external_session_props(
                    session,
                    version,
                    Zone::Local,
                    focused,
                )))
            }
        }
    }

    fn run(&self, app: &mut App, cx: &mut Cx<App>, action: TranscriptViewerAction) {
        let mount = self.mount;
        match action {
            TranscriptViewerAction::Load(key) => match self.kind {
                ViewerKind::Saved => {
                    let Some(session) = app.state.saved_viewer_session.get().clone() else {
                        return;
                    };
                    let host = Arc::clone(&app.services.host);
                    cx.spawn(
                        "saved-transcript",
                        move || {
                            saved_session_transcript(
                                &session,
                                &|reference| read_owned_conversation(&host, reference),
                                Zone::Local,
                            )
                        },
                        move |app, cx, result| {
                            answer::<Viewer>(app, cx, mount, |panel, _, _| {
                                panel.state.loaded(key, result);
                            });
                        },
                    );
                }
                ViewerKind::External => {
                    let later = load_external_transcript(app, cx);
                    later.then(cx, move |app, cx, result| {
                        let result = result.map(|transcript| TranscriptContent {
                            entries: transcript.entries.clone(),
                            notice: transcript.notice.clone(),
                        });
                        answer::<Viewer>(app, cx, mount, |panel, _, _| {
                            panel.state.loaded(key, result);
                        });
                    });
                }
            },
            TranscriptViewerAction::Back => return_to_resume_picker(app, cx),
            TranscriptViewerAction::OpenNative => {
                if let Some(summary) = app.state.external_viewer_session.get().clone() {
                    resume_external_session_native(app, cx, summary);
                }
            }
            TranscriptViewerAction::Continue => match self.kind {
                ViewerKind::Saved => app.state.screen.set(Screen::ResumeWorkspace),
                ViewerKind::External => {
                    if let Some(summary) = app.state.external_viewer_session.get().clone() {
                        let _ = continue_external_session(app, cx, summary);
                    }
                }
            },
        }
    }
}

impl Panel for Viewer {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(
            FocusTargetId::ExternalSessionViewer.id(),
            true,
        )]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        Viewer::with_props(self.kind, app, |props| {
            viewer_view(
                props,
                &self.state,
                &app.derived.theme,
                Some(&room.panel_layout),
            )
        })
        .unwrap_or_else(|| BoxNode::new().into())
    }

    fn drawn(&mut self, app: &mut App, cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        let actions = Viewer::with_props(self.kind, app, |props| self.state.settle(props))
            .unwrap_or_default();
        self.drawn = self.state.clone();
        for action in actions {
            self.run(app, cx, action);
        }
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let layout = room.map(|room| &room.panel_layout);
        let actions = Viewer::with_props(self.kind, app, |props| {
            self.state
                .input(&self.drawn, &key.input, &key.key, props, layout)
        })
        .unwrap_or_default();
        for action in actions {
            self.run(app, cx, action);
        }
    }

    fn unmount(&mut self, _app: &mut App, _cx: &mut Cx<App>) {
        self.state.unmount();
    }
}

// ─── The search for a moved workspace ────────────────────────────────────────────────────

/// The text prompt of `resume-workspace`.
struct Locate {
    state: TextEntryPanelState,
    drawn: TextEntryPanelState,
}

/// Runs `call` with the prompt's props, whose words follow the relocation under way.
fn with_locate_props<R>(app: &App, call: impl FnOnce(&TextEntryPanelProps<'_>) -> R) -> R {
    let target = app.state.relocation_target.get().as_deref();
    let subtitle = match app.state.relocation_error.get() {
        Some(error) => error.clone(),
        None => match target {
            Some(target) => format!(
                "Create a separate conversation in {target}. The original is retained. Type RELOCATE to confirm."
            ),
            None => app
                .state
                .saved_viewer_session
                .get()
                .as_ref()
                .and_then(|session| session.workspace_root.clone())
                .unwrap_or_else(|| {
                    "Enter the original project folder for this saved chat.".to_string()
                }),
        },
    };
    let confirming = target.is_some();
    let props = TextEntryPanelProps {
        title: if confirming {
            "Confirm Workspace Relocation"
        } else {
            "Locate Workspace"
        },
        subtitle: &subtitle,
        placeholder: if confirming {
            "RELOCATE"
        } else {
            "/path/to/project"
        },
        input_label: if confirming { "Confirm" } else { "Folder" },
        footer_hint: "Esc back · Enter locate",
        focused: app.is_focused(FocusTargetId::ResumeWorkspace),
    };
    call(&props)
}

impl Panel for Locate {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::ResumeWorkspace.id(), true)]
    }

    fn view(&mut self, app: &App, _room: &PanelContexts) -> Element {
        with_locate_props(app, |props| {
            entry_view(props, &self.state, &app.derived.theme)
        })
    }

    fn drawn(&mut self, _app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        self.drawn = self.state.clone();
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        _room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let actions = with_locate_props(app, |props| {
            self.state.input(&self.drawn, &key.input, &key.key, props)
        });
        for action in actions {
            match action {
                TextEntryPanelAction::Submit(value) => locate_saved_workspace(app, cx, &value),
                TextEntryPanelAction::Cancel => cancel_relocation(app, cx),
            }
        }
    }
}
