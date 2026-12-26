//! Replays `parity/core/config_files_disk.ts`: loads, saves and mode saves against real
//! files, with another copy of the app editing the settings file between them, comparing
//! the exact bytes of every file and the names in both folders after every step. Also ports
//! the file cases of `src/config/persistence.test.ts` and checks that each app reads what
//! the other wrote.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use ubume_core::config::layered_config::parse_toml_document;
use ubume_core::config::persistence::{
    AppSettings, SettingsStore, get_default_settings, save_runtime_mode_preference,
};
use ubume_core::config::settings::{Mode, WorkspaceDisplayMode};
use ubume_core::{Env, Host, Platform};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
enum FileState {
    Dir { dir: bool },
    Text { text: String },
    Hex { hex: String },
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

fn write_state(path: &Path, state: &Option<FileState>) {
    if path.is_dir() {
        fs::remove_dir_all(path).unwrap();
    } else if path.exists() {
        fs::remove_file(path).unwrap();
    }
    match state {
        None => {}
        Some(FileState::Dir { .. }) => fs::create_dir_all(path).unwrap(),
        Some(FileState::Text { text }) => fs::write(path, text).unwrap(),
        Some(FileState::Hex { hex }) => fs::write(path, hex_bytes(hex)).unwrap(),
    }
}

fn read_state(path: &Path) -> Option<FileState> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.is_dir() {
        return Some(FileState::Dir { dir: true });
    }
    let bytes = fs::read(path).unwrap();
    Some(match String::from_utf8(bytes) {
        Ok(text) => FileState::Text { text },
        Err(error) => FileState::Hex {
            hex: error
                .into_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        },
    })
}

fn listing(dir: &Path) -> Option<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Some(names)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Initial {
    codex_is_file: bool,
    settings: Option<FileState>,
    legacy: Option<FileState>,
    config: Option<FileState>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    op: String,
    result: Option<String>,
    settings: Option<String>,
    state: Option<FileState>,
    mode: Option<String>,
    plan_mode: Option<bool>,
    #[serde(rename = "settings_file")]
    settings_file: Option<FileState>,
    #[serde(rename = "legacy_file")]
    legacy_file: Option<FileState>,
    #[serde(rename = "config_file")]
    config_file: Option<FileState>,
    home: Option<Vec<String>>,
    codex: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Case {
    initial: Initial,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Interop {
    written: String,
    loaded: String,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
    interop: Option<Interop>,
}

/// A home and a Codex home inside `dir`, with the host pointing at them.
struct Folders {
    home: PathBuf,
    codex: PathBuf,
    host: Host,
}

fn folders(dir: &Path) -> Folders {
    let home = dir.join("home");
    let codex = dir.join("codex");
    fs::create_dir_all(&home).unwrap();
    let platform = Platform::current();
    let env = Env::from_pairs(
        platform,
        [
            ("HOME", home.to_str().unwrap()),
            ("USERPROFILE", home.to_str().unwrap()),
            ("CODEX_HOME", codex.to_str().unwrap()),
        ],
    );
    let host = Host::new(platform, env, home.to_str().unwrap(), dir.to_str().unwrap());
    Folders { home, codex, host }
}

#[cfg(unix)]
#[test]
fn settings_files_are_read_and_written_as_the_reference_does() {
    replay("config_files_disk.json");
}

/// Loads, another copy's edits and saves of custom themes, whose keys include the names
/// JavaScript objects inherit.
#[cfg(unix)]
#[test]
fn custom_themes_edited_by_two_copies_merge_as_in_the_reference() {
    replay("config_files_disk_themes.json");
}

#[cfg(unix)]
fn replay(name: &str) {
    let golden: Golden = load_golden("core", name);
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let temporary = tempfile::tempdir().unwrap();
        let Folders { home, codex, host } = folders(temporary.path());
        if case.initial.codex_is_file {
            fs::write(&codex, "blocked").unwrap();
        } else {
            fs::create_dir_all(&codex).unwrap();
        }
        let settings_file = home.join(".ubume-settings.json");
        let legacy_file = home.join(".codexa-settings.json");
        let config_file = codex.join("config.toml");
        write_state(&settings_file, &case.initial.settings);
        write_state(&legacy_file, &case.initial.legacy);
        if !case.initial.codex_is_file {
            write_state(&config_file, &case.initial.config);
        }

        let mut store = SettingsStore::new();
        for (number, step) in case.steps.iter().enumerate() {
            let what =
                |field: &str| format!("{field} after step {number} ({}) of case {index}", step.op);
            match step.op.as_str() {
                "load" => {
                    let loaded = store.load_settings(&host);
                    report.check(
                        || what("loaded settings"),
                        Some(ubume_json::to_string(&loaded).unwrap()),
                        step.result.clone(),
                    );
                }
                "save" => {
                    let text = step.settings.as_deref().unwrap();
                    let settings: AppSettings = ubume_json::from_str(text).unwrap();
                    store.save_settings(&host, &settings);
                }
                "external" => write_state(&settings_file, &step.state),
                "mode" => save_runtime_mode_preference(
                    &host,
                    Mode::from_id(step.mode.as_deref().unwrap()).unwrap(),
                    step.plan_mode.unwrap(),
                ),
                "toml" => {
                    if !case.initial.codex_is_file {
                        write_state(&config_file, &step.state);
                    }
                }
                other => panic!("unknown step {other}"),
            }
            report.check(
                || what("settings file"),
                read_state(&settings_file),
                step.settings_file.clone(),
            );
            report.check(
                || what("legacy settings file"),
                read_state(&legacy_file),
                step.legacy_file.clone(),
            );
            if !case.initial.codex_is_file {
                report.check(
                    || what("config.toml"),
                    read_state(&config_file),
                    step.config_file.clone(),
                );
            }
            report.check(|| what("home folder"), listing(&home), step.home.clone());
            report.check(|| what("Codex home"), listing(&codex), step.codex.clone());
        }
    }
    report.finish(name);
}

fn read_toml(path: &Path) -> ubume_json::Object {
    parse_toml_document(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn persists_auto_and_plan_choices_while_preserving_unrelated_codex_config() {
    let temporary = tempfile::tempdir().unwrap();
    let Folders { codex, host, .. } = folders(temporary.path());
    fs::create_dir_all(&codex).unwrap();
    let config = codex.join("config.toml");
    fs::write(
        &config,
        "model = \"kept-model\"\n[ubume]\nbackend = \"openai-native\"\n",
    )
    .unwrap();
    save_runtime_mode_preference(&host, Mode::AutoEdit, false);
    let parsed = read_toml(&config);
    assert_eq!(parsed["model"], "kept-model");
    assert_eq!(
        parsed["ubume"],
        json!({"backend": "openai-native", "mode": "auto-edit", "plan_mode": false})
    );

    save_runtime_mode_preference(&host, Mode::AutoEdit, true);
    assert_eq!(read_toml(&config)["ubume"]["plan_mode"], true);
}

#[test]
fn mode_persistence_seeds_ubume_from_a_pre_rename_codexa_table_without_rewriting_it() {
    let temporary = tempfile::tempdir().unwrap();
    let Folders { codex, host, .. } = folders(temporary.path());
    fs::create_dir_all(&codex).unwrap();
    let config = codex.join("config.toml");
    fs::write(
        &config,
        "[codexa]\nbackend = \"codex-subprocess\"\nmode = \"suggest\"\n",
    )
    .unwrap();
    save_runtime_mode_preference(&host, Mode::AutoEdit, false);
    let parsed = read_toml(&config);
    assert_eq!(
        parsed["codexa"],
        json!({"backend": "codex-subprocess", "mode": "suggest"})
    );
    assert_eq!(
        parsed["ubume"],
        json!({"backend": "codex-subprocess", "mode": "auto-edit", "plan_mode": false})
    );

    // Repeating the save only updates [ubume]; the legacy table is never written again.
    save_runtime_mode_preference(&host, Mode::FullAuto, true);
    let parsed = read_toml(&config);
    assert_eq!(
        parsed["codexa"],
        json!({"backend": "codex-subprocess", "mode": "suggest"})
    );
    assert_eq!(
        parsed["ubume"],
        json!({"backend": "codex-subprocess", "mode": "full-auto", "plan_mode": true})
    );
}

#[test]
fn runtime_mode_persistence_failures_do_not_escape_into_the_tui() {
    let temporary = tempfile::tempdir().unwrap();
    let Folders { codex, host, .. } = folders(temporary.path());
    fs::write(&codex, "blocked").unwrap();
    save_runtime_mode_preference(&host, Mode::FullAuto, false);
    assert_eq!(fs::read_to_string(&codex).unwrap(), "blocked");
}

#[test]
fn each_app_reads_the_settings_file_the_other_wrote() {
    let Interop { written, loaded } = load_golden::<Golden>("core", "config_files_disk.json")
        .interop
        .unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let Folders { home, host, .. } = folders(temporary.path());
    let file = home.join(".ubume-settings.json");

    // The file the reference wrote reads back as what it saved, and as the reference reads it.
    fs::write(&file, &written).unwrap();
    let mut store = SettingsStore::new();
    let mut settings = store.load_settings(&host);
    let mut expected = get_default_settings();
    expected.ui.theme = "purple".into();
    assert_eq!(settings, expected);
    assert_eq!(ubume_json::to_string(&settings).unwrap(), loaded);

    // Saving the same settings from a fresh store writes the reference's bytes.
    fs::remove_file(&file).unwrap();
    SettingsStore::new().save_settings(&host, &settings);
    assert_eq!(fs::read_to_string(&file).unwrap(), written);
    store.save_settings(&host, &settings);
    assert_eq!(fs::read_to_string(&file).unwrap(), written);

    // A change is written where the reference writes it, keeping keys we do not know.
    let mut on_disk: Value = ubume_json::parse(&written).unwrap();
    on_disk["future"] = json!({"kept": true});
    fs::write(&file, ubume_json::stringify_pretty(&on_disk)).unwrap();
    settings.ui.workspace_display_mode = WorkspaceDisplayMode::Name;
    store.save_settings(&host, &settings);
    on_disk["ui"]["workspace_display_mode"] = json!("name");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        ubume_json::stringify_pretty(&on_disk)
    );
}
