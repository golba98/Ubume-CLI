//! The small animated pieces of the composer's status line: the braille spinner and the
//! status label with trailing dots or a sweeping highlight.
//!
//! Nothing here owns a timer. Each piece is a pure function from a frame index (the number
//! of timer ticks since the animation started) to what is drawn, and the frame intervals are
//! exported so the application loop can schedule the redraw. [`StatusAnimation`] keeps the
//! one piece of state the label's animation has: when its count last restarted.
//!
//! `UBUME_DEBUG_STATIC_STATUS=1` freezes the dots on their last frame and `NO_COLOR` turns
//! off the sweeping highlight; both arrive as [`StatusAnimationFlags`].

use ubume_core::env::Env;
use ubume_json::{Object, Value};
use ubume_layout::{Element, TextNode, TextWrap};
use ubume_text::sanitize::sanitize_terminal_output;

use crate::theme::{Theme, ThemeToken};

/// The spinner's braille frames, in order.
pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Milliseconds between spinner frames.
pub const SPINNER_FRAME_MS: f64 = 80.0;

/// Milliseconds between frames of the trailing dots.
pub const BUSY_STATUS_FRAME_MS: f64 = 900.0;
/// Milliseconds between steps of the sweeping highlight.
pub const FLOW_STATUS_FRAME_MS: f64 = 120.0;
/// The trailing-dots frames, in order.
pub const BUSY_STATUS_FRAMES: [&str; 3] = [" .  ", " .. ", " ..."];

/// How many ticks of a timer firing every `interval_ms` have passed after `elapsed_ms`; none
/// for a time or an interval that is not a positive number.
pub fn ticks_after(elapsed_ms: f64, interval_ms: f64) -> u64 {
    if elapsed_ms > 0.0 && interval_ms > 0.0 {
        (elapsed_ms / interval_ms).floor() as u64
    } else {
        0
    }
}

/// The spinner glyph `frame_index` ticks after it appeared.
pub fn spinner_glyph(frame_index: u64) -> &'static str {
    SPINNER_FRAMES[(frame_index % SPINNER_FRAMES.len() as u64) as usize]
}

/// The spinner at `frame_index` ticks after it appeared, in `color` (the theme's dim text
/// color by default).
pub fn spinner(frame_index: u64, color: Option<&str>, theme: &Theme) -> Element {
    let node = TextNode::new(spinner_glyph(frame_index));
    match color.or_else(|| theme.raw(ThemeToken::TextDim)) {
        Some(color) => node.color(color),
        None => node,
    }
    .into()
}

/// The dots frame for a tick count. Negative and fractional counts are clamped to zero and
/// floored; a count that is not a number has no frame.
pub fn get_busy_status_frame(frame_index: f64) -> Option<&'static str> {
    if frame_index.is_nan() {
        return None;
    }
    let safe_index = frame_index.floor().max(0.0);
    Some(BUSY_STATUS_FRAMES[(safe_index % BUSY_STATUS_FRAMES.len() as f64) as usize])
}

/// Whether a UI state kind (`THINKING`, `RESPONDING`, `SHELL_RUNNING`) shows an animated
/// status.
pub fn is_animated_busy_state(kind: &str) -> bool {
    matches!(kind, "THINKING" | "RESPONDING" | "SHELL_RUNNING")
}

/// How the status label animates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusAnimationStyle {
    /// Trailing dots after the label.
    #[default]
    Dots,
    /// A three-character highlight sweeping across the label.
    Flow,
}

/// The environment switches the status animation honours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusAnimationFlags {
    /// `UBUME_DEBUG_STATIC_STATUS=1`: no timer, and the dots stay on their last frame.
    pub static_status: bool,
    /// `NO_COLOR` set to anything but the empty string: no sweeping highlight.
    pub no_color: bool,
}

impl StatusAnimationFlags {
    /// The switches as `env` sets them.
    pub fn from_env(env: &Env) -> StatusAnimationFlags {
        StatusAnimationFlags {
            static_status: env.get("UBUME_DEBUG_STATIC_STATUS") == Some("1"),
            no_color: env.get("NO_COLOR").is_some_and(|value| !value.is_empty()),
        }
    }
}

/// What the status label is drawn from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimatedStatusTextProps<'a> {
    /// The label; sanitized before it is drawn.
    pub base_text: &'a str,
    /// Whether to animate at all.
    pub is_active: bool,
    /// Draw in the error color instead of the info color.
    pub is_error: bool,
    /// A dots frame chosen by the caller; when given, the label's own count does not run and
    /// this is the suffix.
    pub animation_frame: Option<&'a str>,
    /// Dots or the sweeping highlight.
    pub animation_style: StatusAnimationStyle,
}

/// Whether the label animates: active, and for the highlight only with color.
fn animates(props: &AnimatedStatusTextProps<'_>, flags: StatusAnimationFlags) -> bool {
    props.is_active && (props.animation_style == StatusAnimationStyle::Dots || !flags.no_color)
}

/// Whether the label keeps its own frame count (an external frame replaces it).
fn counts_locally(props: &AnimatedStatusTextProps<'_>, flags: StatusAnimationFlags) -> bool {
    animates(props, flags) && props.animation_frame.is_none()
}

/// The interval of the label's own timer, or `None` when no timer runs: the label is still,
/// its frame comes from the caller, or the animation is frozen.
pub fn status_timer_interval(
    props: &AnimatedStatusTextProps<'_>,
    flags: StatusAnimationFlags,
) -> Option<f64> {
    (counts_locally(props, flags) && !flags.static_status).then_some(match props.animation_style {
        StatusAnimationStyle::Flow => FLOW_STATUS_FRAME_MS,
        StatusAnimationStyle::Dots => BUSY_STATUS_FRAME_MS,
    })
}

/// The frame index the label is drawn at after `ticks` ticks of its timer since its count
/// last restarted: the tick count while the timer runs, the last dots frame when frozen,
/// and zero otherwise.
pub fn status_frame_index(
    props: &AnimatedStatusTextProps<'_>,
    flags: StatusAnimationFlags,
    ticks: u64,
) -> u64 {
    if counts_locally(props, flags) && flags.static_status {
        return (BUSY_STATUS_FRAMES.len() - 1) as u64;
    }
    if status_timer_interval(props, flags).is_some() {
        ticks
    } else {
        0
    }
}

/// The fields of the trace record written on each tick of the label's timer.
pub fn status_tick_fields(label: &str, frame_index: u64) -> Object {
    let mut fields = Object::new();
    fields.insert("owner".to_string(), Value::from("Status"));
    fields.insert("label".to_string(), Value::from(label));
    fields.insert("frameIndex".to_string(), Value::from(frame_index));
    fields
}

/// The status label at `frame_index`: the sanitized label in the info (or error) color,
/// followed by the dots frame, or with a three-character bold accent highlight ending at
/// character `frame_index % (characters + 3)`. One terminal line, cut at the edge.
pub fn animated_status_text(
    props: &AnimatedStatusTextProps<'_>,
    frame_index: u64,
    flags: StatusAnimationFlags,
    theme: &Theme,
) -> Element {
    let flow = props.animation_style == StatusAnimationStyle::Flow;
    let animate = animates(props, flags);
    let local_frame = BUSY_STATUS_FRAMES[(frame_index % BUSY_STATUS_FRAMES.len() as u64) as usize];
    let rendered_text = sanitize_terminal_output(props.base_text);
    let suffix = if animate && !flow {
        props.animation_frame.unwrap_or(local_frame)
    } else {
        ""
    };
    let info = theme.raw(ThemeToken::Info);
    let color = if props.is_error {
        theme.raw(ThemeToken::Error)
    } else {
        info
    };
    let mut node = TextNode::empty().wrap(TextWrap::Truncate);
    if let Some(color) = color {
        node = node.color(color);
    }
    if flow && animate {
        let characters: Vec<char> = rendered_text.chars().collect();
        let highlight = (frame_index % (characters.len() as u64 + 3)) as i64;
        for (index, character) in characters.iter().enumerate() {
            let index = index as i64;
            let lit = index >= highlight - 2 && index <= highlight;
            let mut span = TextNode::new(character.to_string()).bold(lit);
            if let Some(color) = if lit {
                theme.raw(ThemeToken::Accent)
            } else {
                info
            } {
                span = span.color(color);
            }
            node = node.span(span);
        }
    } else {
        node = node.text(rendered_text);
    }
    node.text(suffix).into()
}

/// What restarts the label's count: its text, its style, whether it counts at all, and
/// whether the animation is frozen.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusTimerKey {
    counting: bool,
    label: String,
    static_status: bool,
    flow: bool,
}

/// The label's animation clock: when its tick count last restarted. The count restarts
/// whenever the label, the style, whether it counts or the frozen switch changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatusAnimation {
    key: Option<StatusTimerKey>,
    started_at: f64,
}

impl StatusAnimation {
    /// A clock that has seen no label yet.
    pub fn new() -> StatusAnimation {
        StatusAnimation::default()
    }

    fn observe(
        &mut self,
        props: &AnimatedStatusTextProps<'_>,
        flags: StatusAnimationFlags,
        now: f64,
    ) {
        let key = StatusTimerKey {
            counting: counts_locally(props, flags),
            label: props.base_text.to_string(),
            static_status: flags.static_status,
            flow: props.animation_style == StatusAnimationStyle::Flow,
        };
        if self.key.as_ref() != Some(&key) {
            self.key = Some(key);
            self.started_at = now;
        }
    }

    /// The frame index to draw `props` at, at time `now` (milliseconds).
    pub fn frame_index(
        &mut self,
        props: &AnimatedStatusTextProps<'_>,
        flags: StatusAnimationFlags,
        now: f64,
    ) -> u64 {
        self.observe(props, flags, now);
        let ticks = status_timer_interval(props, flags)
            .map_or(0, |interval| ticks_after(now - self.started_at, interval));
        status_frame_index(props, flags, ticks)
    }

    /// When the next frame is due after `now`, or `None` when nothing animates.
    pub fn next_deadline(
        &mut self,
        props: &AnimatedStatusTextProps<'_>,
        flags: StatusAnimationFlags,
        now: f64,
    ) -> Option<f64> {
        self.observe(props, flags, now);
        let interval = status_timer_interval(props, flags)?;
        let ticks = ticks_after(now - self.started_at, interval);
        Some(self.started_at + (ticks + 1) as f64 * interval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::env::Platform;

    fn props(text: &str) -> AnimatedStatusTextProps<'_> {
        AnimatedStatusTextProps {
            base_text: text,
            is_active: true,
            is_error: false,
            animation_frame: None,
            animation_style: StatusAnimationStyle::Dots,
        }
    }

    #[test]
    fn ticks_count_whole_intervals() {
        assert_eq!(ticks_after(0.0, 80.0), 0);
        assert_eq!(ticks_after(79.0, 80.0), 0);
        assert_eq!(ticks_after(80.0, 80.0), 1);
        assert_eq!(ticks_after(-5.0, 80.0), 0);
        assert_eq!(ticks_after(f64::NAN, 80.0), 0);
        assert_eq!(spinner_glyph(0), "⠋");
        assert_eq!(spinner_glyph(11), "⠙");
    }

    #[test]
    fn flags_turn_on_only_for_the_exact_values_they_expect() {
        let env = Env::from_pairs(
            Platform::Linux,
            [("UBUME_DEBUG_STATIC_STATUS", "1"), ("NO_COLOR", "")],
        );
        assert_eq!(
            StatusAnimationFlags::from_env(&env),
            StatusAnimationFlags {
                static_status: true,
                no_color: false
            }
        );
        let env = Env::from_pairs(
            Platform::Linux,
            [("UBUME_DEBUG_STATIC_STATUS", "true"), ("NO_COLOR", "0")],
        );
        assert_eq!(
            StatusAnimationFlags::from_env(&env),
            StatusAnimationFlags {
                static_status: false,
                no_color: true
            }
        );
    }

    #[test]
    fn the_clock_restarts_when_the_label_changes() {
        let flags = StatusAnimationFlags::default();
        let mut clock = StatusAnimation::new();
        assert_eq!(clock.frame_index(&props("a"), flags, 1000.0), 0);
        assert_eq!(clock.frame_index(&props("a"), flags, 1000.0 + 1800.0), 2);
        assert_eq!(
            clock.next_deadline(&props("a"), flags, 2800.0),
            Some(1000.0 + 2700.0)
        );
        assert_eq!(clock.frame_index(&props("b"), flags, 3000.0), 0);
        assert_eq!(clock.frame_index(&props("b"), flags, 3900.0), 1);
        let frozen = StatusAnimationFlags {
            static_status: true,
            no_color: false,
        };
        assert_eq!(clock.frame_index(&props("b"), frozen, 9000.0), 2);
        assert_eq!(clock.next_deadline(&props("b"), frozen, 9000.0), None);
    }

    #[test]
    fn tick_fields_name_the_owner_label_and_frame() {
        let fields = status_tick_fields("Thinking", 3);
        assert_eq!(
            ubume_json::stringify(&Value::Object(fields)),
            r#"{"owner":"Status","label":"Thinking","frameIndex":3}"#
        );
    }
}
