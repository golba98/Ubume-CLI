//! The rows of the usage panel: a [`UsageViewState`] turned into width-bounded lines of text,
//! each with a semantic tone, plus the pinned footer.
//!
//! Every row is clamped to the given width in terminal cells, so the panel draws each as one
//! truncated line and scrolls by row index. Time-dependent text takes `now` and a time zone,
//! so the module has no state and no side effects.

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::Millis;
use ubume_core::time::{self, Zone};
use ubume_core::usage::types::{
    UsageBillingMode, UsageFact, UsageFactTone, UsageFreshness, UsageLimit, UsageLimitState,
    UsageStatus, UsageUnit,
};
use ubume_core::usage::usage_service::{UsageOrigin, UsageViewState};
use ubume_text::{clamp_visual, js, width as text_width, wrap_plain};

ubume_core::string_enum! {
    /// The semantic color of a row; the panel maps it to a theme color.
    pub enum UsageRowTone {
        Text = "text",
        Muted = "muted",
        Dim = "dim",
        Accent = "accent",
        Success = "success",
        Warning = "warning",
        Error = "error",
    }
}

/// One drawn line. `key` is stable within one build of the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRow {
    /// `r0`, `r1`, … for body rows and `f0`, `f1`, … for footer rows.
    pub key: String,
    /// The row's text, at most the build width in cells.
    pub text: String,
    /// The row's color role.
    pub tone: UsageRowTone,
    /// Whether the row is drawn bold.
    pub bold: bool,
}

/// How the body rows are built.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsageRowOptions {
    /// The width in cells; anything under 12 counts as 12.
    pub width: usize,
    /// The current time, for relative reset times.
    pub now: Millis,
    /// Keep only the essentials (no description, links or source).
    pub compact: bool,
    /// The zone absolute times are shown in.
    pub zone: Zone,
}

const BAR_FILLED: &str = "█";
const BAR_EMPTY: &str = "░";
const MINUTE_MS: f64 = 60_000.0;
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

/// A percentage rounded for display without inventing precision at the extremes:
/// `Unavailable`, `0%`, `<1%`, `42%`, `>99%`, `100%`.
pub fn format_percent(value: Option<f64>) -> String {
    let Some(value) = value else {
        return "Unavailable".to_string();
    };
    if value <= 0.0 {
        return "0%".to_string();
    }
    if value >= 100.0 {
        return "100%".to_string();
    }
    if value < 1.0 {
        return "<1%".to_string();
    }
    if value > 99.0 {
        return ">99%".to_string();
    }
    format!("{}%", js::number_to_string(js::round(value)))
}

/// A bar of `width` cells (at least one) filled in proportion to a 0–100 percentage.
pub fn render_usage_bar(used_percent: f64, width: usize) -> String {
    let cells = width.max(1);
    let filled = js::round(used_percent / 100.0 * cells as f64)
        .max(0.0)
        .min(cells as f64) as usize;
    format!(
        "{}{}",
        BAR_FILLED.repeat(filled),
        BAR_EMPTY.repeat(cells - filled)
    )
}

/// A duration rounded to minutes: `<1m`, `42m`, `3h 5m`, `2d 4h`. Negative input counts as
/// zero.
pub fn format_duration_short(ms: f64) -> String {
    let minutes = js::round(ms / MINUTE_MS).max(0.0);
    if minutes < 1.0 {
        return "<1m".to_string();
    }
    if minutes < 60.0 {
        return format!("{}m", js::number_to_string(minutes));
    }
    let hours = (minutes / 60.0).floor();
    if hours < 24.0 {
        return format!(
            "{}h {}m",
            js::number_to_string(hours),
            js::number_to_string(minutes % 60.0)
        );
    }
    let days = (hours / 24.0).floor();
    format!(
        "{}d {}h",
        js::number_to_string(days),
        js::number_to_string(hours % 24.0)
    )
}

/// An absolute time: `HH:MM` on the same calendar day as `now` (in `zone`), `Wed HH:MM`
/// within six days, otherwise `Mar 4 HH:MM`.
fn format_clock(ms: Millis, now: Millis, zone: Zone) -> String {
    let same_day = time::format_iso_date(ms, zone) == time::format_iso_date(now, zone);
    let clock = time::format_clock_24(ms, zone);
    if same_day {
        return clock;
    }
    let within_week = (ms - now).abs() < 6.0 * DAY_MS;
    let day = if within_week {
        time::format_weekday_short(ms, zone)
    } else {
        time::format_month_day(ms, zone)
    };
    format!("{day} {clock}")
}

/// `Resets in 3h 5m (14:15)`, `Reset due now` once the time has passed, or `None` when the
/// reset time is unknown.
pub fn format_reset_time(resets_at: Option<Millis>, now: Millis, zone: Zone) -> Option<String> {
    let resets_at = resets_at?;
    if resets_at <= now {
        return Some("Reset due now".to_string());
    }
    Some(format!(
        "Resets in {} ({})",
        format_duration_short(resets_at - now),
        format_clock(resets_at, now, zone)
    ))
}

/// How long ago data was read: `just now` under five seconds, `42s ago`, then the short
/// duration followed by `ago`.
pub fn format_checked_ago(at: Millis, now: Millis) -> String {
    let seconds = js::round((now - at) / 1000.0).max(0.0);
    if seconds < 5.0 {
        return "just now".to_string();
    }
    if seconds < 60.0 {
        return format!("{}s ago", js::number_to_string(seconds));
    }
    format!("{} ago", format_duration_short(now - at))
}

fn billing_label(mode: UsageBillingMode) -> &'static str {
    match mode {
        UsageBillingMode::Subscription => "Subscription",
        UsageBillingMode::Api => "API billing",
        UsageBillingMode::Local => "Local inference",
        UsageBillingMode::Unknown => "Billing unknown",
    }
}

fn status_line(status: UsageStatus) -> Option<(&'static str, UsageRowTone)> {
    match status {
        UsageStatus::Available => None,
        UsageStatus::Partial => {
            Some(("Some usage metrics are unavailable.", UsageRowTone::Warning))
        }
        UsageStatus::Unsupported => Some((
            "Usage reporting is not supported for this provider.",
            UsageRowTone::Warning,
        )),
        UsageStatus::AuthenticationRequired => Some(("Sign-in required.", UsageRowTone::Error)),
        UsageStatus::TemporarilyUnavailable => {
            Some(("Usage could not be retrieved.", UsageRowTone::Error))
        }
    }
}

/// Below this width a limit takes two rows (label and numbers, then bar and reset).
const SINGLE_ROW_MIN_WIDTH: usize = 60;
const MAX_LABEL_WIDTH: usize = 28;

fn fact_tone(fact: &UsageFact) -> UsageRowTone {
    match fact.tone {
        None => UsageRowTone::Text,
        Some(UsageFactTone::Muted) => UsageRowTone::Muted,
        Some(UsageFactTone::Warning) => UsageRowTone::Warning,
        Some(UsageFactTone::Error) => UsageRowTone::Error,
        Some(UsageFactTone::Success) => UsageRowTone::Success,
    }
}

/// Exhausted is an error, at least 90% used a warning, anything else the accent.
fn limit_tone(limit: &UsageLimit) -> UsageRowTone {
    if limit.state == Some(UsageLimitState::Exhausted) {
        return UsageRowTone::Error;
    }
    if limit.used_percent.is_some_and(|used| used >= 90.0) {
        return UsageRowTone::Warning;
    }
    UsageRowTone::Accent
}

fn format_count(value: f64) -> String {
    js::to_locale_string_en_us(value)
}

/// The numbers for one limit, without the bar or reset time.
fn limit_summary(limit: &UsageLimit) -> String {
    if limit.unit != UsageUnit::Percent
        && let Some(total) = limit.total
    {
        let used = limit
            .used
            .or_else(|| limit.remaining.map(|remaining| total - remaining));
        let unit = if limit.unit == UsageUnit::Tokens {
            "tokens"
        } else {
            "requests"
        };
        return match used {
            Some(used) => format!("{} / {} {unit}", format_count(used), format_count(total)),
            None => format!("{} {unit} limit", format_count(total)),
        };
    }
    if limit.unit != UsageUnit::Percent
        && let Some(used) = limit.used
    {
        return format!("{} {}", format_count(used), limit.unit.id());
    }
    if limit.used_percent.is_none() {
        return "Unavailable".to_string();
    }
    format!("{} used", format_percent(limit.used_percent))
}

/// Clamps then pads with spaces to exactly `width` cells, for aligned label columns.
fn pad_to_width(text: &str, width: usize) -> String {
    let clamped = clamp_visual(text, width);
    let pad = width.saturating_sub(text_width(&clamped));
    format!("{clamped}{}", " ".repeat(pad))
}

/// ` (14:15)` at the end of a reset text.
static RESET_CLOCK: LazyLock<Regex> = LazyLock::new(|| match Regex::new(r" \([^)]*\)$") {
    Ok(regex) => regex,
    Err(error) => panic!("reset clock pattern: {error}"),
});

/// `text` with its first UTF-16 unit lower-cased, as `text[0].toLowerCase() + text.slice(1)`.
fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_lowercase(), chars.as_str()),
        None => String::new(),
    }
}

/// `line.slice(0, line.length - 1)`: drops the last UTF-16 unit. When that cuts a surrogate
/// pair, JavaScript keeps a lone surrogate, which reaches the terminal as U+FFFD.
fn drop_last_unit(line: &str) -> String {
    match line.chars().next_back() {
        None => String::new(),
        Some(last) => {
            let kept = &line[..line.len() - last.len_utf8()];
            if last.len_utf16() == 2 {
                format!("{kept}\u{FFFD}")
            } else {
                kept.to_string()
            }
        }
    }
}

struct RowSink {
    width: usize,
    rows: Vec<UsageRow>,
}

impl RowSink {
    fn push(&mut self, text: &str, tone: UsageRowTone, bold: bool) {
        let key = format!("r{}", self.rows.len());
        self.rows.push(UsageRow {
            key,
            text: clamp_visual(text, self.width),
            tone,
            bold,
        });
    }

    fn push_wrapped(&mut self, text: &str, tone: UsageRowTone, indent: &str, max_lines: usize) {
        let wrap_width = self.width.saturating_sub(js::utf16_len(indent)).max(4);
        let lines = wrap_plain(text, wrap_width, None);
        let total = lines.len();
        for (index, line) in lines.into_iter().take(max_lines).enumerate() {
            let truncated = index + 1 == max_lines && total > max_lines;
            let body = if truncated {
                format!("{}…", drop_last_unit(&line))
            } else {
                line
            };
            self.push(&format!("{indent}{body}"), tone, false);
        }
    }

    fn blank(&mut self) {
        if self.rows.last().is_some_and(|row| !row.text.is_empty()) {
            self.push("", UsageRowTone::Text, false);
        }
    }
}

struct LimitSpec<'a> {
    limit: &'a UsageLimit,
    indent: &'static str,
    summary: String,
    reset_full: Option<String>,
    reset_short: Option<String>,
    full: String,
    short: String,
    has_bar: bool,
    fixed: usize,
}

/// The body rows for a usage view, data first: status, limits, facts, account, then
/// background text. The panel pins the footer itself.
pub fn build_usage_panel_rows(view: &UsageViewState, options: &UsageRowOptions) -> Vec<UsageRow> {
    let width = options.width.max(12);
    let mut sink = RowSink {
        width,
        rows: Vec::new(),
    };

    let Some(snapshot) = &view.snapshot else {
        let text = if view.in_flight {
            "Checking usage…"
        } else {
            "No usage data yet."
        };
        sink.push(text, UsageRowTone::Muted, false);
        return sink.rows;
    };

    let message = snapshot.message.as_deref().filter(|text| !text.is_empty());
    let status = status_line(snapshot.status);
    if let Some((text, tone)) = status
        && !(snapshot.status == UsageStatus::Partial && message.is_some())
    {
        sink.push(text, tone, true);
    }
    if let Some(message) = message {
        let tone = match status {
            Some((_, UsageRowTone::Error)) => UsageRowTone::Error,
            Some(_) => UsageRowTone::Muted,
            None => UsageRowTone::Warning,
        };
        sink.push_wrapped(message, tone, "", if options.compact { 2 } else { 4 });
    }

    let single_row = width >= SINGLE_ROW_MIN_WIDTH;
    // Labels get at most about a third of the row so the numbers always fit.
    let widest_label = snapshot
        .limits
        .iter()
        .map(|limit| text_width(&limit.label))
        .max()
        .unwrap_or(0);
    let label_width = MAX_LABEL_WIDTH
        .min((width as f64 * 0.35).floor() as usize)
        .min(widest_label);
    let specs: Vec<LimitSpec<'_>> = snapshot
        .limits
        .iter()
        .map(|limit| {
            let indent = if limit
                .group
                .as_deref()
                .is_some_and(|group| !group.is_empty())
            {
                "  "
            } else {
                ""
            };
            let summary = if limit.state == Some(UsageLimitState::Exhausted) {
                format!("{} · limit reached", limit_summary(limit))
            } else {
                limit_summary(limit)
            };
            let reset = format_reset_time(limit.resets_at, options.now, options.zone);
            let reset_full = reset.as_deref().map(lower_first);
            // Without the "(14:15)" clock, for rows that would not otherwise fit.
            let reset_short = reset_full
                .as_deref()
                .map(|full| RESET_CLOCK.replace(full, "").into_owned());
            let with_reset = |reset: &Option<String>| match reset.as_deref() {
                Some(text) if !text.is_empty() => format!("{summary} · {text}"),
                _ => summary.clone(),
            };
            LimitSpec {
                limit,
                indent,
                full: with_reset(&reset_full),
                short: with_reset(&reset_short),
                summary: summary.clone(),
                reset_full,
                reset_short,
                has_bar: limit.used_percent.is_some(),
                fixed: text_width(indent) + label_width + 2,
            }
        })
        .collect();
    // One bar width for the whole panel keeps the columns aligned; rows whose full text would
    // not fit next to it drop the reset clock instead.
    let bar_width = specs
        .iter()
        .filter(|spec| spec.has_bar)
        .map(|spec| width as i64 - spec.fixed as i64 - 1 - text_width(&spec.full) as i64)
        .fold(20_i64, i64::min)
        .max(8) as usize;

    let mut group: Option<&str> = None;
    for (index, spec) in specs.iter().enumerate() {
        let limit = spec.limit;
        if index == 0 || limit.group.as_deref() != group {
            group = limit.group.as_deref();
            if index > 0 || !sink.rows.is_empty() {
                sink.blank();
            }
            if let Some(name) = group.filter(|name| !name.is_empty()) {
                sink.push(name, UsageRowTone::Accent, true);
            }
        }
        let tone = if spec.has_bar {
            limit_tone(limit)
        } else if spec.summary == "Unavailable" {
            UsageRowTone::Muted
        } else {
            UsageRowTone::Text
        };
        let used_percent = limit.used_percent.unwrap_or(0.0);

        if single_row {
            let label = pad_to_width(&limit.label, label_width);
            let bar_cells = if spec.has_bar { bar_width + 1 } else { 0 };
            let numbers = if spec.fixed + bar_cells + text_width(&spec.full) <= width {
                &spec.full
            } else {
                &spec.short
            };
            let bar = if spec.has_bar {
                format!("{} ", render_usage_bar(used_percent, bar_width))
            } else {
                String::new()
            };
            sink.push(
                &format!("{}{label}  {bar}{numbers}", spec.indent),
                tone,
                false,
            );
        } else {
            sink.push(
                &format!("{}{}  {}", spec.indent, limit.label, spec.summary),
                tone,
                true,
            );
            let lead = format!("{}  ", spec.indent);
            let narrow_bar = (width as i64 - text_width(&lead) as i64).clamp(6, 12) as usize;
            let bar = spec
                .has_bar
                .then(|| render_usage_bar(used_percent, narrow_bar));
            let line_for = |reset: &Option<String>| {
                let parts: Vec<&str> = [bar.as_deref(), reset.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .collect();
                format!("{lead}{}", parts.join(" "))
            };
            let full_line = line_for(&spec.reset_full);
            let line = if text_width(&full_line) <= width {
                full_line
            } else {
                line_for(&spec.reset_short)
            };
            if bar.is_some()
                || spec
                    .reset_full
                    .as_deref()
                    .is_some_and(|text| !text.is_empty())
            {
                let line_tone = if tone == UsageRowTone::Error {
                    UsageRowTone::Error
                } else {
                    UsageRowTone::Muted
                };
                sink.push(&line, line_tone, false);
            }
        }
        if let Some(note) = limit.note.as_deref().filter(|note| !note.is_empty()) {
            sink.push_wrapped(note, UsageRowTone::Dim, &format!("{}  ", spec.indent), 1);
        }
    }

    if !snapshot.facts.is_empty() {
        sink.blank();
        for fact in &snapshot.facts {
            sink.push_wrapped(
                &format!("{}: {}", fact.label, fact.value),
                fact_tone(fact),
                "",
                usize::MAX,
            );
        }
    }

    let account = snapshot.account.as_ref();
    let parts: Vec<&str> = [
        account.and_then(|account| account.label.as_deref()),
        account.and_then(|account| account.plan.as_deref()),
        account.and_then(|account| account.auth_method.as_deref()),
        Some(billing_label(snapshot.billing_mode)),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .collect();
    let account_text = parts.join(" · ");
    if snapshot.facts.is_empty() {
        sink.blank();
    }
    let account_line = if account.is_some() {
        format!("Account: {account_text}")
    } else {
        format!("Account: Unavailable · {account_text}")
    };
    sink.push_wrapped(&account_line, UsageRowTone::Muted, "", usize::MAX);

    if !options.compact {
        if let Some(description) = snapshot
            .description
            .as_deref()
            .filter(|text| !text.is_empty())
        {
            sink.blank();
            sink.push_wrapped(description, UsageRowTone::Dim, "", 3);
        }
        if let Some(links) = snapshot.links.as_ref().filter(|links| !links.is_empty()) {
            sink.blank();
            for link in links {
                sink.push(
                    &format!("{}: {}", link.label, link.url),
                    UsageRowTone::Dim,
                    false,
                );
            }
        }
        sink.blank();
        sink.push(
            &format!("Source: {}", snapshot.source),
            UsageRowTone::Dim,
            false,
        );
    }
    sink.rows
}

/// How the footer is built.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsageFooterOptions {
    /// The width in cells; anything under 12 counts as 12.
    pub width: usize,
    /// The current time.
    pub now: Millis,
    /// The zone absolute times are shown in.
    pub zone: Zone,
    /// When R contacts the provider again, in epoch milliseconds.
    pub refresh_available_at: Millis,
    /// Include the scroll hint; the panel reserves room for the scrollable variant.
    pub scrollable: bool,
}

/// The pinned footer: how fresh the data is (live, cached, stale or observed) and the keys,
/// on one line when it fits. A stale view whose latest attempt failed adds the failure.
pub fn build_usage_footer_rows(
    view: &UsageViewState,
    options: &UsageFooterOptions,
) -> Vec<UsageRow> {
    let width = options.width.max(12);
    let mut rows: Vec<UsageRow> = Vec::new();
    let mut push = |text: &str, tone: UsageRowTone| {
        let key = format!("f{}", rows.len());
        rows.push(UsageRow {
            key,
            text: clamp_visual(text, width),
            tone,
            bold: false,
        });
    };

    let freshness = view.snapshot.as_ref().map(|snapshot| {
        let verb = if snapshot.freshness == UsageFreshness::Observed {
            "Observed"
        } else {
            "Checked"
        };
        let mut text = match snapshot.retrieved_at {
            None => format!("{verb} never"),
            Some(at) => format!(
                "{verb} {} ({})",
                format_checked_ago(at, options.now),
                format_clock(at, options.now, options.zone)
            ),
        };
        if view.origin == Some(UsageOrigin::Stale) {
            text.push_str(" · stale");
        } else if view.origin == Some(UsageOrigin::Cached)
            && snapshot.freshness == UsageFreshness::Live
        {
            text.push_str(" · cached");
        }
        text
    });
    let cooldown_ms = options.refresh_available_at - options.now;
    let refresh = if view.in_flight {
        "Checking…".to_string()
    } else if cooldown_ms > 0.0 {
        let wait = if cooldown_ms < 60_000.0 {
            format!("{}s", js::number_to_string((cooldown_ms / 1000.0).ceil()))
        } else {
            format_duration_short(cooldown_ms)
        };
        format!("R in {wait}")
    } else {
        "R refresh".to_string()
    };
    let mut keys = vec![refresh.as_str()];
    if options.scrollable {
        keys.push("↑/↓ scroll");
    }
    keys.push("Esc close");
    let keys = keys.join(" · ");
    let stale = view.origin == Some(UsageOrigin::Stale);
    let tone = if stale {
        UsageRowTone::Warning
    } else {
        UsageRowTone::Dim
    };
    let combined = match &freshness {
        Some(freshness) => format!("{freshness} · {keys}"),
        None => keys.clone(),
    };
    if text_width(&combined) <= width {
        push(&combined, tone);
    } else {
        if let Some(freshness) = &freshness {
            push(freshness, tone);
        }
        push(&keys, UsageRowTone::Dim);
    }
    if stale && let Some(error) = view.last_error.as_deref().filter(|text| !text.is_empty()) {
        let lines = wrap_plain(&format!("Latest attempt failed: {error}"), width, None);
        for line in lines.iter().take(2) {
            push(line, UsageRowTone::Warning);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_round_to_minutes() {
        assert_eq!(format_duration_short(-5.0), "<1m");
        assert_eq!(format_duration_short(29_000.0), "<1m");
        assert_eq!(format_duration_short(42.0 * MINUTE_MS), "42m");
        assert_eq!(format_duration_short(185.0 * MINUTE_MS), "3h 5m");
        assert_eq!(format_duration_short(52.0 * 60.0 * MINUTE_MS), "2d 4h");
    }

    #[test]
    fn a_cut_surrogate_pair_becomes_a_replacement_character() {
        assert_eq!(drop_last_unit("ab😀"), "ab\u{FFFD}");
        assert_eq!(drop_last_unit("abc"), "ab");
        assert_eq!(drop_last_unit(""), "");
    }

    #[test]
    fn the_reset_clock_is_only_stripped_at_the_end() {
        assert_eq!(
            RESET_CLOCK.replace("resets in 2h (14:15)", ""),
            "resets in 2h"
        );
        assert_eq!(RESET_CLOCK.replace("a (b) c", ""), "a (b) c");
    }
}
