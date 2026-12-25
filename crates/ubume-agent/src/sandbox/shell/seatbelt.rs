//! Confining a command with `sandbox-exec`, on macOS.

use ubume_core::Host;

use crate::sandbox::SandboxPolicy;

/// The program that applies the profile. It is part of macOS.
pub(super) const PROGRAM: &str = "sandbox-exec";

/// `path` as a string of the profile language.
fn quoted(path: &str) -> String {
    format!("\"{}\"", path.replace('\\', r"\\").replace('"', "\\\""))
}

/// The arguments for `policy`, up to the `--` before the command. The folders are the ones the
/// file tools may write to ([`SandboxPolicy::writable_roots`]).
pub(super) fn profile(policy: &SandboxPolicy, host: &Host) -> Vec<String> {
    let mut forms = vec![
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        "(deny file-write*)".to_string(),
        "(allow file-write* (literal \"/dev/null\"))".to_string(),
    ];
    let roots: Vec<String> = policy
        .writable_roots(host)
        .iter()
        .map(|root| format!("(subpath {})", quoted(root)))
        .collect();
    if !roots.is_empty() {
        forms.push(format!("(allow file-write* {})", roots.join(" ")));
    }
    vec!["-p".to_string(), forms.join(" ")]
}
