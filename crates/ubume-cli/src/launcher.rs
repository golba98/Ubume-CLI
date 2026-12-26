//! What happens before the application starts: the port of the reference's launcher script,
//! `bin/ubume.js`.
//!
//! The reference launcher is a Node script that starts the application in a second process.
//! Here the launcher and the application are one program, so the launcher's decisions are
//! values: [`plan`] reads the arguments and says whether to print something and exit, to
//! install the browser, or to start the interactive or the headless entry point, and
//! [`apply_environment`] gives the application the environment the script gave its child.
//! Nothing in this module prints, exits or changes the process.

use std::fs;
use std::sync::LazyLock;

use regex::Regex;
use ubume_core::Host;
use ubume_core::clock::Millis;
use ubume_core::config::settings::APP_VERSION;
use ubume_core::env::Env;
use ubume_core::node_error::path_error_message;
use ubume_core::workspace::workspace_root::strip_verbatim_prefix;
use ubume_json::{Object, Value};
use ubume_text::js;

/// The commands that run without the interface, besides `exec` and `--headless-benchmark`.
const TERMINAL_COMMANDS: [&str; 6] = [
    "doctor",
    "status",
    "config",
    "providers",
    "models",
    "sessions",
];

/// The title used when none is given or the given one is not usable.
const DEFAULT_TITLE: &str = "Ubume";

/// Which of the program's standard streams are terminals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Terminals {
    pub stdin: bool,
    pub stdout: bool,
    pub stderr: bool,
}

impl Terminals {
    /// Whether a person is on both ends: the interface needs a terminal to read from and one
    /// to draw on.
    pub fn both_ends(self) -> bool {
        self.stdin && self.stdout
    }
}

/// The part of the program a launch starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// The interface.
    Interactive,
    /// A terminal command: `exec`, `doctor`, `status`, `config`, `providers`, `models`,
    /// `sessions` or `--headless-benchmark`.
    Headless,
}

/// A decision to start the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub entry: Entry,
    /// The arguments the application receives: everything but `--cwd` and its value.
    pub args: Vec<String>,
    /// The workspace: the folder `--cwd` selects with links resolved, else the working
    /// directory as given.
    pub workspace_root: String,
    /// The first argument, or the second when the first is `--json`.
    pub command_name: Option<String>,
    /// The command is `--headless-benchmark`.
    pub headless_benchmark: bool,
    /// Phase timings are written to standard error.
    pub exec_timing: bool,
    /// The terminal title the interface starts with.
    pub intended_title: String,
}

/// What [`plan`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Write these to standard output and standard error, then exit with `code`.
    Exit {
        code: u8,
        stdout: String,
        stderr: String,
    },
    /// `ubume browser install`: download the browser the local tools drive.
    BrowserInstall,
    /// Start the application.
    Launch(Launch),
}

impl Outcome {
    fn usage(message: &str) -> Outcome {
        Outcome::Exit {
            code: 2,
            stdout: String::new(),
            stderr: format!("{message}\n"),
        }
    }

    fn print(text: String) -> Outcome {
        Outcome::Exit {
            code: 0,
            stdout: text,
            stderr: String::new(),
        }
    }
}

/// Whether `long` or `short` appears among `args` before a `--`, after which every argument
/// is literal.
pub fn has_flag(args: &[String], long: &str, short: &str) -> bool {
    for arg in args {
        if arg == "--" {
            return false;
        }
        if arg == long || arg == short {
            return true;
        }
    }
    false
}

static DRIVE_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z]:[\\/]").expect("a valid pattern"));

/// The title to start with for a requested one: escape characters are dropped, other control
/// characters (including the C1 range) become spaces, characters that reorder text
/// (bidirectional marks and overrides) are dropped, the ends are trimmed, and an empty title or
/// a Windows drive or network path gives `Ubume`, because a bare path is not a useful title.
pub fn normalize_terminal_title(title: &str) -> String {
    let spaced: String = title
        .chars()
        .filter(|character| *character != '\u{1b}')
        .map(|character| {
            if character <= '\u{1f}' || ('\u{7f}'..='\u{9f}').contains(&character) {
                ' '
            } else {
                character
            }
        })
        .filter(|character| {
            !matches!(
                character,
                '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
        })
        .collect();
    let clean = js::trim(&spaced);
    if clean.is_empty() || DRIVE_PATH.is_match(clean) || clean.starts_with("\\\\") {
        return DEFAULT_TITLE.to_string();
    }
    clean.to_string()
}

/// The path with every symbolic link resolved, or the message Node's `realpathSync` gives:
/// it names the first part that could not be examined, with the links before it resolved.
fn real_path(path: &str, host: &Host) -> Result<String, String> {
    if let Ok(real) = fs::canonicalize(path) {
        return Ok(strip_verbatim_prefix(&real.to_string_lossy()));
    }
    let flavor = host.flavor();
    let parsed = flavor.parse(path);
    let mut current = parsed.root.to_string();
    let rest = &path[parsed.root.len()..];
    for part in rest.split(['/', '\\']).filter(|part| !part.is_empty()) {
        let candidate = if current.is_empty() {
            part.to_string()
        } else {
            flavor.join(&[&current, part])
        };
        let metadata = fs::symlink_metadata(&candidate)
            .map_err(|error| path_error_message(&error, "lstat", &candidate))?;
        current = if metadata.file_type().is_symlink() {
            let real = fs::canonicalize(&candidate)
                .map_err(|error| path_error_message(&error, "stat", &candidate))?;
            strip_verbatim_prefix(&real.to_string_lossy())
        } else {
            candidate
        };
    }
    // Every part could be examined, so something changed underneath: report the whole path.
    fs::canonicalize(path)
        .map(|real| strip_verbatim_prefix(&real.to_string_lossy()))
        .map_err(|error| path_error_message(&error, "realpath", path))
}

/// The workspace `--cwd` selects, or why it cannot be used.
fn resolve_workspace_root(value: Option<&str>, host: &Host) -> Result<String, String> {
    let value = value
        .filter(|value| !value.is_empty() && !value.starts_with("--"))
        .ok_or("Missing value for --cwd.")?;
    let resolved = real_path(&host.flavor().resolve(&host.cwd, &[value]), host)?;
    let is_directory = fs::metadata(&resolved)
        .map_err(|error| path_error_message(&error, "stat", &resolved))?
        .is_dir();
    if !is_directory {
        return Err("--cwd must select a directory.".to_string());
    }
    Ok(resolved)
}

/// What to print for an unusable `--cwd`: the structured error when `--json` appears anywhere
/// among the arguments, else the plain message.
fn invalid_workspace(reason: &str, original: &[String]) -> Outcome {
    let message = format!("Invalid --cwd: {reason}");
    if !original.iter().any(|arg| arg == "--json") {
        return Outcome::usage(&message);
    }
    let command = original
        .iter()
        .map(String::as_str)
        .find(|arg| *arg == "exec" || TERMINAL_COMMANDS.contains(arg))
        .unwrap_or("exec");
    let mut error = Object::new();
    error.insert("code".to_string(), Value::from("USAGE"));
    error.insert("message".to_string(), Value::from(message));
    let mut record = Object::new();
    record.insert("schemaVersion".to_string(), Value::from(1));
    record.insert("command".to_string(), Value::from(command));
    record.insert("ok".to_string(), Value::Bool(false));
    record.insert("data".to_string(), Value::Null);
    record.insert("error".to_string(), Value::Object(error));
    Outcome::Exit {
        code: 2,
        stdout: format!("{}\n", ubume_json::stringify(&Value::Object(record))),
        stderr: String::new(),
    }
}

/// Splits the arguments into those the application receives and the workspace. `--cwd <dir>`
/// and `--cwd=<dir>` are consumed and checked, each against the working directory; the last
/// one wins. After `--` everything is passed on untouched.
fn parse_forward_arguments(
    original: &[String],
    host: &Host,
) -> Result<(Vec<String>, String), Outcome> {
    let mut forward = Vec::new();
    let mut workspace_root = host.cwd.clone();
    let mut literal = false;
    let mut index = 0;
    while index < original.len() {
        let arg = &original[index];
        if arg == "--" {
            literal = true;
        }
        if !literal && (arg == "--cwd" || arg.starts_with("--cwd=")) {
            let value = if arg == "--cwd" {
                index += 1;
                original.get(index).map(String::as_str)
            } else {
                Some(&arg["--cwd=".len()..])
            };
            workspace_root = resolve_workspace_root(value, host)
                .map_err(|reason| invalid_workspace(&reason, original))?;
        } else {
            forward.push(arg.clone());
        }
        index += 1;
    }
    Ok((forward, workspace_root))
}

/// The text `--help` prints.
pub fn help_text() -> String {
    format!(
        "ubume {}
{HELP_BODY}",
        APP_VERSION
    )
}

const HELP_BODY: &str = r#"
Usage:
  ubume
  ubume "explain this repo"
  ubume --resume <id>
  ubume --import-session <source>:<id>
  ubume exec "print the current directory"
  ubume browser install
  ubume doctor [--probe]
  ubume status | config | providers | models
  ubume sessions list | show <id> | transcript <id> | diff <id>
  ubume exec --resume <id> "next instruction"
  ubume exec --stdin
  ubume --headless-benchmark "print the current directory"
  ubume [options] [prompt]

Options:
  -h, --help              Show this help text and exit.
  -v, --version           Show the installed Ubume version and exit.
      --headless-benchmark
                           Run Ubume through the headless benchmark path.
      --cwd <directory>   Select the workspace.
      --json              Machine-readable output for terminal commands.
      --provider <id>     Select a provider for exec/models.
      --no-save           Run exec without saving a conversation.
      --file <path>       Attach a project text file to exec (repeatable).
      --resume <id>       Open a saved chat without sending a prompt.
      --import-session <source>:<id>
                           Import native history (claude, codex, google, vibe).
      --profile <name>    Load a profile from config.
  -m, --model <name>      Select the model for this launch.
      --reasoning <effort>
                           Reasoning effort for ubume exec: none, minimal, low, medium, high, xhigh.
  -c, --config <key=val>  Override a runtime config value.

Inside Ubume:
  /help                   Show interactive commands.
  /model                  Open model selection.
  /mode                   Open mode selection.
  /exit                   Exit the interactive UI.

"#;

/// Decides what this run does from its arguments (without the program name), the host it
/// runs on and whether its streams are terminals.
pub fn plan(original: &[String], host: &Host, terminals: Terminals) -> Outcome {
    let (args, workspace_root) = match parse_forward_arguments(original, host) {
        Ok(parsed) => parsed,
        Err(exit) => return exit,
    };
    let command_name = if args.first().is_some_and(|arg| arg == "--json") {
        args.get(1)
    } else {
        args.first()
    }
    .cloned();
    let command = command_name.as_deref();
    let headless_benchmark = command == Some("--headless-benchmark");
    let headless = command == Some("exec")
        || headless_benchmark
        || command.is_some_and(|name| TERMINAL_COMMANDS.contains(&name));

    if command == Some("browser") {
        if args.len() != 2 || args[1] != "install" {
            return Outcome::usage("Usage: ubume browser install");
        }
        return Outcome::BrowserInstall;
    }

    let exec_timing = headless
        && (host.env.get("UBUME_EXEC_TIMING") == Some("1")
            || args
                .iter()
                .any(|arg| arg == "--timing" || arg == "--benchmark-diagnostics"));
    let intended_title = if !headless && terminals.both_ends() {
        let requested = host
            .env
            .get("UBUME_INITIAL_TERMINAL_TITLE")
            .filter(|title| !title.is_empty())
            .unwrap_or(DEFAULT_TITLE);
        normalize_terminal_title(requested)
    } else {
        DEFAULT_TITLE.to_string()
    };

    if !headless && has_flag(&args, "--help", "-h") {
        return Outcome::print(help_text());
    }
    if !headless && has_flag(&args, "--version", "-v") {
        return Outcome::print(format!("{}\n", APP_VERSION));
    }

    Outcome::Launch(Launch {
        entry: if headless {
            Entry::Headless
        } else {
            Entry::Interactive
        },
        args,
        workspace_root,
        command_name,
        headless_benchmark,
        exec_timing,
        intended_title,
    })
}

/// JavaScript's `Number(text)` for the forms an epoch can take: decimal with an optional
/// fraction and exponent, or a `0x`, `0o` or `0b` integer. Anything else is not a number.
fn js_number(text: &str) -> f64 {
    let text = js::trim(text);
    if text.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |value| value as f64);
        }
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned == "Infinity" {
        return if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let decimal = unsigned
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-'))
        && unsigned.bytes().any(|byte| byte.is_ascii_digit());
    if !decimal {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

/// The moment timings are measured from: `UBUME_EXEC_TIMING_EPOCH_MS` when it holds a number
/// other than zero, so a wrapper can share its own start, else `now`.
pub fn timing_epoch(env: &Env, now: Millis) -> Millis {
    let given = env
        .get("UBUME_EXEC_TIMING_EPOCH_MS")
        .map_or(f64::NAN, js_number);
    if given.is_nan() || given == 0.0 {
        now
    } else {
        given
    }
}

/// Gives the application the environment the launcher script gave its child process.
/// `executable` is this program's own path and `package_root` the folder it is installed
/// in; `epoch` comes from [`timing_epoch`].
pub fn apply_environment(
    env: &mut Env,
    launch: &Launch,
    terminals: Terminals,
    executable: &str,
    package_root: &str,
    epoch: Millis,
) {
    let flag = |on: bool| if on { "1" } else { "0" };
    let relaunch_args = Value::Array(launch.args.iter().cloned().map(Value::String).collect());
    env.set("CODEX_WORKSPACE_ROOT", &launch.workspace_root);
    env.set("UBUME_LAUNCH_KIND", "installed-bin");
    env.set("UBUME_PACKAGE_ROOT", package_root);
    env.set("UBUME_LAUNCHER_SCRIPT", executable);
    env.set("UBUME_RELAUNCH_EXECUTABLE", executable);
    env.set(
        "UBUME_RELAUNCH_ARGS",
        &ubume_json::stringify(&relaunch_args),
    );
    env.set("UBUME_PARENT_HAS_TTY", flag(terminals.both_ends()));
    env.set("UBUME_HEADLESS_BENCHMARK", flag(launch.headless_benchmark));
    env.set("UBUME_EXEC_TIMING_EPOCH_MS", &js::number_to_string(epoch));
    env.set("UBUME_INITIAL_TERMINAL_TITLE", &launch.intended_title);
}

/// The line `UBUME_DEBUG_LAUNCH=1` asks for on standard error, describing how the run was
/// classified. `argv` is the program's full argument list.
pub fn debug_launch_line(
    launch: &Launch,
    env: &Env,
    terminals: Terminals,
    argv: &[String],
) -> Option<String> {
    if env.get("UBUME_DEBUG_LAUNCH") != Some("1") {
        return None;
    }
    let text = |name: &str| {
        env.get(name).map_or("undefined".to_string(), |value| {
            ubume_json::stringify(&Value::from(value))
        })
    };
    let mode = match launch.entry {
        Entry::Headless => "headless",
        Entry::Interactive => "interactive-ui",
    };
    let argv = Value::Array(argv.iter().cloned().map(Value::String).collect());
    Some(format!(
        "[ubume:launch] resolved launch mode mode=\"{mode}\" stdinIsTTY={} stdoutIsTTY={} stderrIsTTY={} TERM={} WT_SESSION={} TERM_PROGRAM={} argv={}\n",
        terminals.stdin,
        terminals.stdout,
        terminals.stderr,
        text("TERM"),
        text("WT_SESSION"),
        text("TERM_PROGRAM"),
        ubume_json::stringify(&argv),
    ))
}

/// A value in an exec timing line.
#[derive(Debug, Clone, PartialEq)]
pub enum TimingField {
    /// Written as JSON text.
    Text(String),
    /// Written as a JavaScript number.
    Number(f64),
    /// Written as `null`.
    Null,
}

/// The launcher's side of `--timing`: one line on standard error per phase, with the time
/// since the epoch and since the previous line.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecTiming {
    enabled: bool,
    epoch: Millis,
    previous_elapsed: Millis,
}

impl ExecTiming {
    pub fn new(enabled: bool, epoch: Millis) -> ExecTiming {
        ExecTiming {
            enabled,
            epoch,
            previous_elapsed: 0.0,
        }
    }

    /// The line for `phase` at time `now`, when timing is on.
    pub fn mark(
        &mut self,
        now: Millis,
        phase: &str,
        fields: &[(&str, TimingField)],
    ) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let elapsed = now - self.epoch;
        let delta = elapsed - self.previous_elapsed;
        self.previous_elapsed = elapsed;
        let mut line = format!(
            "[ubume exec timing] phase={phase} elapsed_ms={} delta_ms={}",
            js::number_to_string(elapsed),
            js::number_to_string(delta)
        );
        for (name, value) in fields {
            let value = match value {
                TimingField::Text(text) => ubume_json::stringify(&Value::from(text.as_str())),
                TimingField::Number(number) => js::number_to_string(*number),
                TimingField::Null => "null".to_string(),
            };
            line.push_str(&format!(" {name}={value}"));
        }
        line.push('\n');
        Some(line)
    }
}

static MOUSE_REPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("\u{1b}\\[<[0-9]+;[0-9]+;[0-9]+[Mm]").expect("a valid pattern"));
static PARTIAL_MOUSE_REPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("\u{1b}\\[<[0-9]*;?[0-9]*;?[0-9]*$").expect("a valid pattern"));

/// Removes mouse reports from input that arrives through a pipe, so clicks and scrolling in
/// an outer terminal do not reach the interface as text. It is used only when standard input
/// is not a terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MouseReportFilter {
    held: String,
}

impl MouseReportFilter {
    /// Takes the next chunk and returns what to pass on, if anything yet. A chunk that ends
    /// inside a mouse report is held until the rest arrives.
    pub fn feed(&mut self, chunk: &str) -> Option<String> {
        self.held.push_str(chunk);
        if MOUSE_REPORT.is_match(&self.held) {
            let passed = MOUSE_REPORT.replace_all(&self.held, "").into_owned();
            self.held.clear();
            return Some(passed);
        }
        if PARTIAL_MOUSE_REPORT.is_match(&self.held) {
            return None;
        }
        Some(std::mem::take(&mut self.held))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_epoch_is_taken_from_the_environment_only_when_it_is_a_number() {
        let env = |value: &str| {
            Env::from_pairs(
                ubume_core::Platform::Linux,
                [("UBUME_EXEC_TIMING_EPOCH_MS", value)],
            )
        };
        assert_eq!(timing_epoch(&env("12345"), 7.0), 12345.0);
        assert_eq!(timing_epoch(&env(" 1.5e3 "), 7.0), 1500.0);
        assert_eq!(timing_epoch(&env("0x10"), 7.0), 16.0);
        for unusable in ["", "0", "abc", "12ms", "NaN", "inf", "nan", "-"] {
            assert_eq!(timing_epoch(&env(unusable), 7.0), 7.0, "{unusable:?}");
        }
        let unset = Env::new(ubume_core::Platform::Linux);
        assert_eq!(timing_epoch(&unset, 7.0), 7.0);
    }

    #[test]
    fn timing_lines_carry_elapsed_and_delta() {
        let mut timing = ExecTiming::new(true, 1000.0);
        assert_eq!(
            timing.mark(
                1004.0,
                "launcher_start",
                &[("pid", TimingField::Number(42.0))]
            ),
            Some(
                "[ubume exec timing] phase=launcher_start elapsed_ms=4 delta_ms=4 pid=42\n"
                    .to_string()
            )
        );
        assert_eq!(
            timing.mark(
                1010.0,
                "launcher_exit",
                &[
                    ("exit_code", TimingField::Number(0.0)),
                    ("signal", TimingField::Null),
                    ("note", TimingField::Text("a \"b\"".to_string())),
                ]
            ),
            Some(
                "[ubume exec timing] phase=launcher_exit elapsed_ms=10 delta_ms=6 exit_code=0 signal=null note=\"a \\\"b\\\"\"\n"
                    .to_string()
            )
        );
        assert_eq!(ExecTiming::new(false, 0.0).mark(5.0, "x", &[]), None);
    }
}
