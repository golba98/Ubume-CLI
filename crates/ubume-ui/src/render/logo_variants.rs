//! The Ubume logo art variants and their size breakpoints. A port of
//! `src/ui/render/logoVariants.ts`.
//!
//! Each variant is a list of exact terminal rows. Never draw these rows bold: bold full
//! blocks and box-drawing characters leave per-glyph gaps in most terminal fonts. Each row
//! must also stay on exactly one terminal line (truncate, never wrap).
//!
//! Selection reads the `UBUME_*` overrides from the environment on every call.

use ubume_core::env::Env;

/// 6-row ANSI Shadow block-character logo: the canonical wordmark. Requires
/// [`LOGO_LARGE_MIN_COLS`] columns.
pub const LOGO_LARGE: &[&str] = &[
    "██╗   ██╗██████╗ ██╗   ██╗███╗   ███╗███████╗",
    "██║   ██║██╔══██╗██║   ██║████╗ ████║██╔════╝",
    "██║   ██║██████╔╝██║   ██║██╔████╔██║█████╗  ",
    "██║   ██║██╔══██╗██║   ██║██║╚██╔╝██║██╔══╝  ",
    "╚██████╔╝██████╔╝╚██████╔╝██║ ╚═╝ ██║███████╗",
    " ╚═════╝ ╚═════╝  ╚═════╝ ╚═╝     ╚═╝╚══════╝",
];

/// 4-row pure-ASCII art logo. Requires [`LOGO_MEDIUM_MIN_COLS`] columns.
pub const LOGO_MEDIUM: &[&str] = &[
    " _   _ ____  _   _ __  __ _____ ",
    "| | | | __ )| | | |  \\/  | ____|",
    "| |_| |  _ \\| |_| | |\\/| |  _|  ",
    " \\___/|____/ \\___/|_|  |_|_____|",
];

/// 1-row compact logo. Requires [`LOGO_COMPACT_MIN_COLS`] columns.
pub const LOGO_COMPACT: &[&str] = &["✦ UBUME"];

/// No logo: text only.
pub const NO_LOGO: &[&str] = &[];

/// Columns the large logo needs; aligned with the side-by-side header breakpoint so any
/// terminal that can show it gets the block wordmark rather than the thin ASCII fallback.
pub const LOGO_LARGE_MIN_COLS: f64 = 72.0;
/// Columns the medium logo needs.
pub const LOGO_MEDIUM_MIN_COLS: f64 = 72.0;
/// Columns the compact logo needs.
pub const LOGO_COMPACT_MIN_COLS: f64 = 48.0;

/// Terminal rows the large logo needs without crowding out the metadata and composer.
pub const LOGO_LARGE_MIN_ROWS: f64 = 35.0;
/// Terminal rows the medium logo needs.
pub const LOGO_MEDIUM_MIN_ROWS: f64 = 16.0;
/// Terminal rows the compact logo needs.
pub const LOGO_COMPACT_MIN_ROWS: f64 = 12.0;

const LOGO_VARIANTS: [(&[&str], f64, f64); 3] = [
    (LOGO_LARGE, LOGO_LARGE_MIN_COLS, LOGO_LARGE_MIN_ROWS),
    (LOGO_MEDIUM, LOGO_MEDIUM_MIN_COLS, LOGO_MEDIUM_MIN_ROWS),
    (LOGO_COMPACT, LOGO_COMPACT_MIN_COLS, LOGO_COMPACT_MIN_ROWS),
];

fn is_no_logo_env(env: &Env) -> bool {
    env.get("UBUME_NO_ASCII_LOGO") == Some("1")
}

fn is_compact_logo_env(env: &Env) -> bool {
    env.get("UBUME_COMPACT_LOGO") == Some("1")
}

/// The best logo variant for a terminal width. Never the medium ASCII variant: below the
/// large breakpoint it drops straight to the compact logo (or nothing).
///
/// `UBUME_NO_ASCII_LOGO=1` always gives text only; `UBUME_COMPACT_LOGO=1` always gives the
/// compact logo.
pub fn select_logo_variant(cols: f64, env: &Env) -> &'static [&'static str] {
    if is_no_logo_env(env) {
        return NO_LOGO;
    }
    if is_compact_logo_env(env) {
        return LOGO_COMPACT;
    }
    if cols >= LOGO_LARGE_MIN_COLS {
        return LOGO_LARGE;
    }
    if cols >= LOGO_COMPACT_MIN_COLS {
        return LOGO_COMPACT;
    }
    NO_LOGO
}

/// The largest logo variant that fits both the columns and the rows, so a wide but short
/// terminal steps down to a shorter logo before falling back to text only. Honours the same
/// overrides as [`select_logo_variant`].
pub fn select_logo_variant_for_viewport(
    cols: f64,
    rows: f64,
    env: &Env,
) -> &'static [&'static str] {
    if is_no_logo_env(env) {
        return NO_LOGO;
    }
    if is_compact_logo_env(env) {
        return if rows >= LOGO_COMPACT_MIN_ROWS {
            LOGO_COMPACT
        } else {
            NO_LOGO
        };
    }
    LOGO_VARIANTS
        .iter()
        .find(|(_, min_cols, min_rows)| cols >= *min_cols && rows >= *min_rows)
        .map_or(NO_LOGO, |(logo, _, _)| logo)
}

/// The display width of the widest row of a logo.
pub fn get_logo_width(logo: &[&str]) -> usize {
    logo.iter()
        .map(|line| ubume_text::string_width(line))
        .max()
        .unwrap_or(0)
}
