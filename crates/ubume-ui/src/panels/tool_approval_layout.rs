//! Lossless soft wrapping for the evidence a tool approval prompt shows. A shell command is
//! never parsed or rewritten: every printable character stays, in order, and control
//! characters and invisible look-alikes (direction overrides, zero-width characters) are
//! shown as escapes rather than carried out or hidden.

use ubume_core::providers::types::{ToolApprovalKind, ToolApprovalRequest};

/// Whether `scalar` is a character the prompt shows as an escape: C0 controls other than line
/// feed, DEL, the C1 controls, and the invisible characters that can reorder or disguise text
/// (U+061C, U+200B, U+200C, U+200E, U+200F, U+202A..U+202E, U+2060..U+2069, U+FEFF).
pub(crate) fn is_shown_control(scalar: char) -> bool {
    matches!(
        scalar,
        '\u{0}'..='\u{9}'
            | '\u{b}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{61c}'
            | '\u{200b}'
            | '\u{200c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// `text` with every such character but line feed written as a visible escape: `\t`, `\r`,
/// `\xNN` for code points up to U+00FF or `\uNNNN` above, in lower-case hex. Line feeds stay
/// line breaks.
pub fn visible_approval_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for scalar in text.chars() {
        if !is_shown_control(scalar) {
            out.push(scalar);
            continue;
        }
        match scalar {
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ if (scalar as u32) <= 0xff => out.push_str(&format!("\\x{:02x}", scalar as u32)),
            _ => out.push_str(&format!("\\u{:04x}", scalar as u32)),
        }
    }
    out
}

/// Splits `text` (after [`visible_approval_text`]) into rows of at most `width` cells,
/// breaking between graphemes wherever a row is full and at every line feed. A grapheme
/// wider than the row still gets a row of its own, so nothing is lost; joining the rows
/// gives the visible text back without its line feeds.
pub fn wrap_approval_text(text: &str, width: usize) -> Vec<String> {
    let limit = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut cells = 0;
    let visible = visible_approval_text(text);
    for unit in ubume_text::units(&visible) {
        if unit.text == "\n" {
            rows.push(std::mem::take(&mut row));
            cells = 0;
        } else {
            if !row.is_empty() && cells + unit.width > limit {
                rows.push(std::mem::take(&mut row));
                cells = 0;
            }
            row.push_str(unit.text);
            cells += unit.width;
        }
    }
    rows.push(row);
    rows
}

/// Every piece of evidence for `request`, wrapped to `width`: who asks to do what, the
/// description, the exact command, other input, paths, workspace, reason and restrictions.
/// All of it stays reachable in the prompt's scrolling details area.
pub fn approval_evidence_rows(request: &ToolApprovalRequest, width: usize) -> Vec<String> {
    let action = if request.kind == Some(ToolApprovalKind::Command) {
        "run a shell command".to_string()
    } else {
        format!("use {}", request.tool)
    };
    let mut lines: Vec<String> = vec![format!(
        "{} wants to {action}.",
        request.provider.as_deref().unwrap_or("The local model")
    )];
    lines.extend(request.description.clone());
    if let Some(command) = &request.command {
        lines.push(format!("Command: {command}"));
    }
    if let Some(details) = request
        .details
        .as_deref()
        .filter(|details| !details.is_empty() && *details != "{}")
    {
        lines.push(format!("Input: {details}"));
    }
    let path_label = if request.kind == Some(ToolApprovalKind::File) {
        "File"
    } else {
        "Path"
    };
    lines.extend(
        request
            .paths
            .iter()
            .map(|path| format!("{path_label}: {path}")),
    );
    if let Some(workspace) = request.workspace.as_deref().filter(|text| !text.is_empty()) {
        lines.push(format!("Workspace: {workspace}"));
    }
    if let Some(reason) = request.reason.as_deref().filter(|text| !text.is_empty()) {
        lines.push(format!("Reason: {reason}"));
    }
    if request.outside_workspace == Some(true) {
        lines.push("This path is outside the workspace.".to_string());
    }
    lines.extend(request.restriction.clone());
    if request
        .command
        .as_deref()
        .unwrap_or("")
        .chars()
        .any(is_shown_control)
    {
        lines.push("Control characters above are displayed as literal escapes.".to_string());
    }
    let text = lines
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    wrap_approval_text(&text, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_wrapping_preserves_every_printable_source_character() {
        let source = format!(
            "cp \"雪👩🏽‍💻é long  quoted path\" && {} | sed -n '5,14p'",
            "x".repeat(200)
        );
        for width in [2, 10, 54, 76, 96] {
            let lines = wrap_approval_text(&source, width);
            assert_eq!(lines.join(""), source);
            if width > 2 {
                for line in &lines {
                    assert!(ubume_text::width(line) <= width, "{line}");
                }
            }
        }
        assert_eq!(wrap_approval_text("a\n\nb", 10), vec!["a", "", "b"]);
        assert_eq!(
            visible_approval_text("\u{1b}[31mCOMMAND\t\r\u{1b}[0m"),
            "\\x1b[31mCOMMAND\\t\\r\\x1b[0m"
        );
        assert_eq!(
            visible_approval_text("cat \u{202E}txt.exe\u{200B}"),
            "cat \\u202etxt.exe\\u200b"
        );
    }

    fn command_request(command: &str) -> ToolApprovalRequest {
        let mut request: ToolApprovalRequest = serde_json::from_value(
            serde_json::json!({ "tool": "Bash", "signature": "s", "paths": [] }),
        )
        .expect("a request");
        request.command = Some(command.to_string());
        request
    }

    /// The reference checks with one shared `/g` regex, whose position its own escaping resets
    /// before each check, so its note is never missing either.
    #[test]
    fn the_control_character_note_is_shown_on_every_check() {
        const NOTE: &str = "Control characters above are displayed as literal escapes.";
        for command in ["a\u{1b}b", "x\u{202e}y", "z\u{200b}", "\u{feff}"] {
            let request = command_request(command);
            // The same request checked again and again, at several widths.
            for _ in 0..5 {
                let rows = approval_evidence_rows(&request, 200);
                assert_eq!(rows.last().map(String::as_str), Some(NOTE), "{command:?}");
            }
        }
        let plain = approval_evidence_rows(&command_request("ls\tx\nf"), 200);
        assert!(plain.last().is_some_and(|row| row == NOTE), "a tab counts");
        let clean = approval_evidence_rows(&command_request("ls -la"), 200);
        assert!(!clean.iter().any(|row| row.contains("Control characters")));
    }

    #[test]
    fn c1_controls_and_delete_are_escaped() {
        assert_eq!(
            visible_approval_text("a\u{7f}b\u{9b}c\u{85}"),
            "a\\x7fb\\x9bc\\x85"
        );
        assert_eq!(visible_approval_text("keep\nline"), "keep\nline");
    }
}
