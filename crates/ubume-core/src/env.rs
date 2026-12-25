//! The process environment and platform as values, so nothing below the entry points reads
//! process globals and every function can be tested for another platform.

use std::collections::BTreeMap;

use ubume_text::js;

/// The operating system family, named as Node's `process.platform` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    Darwin,
    Linux,
    Win32,
    /// Any other Unix.
    Other,
}

impl Platform {
    /// The platform this binary was built for.
    pub const fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::Darwin
        } else if cfg!(target_os = "linux") {
            Platform::Linux
        } else if cfg!(windows) {
            Platform::Win32
        } else {
            Platform::Other
        }
    }

    /// Node's name for the platform: `darwin`, `linux`, `win32`, or the Rust OS name.
    pub const fn node_name(self) -> &'static str {
        match self {
            Platform::Darwin => "darwin",
            Platform::Linux => "linux",
            Platform::Win32 => "win32",
            Platform::Other => std::env::consts::OS,
        }
    }

    pub const fn is_windows(self) -> bool {
        matches!(self, Platform::Win32)
    }

    pub const fn is_macos(self) -> bool {
        matches!(self, Platform::Darwin)
    }
}

/// A set of environment variables. On Windows names are matched without regard to case, as
/// the operating system does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    vars: BTreeMap<String, (String, String)>,
    ignore_case: bool,
}

impl Env {
    /// An empty environment with the name matching of `platform`.
    pub fn new(platform: Platform) -> Env {
        Env {
            vars: BTreeMap::new(),
            ignore_case: platform.is_windows(),
        }
    }

    /// The variables of this process. Names or values that are not valid Unicode are skipped.
    pub fn from_process() -> Env {
        let mut env = Env::new(Platform::current());
        for (name, value) in std::env::vars_os() {
            if let (Ok(name), Ok(value)) = (name.into_string(), value.into_string()) {
                env.set(&name, &value);
            }
        }
        env
    }

    /// An environment holding `pairs`.
    pub fn from_pairs<N: AsRef<str>, V: AsRef<str>>(
        platform: Platform,
        pairs: impl IntoIterator<Item = (N, V)>,
    ) -> Env {
        let mut env = Env::new(platform);
        for (name, value) in pairs {
            env.set(name.as_ref(), value.as_ref());
        }
        env
    }

    fn key(&self, name: &str) -> String {
        if self.ignore_case {
            name.to_uppercase()
        } else {
            name.to_string()
        }
    }

    /// The value of `name`, if set. An empty value is still a value.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars
            .get(&self.key(name))
            .map(|(_, value)| value.as_str())
    }

    /// The value of `name` with surrounding whitespace removed, or `None` when it is unset or
    /// blank: the reference's `env.NAME?.trim() || fallback`.
    pub fn get_trimmed(&self, name: &str) -> Option<&str> {
        self.get(name)
            .map(js::trim)
            .filter(|value| !value.is_empty())
    }

    /// Whether `name` is set to a non-empty value: the reference's `Boolean(env.NAME)`.
    pub fn is_truthy(&self, name: &str) -> bool {
        self.get(name).is_some_and(|value| !value.is_empty())
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.vars
            .insert(self.key(name), (name.to_string(), value.to_string()));
    }

    pub fn remove(&mut self, name: &str) {
        self.vars.remove(&self.key(name));
    }

    /// Every variable as `(name, value)`, with names as they were set.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.vars
            .values()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_values_count_as_set_but_not_as_usable() {
        let env = Env::from_pairs(
            Platform::Linux,
            [("EMPTY", ""), ("BLANK", " \t"), ("HOME", " /home/me ")],
        );
        assert_eq!(env.get("EMPTY"), Some(""));
        assert_eq!(env.get_trimmed("EMPTY"), None);
        assert_eq!(env.get_trimmed("BLANK"), None);
        assert_eq!(env.get_trimmed("HOME"), Some("/home/me"));
        assert!(!env.is_truthy("EMPTY"));
        assert!(env.is_truthy("BLANK"));
        assert_eq!(env.get("home"), None);
    }

    #[test]
    fn windows_names_ignore_case_and_keep_their_spelling() {
        let mut env = Env::from_pairs(Platform::Win32, [("Path", "C:\\bin")]);
        assert_eq!(env.get("PATH"), Some("C:\\bin"));
        assert_eq!(env.iter().collect::<Vec<_>>(), [("Path", "C:\\bin")]);
        env.set("PATH", "D:\\bin");
        assert_eq!(env.iter().collect::<Vec<_>>(), [("PATH", "D:\\bin")]);
        env.remove("path");
        assert_eq!(env.get("Path"), None);
    }
}
