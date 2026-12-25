//! Replays the status indicator goldens dumped by `parity/ui/chrome_status_indicators.ts`:
//! every frame the reference's spinner and status label drew after each tick of their timers,
//! cell for cell, with the timers they had running.

mod panel_support;

use panel_support::{check_frame, theme};
use serde::Deserialize;
use serde_json::Value;
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::status_indicators::{
    AnimatedStatusTextProps, BUSY_STATUS_FRAME_MS, BUSY_STATUS_FRAMES, SPINNER_FRAME_MS,
    StatusAnimation, StatusAnimationFlags, StatusAnimationStyle, animated_status_text,
    get_busy_status_frame, is_animated_busy_state, spinner, status_timer_interval,
};

#[derive(Deserialize)]
struct Tick {
    frame: String,
    intervals: Vec<f64>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Props {
    base_text: String,
    is_active: bool,
    #[serde(default)]
    is_error: bool,
    animation_frame: Option<String>,
    animation_style: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Flags {
    static_status: bool,
    no_color: Option<String>,
}

#[derive(Deserialize)]
struct TextCase {
    theme: String,
    columns: usize,
    props: Props,
    flags: Flags,
    frames: Vec<Tick>,
    relabel: Option<String>,
    after: Option<Vec<Tick>>,
}

#[derive(Deserialize)]
struct SpinnerCase {
    theme: String,
    color: Option<String>,
    frames: Vec<Tick>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BusyFrame {
    frame_index: Value,
    frame: Option<String>,
}

#[derive(Deserialize)]
struct BusyState {
    kind: String,
    animated: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    busy_frame_ms: f64,
    busy_status_frames: Vec<String>,
    busy_frames: Vec<BusyFrame>,
    busy_states: Vec<BusyState>,
    text_cases: Vec<TextCase>,
    spinner_cases: Vec<SpinnerCase>,
}

fn style(name: Option<&str>) -> StatusAnimationStyle {
    match name {
        Some("flow") => StatusAnimationStyle::Flow,
        _ => StatusAnimationStyle::Dots,
    }
}

/// The label's animation clock and the virtual time of the replay.
struct VirtualTime {
    clock: StatusAnimation,
    now: f64,
}

/// Replays one run of ticks through the label's animation clock in virtual time: each tick of
/// the reference's timer is one interval later. A change of label restarts the count only
/// when the clock sees a different label, as the reference's effect does.
fn replay_ticks(
    report: &mut Report,
    label: &str,
    case: &TextCase,
    props: &AnimatedStatusTextProps<'_>,
    flags: StatusAnimationFlags,
    ticks: &[Tick],
    time: &mut VirtualTime,
) {
    let VirtualTime { clock, now } = time;
    let theme = theme(&case.theme);
    let interval: Vec<f64> = status_timer_interval(props, flags).into_iter().collect();
    for (count, tick) in ticks.iter().enumerate() {
        if count > 0 {
            *now += interval.first().copied().unwrap_or(1000.0);
        }
        let what = || {
            format!(
                "{label} {} {} {:?} {:?} static {} no-color {:?} tick {count}",
                case.theme,
                case.columns,
                props.base_text,
                props.animation_style,
                case.flags.static_status,
                case.flags.no_color
            )
        };
        report.check(
            || format!("{} intervals", what()),
            interval.clone(),
            tick.intervals.clone(),
        );
        let index = clock.frame_index(props, flags, *now);
        check_frame(
            report,
            what,
            &animated_status_text(props, index, flags, theme),
            case.columns,
            &tick.frame,
        );
    }
}

#[test]
fn status_indicator_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "chrome_status_indicators.json");
    let mut report = Report::default();
    report.check(
        || "busy frame constants".to_string(),
        (
            BUSY_STATUS_FRAME_MS,
            BUSY_STATUS_FRAMES.map(str::to_string).to_vec(),
        ),
        (golden.busy_frame_ms, golden.busy_status_frames.clone()),
    );
    for entry in &golden.busy_frames {
        let index = entry.frame_index.as_f64().unwrap_or(f64::NAN);
        report.check(
            || format!("busy frame {}", entry.frame_index),
            get_busy_status_frame(index).map(str::to_string),
            entry.frame.clone(),
        );
    }
    for entry in &golden.busy_states {
        report.check(
            || format!("busy state {}", entry.kind),
            is_animated_busy_state(&entry.kind),
            entry.animated,
        );
    }
    for case in &golden.text_cases {
        let flags = StatusAnimationFlags {
            static_status: case.flags.static_status,
            no_color: case
                .flags
                .no_color
                .as_deref()
                .is_some_and(|v| !v.is_empty()),
        };
        let props = AnimatedStatusTextProps {
            base_text: &case.props.base_text,
            is_active: case.props.is_active,
            is_error: case.props.is_error,
            animation_frame: case.props.animation_frame.as_deref(),
            animation_style: style(case.props.animation_style.as_deref()),
        };
        let mut time = VirtualTime {
            clock: StatusAnimation::new(),
            now: 0.0,
        };
        replay_ticks(
            &mut report,
            "status",
            case,
            &props,
            flags,
            &case.frames,
            &mut time,
        );
        if let (Some(relabel), Some(after)) = (&case.relabel, &case.after) {
            let props = AnimatedStatusTextProps {
                base_text: relabel,
                ..props
            };
            replay_ticks(
                &mut report,
                "relabelled",
                case,
                &props,
                flags,
                after,
                &mut time,
            );
        }
    }
    for case in &golden.spinner_cases {
        for (count, tick) in case.frames.iter().enumerate() {
            let what = || format!("spinner {} {:?} tick {count}", case.theme, case.color);
            report.check(
                || format!("{} intervals", what()),
                vec![SPINNER_FRAME_MS],
                tick.intervals.clone(),
            );
            check_frame(
                &mut report,
                what,
                &spinner(count as u64, case.color.as_deref(), theme(&case.theme)),
                10,
                &tick.frame,
            );
        }
    }
    report.finish("status indicators");
}
