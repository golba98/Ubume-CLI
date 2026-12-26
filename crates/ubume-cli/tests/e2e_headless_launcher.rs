//! `src/headless/launcherExecutableSelection.test.ts`, run against the built `ubume` binary.
//!
//! The reference runs these through its Node launcher (`bin/ubume.js` → Bun → `src/cli.ts`) so
//! that the launcher's environment and argument forwarding are part of what is verified. None of
//! the five cases is about how the launcher finds Bun; the launcher is only the way in. Here the
//! binary is the way in, and every case keeps its assertions: each has a decoy `codex` first on
//! the search path and `CODEX_EXECUTABLE` naming a different valid fake, so a silent fallback is
//! observable in the spawn log and in the decoy's marker file.

#![cfg(unix)]

mod e2e_headless;

use std::fs;
use std::path::{Path, PathBuf};

use e2e_headless::{Finished, Sandbox, log_entries};
use ubume_json::Value;

/// The reference's fake Codex: `app-server` answers `model/list`, `exec --json` answers one turn
/// and names the file it was started as.
const FAKE_CODEX: &str = r#"
const args = process.argv.slice(2);
if (args.includes("--version")) { console.log("codex-cli 0.0.0-offline"); process.exit(0); }
if (args.includes("--help")) { console.log("Usage: codex exec\n  -c, --config <key=value>"); process.exit(0); }
if (args[0] === "login") { console.log(JSON.stringify({ loggedIn: true, authMode: "chatgpt" })); process.exit(0); }
if (args[0] === "app-server") {
  require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
    const message = JSON.parse(line);
    if (message.id == null) return;
    const result = message.method === "model/list"
      ? { data: [{ id: "offline-model", model: "offline-model", displayName: "Offline", supportedReasoningEfforts: [], defaultReasoningEffort: "medium" }], nextCursor: null }
      : {};
    console.log(JSON.stringify({ id: message.id, result }));
  });
  return;
}
(async () => {
  for await (const _ of process.stdin);
  console.log(JSON.stringify({ type: "item.completed", item: { id: "a", type: "agent_message", text: "answer from " + require("node:path").basename(process.argv[1]) } }));
  console.log(JSON.stringify({ type: "turn.completed" }));
})();
"#;

const PROVIDER_COMMANDS: [&str; 6] = ["codex", "claude", "gemini", "agy", "antigravity", "vibe"];

struct Fixture {
    sandbox: Sandbox,
    decoy_marker: PathBuf,
    spawn_log: PathBuf,
    user: PathBuf,
    project: PathBuf,
    profile: PathBuf,
    over: PathBuf,
    env: PathBuf,
}

fn fake(sandbox: &Sandbox, name: &str, spawn_log: &Path) -> PathBuf {
    let header = format!(
        "#!/usr/bin/env node\nrequire(\"node:fs\").appendFileSync({}, JSON.stringify({{\n  provider: \"codex\",\n  executable: require(\"node:fs\").realpathSync(process.argv[1]),\n  argv: process.argv.slice(2),\n  pid: process.pid,\n}}) + \"\\n\");\n",
        Value::String(spawn_log.display().to_string())
    );
    sandbox.write_executable(&format!("fake-providers/{name}"), &(header + FAKE_CODEX))
}

fn fixture() -> Fixture {
    let mut sandbox = Sandbox::new();
    let root = sandbox.root().to_path_buf();
    let spawn_log = root.join("spawns.jsonl");
    fs::write(&spawn_log, "").expect("the spawn log is created");
    let user = fake(&sandbox, "codex", &spawn_log);
    let project = fake(&sandbox, "codex-project", &spawn_log);
    let profile = fake(&sandbox, "codex-profile", &spawn_log);
    let over = fake(&sandbox, "codex-override", &spawn_log);
    let env = fake(&sandbox, "codex-env", &spawn_log);

    let decoy_dir = root.join("decoy-bin");
    let decoy_marker = decoy_dir.join("REAL-INVOKED");
    for command in PROVIDER_COMMANDS {
        sandbox.write_executable(
            &format!("decoy-bin/{command}"),
            &format!(
                "#!/bin/sh\necho \"{command} $*\" >> \"{}\"\nexit 1\n",
                decoy_marker.display()
            ),
        );
    }
    // Pins the project root: layered configuration walks up to the nearest `.git`.
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .env_clear()
        .envs(sandbox.env.vars())
        .current_dir(sandbox.workspace())
        .status()
        .expect("git runs");
    assert!(init.success());
    fs::create_dir_all(sandbox.env.get("CODEX_HOME").expect("CODEX_HOME")).expect("provider home");
    sandbox.prepend_path(&decoy_dir);
    sandbox
        .env
        .set("CODEX_EXECUTABLE", &env.display().to_string());
    Fixture {
        sandbox,
        decoy_marker,
        spawn_log,
        user,
        project,
        profile,
        over,
        env,
    }
}

impl Fixture {
    fn codex_home(&self) -> PathBuf {
        PathBuf::from(self.sandbox.env.get("CODEX_HOME").expect("CODEX_HOME"))
    }

    fn write_user_config(&self, toml: &str) {
        fs::write(self.codex_home().join("config.toml"), toml).expect("config is written");
    }

    fn write_project_config(&self, toml: &str, trusted: bool) {
        let workspace = self.sandbox.workspace();
        fs::create_dir_all(workspace.join(".codex")).expect("folder is created");
        fs::write(workspace.join(".codex/config.toml"), toml).expect("config is written");
        // The trust store keeps roots lower-cased where paths are case-insensitive.
        let root = workspace.display().to_string();
        let root = if cfg!(any(target_os = "macos", windows)) {
            root.to_lowercase()
        } else {
            root
        };
        let roots: Vec<String> = if trusted { vec![root] } else { Vec::new() };
        fs::write(
            self.codex_home().join("ubume-trust.json"),
            ubume_json::stringify(&ubume_json::json!({ "trustedProjectRoots": roots })),
        )
        .expect("the trust store is written");
    }

    fn exec(&self, extra: &[&str]) -> Finished {
        let mut args = vec!["exec", "--provider", "openai", "--no-save", "--json"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["--", "hi"]);
        self.sandbox.run(&args)
    }

    fn refresh(&self) -> Finished {
        self.sandbox
            .run(&["models", "--provider", "openai", "--refresh", "--json"])
    }

    fn clear_spawn_log(&self) {
        fs::write(&self.spawn_log, "").expect("the spawn log is cleared");
    }

    fn spawned(&self) -> Vec<String> {
        log_entries(&self.spawn_log)
            .iter()
            .map(|record| {
                record["executable"]
                    .as_str()
                    .expect("an executable")
                    .to_string()
            })
            .collect()
    }

    fn decoy_output(&self) -> String {
        fs::read_to_string(&self.decoy_marker).unwrap_or_default()
    }

    /// The run succeeded and every provider spawn used exactly `expected`.
    fn expect_only(&self, expected: &Path, run: &Finished) {
        assert_eq!(run.code, Some(0), "{}", run.streams());
        let spawned = self.spawned();
        assert!(
            !spawned.is_empty(),
            "nothing was spawned: {}",
            run.streams()
        );
        let expected = expected
            .canonicalize()
            .expect("the fake exists")
            .display()
            .to_string();
        for executable in &spawned {
            assert_eq!(executable, &expected, "{}", run.streams());
        }
        assert_eq!(self.decoy_output(), "");
    }
}

fn path_setting(path: &Path) -> String {
    format!(
        "codex_command_path = {}\n",
        Value::String(path.display().to_string())
    )
}

#[test]
fn user_config_toml_codex_command_path_wins_over_codex_executable_for_exec_and_refresh() {
    let f = fixture();
    f.write_user_config(&path_setting(&f.user));
    let run = f.exec(&[]);
    f.expect_only(&f.user, &run);
    assert_eq!(run.json()["data"]["text"], "answer from codex");
    f.clear_spawn_log();
    let listed = f.refresh();
    f.expect_only(&f.user, &listed);
    assert!(listed.stdout.contains("offline-model"), "{}", listed.stdout);
}

#[test]
fn project_config_codex_command_path_is_ignored_whether_trusted_or_untrusted() {
    let f = fixture();
    f.write_user_config(&path_setting(&f.user));
    f.write_project_config(&path_setting(&f.project), false);
    f.expect_only(&f.user, &f.exec(&[]));

    f.clear_spawn_log();
    f.write_project_config(&path_setting(&f.project), true);
    f.expect_only(&f.user, &f.exec(&[]));
    f.clear_spawn_log();
    f.expect_only(&f.user, &f.refresh());
}

#[test]
fn profile_and_c_overrides_select_their_executable() {
    let f = fixture();
    f.write_user_config(&format!(
        "{}\n[profiles.offline]\n{}",
        path_setting(&f.user),
        path_setting(&f.profile)
    ));
    f.expect_only(&f.profile, &f.exec(&["--profile", "offline"]));
    f.clear_spawn_log();
    let setting = format!(
        "codex_command_path={}",
        Value::String(f.over.display().to_string())
    );
    f.expect_only(&f.over, &f.exec(&["-c", &setting]));
}

#[test]
fn codex_executable_is_used_when_no_layer_configures_a_path() {
    let f = fixture();
    f.expect_only(&f.env, &f.exec(&[]));
}

#[test]
fn a_configured_but_missing_executable_fails_instead_of_falling_back_to_env_or_path() {
    let f = fixture();
    let missing = f.sandbox.root().join("missing").join("codex");
    f.write_user_config(&path_setting(&missing));
    let executed = f.exec(&[]);
    let refreshed = f.refresh();
    for run in [&executed, &refreshed] {
        assert_ne!(run.code, Some(0), "{}", run.streams());
        assert_eq!(run.json()["ok"], false, "{}", run.streams());
    }
    let message = executed.json()["error"]["message"]
        .as_str()
        .expect("an error message")
        .to_string();
    assert!(
        message.contains(&missing.display().to_string()),
        "{message}"
    );
    assert!(f.spawned().is_empty(), "{:?}", f.spawned());
    assert_eq!(f.decoy_output(), "");
}
