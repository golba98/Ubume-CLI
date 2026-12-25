//! Replays the usage row goldens dumped by `parity/ui/panels_work_usage_rows.ts`.

use serde::Deserialize;
use ubume_core::time::Zone;
use ubume_core::usage::types::ProviderUsageSnapshot;
use ubume_core::usage::usage_service::{UsageOrigin, UsageViewState};
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::usage_panel_rows::{
    UsageFooterOptions, UsageRow, UsageRowOptions, UsageRowTone, build_usage_footer_rows,
    build_usage_panel_rows, format_checked_ago, format_duration_short, format_percent,
    format_reset_time, render_usage_bar,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViewJson {
    scope_key: String,
    snapshot: Option<ProviderUsageSnapshot>,
    origin: Option<String>,
    in_flight: bool,
    last_error: Option<String>,
    next_refresh_at: f64,
}

impl ViewJson {
    fn to_view(&self) -> UsageViewState {
        UsageViewState {
            scope_key: self.scope_key.clone(),
            snapshot: self.snapshot.clone(),
            origin: self.origin.as_deref().and_then(UsageOrigin::from_id),
            in_flight: self.in_flight,
            last_error: self.last_error.clone(),
            next_refresh_at: self.next_refresh_at,
        }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
struct RowJson {
    key: String,
    text: String,
    tone: String,
    #[serde(default)]
    bold: Option<bool>,
}

fn rows_json(rows: Vec<UsageRow>) -> Vec<RowJson> {
    rows.into_iter()
        .map(|row| RowJson {
            key: row.key,
            text: row.text,
            tone: row.tone.id().to_string(),
            bold: row.bold.then_some(true),
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WidthCase {
    width: usize,
    compact: bool,
    refresh_available_at: f64,
    scrollable: bool,
    body: Vec<RowJson>,
    footer: Vec<RowJson>,
}

#[derive(Deserialize)]
struct ViewCase {
    view: ViewJson,
    now: f64,
    offset: i32,
    cases: Vec<WidthCase>,
}

#[derive(Deserialize)]
struct PercentCase {
    value: Option<f64>,
    text: String,
}

#[derive(Deserialize)]
struct BarCase {
    used: f64,
    width: i64,
    text: String,
}

#[derive(Deserialize)]
struct DurationCase {
    ms: f64,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetCase {
    resets_at: Option<f64>,
    now: f64,
    offset: i32,
    text: Option<String>,
}

#[derive(Deserialize)]
struct CheckedCase {
    at: f64,
    now: f64,
    text: String,
}

#[derive(Deserialize)]
struct Formatters {
    percent: Vec<PercentCase>,
    bar: Vec<BarCase>,
    duration: Vec<DurationCase>,
    reset: Vec<ResetCase>,
    checked: Vec<CheckedCase>,
}

#[derive(Deserialize)]
struct Golden {
    formatters: Formatters,
    views: Vec<ViewCase>,
}

fn normalize(rows: &[RowJson]) -> Vec<RowJson> {
    rows.iter()
        .map(|row| RowJson {
            key: row.key.clone(),
            text: row.text.clone(),
            tone: row.tone.clone(),
            bold: row.bold.filter(|bold| *bold),
        })
        .collect()
}

#[test]
fn usage_rows_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_work_usage_rows.json");
    let mut report = Report::default();
    let f = &golden.formatters;
    for case in &f.percent {
        report.check(
            || format!("percent {:?}", case.value),
            format_percent(case.value),
            case.text.clone(),
        );
    }
    for case in &f.bar {
        report.check(
            || format!("bar {} {}", case.used, case.width),
            render_usage_bar(case.used, case.width.max(0) as usize),
            case.text.clone(),
        );
    }
    for case in &f.duration {
        report.check(
            || format!("duration {}", case.ms),
            format_duration_short(case.ms),
            case.text.clone(),
        );
    }
    for case in &f.reset {
        report.check(
            || format!("reset {:?} {} {}", case.resets_at, case.now, case.offset),
            format_reset_time(case.resets_at, case.now, Zone::fixed_minutes(case.offset)),
            case.text.clone(),
        );
    }
    for case in &f.checked {
        report.check(
            || format!("checked {} {}", case.at, case.now),
            format_checked_ago(case.at, case.now),
            case.text.clone(),
        );
    }
    for view_case in &golden.views {
        let view = view_case.view.to_view();
        let zone = Zone::fixed_minutes(view_case.offset);
        for case in &view_case.cases {
            let body = build_usage_panel_rows(
                &view,
                &UsageRowOptions {
                    width: case.width,
                    now: view_case.now,
                    compact: case.compact,
                    zone,
                },
            );
            report.check(
                || format!("body {:?} at {}", view, case.width),
                rows_json(body),
                normalize(&case.body),
            );
            let footer = build_usage_footer_rows(
                &view,
                &UsageFooterOptions {
                    width: case.width,
                    now: view_case.now,
                    zone,
                    refresh_available_at: case.refresh_available_at,
                    scrollable: case.scrollable,
                },
            );
            report.check(
                || format!("footer {:?} at {}", view, case.width),
                rows_json(footer),
                normalize(&case.footer),
            );
        }
    }
    let _ = UsageRowTone::Text;
    report.finish("panels_work_usage_rows");
}

// The colocated reference tests, `usagePanelRows.test.ts`.

mod reference {
    use regex::Regex;
    use ubume_core::time::Zone;
    use ubume_core::usage::types::{
        ProviderUsageSnapshot, UsageAccount, UsageBillingMode, UsageFact, UsageFactTone,
        UsageFreshness, UsageLimit, UsageLimitState, UsageLink, UsageStatus, UsageUnit,
    };
    use ubume_core::usage::usage_service::{UsageOrigin, UsageViewState};
    use ubume_ui::panels::usage_panel_rows::*;

    const NOW: f64 = 1_791_547_200_000.0; // 2026-10-09T12:00:00Z
    const TZ: Zone = Zone::UTC;
    const HOUR: f64 = 3_600_000.0;
    const DAY: f64 = 86_400_000.0;

    fn limit(id: &str, label: &str) -> UsageLimit {
        UsageLimit {
            id: id.into(),
            label: label.into(),
            group: None,
            window_minutes: None,
            unit: UsageUnit::Percent,
            used: None,
            remaining: None,
            total: None,
            used_percent: None,
            remaining_percent: None,
            resets_at: None,
            state: None,
            note: None,
        }
    }

    fn snapshot() -> ProviderUsageSnapshot {
        ProviderUsageSnapshot {
            provider_id: "google".into(),
            provider_label: "Google (Antigravity)".into(),
            scope_key: "google".into(),
            account: Some(UsageAccount {
                auth_method: Some("Antigravity CLI sign-in".into()),
                ..UsageAccount::default()
            }),
            billing_mode: UsageBillingMode::Subscription,
            status: UsageStatus::Available,
            retrieved_at: Some(NOW - 2_000.0),
            freshness: UsageFreshness::Live,
            source: "Antigravity CLI print-mode /usage and /credits".into(),
            limits: vec![
                UsageLimit {
                    group: Some("Gemini Models".into()),
                    used_percent: Some(10.8),
                    remaining_percent: Some(89.2),
                    resets_at: Some(NOW + 6.0 * DAY + HOUR),
                    state: Some(UsageLimitState::Ok),
                    ..limit("a", "Weekly Limit")
                },
                UsageLimit {
                    group: Some("Gemini Models".into()),
                    used_percent: Some(100.0),
                    remaining_percent: Some(0.0),
                    resets_at: Some(NOW + 2.0 * HOUR + 15.0 * 60_000.0),
                    state: Some(UsageLimitState::Exhausted),
                    ..limit("b", "Five Hour Limit")
                },
                UsageLimit {
                    group: Some("Claude and GPT models".into()),
                    note: Some("Quota unavailable.".into()),
                    ..limit("c", "Weekly Limit")
                },
            ],
            facts: vec![UsageFact {
                id: "credits".into(),
                label: "G1 credits remaining".into(),
                value: "0".into(),
                tone: None,
            }],
            message: None,
            description: None,
            links: Some(vec![UsageLink {
                label: "G1 credits".into(),
                url: "https://antigravity.google/g1-upgrade".into(),
            }]),
        }
    }

    fn view() -> UsageViewState {
        UsageViewState {
            scope_key: "google".into(),
            snapshot: Some(snapshot()),
            origin: Some(UsageOrigin::Live),
            in_flight: false,
            last_error: None,
            next_refresh_at: 0.0,
        }
    }

    fn body(view: &UsageViewState, width: usize, compact: bool) -> Vec<String> {
        let options = UsageRowOptions {
            width,
            now: NOW,
            compact,
            zone: TZ,
        };
        build_usage_panel_rows(view, &options)
            .into_iter()
            .map(|row| row.text)
            .collect()
    }

    fn footer(view: &UsageViewState, now: f64, refresh_available_at: f64) -> String {
        build_usage_footer_rows(
            view,
            &UsageFooterOptions {
                width: 80,
                now,
                zone: TZ,
                refresh_available_at,
                scrollable: false,
            },
        )
        .into_iter()
        .map(|row| row.text)
        .collect::<Vec<_>>()
        .join("\n")
    }

    #[test]
    fn percentages_avoid_false_precision_at_the_extremes() {
        assert_eq!(format_percent(None), "Unavailable");
        assert_eq!(format_percent(Some(0.0)), "0%");
        assert_eq!(format_percent(Some(0.04)), "<1%");
        assert_eq!(format_percent(Some(89.156)), "89%");
        assert_eq!(format_percent(Some(99.96)), ">99%");
        assert_eq!(format_percent(Some(100.0)), "100%");
    }

    #[test]
    fn bars_fill_proportionally_and_keep_their_width() {
        assert_eq!(render_usage_bar(0.0, 10), "░░░░░░░░░░");
        assert_eq!(render_usage_bar(60.0, 10), "██████░░░░");
        assert_eq!(render_usage_bar(100.0, 10), "██████████");
    }

    #[test]
    fn reset_and_freshness_times_are_relative_plus_absolute_in_the_given_zone() {
        let reset = |at: Option<f64>| format_reset_time(at, NOW, TZ);
        assert_eq!(
            reset(Some(NOW + 2.0 * HOUR + 15.0 * 60_000.0)).as_deref(),
            Some("Resets in 2h 15m (14:15)")
        );
        assert_eq!(
            reset(Some(NOW + 3.0 * DAY)).as_deref(),
            Some("Resets in 3d 0h (Mon 12:00)")
        );
        assert_eq!(
            reset(Some(NOW + 10.0 * DAY)).as_deref(),
            Some("Resets in 10d 0h (Oct 19 12:00)")
        );
        assert_eq!(reset(Some(NOW - 1.0)).as_deref(), Some("Reset due now"));
        assert_eq!(reset(None), None);
        assert_eq!(format_checked_ago(NOW - 2_000.0, NOW), "just now");
        assert_eq!(format_checked_ago(NOW - 42_000.0, NOW), "42s ago");
        assert_eq!(format_checked_ago(NOW - 300_000.0, NOW), "5m ago");
    }

    #[test]
    fn absolute_times_follow_the_configured_time_zone() {
        let reset = NOW + 11.5 * HOUR; // 2026-10-09T23:30:00Z
        assert_eq!(
            format_reset_time(Some(reset), NOW, Zone::UTC).as_deref(),
            Some("Resets in 11h 30m (23:30)")
        );
        // Pacific/Auckland is UTC+13 in October; 12:00Z is already 10 Oct 01:00 there.
        assert_eq!(
            format_reset_time(Some(reset), NOW, Zone::fixed_minutes(13 * 60)).as_deref(),
            Some("Resets in 11h 30m (12:30)")
        );
        // America/New_York is UTC-4 in October.
        assert_eq!(
            format_reset_time(Some(reset), NOW, Zone::fixed_minutes(-4 * 60)).as_deref(),
            Some("Resets in 11h 30m (19:30)")
        );
    }

    #[test]
    fn wide_panels_show_one_row_per_limit_with_bar_usage_and_reset() {
        let rows = body(&view(), 95, false);
        assert_eq!(rows[0], "Gemini Models");
        assert!(
            Regex::new(r"^ {2}Weekly Limit {5}█+░+ 11% used · resets in 6d 1h \(Oct 15 13:00\)$")
                .unwrap()
                .is_match(&rows[1]),
            "{}",
            rows[1]
        );
        assert!(
            Regex::new(
                r"^ {2}Five Hour Limit {2}█+ 100% used · limit reached · resets in 2h 15m \(14:15\)$"
            )
            .unwrap()
            .is_match(&rows[2]),
            "{}",
            rows[2]
        );
        assert_eq!(rows[3], "");
        assert_eq!(rows[4], "Claude and GPT models");
        assert_eq!(rows[5], "  Weekly Limit     Unavailable");
        assert_eq!(rows[6], "    Quota unavailable.");
    }

    #[test]
    fn narrow_panels_split_each_limit_over_two_rows() {
        let rows = body(&view(), 40, false);
        assert_eq!(rows[1], "  Weekly Limit  11% used");
        assert!(
            Regex::new(r"^ {4}█{1}░{11} resets in 6d 1h$")
                .unwrap()
                .is_match(&rows[2]),
            "{}",
            rows[2]
        );
    }

    #[test]
    fn usage_comes_before_account_details() {
        let rows = body(&view(), 95, false);
        let first_limit = rows.iter().position(|row| row.contains("% used")).unwrap();
        let account = rows
            .iter()
            .position(|row| row.starts_with("Account:"))
            .unwrap();
        assert!(account > first_limit);
        assert_eq!(
            rows[account],
            "Account: Antigravity CLI sign-in · Subscription"
        );
        assert!(rows.iter().any(|row| row == "G1 credits remaining: 0"));
    }

    #[test]
    fn no_row_exceeds_the_panel_width_even_at_narrow_sizes() {
        for width in [12, 24, 40, 60, 80, 120] {
            let mut snap = snapshot();
            snap.message =
                Some("Codex reports included usage is currently blocked for this account.".into());
            snap.description = Some("Within each group, models share a weekly limit and a 5-hour limit. Quota is consumed proportionally to the cost of the tokens.".into());
            let v = UsageViewState {
                snapshot: Some(snap),
                origin: Some(UsageOrigin::Stale),
                last_error: Some("HTTP 429 Too Many Requests from the usage endpoint".into()),
                ..view()
            };
            let mut rows = build_usage_panel_rows(
                &v,
                &UsageRowOptions {
                    width,
                    now: NOW,
                    compact: false,
                    zone: TZ,
                },
            );
            rows.extend(build_usage_footer_rows(
                &v,
                &UsageFooterOptions {
                    width,
                    now: NOW,
                    zone: TZ,
                    refresh_available_at: NOW + 9_000.0,
                    scrollable: true,
                },
            ));
            for row in rows {
                assert!(
                    ubume_text::width(&row.text) <= width.max(12),
                    "{width}: {}",
                    row.text
                );
            }
        }
    }

    #[test]
    fn the_footer_combines_freshness_and_keys_on_one_line_when_it_fits() {
        assert_eq!(
            footer(&view(), NOW, 0.0),
            "Checked just now (11:59) · R refresh · Esc close"
        );
        let cached = UsageViewState {
            origin: Some(UsageOrigin::Cached),
            ..view()
        };
        assert_eq!(
            footer(&cached, NOW, NOW + 12_000.0),
            "Checked just now (11:59) · cached · R in 12s · Esc close"
        );
        let in_flight = UsageViewState {
            in_flight: true,
            ..view()
        };
        assert_eq!(
            footer(&in_flight, NOW, 0.0),
            "Checked just now (11:59) · Checking… · Esc close"
        );
        let narrow: Vec<String> = build_usage_footer_rows(
            &view(),
            &UsageFooterOptions {
                width: 30,
                now: NOW,
                zone: TZ,
                refresh_available_at: 0.0,
                scrollable: true,
            },
        )
        .into_iter()
        .map(|row| row.text)
        .collect();
        assert_eq!(
            narrow,
            vec!["Checked just now (11:59)", "R refresh · ↑/↓ scroll · Esc …"]
        );
    }

    #[test]
    fn stale_data_is_labelled_and_the_failure_is_shown_cached_data_is_never_called_live() {
        let stale = UsageViewState {
            origin: Some(UsageOrigin::Stale),
            last_error: Some("HTTP 429".into()),
            ..view()
        };
        let text = footer(&stale, NOW + 60_000.0, 0.0);
        assert!(text.contains("Checked 1m ago (11:59) · stale"), "{text}");
        assert!(text.contains("Latest attempt failed: HTTP 429"), "{text}");
        let live = footer(&view(), NOW, 0.0);
        assert!(!live.contains("cached") && !live.contains("stale"));
        let empty = UsageViewState {
            snapshot: None,
            ..view()
        };
        let rows: Vec<String> = build_usage_footer_rows(
            &empty,
            &UsageFooterOptions {
                width: 80,
                now: NOW,
                zone: TZ,
                refresh_available_at: 0.0,
                scrollable: false,
            },
        )
        .into_iter()
        .map(|row| row.text)
        .collect();
        assert_eq!(rows, vec!["R refresh · Esc close"]);
    }

    #[test]
    fn observed_data_says_observed_not_checked() {
        let mut snap = snapshot();
        snap.freshness = UsageFreshness::Observed;
        let v = UsageViewState {
            snapshot: Some(snap),
            origin: Some(UsageOrigin::Cached),
            ..view()
        };
        let output = footer(&v, NOW, 0.0);
        assert!(output.starts_with("Observed just now"), "{output}");
        assert!(!output.contains("cached"));
    }

    #[test]
    fn unsupported_providers_explain_why_first_and_show_no_fabricated_metrics() {
        let mut snap = snapshot();
        snap.provider_label = "Mistral Vibe".into();
        snap.billing_mode = UsageBillingMode::Unknown;
        snap.status = UsageStatus::Unsupported;
        snap.limits = vec![];
        snap.facts = vec![UsageFact {
            id: "f".into(),
            label: "Vibe subscription budget".into(),
            value: "Unavailable".into(),
            tone: None,
        }];
        snap.message = Some("Mistral Vibe does not expose subscription usage.".into());
        snap.account = None;
        let rows = body(
            &UsageViewState {
                snapshot: Some(snap),
                ..view()
            },
            80,
            false,
        );
        assert_eq!(
            rows[0],
            "Usage reporting is not supported for this provider."
        );
        assert_eq!(rows[1], "Mistral Vibe does not expose subscription usage.");
        assert!(
            rows.iter()
                .any(|row| row == "Account: Unavailable · Billing unknown")
        );
        assert!(!rows.join("\n").contains('%'));
    }

    #[test]
    fn local_quota_shows_na_and_token_unit_limits_show_counts() {
        let mut snap = snapshot();
        snap.provider_label = "Local · LM Studio".into();
        snap.billing_mode = UsageBillingMode::Local;
        snap.freshness = UsageFreshness::Observed;
        snap.account = None;
        snap.limits = vec![UsageLimit {
            unit: UsageUnit::Tokens,
            used: Some(8192.0),
            total: Some(32768.0),
            used_percent: Some(25.0),
            remaining_percent: Some(75.0),
            ..limit("ctx", "Context window (last request)")
        }];
        snap.facts = vec![UsageFact {
            id: "q".into(),
            label: "Account quota".into(),
            value: "N/A — local inference".into(),
            tone: Some(UsageFactTone::Muted),
        }];
        snap.links = None;
        let output = body(
            &UsageViewState {
                snapshot: Some(snap),
                ..view()
            },
            80,
            false,
        )
        .join("\n");
        assert!(
            Regex::new(r"█+░+ 8,192 / 32,768 tokens")
                .unwrap()
                .is_match(&output)
        );
        assert!(output.contains("Account quota: N/A — local inference"));
        assert!(output.contains("Account: Unavailable · Local inference"));
    }

    #[test]
    fn an_empty_view_says_it_is_checking_or_has_no_data() {
        let checking = UsageViewState {
            snapshot: None,
            origin: None,
            in_flight: true,
            ..view()
        };
        assert_eq!(body(&checking, 40, false).join("\n"), "Checking usage…");
        let empty = UsageViewState {
            snapshot: None,
            origin: None,
            ..view()
        };
        assert_eq!(body(&empty, 40, false).join("\n"), "No usage data yet.");
    }

    #[test]
    fn compact_mode_keeps_only_the_essentials() {
        let mut snap = snapshot();
        snap.description = Some("Background.".into());
        let output = body(
            &UsageViewState {
                snapshot: Some(snap),
                ..view()
            },
            80,
            true,
        )
        .join("\n");
        assert!(!output.contains("https://"));
        assert!(!output.contains("Source:"));
        assert!(!output.contains("Background."));
    }

    #[test]
    fn provider_descriptions_follow_the_limits() {
        let mut snap = snapshot();
        snap.description = Some("Models in a group share limits.".into());
        let rows = body(
            &UsageViewState {
                snapshot: Some(snap),
                ..view()
            },
            80,
            false,
        );
        let description = rows
            .iter()
            .position(|row| row == "Models in a group share limits.")
            .unwrap();
        let first_limit = rows.iter().position(|row| row.contains("% used")).unwrap();
        assert!(description > first_limit);
    }

    #[test]
    fn long_limit_labels_stay_whole_on_wide_panels_and_shrink_on_narrow_ones() {
        let mut snap = snapshot();
        snap.limits = vec![UsageLimit {
            used_percent: Some(35.0),
            remaining_percent: Some(65.0),
            ..limit("a", "Weekly limit (all models)")
        }];
        let long = UsageViewState {
            snapshot: Some(snap),
            ..view()
        };
        let local = |width| {
            build_usage_panel_rows(
                &long,
                &UsageRowOptions {
                    width,
                    now: NOW,
                    compact: false,
                    zone: Zone::Local,
                },
            )
            .into_iter()
            .map(|row| row.text)
            .collect::<Vec<_>>()
        };
        assert!(
            local(95)
                .iter()
                .any(|row| row.starts_with("Weekly limit (all models)  █"))
        );
        assert!(
            local(60)
                .iter()
                .any(|row| row.starts_with("Weekly limit (all mo…  █"))
        );
    }

    #[test]
    fn bars_share_one_width_so_the_columns_line_up() {
        let rows: Vec<String> = body(&view(), 76, false)
            .into_iter()
            .filter(|row| row.contains('█') || row.contains('░'))
            .collect();
        let bar = Regex::new("[█░]+").unwrap();
        let widths: std::collections::HashSet<usize> = rows
            .iter()
            .map(|row| {
                bar.find(row)
                    .map_or(0, |found| found.as_str().chars().count())
            })
            .collect();
        assert_eq!(widths.len(), 1, "{}", rows.join("\n"));
        for row in &rows {
            assert!(ubume_text::width(row) <= 76, "{row}");
        }
    }
}
