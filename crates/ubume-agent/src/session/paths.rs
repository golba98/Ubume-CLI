//! The names of a session's folders. Reference: `dsh-session-persistence-jsonl` (`format`).

/// Whether the reference keeps this UTF-16 unit as it is in a file name.
fn is_safe(unit: u16) -> bool {
    u8::try_from(unit)
        .is_ok_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn escape(out: &mut String, unit: u16) {
    out.push_str(&format!("~{unit:04X}"));
}

/// A session id as one folder name; `None` for the empty id, which has none.
pub fn encode_segment(raw: &str) -> Option<String> {
    Some(match raw {
        "" => return None,
        "." => "~002E".into(),
        ".." => "~002E~002E".into(),
        _ => {
            let mut out = String::new();
            for unit in raw.encode_utf16() {
                if is_safe(unit) {
                    out.push(char::from(unit as u8));
                } else {
                    escape(&mut out, unit);
                }
            }
            out
        }
    })
}

/// The folder of the sessions of one project; `None` for an empty path.
pub fn project_key(cwd: &str) -> Option<String> {
    if cwd.is_empty() {
        return None;
    }
    let mut readable = String::new();
    let mut separator_run = false;
    for unit in cwd.encode_utf16() {
        let separator = matches!(u8::try_from(unit), Ok(b'/' | b'\\' | b':'));
        if separator {
            if !separator_run {
                readable.push('-');
            }
        } else if is_safe(unit) {
            readable.push(char::from(unit as u8));
        } else {
            escape(&mut readable, unit);
        }
        separator_run = separator;
    }
    let trimmed = readable.trim_start_matches('-');
    let name = if trimmed.is_empty() { "root" } else { trimmed };
    // Every character is ASCII, so bytes are the reference's UTF-16 units.
    Some(format!("--{}--", &name[..name.len().min(251)]))
}
