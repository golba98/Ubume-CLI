//! The settings screens' keys and what they do in the application: where the preferences lead,
//! what choosing a renderer saves, how the user settings and the Codexa settings are saved, and
//! what happens to answers that arrive late.

mod app_overlays;
mod app_support;
mod overlays_settings;

use std::fs;

use app_overlays::{Step, call, notices, run_script};
use overlays_settings::{
    At, at, at_typed, kitty_channel, machine, opening, run_timed, silent_channel, typed,
};
use ubume_cli::app::App;
use ubume_cli::app::overlays::settings;
use ubume_cli::runtime::event_loop::{Cx, Task};
use ubume_core::config::settings::{StartupLogoRendering, TerminalTitleMode, WorkspaceDisplayMode};
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::session::types::Screen;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_testkit::IsolatedEnv;

const DOWN: &str = "\x1b[B";
const UP: &str = "\x1b[A";
const LEFT: &str = "\x1b[D";
const RIGHT: &str = "\x1b[C";
const END: &str = "\x1b[F";
const HOME: &str = "\x1b[H";
const PAGE_DOWN: &str = "\x1b[6~";
const ENTER: &str = "\r";
const ESC: &str = "\x1b";

const CODEXA: &str = r#"{"activeRoute":{"providerId":"codexa-native","modelId":"codexa-934m-base","backendKind":"codexa-native-pytorch","reasoning":"none"},"providers":{"codexa-native":{"codexaNative":{"python":"/usr/bin/python3","generation":{"preset":"evaluation"}}}}}"#;

fn run(open: &str, keys: &[&str], providers: Option<&str>) -> (app_overlays::Ran, IsolatedEnv) {
    let sandbox = IsolatedEnv::new();
    let value = providers.map(|text| ubume_json::parse(text).expect("json"));
    let host = machine(&sandbox, value.as_ref(), &[]);
    let mut script = opening(open);
    script.extend(keys.iter().map(|key| typed(key)));
    (run_script(&host, 100, 30, script), sandbox)
}

fn screen_after(open: &str, keys: &[&str]) -> Screen {
    run(open, keys, None).0.screen
}

fn text(grid: &ubume_testkit::Grid) -> String {
    grid.text().join("\n")
}

fn repeat(key: &str, count: usize) -> Vec<&str> {
    vec![key; count]
}

// ─── Preferences ─────────────────────────────────────────────────────────────────────────

#[test]
fn each_preference_leads_to_its_screen() {
    let wanted = [
        Screen::StartupLogoPicker,
        Screen::StartupAnimationPicker,
        Screen::ThemePicker,
        Screen::StartupRenderingPicker,
        Screen::StartupHeaderPicker,
    ];
    for (index, screen) in wanted.into_iter().enumerate() {
        let mut keys = repeat(DOWN, index);
        keys.push(ENTER);
        assert_eq!(screen_after("/preferences", &keys), screen, "entry {index}");
    }
}

#[test]
fn escape_closes_the_preferences() {
    assert_eq!(screen_after("/preferences", &[ESC]), Screen::Main);
}

#[test]
fn the_theme_picker_returns_to_the_preferences() {
    let (ran, _sandbox) = run("/preferences", &[DOWN, DOWN, ENTER], None);
    assert_eq!(ran.screen, Screen::ThemePicker);
    assert_eq!(
        *ran.app.state.theme_picker_return_screen.get(),
        Screen::Preferences
    );
    let (ran, _sandbox) = run("/preferences", &[DOWN, DOWN, ENTER, ESC], None);
    assert_eq!(ran.screen, Screen::Preferences);
    assert_eq!(
        *ran.app.state.theme_picker_return_screen.get(),
        Screen::Main
    );
    let (ran, _sandbox) = run("/preferences", &[DOWN, DOWN, ENTER, ENTER], None);
    assert_eq!(ran.screen, Screen::Preferences);
    assert_eq!(
        *ran.app.state.theme_picker_return_screen.get(),
        Screen::Main
    );
}

#[test]
fn the_keys_move_through_the_entries() {
    let cases: [(&[&str], Screen); 6] = [
        (&[END], Screen::StartupHeaderPicker),
        (&[END, HOME], Screen::StartupLogoPicker),
        (&[UP, UP], Screen::StartupLogoPicker),
        (&["j", "j", "k", "j", "j"], Screen::StartupRenderingPicker),
        (&[PAGE_DOWN], Screen::StartupHeaderPicker),
        (&[END, DOWN, DOWN], Screen::StartupHeaderPicker),
    ];
    for (keys, screen) in cases {
        let mut all = keys.to_vec();
        all.push(ENTER);
        assert_eq!(screen_after("/preferences", &all), screen, "{keys:?}");
    }
}

#[test]
fn the_value_of_logo_rendering_follows_what_the_terminal_confirms() {
    let sandbox = IsolatedEnv::new();
    let host = machine(&sandbox, None, &[]);
    let channel = silent_channel();
    let late = channel.clone();
    let mut script: Vec<(u64, At)> = Vec::new();
    for (index, step) in opening("/preferences").into_iter().enumerate() {
        script.push((index as u64 * 10, step_action(step)));
    }
    script.push((300, At::Snap));
    script.push((
        400,
        at(move |app, _| {
            late.borrow_mut()
                .handle_reply("\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.35.2)\x1b\\");
            app.redraw();
        }),
    ));
    script.push((500, At::Snap));
    let ran = run_timed(&host, 100, 30, Some(24), Some(channel), script);
    let before = text(&ran.pictures[0]);
    let after = text(&ran.pictures[1]);
    assert!(before.contains("Logo Rendering     Solid Text"), "{before}");
    assert!(
        after.contains("Logo Rendering     Kitty Graphics"),
        "{after}"
    );
}

fn step_action(step: Step) -> At {
    match step {
        Step::Do(action) => At::Do(action),
        Step::Snap => At::Snap,
    }
}

// ─── Logo rendering ──────────────────────────────────────────────────────────────────────

#[test]
fn choosing_a_renderer_saves_it_and_returns_to_the_preferences() {
    let (ran, sandbox) = run(
        "/preferences",
        &[DOWN, DOWN, DOWN, ENTER, DOWN, ENTER],
        None,
    );
    assert_eq!(ran.screen, Screen::Preferences);
    assert_eq!(
        *ran.app.state.startup_logo_rendering.get(),
        StartupLogoRendering::Kitty
    );
    let saved =
        fs::read_to_string(sandbox.root().join("home/.ubume-settings.json")).expect("saved");
    assert!(
        saved.contains(r#""startup_logo_rendering": "kitty""#),
        "{saved}"
    );
}

#[test]
fn highlighting_and_closing_keep_the_saved_renderer() {
    let (ran, _sandbox) = run("/preferences", &[DOWN, DOWN, DOWN, ENTER, DOWN, DOWN], None);
    assert_eq!(ran.screen, Screen::StartupRenderingPicker);
    assert_eq!(
        *ran.app.state.startup_logo_rendering.get(),
        StartupLogoRendering::Auto
    );
    let (ran, _sandbox) = run("/preferences", &[DOWN, DOWN, DOWN, ENTER, DOWN, ESC], None);
    assert_eq!(ran.screen, Screen::Preferences);
    assert_eq!(
        *ran.app.state.startup_logo_rendering.get(),
        StartupLogoRendering::Auto
    );
}

#[test]
fn the_replay_item_and_r_keep_the_picker_open() {
    let (ran, _sandbox) = run(
        "/preferences",
        &[DOWN, DOWN, DOWN, ENTER, END, ENTER, "r"],
        None,
    );
    assert_eq!(ran.screen, Screen::StartupRenderingPicker);
}

#[test]
fn on_a_low_terminal_a_replay_shows_the_preview_alone() {
    let sandbox = IsolatedEnv::new();
    let host = machine(&sandbox, None, &[]);
    let mut script = opening("/preferences");
    for key in [DOWN, DOWN, DOWN, ENTER, "r"] {
        script.push(typed(key));
    }
    script.push(Step::Snap);
    script.push(typed(ESC));
    script.push(Step::Snap);
    script.push(typed(ESC));
    let ran = run_script(&host, 60, 10, script);
    let alone = text(&ran.pictures[0]);
    assert!(alone.contains("Ubume CLI v"), "{alone}");
    assert!(!alone.contains("Logo Rendering"), "{alone}");
    let list = text(&ran.pictures[1]);
    assert!(list.contains("Kitty Graphics"), "{list}");
    assert!(!list.contains("Ubume CLI v"), "{list}");
    assert_eq!(ran.screen, Screen::Preferences);
}

/// Opens the logo rendering picker. `then` runs in the turn after the one that opened it, when
/// the image of the preview is still being prepared on another thread.
fn picker_script(then: Option<Task<App>>, extra: Vec<(u64, At)>) -> Vec<(u64, At)> {
    let mut script: Vec<(u64, At)> = Vec::new();
    let mut time = 0;
    for step in opening("/preferences") {
        script.push((time, step_action(step)));
        time += 10;
    }
    for key in [DOWN, DOWN, DOWN] {
        script.push((time, at_typed(key)));
        time += 10;
    }
    let Step::Do(enter) = typed(ENTER) else {
        unreachable!("a key is a handler")
    };
    script.push((
        time,
        at(move |app, cx| {
            enter(app, cx);
            if let Some(then) = then {
                cx.next_turn(then);
            }
        }),
    ));
    script.extend(extra.into_iter().map(|(at, step)| (at + time, step)));
    script
}

#[test]
fn a_terminal_that_shows_images_gets_the_preview_as_one() {
    let sandbox = IsolatedEnv::new();
    let host = machine(&sandbox, None, &[]);
    let script = picker_script(None, vec![(500, At::Snap)]);
    let ran = run_timed(&host, 100, 30, Some(24), Some(kitty_channel()), script);
    let written = &ran.written[0];
    assert!(
        written.contains("\x1b_G"),
        "an image was handed to the terminal"
    );
    assert!(
        written.contains('\u{10EEEE}'),
        "placeholders mark where it is"
    );
}

#[test]
fn an_image_that_is_ready_after_the_panel_closed_is_dropped() {
    let sandbox = IsolatedEnv::new();
    let host = machine(&sandbox, None, &[]);
    let channel = kitty_channel();
    let close = typed(ESC);
    let script = picker_script(
        Some(Box::new(move |app, cx| {
            if let Step::Do(action) = close {
                action(app, cx);
            }
        })),
        vec![(1000, At::Snap)],
    );
    let ran = run_timed(&host, 100, 30, Some(24), Some(channel), script);
    assert_eq!(*ran.app.state.screen.get(), Screen::Preferences);
    assert!(
        !ran.written[0].contains('\u{10EEEE}'),
        "the image of a closed panel was drawn"
    );
}

#[test]
fn an_image_for_an_earlier_preview_is_not_given_to_a_later_one() {
    let sandbox = IsolatedEnv::new();
    let host = machine(&sandbox, None, &[]);
    // A replay in the next turn mounts a new preview while the first one's image is prepared;
    // its own image is drawn in the end.
    let replay = typed("r");
    let script = picker_script(
        Some(Box::new(move |app, cx| {
            if let Step::Do(action) = replay {
                action(app, cx);
            }
        })),
        vec![(1500, At::Snap)],
    );
    let ran = run_timed(&host, 100, 30, Some(24), Some(kitty_channel()), script);
    assert_eq!(*ran.app.state.screen.get(), Screen::StartupRenderingPicker);
    assert!(ran.written[0].contains('\u{10EEEE}'));
}

// ─── The application's settings ──────────────────────────────────────────────────────────

#[test]
fn saving_the_settings_changes_what_differs_and_closes_without_a_notice() {
    let (ran, _sandbox) = run("/settings", &[RIGHT, DOWN, RIGHT, DOWN, RIGHT, ENTER], None);
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(
        *ran.app.state.workspace_display_mode.get(),
        WorkspaceDisplayMode::Name
    );
    assert_eq!(
        *ran.app.state.terminal_title_mode.get(),
        TerminalTitleMode::Name
    );
    assert!(!*ran.app.state.show_busy_loader.get());
    assert!(notices(&ran.app).is_empty());
}

#[test]
fn the_option_cycle_wraps_and_the_row_stops_at_the_ends() {
    let (ran, _sandbox) = run("/settings", &[LEFT, ENTER], None);
    assert_eq!(
        *ran.app.state.workspace_display_mode.get(),
        WorkspaceDisplayMode::Simple
    );
    // Up at the first row and Down at the last stay where they are.
    let (ran, _sandbox) = run("/settings", &[UP, RIGHT, ENTER], None);
    assert_eq!(
        *ran.app.state.workspace_display_mode.get(),
        WorkspaceDisplayMode::Name
    );
    let (ran, _sandbox) = run("/settings", &[DOWN, DOWN, DOWN, DOWN, RIGHT, ENTER], None);
    assert!(!*ran.app.state.show_busy_loader.get());
}

#[test]
fn closing_the_settings_discards_the_draft() {
    let (ran, _sandbox) = run("/settings", &[RIGHT, DOWN, RIGHT, ESC], None);
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(
        *ran.app.state.workspace_display_mode.get(),
        WorkspaceDisplayMode::Dir
    );
    assert_eq!(
        *ran.app.state.terminal_title_mode.get(),
        TerminalTitleMode::Dir
    );
}

#[test]
fn the_active_route_picks_which_settings_component_is_shown() {
    let sandbox = IsolatedEnv::new();
    let plain = machine(&sandbox, None, &[]);
    let probe = |host: &ubume_core::Host| -> Option<String> {
        let app = app_support::app(host, &[]);
        settings::key(&app, Screen::SettingsPanel)
    };
    assert_eq!(probe(&plain).as_deref(), Some("settings"));
    let codexa = IsolatedEnv::new();
    let value = ubume_json::parse(CODEXA).expect("json");
    let host = machine(&codexa, Some(&value), &[]);
    assert_eq!(probe(&host).as_deref(), Some("codexa-native"));
    assert_eq!(
        settings::key(&app_support::app(&host, &[]), Screen::Preferences),
        None
    );
}

// ─── The Codexa settings ─────────────────────────────────────────────────────────────────

fn generation(saved: &ubume_json::Value) -> String {
    ubume_json::stringify(&saved["providers"]["codexa-native"]["codexaNative"]["generation"])
}

#[test]
fn saving_the_evaluation_preset_says_so_and_closes() {
    let (ran, sandbox) = run("/settings", &[ENTER], Some(CODEXA));
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(
        notices(&ran.app),
        [(
            "Codexa settings".to_string(),
            "Saved evaluation preset; applies to the next message.".to_string()
        )]
    );
    let _ = sandbox;
}

#[test]
fn saving_a_preset_replaces_every_field_and_keeps_the_rest_of_the_record() {
    let sandbox = IsolatedEnv::new();
    let value = ubume_json::parse(CODEXA).expect("json");
    let host = machine(&sandbox, Some(&value), &[]);
    let mut script = opening("/settings");
    script.push(typed(RIGHT));
    script.push(typed(ENTER));
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(
        notices(&ran.app),
        [(
            "Codexa settings".to_string(),
            "Saved conversation preset; applies to the next message.".to_string()
        )]
    );
    let file = get_provider_workspace_config_file(&host, &resolve_workspace_root(&host), false);
    let saved = ubume_json::parse(&fs::read_to_string(file).expect("saved")).expect("json");
    assert_eq!(
        generation(&saved),
        r#"{"preset":"conversation","max_new_tokens":128,"do_sample":true,"temperature":0.7,"top_p":0.9,"top_k":null,"repetition_penalty":1,"seed":42}"#
    );
    assert_eq!(
        ubume_json::stringify(&saved["providers"]["codexa-native"]["codexaNative"]["python"]),
        r#""/usr/bin/python3""#
    );
    assert_eq!(
        ubume_json::stringify(&saved["activeRoute"]["providerId"]),
        r#""codexa-native""#
    );
}

#[test]
fn saving_the_custom_preset_checks_and_keeps_the_chosen_fields() {
    let sandbox = IsolatedEnv::new();
    let value = ubume_json::parse(CODEXA).expect("json");
    let host = machine(&sandbox, Some(&value), &[]);
    let mut script = opening("/settings");
    // preset: custom; max new tokens 256; do sample true; top k 20.
    for key in [
        RIGHT, RIGHT, DOWN, RIGHT, DOWN, RIGHT, DOWN, DOWN, DOWN, RIGHT, ENTER,
    ] {
        script.push(typed(key));
    }
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(
        notices(&ran.app)[0].1,
        "Saved custom preset; applies to the next message."
    );
    let file = get_provider_workspace_config_file(&host, &resolve_workspace_root(&host), false);
    let saved = ubume_json::parse(&fs::read_to_string(file).expect("saved")).expect("json");
    assert_eq!(
        generation(&saved),
        r#"{"preset":"custom","max_new_tokens":256,"do_sample":true,"temperature":0.7,"top_p":0.9,"top_k":20,"repetition_penalty":1,"seed":42}"#
    );
}

#[test]
fn the_save_merges_into_the_newest_saved_choices() {
    let sandbox = IsolatedEnv::new();
    let value = ubume_json::parse(CODEXA).expect("json");
    let host = machine(&sandbox, Some(&value), &[]);
    let mut script = opening("/settings");
    // A change of the saved choices that is not drawn yet when Enter is pressed.
    script.push(call(|app: &mut App, cx: &mut Cx<App>| {
        app.state.provider_workspace_config.update(|config| {
            let mut next = config.clone();
            next.workspace_default_provider_id =
                Some(ubume_core::provider_launcher::types::ProviderId::Local);
            next
        });
        let Step::Do(enter) = typed(ENTER) else {
            return;
        };
        enter(app, cx);
    }));
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::Main);
    let file = get_provider_workspace_config_file(&host, &resolve_workspace_root(&host), false);
    let saved = ubume_json::parse(&fs::read_to_string(file).expect("saved")).expect("json");
    assert_eq!(
        ubume_json::stringify(&saved["workspaceDefaultProviderId"]),
        r#""local""#,
        "the newest choices were kept"
    );
}

#[test]
fn a_failed_save_is_an_error_notice_and_the_panel_stays() {
    let sandbox = IsolatedEnv::new();
    let value = ubume_json::parse(CODEXA).expect("json");
    let host = machine(&sandbox, Some(&value), &[]);
    let file = get_provider_workspace_config_file(&host, &resolve_workspace_root(&host), false);
    let mut script = opening("/settings");
    let blocked = file.clone();
    script.push(call(move |_, _| {
        fs::remove_file(&blocked).expect("removed");
        fs::create_dir(&blocked).expect("blocked by a folder");
    }));
    script.push(typed(ENTER));
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::SettingsPanel);
    let said = notices(&ran.app);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, "Codexa settings");
    assert!(said[0].1.starts_with("Error: "), "{}", said[0].1);
    assert!(said[0].1.contains(&file), "{}", said[0].1);
    let shown = text(&ran.pictures[0]);
    assert!(shown.contains("Codexa Native generation"), "{shown}");
}

#[test]
fn invalid_settings_show_a_line_and_no_key_works_until_they_are_valid() {
    let invalid = r#"{"activeRoute":{"providerId":"codexa-native","modelId":"codexa-934m-base","backendKind":"codexa-native-pytorch","reasoning":"none"},"providers":{"codexa-native":{"codexaNative":{"generation":{"temperature":-1}}}}}"#;
    let sandbox = IsolatedEnv::new();
    let value = ubume_json::parse(invalid).expect("json");
    let host = machine(&sandbox, Some(&value), &[]);
    let mut script = opening("/settings");
    for key in [DOWN, RIGHT, ENTER, ESC] {
        script.push(typed(key));
    }
    script.push(Step::Snap);
    // The saved settings become valid: the form mounts, from the values then.
    script.push(call(|app: &mut App, _| {
        app.state.provider_workspace_config.update(|config| {
            let mut next = config.clone();
            if let Some(providers) = &mut next.providers
                && let Some(entry) = providers
                    .get_mut(&ubume_core::provider_launcher::types::ProviderId::CodexaNative)
            {
                entry.codexa_native = None;
            }
            next
        });
    }));
    script.push(Step::Snap);
    let ran = run_script(&host, 100, 30, script);
    assert_eq!(ran.screen, Screen::SettingsPanel);
    assert!(notices(&ran.app).is_empty());
    let first = text(&ran.pictures[0]);
    assert!(
        first.contains("Invalid Codexa generation settings."),
        "{first}"
    );
    let second = text(&ran.pictures[1]);
    assert!(second.contains("Codexa Native generation"), "{second}");
    assert!(second.contains("[evaluation]"), "{second}");
}
