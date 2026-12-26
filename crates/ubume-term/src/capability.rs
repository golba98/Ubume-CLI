//! Whether this terminal can run the interactive UI. A port of the reference's
//! `terminalCapabilities.ts`; the messages are shown to the user verbatim.

use ubume_text::js;

use crate::color::EnvVars;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityReason {
    Supported,
    NoTty,
    UnsupportedTerminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capability {
    pub supported: bool,
    pub reason: CapabilityReason,
    /// Why the UI cannot start. Empty when supported.
    pub message: &'static str,
    /// Shown once when the UI starts anyway.
    pub warning: Option<&'static str>,
}

const SUPPORTED: Capability = Capability {
    supported: true,
    reason: CapabilityReason::Supported,
    message: "",
    warning: None,
};

const WINDOWS_TERM_PREFIXES: [&str; 6] = ["xterm", "screen", "tmux", "ansi", "cygwin", "linux"];

fn starts_with_ignoring_case(text: &str, prefix: &str) -> bool {
    text.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn windows_terminal_is_known(env: &impl EnvVars) -> bool {
    let term = env.var("TERM").unwrap_or("");
    let program = env.var("TERM_PROGRAM").unwrap_or("");
    if env.truthy("WT_SESSION") || env.truthy("ANSICON") {
        return true;
    }
    if env
        .var("ConEmuANSI")
        .is_some_and(|value| value.eq_ignore_ascii_case("ON"))
    {
        return true;
    }
    if ["vscode", "hyper", "jetbrains-jediterm"]
        .iter()
        .any(|name| program.eq_ignore_ascii_case(name))
    {
        return true;
    }
    // "vt" followed by at least one digit: vt100, VT220.
    let vt = starts_with_ignoring_case(term, "vt")
        && term.as_bytes().get(2).is_some_and(u8::is_ascii_digit);
    vt || WINDOWS_TERM_PREFIXES
        .iter()
        .any(|prefix| starts_with_ignoring_case(term, prefix))
}

/// Decides from the environment alone; nothing is written to the terminal. Forcing VT support
/// does not waive the need for an interactive terminal.
pub fn terminal_capability(
    stdin_is_tty: bool,
    stdout_is_tty: bool,
    windows: bool,
    env: &impl EnvVars,
) -> Capability {
    if !stdin_is_tty || !stdout_is_tty {
        return Capability {
            supported: false,
            reason: CapabilityReason::NoTty,
            message: "This UI requires an interactive terminal.",
            warning: None,
        };
    }
    if env.var("UBUME_FORCE_VT") == Some("1") {
        return SUPPORTED;
    }
    if js::trim(env.var("TERM").unwrap_or("")).to_lowercase() == "dumb" {
        return Capability {
            supported: false,
            reason: CapabilityReason::UnsupportedTerminal,
            message: "This terminal does not support the VT control sequences required by the Ubume UI. Use a VT-compatible terminal such as Windows Terminal or the VS Code terminal.",
            warning: None,
        };
    }
    if !windows || windows_terminal_is_known(env) {
        return SUPPORTED;
    }
    if env.var("UBUME_REQUIRE_VT") == Some("1") {
        return Capability {
            supported: false,
            reason: CapabilityReason::UnsupportedTerminal,
            message: "This terminal does not appear to support the VT control sequences required by the Ubume UI. Use Windows Terminal, the VS Code terminal, or another VT-compatible terminal, or set UBUME_FORCE_VT=1 to bypass this check.",
            warning: None,
        };
    }
    Capability {
        warning: Some(
            "This terminal does not advertise VT control sequence support. Ubume will continue because modern Windows terminals usually support VT; set UBUME_REQUIRE_VT=1 to hard-fail when support is not detected.",
        ),
        ..SUPPORTED
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn a_terminal_is_required_even_when_vt_is_forced() {
        let forced = env(&[("UBUME_FORCE_VT", "1")]);
        for (stdin, stdout) in [(false, true), (true, false), (false, false)] {
            let result = terminal_capability(stdin, stdout, false, &forced);
            assert_eq!(
                (result.supported, result.reason),
                (false, CapabilityReason::NoTty)
            );
            assert_eq!(result.message, "This UI requires an interactive terminal.");
        }
        assert!(terminal_capability(true, true, false, &forced).supported);
    }

    #[test]
    fn dumb_terminals_are_refused_unless_forced() {
        for term in ["dumb", " DUMB ", "Dumb\n"] {
            let result = terminal_capability(true, true, false, &env(&[("TERM", term)]));
            assert_eq!(
                result.reason,
                CapabilityReason::UnsupportedTerminal,
                "{term:?}"
            );
            assert!(
                result
                    .message
                    .starts_with("This terminal does not support the VT control sequences")
            );
        }
        assert!(
            terminal_capability(
                true,
                true,
                true,
                &env(&[("TERM", "dumb"), ("UBUME_FORCE_VT", "1")])
            )
            .supported
        );
        assert!(
            terminal_capability(true, true, false, &env(&[])).supported,
            "any other Unix terminal is accepted"
        );
    }

    #[test]
    fn windows_accepts_known_terminals_and_warns_about_the_rest() {
        let known: [&[(&str, &str)]; 9] = [
            &[("WT_SESSION", "abc")],
            &[("ANSICON", "1")],
            &[("ConEmuANSI", "on")],
            &[("TERM_PROGRAM", "VSCode")],
            &[("TERM_PROGRAM", "Hyper")],
            &[("TERM_PROGRAM", "JetBrains-JediTerm")],
            &[("TERM", "XTERM-256color")],
            &[("TERM", "vt100")],
            &[("TERM", "cygwin")],
        ];
        for pairs in known {
            let result = terminal_capability(true, true, true, &env(pairs));
            assert_eq!(
                (result.supported, result.warning),
                (true, None),
                "{pairs:?}"
            );
        }
        for pairs in [
            &[][..],
            &[("TERM", "vt")],
            &[("TERM", "vtx")],
            &[("WT_SESSION", "")],
            &[("ConEmuANSI", "OFF")],
        ] {
            let result = terminal_capability(true, true, true, &env(pairs));
            assert!(
                result.supported
                    && result
                        .warning
                        .is_some_and(|text| text.contains("UBUME_REQUIRE_VT=1")),
                "{pairs:?}"
            );
            let mut strict = env(pairs);
            strict.insert("UBUME_REQUIRE_VT".into(), "1".into());
            let result = terminal_capability(true, true, true, &strict);
            assert_eq!(
                result.reason,
                CapabilityReason::UnsupportedTerminal,
                "{pairs:?}"
            );
            assert!(result.message.contains("UBUME_FORCE_VT=1"));
        }
    }
}
