//! Editing a prompt in the user's own editor (`VISUAL` or `EDITOR`): the editor command is
//! parsed without a shell, the draft goes to a private temporary file, and the edited text is
//! read back.

use std::path::Path;
use std::process::{Command, Stdio};

use ubume_text::js;

use crate::config::atomic_file::write_text_file_atomic;
use crate::env::Env;
use crate::host::Host;
use crate::process::command_runner::{launch_failure, sys};
use crate::process::start;

/// Splits an editor setting into the program and its arguments. Single and double quotes
/// group text and are removed; nothing is expanded or substituted. An unclosed quote or an
/// empty setting is an error.
pub fn editor_command(value: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for scalar in js::trim(value).chars() {
        if let Some(open) = quote {
            if scalar == open {
                quote = None;
            } else {
                current.push(scalar);
            }
        } else if scalar == '"' || scalar == '\'' {
            quote = Some(scalar);
            started = true;
        } else if js::is_whitespace(scalar) {
            if started || !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
            current.clear();
            started = false;
        } else {
            current.push(scalar);
            started = true;
        }
    }
    if quote.is_some() {
        return Err("Editor command has an unclosed quote.".to_string());
    }
    if started || !current.is_empty() {
        args.push(current);
    }
    if args.first().is_none_or(String::is_empty) {
        return Err("Set VISUAL or EDITOR to edit prompts externally.".to_string());
    }
    Ok(args)
}

/// The editor setting in effect: `VISUAL`, else `EDITOR`, each trimmed; empty when neither
/// is set.
pub fn editor_setting(env: &Env) -> String {
    env.get_trimmed("VISUAL")
        .or_else(|| env.get_trimmed("EDITOR"))
        .unwrap_or("")
        .to_string()
}

/// The system's temporary folder for `host`, as Node's `os.tmpdir()` finds it.
pub fn temp_dir(host: &Host) -> String {
    let env = &host.env;
    let non_empty = |name: &str| env.get(name).filter(|value| !value.is_empty());
    if host.platform.is_windows() {
        let mut path = non_empty("TEMP")
            .or_else(|| non_empty("TMP"))
            .map(str::to_string)
            .unwrap_or_else(|| {
                let root = non_empty("SystemRoot")
                    .or_else(|| env.get("windir"))
                    // Node joins a missing value as the text `undefined`.
                    .unwrap_or("undefined");
                format!("{root}\\temp")
            });
        if path.len() > 1 && path.ends_with('\\') && !path.ends_with(":\\") {
            path.pop();
        }
        path
    } else {
        let mut path = non_empty("TMPDIR")
            .or_else(|| non_empty("TMP"))
            .or_else(|| non_empty("TEMP"))
            .unwrap_or("/tmp")
            .to_string();
        if path.len() > 1 && path.ends_with('/') {
            path.pop();
        }
        path
    }
}

/// Creates a new folder named `prefix` plus six random letters and digits, readable by the
/// user only, as Node's `mkdtemp` does. Returns its path.
pub(crate) fn make_temp_dir(prefix: &str) -> Result<String, String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for _ in 0..100 {
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
        let suffix: String = bytes
            .iter()
            .map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()]))
            .collect();
        let path = format!("{prefix}{suffix}");
        match sys::create_private_dir(Path::new(&path)) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("{error}")),
        }
    }
    Err(format!("Could not create a temporary folder at {prefix}"))
}

/// Removes a temporary folder and everything in it, ignoring failures.
pub(crate) fn remove_temp_dir(path: &str) {
    let _ = std::fs::remove_dir_all(path);
}

/// Runs the action that starts the editor, after taking over the terminal however the
/// caller needs (the reference suspends the interface), and gives the terminal back.
pub type SuspendFn<'a> =
    &'a mut dyn FnMut(&mut dyn FnMut() -> Result<(), String>) -> Result<(), String>;

/// Runs `command` with `args` attached to the terminal and waits for it; a launch failure
/// or a non-zero exit is an error.
fn run_editor(command: &str, args: &[String], host: &Host) -> Result<(), String> {
    let mut editor = Command::new(command);
    editor
        .args(args)
        .current_dir(&host.cwd)
        .env_clear()
        .envs(host.env.iter())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let mut child = start::spawn(&mut editor)
        .map_err(|error| launch_failure(&error, command, command).message)?;
    match child.wait() {
        Ok(status) if status.success() => Ok(()),
        _ => Err("Editor closed without saving successfully; draft retained.".to_string()),
    }
}

/// Writes `value` to a private temporary file, runs the editor from `env` (`VISUAL` or
/// `EDITOR`) on it inside `suspend`, and returns the saved text. The temporary folder is
/// always removed; a missing editor, a launch failure or an unsuccessful exit is an error.
pub fn edit_external_prompt(
    value: &str,
    suspend: SuspendFn<'_>,
    env: &Env,
    host: &Host,
) -> Result<String, String> {
    let parts = editor_command(&editor_setting(env))?;
    let (command, args) = parts
        .split_first()
        .ok_or_else(|| "Set VISUAL or EDITOR to edit prompts externally.".to_string())?;
    let flavor = host.flavor();
    let directory = make_temp_dir(&flavor.join(&[&temp_dir(host), "ubume-prompt-"]))?;
    let file = flavor.join(&[&directory, "prompt.txt"]);
    let outcome = (|| {
        write_text_file_atomic(Path::new(&file), value).map_err(|error| error.to_string())?;
        let mut editor_args = args.to_vec();
        editor_args.push(file.clone());
        let mut action = || run_editor(command, &editor_args, host);
        suspend(&mut action)?;
        let bytes = std::fs::read(&file).map_err(|error| error.to_string())?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })();
    remove_temp_dir(&directory);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_arguments_preserve_quotes_without_evaluating_shell_substitutions() {
        assert_eq!(
            editor_command("\"/path with spaces/editor\" --wait \"$(secret)\"").unwrap(),
            ["/path with spaces/editor", "--wait", "$(secret)"]
        );
        assert!(
            editor_command("editor \"unfinished")
                .unwrap_err()
                .contains("unclosed quote")
        );
        assert!(editor_command("").unwrap_err().contains("Set VISUAL"));
    }
}
