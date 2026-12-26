//! Checks executable names and paths, and the arguments of Windows batch launches, before a
//! process is started, so a configured value can never smuggle shell syntax or arguments.

use crate::host::Host;
use ubume_text::js;

/// What executable lookups ask of the file system. The real one is [`RealFiles`]; tests
/// give a fake so both the Windows and Unix rules can be checked on any machine.
pub trait FileProbe {
    /// Whether something exists at `path`, following links: Node's `existsSync`.
    fn exists(&self, path: &str) -> bool;
    /// Whether `path` may be executed: Node's `accessSync(path, X_OK)`. Windows has no
    /// execute permission, so there it is the same as [`FileProbe::exists`].
    fn is_executable(&self, path: &str) -> bool;
    /// Whether `path` is a regular file, following links: `statSync(path).isFile()`. A probe
    /// that does not tell files from folders says what [`FileProbe::exists`] says.
    fn is_file(&self, path: &str) -> bool {
        self.exists(path)
    }
}

/// The machine's own file system.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealFiles;

impl FileProbe for RealFiles {
    fn exists(&self, path: &str) -> bool {
        !path.contains('\0') && std::fs::metadata(path).is_ok()
    }

    fn is_executable(&self, path: &str) -> bool {
        !path.contains('\0')
            && crate::process::command_runner::sys::can_execute(std::path::Path::new(path))
    }

    fn is_file(&self, path: &str) -> bool {
        !path.contains('\0') && std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
    }
}

/// How [`normalize_executable_value`] treats a value.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecutableValidationOptions<'a> {
    /// The name of the setting, used in error messages.
    pub label: &'a str,
    /// The folder relative paths are resolved from; the working directory when absent.
    pub cwd: Option<&'a str>,
    /// Refuse a path that does not exist. Off when absent.
    pub require_existing_path: Option<bool>,
    /// Accept a bare command name such as `codex`. On when absent.
    pub allow_bare_executable: Option<bool>,
}

fn is_control(scalar: char) -> bool {
    matches!(scalar, '\u{0}'..='\u{1f}' | '\u{7f}')
}

fn is_shell_metacharacter(scalar: char) -> bool {
    matches!(scalar, ';' | '&' | '|' | '<' | '>' | '`' | '$')
}

fn is_batch_metacharacter(scalar: char) -> bool {
    is_shell_metacharacter(scalar) || is_control(scalar) || matches!(scalar, '"' | '^' | '%' | '!')
}

fn is_bare_executable(value: &str) -> bool {
    let mut scalars = value.chars();
    scalars
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && scalars.all(|scalar| scalar.is_ascii_alphanumeric() || matches!(scalar, '.' | '_' | '-'))
}

fn strip_balanced_wrapping_quotes(value: &str) -> &str {
    if js::utf16_len(value) < 2 {
        return value;
    }
    let bytes = value.as_bytes();
    let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
    if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
        return js::trim(&value[1..value.len() - 1]);
    }
    value
}

fn starts_with_drive(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn looks_like_path(value: &str) -> bool {
    value.contains(['\\', '/']) || starts_with_drive(value)
}

fn is_windows_absolute_path(value: &str) -> bool {
    starts_with_drive(value) && matches!(value.as_bytes().get(2), Some(b'\\' | b'/'))
}

fn has_windows_batch_extension(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

fn validate_common_executable_syntax(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{label} is empty."));
    }
    if value.chars().any(is_control) {
        return Err(format!(
            "{label} contains control characters and cannot be used as an executable."
        ));
    }
    if value.contains(['"', '\'']) {
        return Err(format!(
            "{label} must be a command/path only, without embedded quotes."
        ));
    }
    if value.chars().any(is_shell_metacharacter) {
        return Err(format!(
            "{label} contains shell metacharacters and cannot be used as an executable."
        ));
    }
    Ok(())
}

/// Normalizes a command name or path without accepting shell arguments: surrounding
/// whitespace and one pair of wrapping quotes are removed, and a relative path is resolved
/// from the working folder. Invalid syntax, a refused bare name or a required path that is
/// missing is an error.
pub fn normalize_executable_value(
    raw_value: &str,
    options: &ExecutableValidationOptions<'_>,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    let label = options.label;
    let allow_bare_executable = options.allow_bare_executable.unwrap_or(true);
    let require_existing_path = options.require_existing_path.unwrap_or(false);
    let cwd = options.cwd.unwrap_or(&host.cwd);
    let trimmed = strip_balanced_wrapping_quotes(js::trim(raw_value));

    validate_common_executable_syntax(trimmed, label)?;

    if !looks_like_path(trimmed) {
        if !allow_bare_executable {
            return Err(format!("{label} must be an executable path."));
        }
        if !is_bare_executable(trimmed) {
            return Err(format!(
                "{label} must be a single executable name without arguments."
            ));
        }
        return Ok(trimmed.to_string());
    }

    let flavor = host.flavor();
    let normalized = if flavor.is_absolute(trimmed) || is_windows_absolute_path(trimmed) {
        trimmed.to_string()
    } else {
        flavor.resolve(&host.cwd, &[cwd, trimmed])
    };
    validate_common_executable_syntax(&normalized, label)?;

    if require_existing_path && !files.exists(&normalized) {
        return Err(format!(
            "{label} path does not exist: \"{normalized}\"\nCheck the path is correct and the file is accessible, or unset {label}."
        ));
    }

    Ok(normalized)
}

/// Checks executable syntax before a direct launch. A path that does not exist is accepted
/// unless the caller asks for it to exist.
pub fn validate_executable_for_spawn(
    executable: &str,
    options: &ExecutableValidationOptions<'_>,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    normalize_executable_value(
        executable,
        &ExecutableValidationOptions {
            require_existing_path: Some(options.require_existing_path.unwrap_or(false)),
            ..*options
        },
        host,
        files,
    )
}

/// Refuses `cmd.exe` metacharacters in the path of a `.cmd` or `.bat` file before it is
/// wrapped in a `cmd.exe` launch.
pub fn validate_windows_batch_executable_for_cmd(
    executable: &str,
    label: &str,
) -> Result<(), String> {
    if !has_windows_batch_extension(executable) {
        return Ok(());
    }
    validate_windows_batch_argument_for_cmd(executable, label)
}

/// Refuses `cmd.exe` metacharacters in an argument passed through the Windows batch wrapper.
pub fn validate_windows_batch_argument_for_cmd(argument: &str, label: &str) -> Result<(), String> {
    if argument.chars().any(is_batch_metacharacter) {
        return Err(format!(
            "{label} contains characters that are unsafe for cmd.exe batch launch."
        ));
    }
    Ok(())
}
