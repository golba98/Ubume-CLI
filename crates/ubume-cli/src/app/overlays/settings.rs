//! The overlays of the application's own settings: the preferences with the logo rendering, the
//! user settings and the Codexa settings.
//!
//! Port of the parts of `src/app/overlays/OverlayPanels.tsx` for the `preferences`,
//! `startup-rendering-picker` and `settings-panel` screens. The three pickers the preferences
//! open (`startup-logo-picker`, `startup-animation-picker`, `startup-header-picker`) are in
//! [`super::choices`]; the theme picker returns here through `theme_picker_return_screen`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ubume_core::Millis;
use ubume_core::config::settings::{
    StartupLogoStyle, TerminalTitleMode, USER_SETTING_DEFINITIONS, UserSettingValues,
    WorkspaceDisplayMode, format_busy_loader_setting_value, format_startup_logo_style_label,
    format_theme_label, format_workspace_branding_path, parse_busy_loader_setting_value,
};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::session::types::Screen;
use ubume_core::terminal::startup_graphics::{
    GraphicsCapabilities, NO_GRAPHICS, logo_renderer_status,
};
use ubume_core::version::channel::{app_version, format_ubume_version_label};
use ubume_json::{Object, Tri, Value};
use ubume_layout::Element;
use ubume_term::input::KeyInput;
use ubume_ui::chrome::app_shell::PanelContexts;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::layout::LayoutMode;
use ubume_ui::panels::codexa_settings_panel::{
    CODEXA_SETTINGS_TITLE, CodexaSettingsForm, codexa_settings_form, invalid_view,
    save_codexa_settings,
};
use ubume_ui::panels::logo_rendering_panel::{
    LogoRenderingPanelAction, LogoRenderingPanelProps, LogoRenderingPanelState,
    view as rendering_view,
};
use ubume_ui::panels::preferences_panel::{
    PreferencesEntry, PreferencesPanelAction, PreferencesPanelProps, PreferencesPanelState,
    PreferencesTarget, view as preferences_view,
};
use ubume_ui::panels::settings_panel::{
    DEFAULT_SETTINGS_TITLE, SettingRow, SettingValues, SettingsPanelAction, SettingsPanelProps,
    SettingsPanelState, view as settings_view,
};
use ubume_ui::render::use_startup_logo_graphic::LogoGraphicUpdate;
use ubume_ui::timeline::measure::startup_branding_rows::{IntroDetails, IntroRenderTimelineItem};

use super::overlay_panels::{answer, next_mount};
use super::panel::Panel;
use crate::app::logo_images;
use crate::app::screen::{header_summary, usage_label};
use crate::app::settings::use_runtime_settings::update_provider_workspace_config;
use crate::app::settings::use_settings::save_settings_from_panel;
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// The key the component of `screen` is given, when the screen is one of this file's and its
/// component has one.
///
/// The settings screen shows one of two components, which React tells apart by their type: the
/// Codexa settings while the active route is `codexa-native`, the application's otherwise.
pub fn key(app: &App, screen: Screen) -> Option<String> {
    (screen == Screen::SettingsPanel).then(|| {
        if codexa_route(app) {
            "codexa-native"
        } else {
            "settings"
        }
        .to_string()
    })
}

/// The panel `screen` shows, when it is one of this file's.
pub fn open(app: &App, screen: Screen) -> Option<Box<dyn Panel>> {
    match screen {
        Screen::Preferences => Some(Box::new(Preferences::new())),
        Screen::StartupRenderingPicker => Some(Box::new(Rendering::new(app))),
        Screen::SettingsPanel if codexa_route(app) => Some(Box::new(CodexaSettings::new(app))),
        Screen::SettingsPanel => Some(Box::new(UserSettings::new(app))),
        _ => None,
    }
}

fn codexa_route(app: &App) -> bool {
    app.derived.active_route.provider_id.id() == "codexa-native"
}

/// What the terminal confirmed for startup images, as the channel holds it now.
fn read_capabilities(cx: &Cx<App>) -> GraphicsCapabilities {
    cx.terminal.graphics().map_or(NO_GRAPHICS, |channel| {
        channel.borrow().capabilities().clone()
    })
}

fn true_color(app: &App) -> bool {
    app.services
        .output
        .color_bits
        .is_some_and(|depth| depth >= 24)
}

// ─── Preferences ─────────────────────────────────────────────────────────────────────────

/// The preferences list.
struct Preferences {
    state: PreferencesPanelState,
    drawn: PreferencesPanelState,
    /// What the terminal confirmed for images, as of the last drawing.
    capabilities: GraphicsCapabilities,
}

impl Preferences {
    fn new() -> Preferences {
        let state = PreferencesPanelState::new();
        Preferences {
            drawn: state.clone(),
            state,
            capabilities: NO_GRAPHICS,
        }
    }

    /// The five entries, from the application as last drawn.
    fn entries(&self, app: &App) -> Vec<PreferencesEntry> {
        let state = &app.state;
        let entry =
            |id: &str, label: &str, value: String, target: PreferencesTarget| PreferencesEntry {
                id: id.to_string(),
                label: label.to_string(),
                value,
                section: None,
                target,
            };
        vec![
            entry(
                "startup-logo",
                "Startup Logo",
                format_startup_logo_style_label(state.startup_logo_style.get().id()).to_string(),
                PreferencesTarget::StartupLogoPicker,
            ),
            entry(
                "startup-animation",
                "Startup Animation",
                if *state.startup_animation.get() {
                    "Enabled"
                } else {
                    "Disabled"
                }
                .to_string(),
                PreferencesTarget::StartupAnimationPicker,
            ),
            entry(
                "color-theme",
                "Color Theme",
                format_theme_label(&state.theme_selection.get().committed_theme).to_string(),
                PreferencesTarget::ThemePicker,
            ),
            entry(
                "startup-rendering",
                "Logo Rendering",
                logo_renderer_status(
                    *state.startup_logo_rendering.get(),
                    &self.capabilities,
                    true_color(app),
                ),
                PreferencesTarget::StartupRenderingPicker,
            ),
            PreferencesEntry {
                section: Some("Startup Header".to_string()),
                ..entry(
                    "startup-header",
                    "Middle Line",
                    state.startup_header_middle_line.get().label().to_string(),
                    PreferencesTarget::StartupHeaderPicker,
                )
            },
        ]
    }
}

impl Panel for Preferences {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::PreferencesPanel.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        let entries = self.entries(app);
        let props = PreferencesPanelProps {
            entries: &entries,
            focused: app.is_focused(FocusTargetId::PreferencesPanel),
        };
        preferences_view(
            &props,
            &self.state,
            &app.derived.theme,
            Some(&room.panel_layout),
        )
    }

    fn drawn(&mut self, app: &mut App, cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        let capabilities = read_capabilities(cx);
        if capabilities != self.capabilities {
            self.capabilities = capabilities;
            app.redraw();
        }
        let entries = self.entries(app);
        self.state
            .sync_render(&entries, room.map(|room| &room.panel_layout));
        self.drawn = self.state.clone();
    }

    fn input(
        &mut self,
        app: &mut App,
        _cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let entries = self.entries(app);
        let props = PreferencesPanelProps {
            entries: &entries,
            focused: app.is_focused(FocusTargetId::PreferencesPanel),
        };
        let layout = room.map(|room| &room.panel_layout);
        for action in self
            .state
            .input(&self.drawn, &key.input, &key.key, &props, layout)
        {
            match action {
                PreferencesPanelAction::Select(entry) => select_entry(app, &entry),
                PreferencesPanelAction::Cancel => app.state.screen.set(Screen::Main),
            }
        }
    }
}

/// Opens what an entry leads to. The theme picker commits through the same path as `/theme`
/// and comes back to the preferences afterwards.
fn select_entry(app: &mut App, entry: &PreferencesEntry) {
    if entry.target == PreferencesTarget::ThemePicker {
        app.state
            .theme_picker_return_screen
            .set(Screen::Preferences);
        app.state.screen.set(Screen::ThemePicker);
        return;
    }
    if let Some(screen) = Screen::from_id(entry.target.id()) {
        app.state.screen.set(screen);
    }
}

// ─── Logo rendering ──────────────────────────────────────────────────────────────────────

/// The logo rendering picker with its live preview.
struct Rendering {
    state: LogoRenderingPanelState,
    drawn: LogoRenderingPanelState,
    /// The number of this panel's mounting, which answers from other threads carry back.
    mount: u64,
    /// Which focusable part is mounted: `Some(true)` the preview-only keys, `Some(false)` the
    /// list, `None` before the first commit.
    keys: Option<bool>,
    capabilities: GraphicsCapabilities,
    /// The frames being prepared ahead, for the thread doing it; 0 stops it.
    warming: Arc<AtomicU64>,
    /// Counts the previews that were mounted: a replay or a layout without the preview ends one
    /// and starts the next. An image prepared for an earlier preview is not given to a later one,
    /// whose preparation numbers start again.
    epoch: u64,
    /// The replay count and whether a preview was mounted at the last commit.
    preview: (u64, bool),
}

impl Rendering {
    fn new(app: &App) -> Rendering {
        let state = LogoRenderingPanelState::new(*app.state.startup_logo_rendering.get());
        Rendering {
            drawn: state.clone(),
            state,
            mount: next_mount(app),
            keys: None,
            capabilities: NO_GRAPHICS,
            warming: Arc::default(),
            epoch: 0,
            preview: (0, false),
        }
    }
}

/// The header the preview draws: the actual workspace, provider, model and usage.
fn preview_item(app: &App) -> IntroRenderTimelineItem {
    let host = &app.services.host;
    IntroRenderTimelineItem {
        key: "startup-preview".to_string(),
        padded: false,
        intro: IntroDetails {
            version: format_ubume_version_label(app_version(), &host.env),
            layout_mode: LayoutMode::Regular,
            startup_header_mode: None,
            auth_label: String::new(),
            workspace_label: String::new(),
            provider_label: Tri::Value(header_summary(app).provider_label),
            model_label: Tri::Absent,
            middle_line: Some(*app.state.startup_header_middle_line.get()),
            startup_model_label: Tri::Value(app.derived.runtime_display.model_only_display.clone()),
            usage_label: Tri::Value(usage_label(app)),
            workspace_path: Tri::Value(format_workspace_branding_path(
                &app.services.workspace_root,
                host,
            )),
            logo_style: Some(StartupLogoStyle::Minimal),
            logo_size: Tri::Absent,
            header_layout: None,
        },
    }
}

fn rendering_props<'a>(
    app: &App,
    item: &'a IntroRenderTimelineItem,
    capabilities: &'a GraphicsCapabilities,
) -> LogoRenderingPanelProps<'a> {
    LogoRenderingPanelProps {
        value: *app.state.startup_logo_rendering.get(),
        item,
        animation: *app.state.startup_animation.get(),
        animation_disabled: app.services.host.env.get("UBUME_NO_STARTUP_ANIMATION") == Some("1"),
        capabilities,
        color_depth: app.services.output.color_bits,
        focused: app.is_focused(FocusTargetId::StartupRenderingPicker),
    }
}

impl Rendering {
    /// Commits the state as React commits a render: mounts what the state asks for and starts
    /// the work the preview image needs. Draws again when anything that shows changed.
    fn commit(&mut self, app: &mut App, cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        let capabilities = read_capabilities(cx);
        let mut redraw = capabilities != self.capabilities;
        self.capabilities = capabilities;
        let item = preview_item(app);
        let props = rendering_props(app, &item, &self.capabilities);
        let shared = cx.terminal.graphics().cloned();
        let mut guard = shared.as_ref().map(|channel| channel.borrow_mut());
        let commit = self.state.commit(
            &props,
            room.map(|room| &room.panel_layout),
            &app.derived.theme,
            guard.as_deref_mut(),
            app.services.clock.now_ms(),
        );
        drop(guard);
        self.keys = Some(self.state.preview_only());
        redraw |= commit.focus;
        let preview = (self.state.replays(), self.state.graphic_mut().is_some());
        if preview.0 != self.preview.0 || (self.preview.1 && !preview.1) {
            self.epoch += 1;
        }
        self.preview = preview;
        redraw |= self.state != self.drawn;
        self.drawn = self.state.clone();
        self.start_work(app, cx, commit.graphic);
        if redraw {
            app.redraw();
        }
    }

    /// Starts what the preview image asks for: the terminal query, the image on another thread
    /// and the frames ahead. An answer reaches this panel only while it is on screen.
    fn start_work(&mut self, app: &mut App, cx: &mut Cx<App>, work: LogoGraphicUpdate) {
        let (mount, epoch) = (self.mount, self.epoch);
        let rasterizer = Arc::clone(&app.screen.rasterizer);
        let graphic = self.state.graphic_mut();
        let wanted = |token| graphic.is_some_and(|graphic| graphic.warming(token));
        logo_images::start(
            work,
            &rasterizer,
            &self.warming,
            wanted,
            cx,
            move |app, cx, done| {
                let Some(channel) = cx.terminal.graphics().cloned() else {
                    return;
                };
                answer::<Rendering>(app, cx, mount, |panel, _, _| {
                    if panel.epoch != epoch {
                        return;
                    }
                    if let Some(graphic) = panel.state.graphic_mut() {
                        graphic.complete(done.token, done.image, &mut channel.borrow_mut());
                    }
                });
            },
        );
    }
}

impl Panel for Rendering {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        let part = match self.keys {
            None => return Vec::new(),
            Some(true) => "preview-keys",
            Some(false) => "list",
        };
        vec![Mounted {
            key: part.to_string(),
            ..Mounted::new(FocusTargetId::StartupRenderingPicker.id(), true)
        }]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        let item = preview_item(app);
        let props = rendering_props(app, &item, &self.capabilities);
        rendering_view(
            &props,
            &self.state,
            &app.derived.theme,
            Some(&room.panel_layout),
        )
    }

    fn drawn(&mut self, app: &mut App, cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        self.commit(app, cx, room);
    }

    fn input(
        &mut self,
        app: &mut App,
        _cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let item = preview_item(app);
        let props = rendering_props(app, &item, &self.capabilities);
        let actions = self.state.input(
            &self.drawn,
            &key.input,
            &key.key,
            &props,
            room.map(|room| &room.panel_layout),
        );
        for action in actions {
            match action {
                LogoRenderingPanelAction::Select(value) => {
                    app.state.startup_logo_rendering.set(value);
                    app.state.screen.set(Screen::Preferences);
                }
                LogoRenderingPanelAction::Cancel => app.state.screen.set(Screen::Preferences),
            }
        }
    }

    fn next_deadline(&self, _app: &App) -> Option<Millis> {
        self.state.next_deadline()
    }

    fn poll(&mut self, app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        self.state.fire(app.services.clock.now_ms());
    }

    fn unmount(&mut self, _app: &mut App, _cx: &mut Cx<App>) {
        if let Some(graphic) = self.state.graphic_mut() {
            graphic.unmount();
        }
        self.warming.store(0, Ordering::Relaxed);
    }
}

// ─── The application's settings ──────────────────────────────────────────────────────────

/// The three user settings as the form holds them: what the application shows now.
fn current_user_settings(app: &App) -> SettingValues {
    let state = &app.state;
    [
        (
            "workspaceDisplayMode",
            state.workspace_display_mode.get().id().to_string(),
        ),
        (
            "terminalTitleMode",
            state.terminal_title_mode.get().id().to_string(),
        ),
        (
            "showBusyLoader",
            format_busy_loader_setting_value(*state.show_busy_loader.get()).to_string(),
        ),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// The form's values read back as the settings they stand for. A value the form cannot hold
/// leaves the setting as drawn.
fn user_setting_values(app: &App, values: &SettingValues) -> UserSettingValues {
    let state = &app.state;
    let text = |key: &str| values.get(key).map(String::as_str);
    UserSettingValues {
        workspace_display_mode: text("workspaceDisplayMode")
            .and_then(WorkspaceDisplayMode::from_id)
            .unwrap_or(*state.workspace_display_mode.get()),
        terminal_title_mode: text("terminalTitleMode")
            .and_then(TerminalTitleMode::from_id)
            .unwrap_or(*state.terminal_title_mode.get()),
        show_busy_loader: text("showBusyLoader").map_or(
            *state.show_busy_loader.get(),
            parse_busy_loader_setting_value,
        ),
    }
}

fn user_rows() -> Vec<SettingRow> {
    USER_SETTING_DEFINITIONS
        .iter()
        .map(SettingRow::from)
        .collect()
}

/// The settings form for the application's own settings.
struct UserSettings {
    state: SettingsPanelState,
    drawn: SettingsPanelState,
}

impl UserSettings {
    fn new(app: &App) -> UserSettings {
        let state = SettingsPanelState::new(&current_user_settings(app));
        UserSettings {
            drawn: state.clone(),
            state,
        }
    }
}

impl Panel for UserSettings {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::SettingsPanel.id(), true)]
    }

    fn view(&mut self, app: &App, _room: &PanelContexts) -> Element {
        let rows = user_rows();
        let props = SettingsPanelProps {
            title: DEFAULT_SETTINGS_TITLE,
            settings: &rows,
            focused: app.is_focused(FocusTargetId::SettingsPanel),
        };
        settings_view(&props, &self.state, &app.derived.theme)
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
        let rows = user_rows();
        let props = SettingsPanelProps {
            title: DEFAULT_SETTINGS_TITLE,
            settings: &rows,
            focused: app.is_focused(FocusTargetId::SettingsPanel),
        };
        for action in self.state.input(&self.drawn, &key.key, &props) {
            match action {
                SettingsPanelAction::Save(values) => {
                    let next = user_setting_values(app, &values);
                    save_settings_from_panel(app, cx, next);
                }
                SettingsPanelAction::Cancel => app.state.screen.set(Screen::Main),
            }
        }
    }
}

// ─── The Codexa settings ─────────────────────────────────────────────────────────────────

/// The saved `codexaNative` record, as last drawn.
fn codexa_options(app: &App) -> Option<&Object> {
    app.state
        .provider_workspace_config
        .get()
        .providers
        .as_ref()?
        .get(&ProviderId::CodexaNative)?
        .codexa_native
        .as_ref()
}

/// The generation settings form of the `codexa-native` provider. The form is the settings form
/// of the reference, mounted while the saved settings are valid: when they are not, an error
/// line takes its place and nothing takes the focus.
struct CodexaSettings {
    /// The form's state now and as last drawn: present while the form is mounted.
    form: Option<(SettingsPanelState, SettingsPanelState)>,
}

impl CodexaSettings {
    fn new(app: &App) -> CodexaSettings {
        let mut panel = CodexaSettings { form: None };
        panel.mount_form(codexa_settings_form(codexa_options(app)).as_ref());
        panel
    }

    /// Mounts the form when the saved settings became valid, unmounts it when they became
    /// invalid.
    fn mount_form(&mut self, form: Option<&CodexaSettingsForm>) {
        match (form, &self.form) {
            (Some(form), None) => {
                let state = SettingsPanelState::new(&form.values);
                self.form = Some((state.clone(), state));
            }
            (None, Some(_)) => self.form = None,
            _ => {}
        }
    }
}

impl Panel for CodexaSettings {
    fn mounted(&self, app: &App) -> Vec<Mounted> {
        match codexa_settings_form(codexa_options(app)) {
            Some(_) => vec![Mounted::new(FocusTargetId::SettingsPanel.id(), true)],
            None => Vec::new(),
        }
    }

    fn view(&mut self, app: &App, _room: &PanelContexts) -> Element {
        let form = codexa_settings_form(codexa_options(app));
        self.mount_form(form.as_ref());
        match (form, &self.form) {
            (Some(form), Some((state, _))) => {
                let props = SettingsPanelProps {
                    title: CODEXA_SETTINGS_TITLE,
                    settings: &form.settings,
                    focused: app.is_focused(FocusTargetId::SettingsPanel),
                };
                settings_view(&props, state, &app.derived.theme)
            }
            _ => invalid_view(),
        }
    }

    fn drawn(&mut self, app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        let form = codexa_settings_form(codexa_options(app));
        self.mount_form(form.as_ref());
        if let Some((state, drawn)) = &mut self.form {
            *drawn = state.clone();
        }
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        _room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let Some(form) = codexa_settings_form(codexa_options(app)) else {
            return;
        };
        let Some((state, drawn)) = &mut self.form else {
            return;
        };
        let props = SettingsPanelProps {
            title: CODEXA_SETTINGS_TITLE,
            settings: &form.settings,
            focused: app.is_focused(FocusTargetId::SettingsPanel),
        };
        for action in state.input(drawn, &key.key, &props) {
            match action {
                SettingsPanelAction::Save(draft) => save_codexa(app, cx, &draft),
                SettingsPanelAction::Cancel => app.state.screen.set(Screen::Main),
            }
        }
    }
}

/// Saves the Codexa generation settings the form holds: merges them into the newest saved
/// provider configuration and says which preset was saved. A failure to save is an error
/// notice and the panel stays open.
fn save_codexa(app: &mut App, _cx: &mut Cx<App>, draft: &SettingValues) {
    let options = codexa_options(app).cloned();
    let next = match save_codexa_settings(options.as_ref(), draft) {
        Ok(next) => next,
        Err(message) => {
            app.append_event(
                Notice::Error,
                "Codexa settings",
                &format!("Error: {message}"),
            );
            return;
        }
    };
    let preset = match next
        .get("generation")
        .and_then(|generation| generation.get("preset"))
    {
        Some(Value::String(preset)) => preset.clone(),
        _ => "undefined".to_string(),
    };
    let saved = update_provider_workspace_config(app, |latest| {
        let mut config = latest.clone();
        let providers = config.providers.get_or_insert_with(Default::default);
        providers
            .entry(ProviderId::CodexaNative)
            .or_default()
            .codexa_native = Some(next);
        config
    });
    match saved {
        Ok(()) => {
            app.append_event(
                Notice::System,
                "Codexa settings",
                &format!("Saved {preset} preset; applies to the next message."),
            );
            app.state.screen.set(Screen::Main);
        }
        Err(message) => {
            app.append_event(
                Notice::Error,
                "Codexa settings",
                &format!("Error: {message}"),
            );
        }
    }
}
