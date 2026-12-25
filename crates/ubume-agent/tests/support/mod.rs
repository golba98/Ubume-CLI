//! What several tests of the runtime need.

/// What the Landlock launcher adds to the error output of every command on a kernel older than
/// 6.10. The tests of the shell sandbox check it; elsewhere it would tie a test to a kernel.
const LAUNCHER_NOTE: &str = "landlock-run: partial enforcement (older Landlock ABI)\n";

/// `text` without the launcher's note, and without the heading for error output when nothing
/// else was below it.
pub fn without_launcher_note(text: &str) -> String {
    let Some((before, after)) = text.split_once(LAUNCHER_NOTE) else {
        return text.to_string();
    };
    let alone =
        after.is_empty() || after.starts_with("[exit code: ") || after.starts_with("[status: ");
    let before = if alone {
        before.strip_suffix("[stderr]\n").unwrap_or(before)
    } else {
        before
    };
    format!("{before}{after}")
}
