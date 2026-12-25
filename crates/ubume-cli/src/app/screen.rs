//! From the state to the terminal: builds each frame, hands the keys to the parts of the
//! screen, and keeps the timers of what moves.
//!
//! The screen has three parts: the transcript, drawn here; the composer below it
//! ([`use_app_composer`]); and, while one is open, an overlay ([`overlay_panels`]). The last
//! two each offer the same functions:
//!
//! - `mount`, before drawing: brings in the component the state asks for and drops the one it
//!   replaces, as mounting and unmounting do in the reference;
//! - `mounted`: the focusable components on screen, in tree order;
//! - `view`: the element to draw;
//! - `drawn`, after drawing: makes the component's state the drawn one and runs its effects;
//! - `chunk` and `input`: one piece of raw text, and one key;
//! - `next_deadline` and `poll`: when it next changes by itself, and that change.
//!
//! A part whose own state changed calls [`App::redraw`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ubume_core::Millis;
use ubume_core::clock::Clock;
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::{HeaderConfig, StartupLogoStyle, estimate_tokens};
use ubume_core::perf::render_debug;
use ubume_core::session::types::Screen;
use ubume_core::shared::startup_logo_dimensions::STARTUP_LOGO_BASE_SIZE;
use ubume_core::version::package_manager::{detect_global_package_manager, get_update_command};
use ubume_core::version::update_check::UpdateStatus;
use ubume_json::Value;
use ubume_layout::{Element, render_frame};
use ubume_term::{Clear, Frame, Line};
use ubume_ui::chrome::app_shell::{self, AppShellProps};
use ubume_ui::chrome::top_header::UpdateAvailableInfo;
use ubume_ui::render::runtime_display::runtime_display_to_summary;
use ubume_ui::render::startup_header_usage::startup_header_usage;
use ubume_ui::render::startup_logo_raster::StartupLogoRasterizer;
use ubume_ui::render::use_startup_logo_graphic::LogoGraphicInputs;
use ubume_ui::timeline::timeline_measure::TimelineMeasureCaches;
use ubume_ui::timeline::transcript_shell::{
    TranscriptShellProps, TranscriptState, is_transcript_event,
};

use super::App;
use super::input::use_app_composer::{self, ComposerPart};
use super::input::use_interrupt_keys::{self, InterruptKeys};
use super::logo_images::{LogoImage, SharedRasterizer};
use super::overlays::overlay_panels::{self, OverlayPart};
use super::providers::use_provider_usage::{usage_scope_key, usage_view};
use crate::runtime::event_loop::{Cx, TimerId};
use crate::runtime::input::Delivery;
use crate::runtime::state::State;

/// How long a frame may wait for the history of a long conversation after a resize. Within
/// it the new history appears at once; beyond it the last rows stand in meanwhile.
const HISTORY_PATIENCE: Duration = Duration::from_millis(50);

/// The parts of the screen that change by themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Transcript,
    Composer,
    Overlay,
}

/// What drawing remembers between frames.
pub struct ScreenView {
    transcript: TranscriptState,
    caches: TimelineMeasureCaches,
    /// The transcript was on screen at least once.
    transcript_mounted: bool,
    /// The rows of the open overlay.
    overlay: Vec<Line>,
    /// Counts what the parts changed in their own state.
    redraws: State<u64>,
    /// How the next repaint of the history clears the screen.
    clear: Option<Clear>,
    /// The next frame is written without waiting: more changed than a part by itself.
    at_once: bool,
    /// The last frame showed stand-in rows for history still being prepared.
    history_pending: bool,
    timers: HashMap<Part, (Millis, TimerId)>,
    /// The transcript's logo as an image.
    logo: LogoImage,
    pub rasterizer: SharedRasterizer,
    /// The last change of appearance the home screen was repainted for.
    home_repaint: HomeRepaint,
    /// What the composer keeps between keys.
    pub composer: ComposerPart,
    /// What the keys of the whole application keep.
    pub interrupts: InterruptKeys,
    /// What the open overlay keeps between keys.
    pub panels: OverlayPart,
}

#[derive(Default)]
struct HomeRepaint {
    handled: u64,
    /// The logo style then; the one the application started with before that.
    style: Option<StartupLogoStyle>,
}

impl Default for ScreenView {
    fn default() -> Self {
        ScreenView {
            transcript: TranscriptState::default(),
            caches: TimelineMeasureCaches::default(),
            transcript_mounted: false,
            overlay: Vec::new(),
            redraws: State::default(),
            clear: None,
            at_once: false,
            history_pending: false,
            timers: HashMap::new(),
            logo: LogoImage::default(),
            rasterizer: Arc::new(Mutex::new(StartupLogoRasterizer::with_random_ids())),
            home_repaint: HomeRepaint::default(),
            composer: ComposerPart::default(),
            interrupts: InterruptKeys::default(),
            panels: OverlayPart::default(),
        }
    }
}

impl ScreenView {
    /// Makes the latest changes the drawn ones. Returns whether there were any.
    pub fn commit(&mut self) -> bool {
        self.redraws.commit()
    }

    /// Has the next frame written without waiting.
    pub fn write_at_once(&mut self) {
        self.at_once = true;
    }

    /// The transcript as last drawn.
    pub fn transcript(&self) -> &TranscriptState {
        &self.transcript
    }
}

/// The time while the history is prepared ahead of its timer: as if that had fired.
struct Ahead<'a> {
    clock: &'a dyn Clock,
    due: AtomicU64,
}

impl Clock for Ahead<'_> {
    fn now_ms(&self) -> Millis {
        let due = f64::from_bits(self.due.load(Ordering::Relaxed));
        self.clock.now_ms().max(due)
    }

    fn instant(&self) -> Instant {
        self.clock.instant()
    }
}

impl App {
    /// Draws the screen again: a part of it changed something of its own, such as the next step
    /// of a spinner. Where the reference keeps that in the part's component, Ink writes it at
    /// most once per [`ubume_term::LIVE_THROTTLE`]; every other change is written at once.
    pub fn redraw(&mut self) {
        self.screen.redraws.update(|count| count + 1);
    }

    /// The same for what the transcript itself keeps, such as the step of the logo's animation.
    pub fn redraw_transcript(&mut self) {
        self.screen.write_at_once();
        self.redraw();
    }

    /// Writes the whole screen again, as Ctrl+L does. What the terminal has above it stays.
    pub fn repaint(&mut self) {
        self.screen.clear = Some(Clear::Viewport);
        self.state
            .static_repaint_generation
            .update(|generation| generation + 1);
    }

    /// Call just before another conversation, or an empty one, takes the place of the one on
    /// screen: the rows measured for the old one are forgotten. The frame that shows the new
    /// one clears the screen and the scrollback by itself. `source` names the caller in the
    /// debug log.
    pub fn begin_transcript_replacement(&mut self, source: &str) {
        let generation = self.session.get().clear_epoch + 1;
        render_debug::trace_event("terminal", "clearCommandReceived", || {
            [
                ("source", Value::from(source)),
                ("clearGeneration", Value::from(generation)),
                ("clearPending", Value::from(true)),
            ]
            .map(|(name, value)| (name.to_string(), value))
            .into_iter()
            .collect()
        });
        self.screen.caches.reset();
    }

    fn on_main_screen(&self) -> bool {
        *self.state.screen.get() == Screen::Main
    }
}

/// The runtime labels in the header.
pub fn header_summary(app: &App) -> RuntimeSummary {
    runtime_display_to_summary(&app.derived.runtime_display, &app.derived.runtime_summary)
}

/// The home screen's usage line.
pub fn usage_label(app: &App) -> String {
    let characters = usize::try_from(*app.state.conversation_chars.get()).unwrap_or(usize::MAX);
    startup_header_usage(
        estimate_tokens(characters) as f64,
        &app.derived.runtime_display.model_spec,
        &usage_view(app),
        &usage_scope_key(app),
        app.derived.active_route.provider_id.id(),
    )
}

/// Writes the home screen again when its appearance changed: its header may already be in the
/// terminal's scrollback, where nothing recolors it. The compact header is live on the home
/// screen and needs none of this, and a conversation's history stays as it is. A request made
/// while an overlay is open waits for it to close.
pub fn repaint_home(app: &mut App) {
    let style = *app.state.startup_logo_style.get();
    let previous = *app.screen.home_repaint.style.get_or_insert(style);
    let requested = *app.state.home_repaint_tick.get();
    if requested == app.screen.home_repaint.handled || !app.on_main_screen() {
        return;
    }
    app.screen.home_repaint = HomeRepaint {
        handled: requested,
        style: Some(style),
    };
    if previous != StartupLogoStyle::Normal && style != StartupLogoStyle::Normal {
        return;
    }
    let (finished, live) = (
        app.session.drawn_static_events(),
        app.session.drawn_active_events(),
    );
    let keep = if previous == style {
        !finished.is_empty() || !live.is_empty()
    } else {
        finished.iter().chain(live).any(is_transcript_event)
    };
    if !keep {
        app.repaint();
    }
}

/// The update notice in the header. The update prompt says the same itself.
fn update_notice(app: &App) -> Option<UpdateAvailableInfo> {
    let found = app.state.update_check_result.get().as_ref()?;
    if *app.state.screen.get() == Screen::UpdatePrompt
        || found.status != UpdateStatus::UpdateAvailable
    {
        return None;
    }
    let manager = detect_global_package_manager(&app.services.host.env, None);
    Some(UpdateAvailableInfo {
        latest_version: found
            .latest_version
            .clone()
            .filter(|version| !version.is_empty())?,
        current_version: found.current_version.clone(),
        update_command: Some(get_update_command(manager).display_command),
    })
}

/// Builds the next frame and runs what follows from a part being on screen.
pub fn draw(app: &mut App, cx: &mut Cx<App>) {
    use_app_composer::mount(app, cx);
    overlay_panels::mount(app, cx);
    let composer = use_app_composer::view(app);
    let on_main = app.on_main_screen();
    if on_main || app.screen.transcript_mounted {
        app.screen.transcript_mounted = true;
        draw_transcript(app, on_main.then_some(&composer), cx);
    }
    if !on_main {
        draw_overlay(app, composer);
    }
    let mut mounted = overlay_panels::mounted(app);
    mounted.extend(use_app_composer::mounted(app));
    app.focus.sync(&mounted);
    overlay_panels::drawn(app, cx);
    use_app_composer::drawn(app, cx);
}

fn draw_transcript(app: &mut App, composer: Option<&Element>, cx: &mut Cx<App>) {
    let summary = header_summary(app);
    let usage = usage_label(app);
    let App {
        services,
        state,
        session,
        derived,
        screen,
        ..
    } = app;
    let mut props = TranscriptShellProps {
        layout: *state.viewport.get(),
        auth_state: state.auth_status.get().state,
        workspace_label: &derived.workspace_label,
        workspace_root: Some(&services.workspace_root),
        runtime_summary: Some(&summary),
        logo_style: *state.startup_logo_style.get(),
        startup_animation: *state.startup_animation.get(),
        startup_header_middle_line: *state.startup_header_middle_line.get(),
        startup_model_label: Some(&derived.runtime_display.model_only_display),
        startup_usage_label: Some(&usage),
        static_events: session.drawn_static_events(),
        static_version: session.static_version(),
        active_events: session.drawn_active_events(),
        ui_state: &session.get().ui_state,
        composer,
        composer_rows: Some(derived.composer_rows),
        notice: state.theme_notice.get().as_deref(),
        verbose_mode: *state.verbose_mode.get(),
        clear_count: session.get().clear_count,
        repaint_generation: *state.static_repaint_generation.get(),
        visible: composer.is_some(),
        logo_image_id: screen.logo.id(),
        theme: &derived.theme,
        theme_name: &derived.theme_name,
        is_tty: services.output.is_tty,
        host: &services.host,
    };
    let clock = &*services.clock;
    let mut drawn = screen.transcript.render(&props, clock, &mut screen.caches);
    if let Ok(frame) = &drawn {
        let inputs = LogoGraphicInputs {
            frame: screen.transcript.logo_frame(),
            requested: *state.startup_logo_rendering.get(),
            enabled: frame.logo_graphic_wanted,
            size: frame
                .logo_size
                .map_or(STARTUP_LOGO_BASE_SIZE, |size| size.cells()),
            paused: props.layout.is_resizing,
            theme: props.theme,
            color_depth: services.output.color_bits,
        };
        screen
            .logo
            .update(&inputs, &screen.rasterizer, cx, |app| &mut app.screen.logo);
        if screen.logo.id() != props.logo_image_id {
            props.logo_image_id = screen.logo.id();
            drawn = screen.transcript.render(&props, clock, &mut screen.caches);
        }
    }
    let mut prepared = false;
    if drawn
        .as_ref()
        .is_ok_and(|frame| frame.history_reflow_pending)
    {
        prepared = prepare_history(
            &mut screen.transcript,
            &mut screen.caches,
            clock,
            props.host,
        );
        if prepared {
            drawn = screen.transcript.render(&props, clock, &mut screen.caches);
        }
    }
    let Ok(frame) = drawn else {
        // The reference ends with a stack trace here; its error boundary is the process.
        cx.exit(1);
        return;
    };
    let pending = frame.history_reflow_pending;
    let complete = std::mem::replace(&mut screen.history_pending, pending) && !pending;
    // The stand-in rows went into the scrollback; the complete history replaces them.
    if complete || prepared {
        screen.clear = Some(Clear::Transcript);
    }
}

/// Prepares the history of a long conversation for a new width, unless that takes longer than
/// a frame may wait. Returns whether it is complete.
fn prepare_history(
    transcript: &mut TranscriptState,
    caches: &mut TimelineMeasureCaches,
    clock: &dyn Clock,
    host: &ubume_core::Host,
) -> bool {
    let start = clock.instant();
    let ahead = Ahead {
        clock,
        due: AtomicU64::new(0),
    };
    while clock.instant().duration_since(start) < HISTORY_PATIENCE {
        let Some(due) = transcript.next_deadline() else {
            break;
        };
        ahead.due.store(due.to_bits(), Ordering::Relaxed);
        if transcript.step(&ahead, caches, host).is_err() {
            break;
        }
        if transcript.needs_render() {
            return true;
        }
    }
    false
}

fn draw_overlay(app: &mut App, composer: Element) {
    let mut part = std::mem::take(&mut app.screen.panels);
    let summary = header_summary(app);
    let update = update_notice(app);
    let props = AppShellProps {
        layout: *app.state.viewport.get(),
        auth_state: app.state.auth_status.get().state,
        workspace_label: &app.derived.workspace_label,
        runtime_summary: Some(&summary),
        header_config: HeaderConfig {
            show_provider: true,
            show_model: false,
            show_reasoning: false,
            show_context: false,
            ..app.state.settings.header
        },
        update_available: update.as_ref(),
        composer,
        composer_rows: app.derived.composer_rows,
        panel_hint: None,
        theme: &app.derived.theme,
        env: &app.services.host.env,
    };
    let columns = props.layout.cols;
    let shell = app_shell::view(props, |contexts| {
        overlay_panels::view(&mut part, app, contexts)
    });
    app.screen.panels = part;
    app.screen.overlay = render_frame(&shell, columns).lines;
}

/// Sends the frame last built to the terminal and sets the timers of what moves in it.
pub fn present(app: &mut App, cx: &mut Cx<App>) {
    let now = cx.now();
    let on_main = app.on_main_screen();
    let screen = &mut app.screen;
    let at_once = std::mem::take(&mut screen.at_once);
    let sent = if !on_main {
        cx.terminal.present(
            Frame::Overlay {
                rows: &screen.overlay,
            },
            now,
        )
    } else if let Some(frame) = screen.transcript.last_frame() {
        let frame = Frame::Main {
            generation: frame.generation,
            history: screen.transcript.history(),
            live: &frame.live,
            clear: screen.clear.take(),
            at_once,
        };
        cx.terminal.present(frame, now)
    } else {
        Ok(())
    };
    if sent.is_err() {
        cx.exit(crate::runtime::event_loop::HANGUP_EXIT_CODE);
        return;
    }
    let transcript = app.screen.transcript.next_deadline();
    set_timer(app, cx, Part::Transcript, transcript.filter(|_| on_main));
    let composer = use_app_composer::next_deadline(app);
    set_timer(app, cx, Part::Composer, composer);
    let overlay = overlay_panels::next_deadline(app);
    set_timer(app, cx, Part::Overlay, overlay);
}

/// Sets the timer of `part` to the time of day it next changes, if that is another one.
fn set_timer(app: &mut App, cx: &mut Cx<App>, part: Part, due: Option<Millis>) {
    let set = app.screen.timers.get(&part);
    if set.map(|(due, _)| *due) == due {
        return;
    }
    if let Some((_, timer)) = app.screen.timers.remove(&part) {
        cx.clear_timer(timer);
    }
    let Some(due) = due else { return };
    let wait = (due - app.services.clock.now_ms()).max(0.0).ceil();
    let delay = Duration::from_millis(wait as u64);
    let timer = cx.set_timeout(delay, move |app: &mut App, cx| {
        app.screen.timers.remove(&part);
        match part {
            Part::Transcript => {
                step_transcript(app, cx);
                app.redraw_transcript();
            }
            Part::Composer => {
                use_app_composer::poll(app, cx);
                app.redraw();
            }
            Part::Overlay => {
                overlay_panels::poll(app, cx);
                app.redraw();
            }
        }
    });
    app.screen.timers.insert(part, (due, timer));
}

fn step_transcript(app: &mut App, cx: &mut Cx<App>) {
    let App {
        services, screen, ..
    } = app;
    let stepped = screen
        .transcript
        .step(&*services.clock, &mut screen.caches, &services.host);
    if stepped.is_err() {
        cx.exit(1);
    }
}

/// Hands one read of the terminal to whoever listens. The order is the reference's: the keys
/// of the whole application first, then the panel or the composer that has the focus.
pub fn input(app: &mut App, cx: &mut Cx<App>, batch: Vec<Delivery>) {
    if batch.len() > 1 {
        app.session.keep_drawn_events();
    }
    let overlay = !app.on_main_screen();
    for delivery in batch {
        match delivery {
            Delivery::Reply { .. } => {}
            Delivery::Chunk(text) => {
                use_app_composer::chunk(app, cx, &text);
                if overlay {
                    overlay_panels::chunk(app, cx, &text);
                }
            }
            Delivery::Input { text, key } => {
                app.focus.on_input(&text);
                use_interrupt_keys::input(app, cx, &key);
                use_app_composer::input(app, cx, &key);
                if overlay {
                    overlay_panels::input(app, cx, &key);
                }
            }
        }
    }
}
