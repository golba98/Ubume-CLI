//! The interactive application, grouped by domain.
//!
//! [`App`] owns all state. Each module under it is a port of the reference's hook of the same
//! name: functions that take the application and the loop's [`Cx`], and a struct for the state
//! only that module needs.

pub mod conversation;
pub mod hooks;
pub mod input;
pub mod lifecycle;
pub mod logo_images;
pub mod models;
pub mod overlays;
pub mod providers;
pub mod run;
pub mod screen;
pub mod settings;
pub mod state;

use ubume_core::session::app_session::SessionAction;
use ubume_core::session::event_ids::create_startup_static_events;
use ubume_core::session::types::{ErrorEvent, SystemEvent, TimelineEvent};
use ubume_core::workspace::workspace_handoff::WorkspaceHandoff;
use ubume_term::sys::Size;
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_ui::input::focus::FocusTargetId;

use crate::app::lifecycle::use_app_debug_tracing::trace_viewport;
use crate::runtime::event_loop::{Application, Cx};
use crate::runtime::focus::FocusManager;
use crate::runtime::input::Delivery;
use crate::runtime::screen::apply_size;
use hooks::{Hooks, run_effects, run_ended};
use screen::ScreenView;
use state::app_state::{AppState, Services, Startup, start};
use state::derived::Derived;
use state::session_cell::SessionCell;

/// The interactive application.
pub struct App {
    pub services: Services,
    pub state: AppState,
    /// The conversation on screen.
    pub session: SessionCell,
    /// What follows from the state, for the frame on screen.
    pub derived: Derived,
    /// The selection the frame on screen was drawn for: choosing a model redraws.
    drawn_selection: u64,
    /// What each module remembers for itself.
    pub hooks: Hooks,
    /// Which part of the screen has the keys.
    pub focus: FocusManager,
    /// The focused component of the frame on screen.
    drawn_focus: Option<String>,
    /// The screen's parts as last drawn.
    pub screen: ScreenView,
    was_busy: bool,
    /// Set when the application ends to go on in another workspace.
    pub handoff: Option<WorkspaceHandoff>,
}

/// How a notice in the transcript is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    System,
    Error,
}

impl App {
    /// The application as it is before its first frame.
    pub fn new(startup: Startup) -> App {
        let (services, state) = start(startup);
        let session = SessionCell::new(create_startup_static_events(
            state.provider_workspace_config.get(),
            &services.ids,
            &*services.clock,
        ));
        App {
            derived: Derived::new(&services, &state, &session),
            drawn_selection: state.selection_coordinator.snapshot(),
            services,
            state,
            session,
            hooks: Hooks::default(),
            focus: FocusManager::new(),
            drawn_focus: None,
            screen: ScreenView::default(),
            was_busy: false,
            handoff: None,
        }
    }

    /// Applies `action` to the conversation on screen.
    pub fn dispatch(&mut self, action: SessionAction<'_>) {
        self.session.dispatch(action, &*self.services.clock);
    }

    /// Adds a finished event to the transcript.
    pub fn append_static_event(&mut self, event: TimelineEvent) {
        self.dispatch(SessionAction::AppendStaticEvent(event));
    }

    /// Tells the user something in the transcript.
    pub fn append_event(&mut self, notice: Notice, title: &str, content: &str) {
        let id = self.services.ids.create_event_id();
        let created_at = self.services.clock.now_ms();
        let title = sanitize_terminal_output(title);
        let content = sanitize_terminal_output(content);
        self.append_static_event(match notice {
            Notice::System => TimelineEvent::System(SystemEvent {
                id,
                created_at,
                title,
                content,
            }),
            Notice::Error => TimelineEvent::Error(ErrorEvent {
                id,
                created_at,
                title,
                content,
            }),
        });
    }

    /// Gives the keys to `target`, if it is on screen.
    pub fn focus(&mut self, target: FocusTargetId) {
        self.state.intended_focus_target = target;
        self.focus.focus(target.id());
    }

    /// Whether `target` had the keys in the frame on screen.
    pub fn is_focused(&self, target: FocusTargetId) -> bool {
        self.drawn_focus.as_deref() == Some(target.id())
    }

    /// Tells the workbench that the queue, the checkpoints or the attachments changed.
    pub fn bump_workbench(&mut self) {
        self.state.workbench_version.update(|version| version + 1);
    }

    /// Whether a prompt or a shell command was running in the frame on screen.
    pub fn busy(&self) -> bool {
        self.session.get().ui_state.is_busy()
    }
}

impl Application for App {
    fn commit(&mut self) -> bool {
        let selection = self.state.selection_coordinator.snapshot();
        let selected = std::mem::replace(&mut self.drawn_selection, selection) != selection;
        let focused = self.drawn_focus.as_deref() != self.focus.active_id();
        if focused {
            self.drawn_focus = self.focus.active_id().map(str::to_string);
        }
        // Each commits, whatever the ones before it did.
        let whole =
            self.state.commit() | self.session.commit() | self.hooks.commit() | selected | focused;
        if whole {
            self.screen.write_at_once();
        }
        let changed = self.screen.commit() | whole;
        if changed {
            self.derived
                .update(&self.services, &self.state, &self.session);
        }
        changed
    }

    fn effects(&mut self, cx: &mut Cx<Self>) {
        run_effects(self, cx);
    }

    fn ended(&mut self, cx: &mut Cx<Self>) {
        run_ended(self, cx);
    }

    fn draw(&mut self, cx: &mut Cx<Self>) {
        screen::draw(self, cx);
    }

    fn present(&mut self, cx: &mut Cx<Self>) {
        screen::present(self, cx);
    }

    fn input(&mut self, cx: &mut Cx<Self>, batch: Vec<Delivery>) {
        screen::input(self, cx, batch);
    }

    fn graphics_changed(&mut self, _cx: &mut Cx<Self>) {
        self.redraw_transcript();
    }

    fn resized(&mut self, cx: &mut Cx<Self>, size: Option<Size>) {
        apply_size(cx.terminal.renderer(), &mut self.state.viewport, size);
        trace_viewport(&self.services.host.env, self.state.viewport.latest());
    }
}
