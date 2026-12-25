//! Throwaway stand-ins for provider command-line tools.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::TempDir;

/// A Node script in its own temporary folder that plays the part of a provider tool. The
/// folder is removed when this is dropped; the caller makes sure the child has exited first.
pub struct FakeExecutable {
    path: PathBuf,
    log: PathBuf,
    dir: TempDir,
}

/// Makes the file a test has just written a program that can be started at once.
///
/// Changing its mode is not enough on Linux, which refuses to start a file that anyone still
/// has open for writing (`ETXTBSY`). A test closes the file, but a program another thread
/// starts at that moment holds a copy of the open file until it runs. So another process
/// makes a copy, which this one never had open, and puts it in the place of the first.
pub fn make_executable(path: impl AsRef<Path>) {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        let done = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                r#"/bin/cp "$1" "$1.program" && /bin/chmod 700 "$1.program" && /bin/mv -f "$1.program" "$1""#,
                "sh",
            ])
            .arg(path)
            .status()
            .expect("the shell runs");
        assert!(done.success(), "{} is made executable", path.display());
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// A program in `folder` that is `program`, but leaves no crash dump: for tests that make it
/// crash. A system may write the dump before the program is gone (Fedora takes half a minute
/// for Chromium), and only then can anyone tell that it crashed.
pub fn without_crash_dumps(program: &Path, folder: &Path) -> PathBuf {
    if cfg!(not(unix)) {
        return program.to_path_buf();
    }
    let quoted = program.display().to_string().replace('\'', r"'\''");
    let path = folder.join("no-crash-dumps");
    let script = format!("#!/bin/sh\nulimit -S -c 0\nexec '{quoted}' \"$@\"\n");
    fs::write(&path, script).expect("the script is written");
    make_executable(&path);
    path
}

/// Script source for fake tools that speak newline-delimited JSON: `onLine(handler)` calls
/// the handler with each parsed line of standard input, and `send(message)` writes one line.
/// Partial chunks are kept until their line ends, empty lines are skipped, and malformed
/// JSON fails the script on purpose.
pub const FAKE_STDIO_READER: &str = r#"
let buffer = "";
const onLine = (handler) => {
  process.stdin.setEncoding("utf8");
  process.stdin.on("data", (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      if (line.trim()) handler(JSON.parse(line));
    }
  });
};
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
"#;

impl FakeExecutable {
    /// Writes an executable Node script called `name` whose source is `body`. Inside it,
    /// `scenario` is the given value, and `log(entry)` appends one JSON line that
    /// [`FakeExecutable::read_log`] returns, so a test can see what the tool was asked.
    pub fn new(name: &str, body: &str, scenario: &Value) -> FakeExecutable {
        let dir = tempfile::Builder::new()
            .prefix(&format!("ubume-fake-{name}-"))
            .tempdir()
            .expect("a temporary directory");
        let root = dir
            .path()
            .canonicalize()
            .expect("the temporary directory resolves");
        let path = root.join(name);
        let log = root.join("log.jsonl");
        fs::write(&log, "").expect("the log is created");
        let source = [
            "#!/usr/bin/env node".to_string(),
            format!("const scenario = {scenario};"),
            format!("const logPath = {};", Value::String(log.to_string_lossy().into_owned())),
            r#"const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\n");"#
                .to_string(),
            body.to_string(),
        ]
        .join("\n");
        fs::write(&path, source).expect("the script is written");
        make_executable(&path);
        FakeExecutable { path, log, dir }
    }

    /// The script, to pass where a provider executable is expected.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder holding the script, to put on a search path.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// Everything the script logged, in order.
    pub fn read_log(&self) -> Vec<Value> {
        let text = fs::read_to_string(&self.log).expect("the log is readable");
        text.lines()
            .enumerate()
            .filter(|(_, line)| !line.is_empty())
            .map(|(index, line)| {
                serde_json::from_str(line).unwrap_or_else(|error| {
                    panic!(
                        "Invalid JSON in fake executable log {}:{}: {error}",
                        self.log.display(),
                        index + 1
                    )
                })
            })
            .collect()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::process::{Command, Stdio};

    use serde_json::json;

    use super::*;

    #[test]
    fn a_program_starts_although_its_first_file_is_still_open_for_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");
        // What a program another thread is just starting holds.
        let mut open = fs::File::create(&path).unwrap();
        open.write_all(b"#!/bin/sh\nexit 7\n").unwrap();
        make_executable(&path);
        let status = Command::new(&path).status().expect("it starts");
        assert_eq!(status.code(), Some(7));
        drop(open);
    }

    #[test]
    fn a_fake_tool_sees_its_scenario_answers_lines_and_logs() {
        let body = format!(
            "{FAKE_STDIO_READER}\nlog({{ argv: process.argv.slice(2) }});\nonLine((message) => {{ log(message); send({{ echo: message.text, greeting: scenario.greeting }}); process.exit(0); }});"
        );
        let fake = FakeExecutable::new("codex", &body, &json!({ "greeting": "hello \"there\"" }));
        assert!(fake.path().starts_with(fake.dir().canonicalize().unwrap()));
        let mut child = Command::new(fake.path())
            .args(["exec", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("node runs the fake tool");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"\n{\"text\":\"ping\"}\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "{\"echo\":\"ping\",\"greeting\":\"hello \\\"there\\\"\"}\n"
        );
        assert_eq!(
            fake.read_log(),
            [
                json!({ "argv": ["exec", "--json"] }),
                json!({ "text": "ping" })
            ]
        );
    }
}
