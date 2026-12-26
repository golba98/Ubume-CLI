//! Replays the usage normalization goldens dumped from the reference by
//! `parity/core/usage_base_normalize.ts`.

use serde::Deserialize;
use ubume_core::Env;
use ubume_core::Platform;
use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::time::Zone;
use ubume_core::usage::normalize::{
    DEFAULT_PROVIDER_TEXT_LENGTH, build_usage_scope_key, clean_provider_text,
    complete_percent_pair, derive_limit_state, format_plan_name, normalize_percent,
    parse_reset_epoch, parse_reset_time, percent_from_fraction, percent_of_total, window_label,
};
use ubume_core::usage::types::{UsageLimit, UsageLimitState};
use ubume_core::usage::usage_service::{DEFAULT_USAGE_COOLDOWN_MS, resolve_usage_cooldown_ms};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

/// A number from a golden: JSON numbers, the names of non-finite values, or `null` for none.
#[derive(Debug, Clone, Copy)]
struct Num(Option<f64>);

impl PartialEq for Num {
    fn eq(&self, other: &Num) -> bool {
        match (self.0, other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b || (a.is_nan() && b.is_nan()),
            _ => false,
        }
    }
}

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Num, D::Error> {
        Ok(Num(match Value::deserialize(deserializer)? {
            Value::Null => None,
            Value::String(name) => Some(match name.as_str() {
                "NaN" => f64::NAN,
                "Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                other => return Err(serde::de::Error::custom(format!("not a number: {other}"))),
            }),
            value => value.as_f64(),
        }))
    }
}

#[derive(Deserialize)]
struct PercentCase {
    v: Option<Value>,
    percent: Num,
    fraction: Num,
}

#[derive(Deserialize)]
struct OfTotalCase {
    part: Num,
    total: Num,
    result: Num,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetCase {
    v: Option<Value>,
    now: f64,
    result: Num,
    free_form: bool,
}

#[derive(Deserialize)]
struct ResetEpochCase {
    value: Num,
    now: f64,
    result: Num,
}

#[derive(Deserialize)]
struct WindowCase {
    minutes: Num,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairResult {
    used_percent: Num,
    remaining_percent: Num,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairCase {
    used_percent: Num,
    remaining_percent: Num,
    result: PairResult,
}

#[derive(Deserialize)]
struct StateCase {
    limit: UsageLimit,
    state: Option<UsageLimitState>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextCase {
    v: Option<Value>,
    max_length: Option<usize>,
    result: Option<String>,
}

#[derive(Deserialize)]
struct PlanCase {
    v: Option<Value>,
    result: Option<String>,
}

#[derive(Deserialize)]
struct ScopeCase {
    route: ProviderRoute,
    config: Option<ProviderWorkspaceOverride>,
    key: String,
}

#[derive(Deserialize)]
struct CooldownCase {
    text: Option<String>,
    result: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    offset_minutes: i32,
    default_cooldown_ms: f64,
    percents: Vec<PercentCase>,
    of_total: Vec<OfTotalCase>,
    resets: Vec<ResetCase>,
    reset_epochs: Vec<ResetEpochCase>,
    windows: Vec<WindowCase>,
    pairs: Vec<PairCase>,
    states: Vec<StateCase>,
    texts: Vec<TextCase>,
    plans: Vec<PlanCase>,
    scopes: Vec<ScopeCase>,
    cooldowns: Vec<CooldownCase>,
}

#[test]
fn usage_normalization_matches_the_reference() {
    let golden: Golden = load_golden("core", "usage_base_normalize.json");
    let zone = Zone::fixed_minutes(golden.offset_minutes);
    let mut report = Report::default();

    for case in &golden.percents {
        report.check(
            || format!("normalize_percent({:?})", case.v),
            Num(normalize_percent(case.v.as_ref())),
            case.percent,
        );
        report.check(
            || format!("percent_from_fraction({:?})", case.v),
            Num(percent_from_fraction(case.v.as_ref())),
            case.fraction,
        );
    }
    for case in &golden.of_total {
        report.check(
            || format!("percent_of_total({:?}, {:?})", case.part, case.total),
            Num(percent_of_total(case.part.0, case.total.0)),
            case.result,
        );
    }

    let mut free_form = 0;
    for case in &golden.resets {
        let got = Num(parse_reset_time(case.v.as_ref(), case.now, zone));
        if case.free_form {
            // Text the reference's engine reads with its free-form date parser is no date
            // here (DIVERGENCES.md #9).
            free_form += 1;
            report.check(
                || format!("free-form {:?} is not read", case.v),
                got,
                Num(None),
            );
            continue;
        }
        report.check(
            || format!("parse_reset_time({:?}, {})", case.v, case.now),
            got,
            case.result,
        );
    }
    for case in &golden.reset_epochs {
        report.check(
            || format!("parse_reset_epoch({:?}, {})", case.value, case.now),
            Num(case
                .value
                .0
                .and_then(|value| parse_reset_epoch(value, case.now))),
            case.result,
        );
    }

    for case in &golden.windows {
        report.check(
            || format!("window_label({:?})", case.minutes),
            window_label(case.minutes.0),
            case.label.clone(),
        );
    }
    for case in &golden.pairs {
        let pair = complete_percent_pair(case.used_percent.0, case.remaining_percent.0);
        report.check(
            || {
                format!(
                    "complete_percent_pair({:?}, {:?})",
                    case.used_percent, case.remaining_percent
                )
            },
            (Num(pair.used_percent), Num(pair.remaining_percent)),
            (case.result.used_percent, case.result.remaining_percent),
        );
    }
    for case in &golden.states {
        report.check(
            || format!("derive_limit_state({:?})", case.limit),
            derive_limit_state(&case.limit),
            case.state,
        );
    }
    for case in &golden.texts {
        let max = case.max_length.unwrap_or(DEFAULT_PROVIDER_TEXT_LENGTH);
        report.check(
            || format!("clean_provider_text({:?}, {max})", case.v),
            clean_provider_text(case.v.as_ref(), max),
            case.result.clone(),
        );
    }
    for case in &golden.plans {
        report.check(
            || format!("format_plan_name({:?})", case.v),
            format_plan_name(case.v.as_ref()),
            case.result.clone(),
        );
    }
    for case in &golden.scopes {
        report.check(
            || format!("build_usage_scope_key({:?}, {:?})", case.route, case.config),
            build_usage_scope_key(&case.route, case.config.as_ref()),
            case.key.clone(),
        );
    }

    assert_eq!(golden.default_cooldown_ms, DEFAULT_USAGE_COOLDOWN_MS);
    for case in &golden.cooldowns {
        let mut env = Env::new(Platform::Linux);
        if let Some(text) = &case.text {
            env.set("UBUME_USAGE_COOLDOWN_SECONDS", text);
        }
        report.check(
            || format!("resolve_usage_cooldown_ms({:?})", case.text),
            resolve_usage_cooldown_ms(&env),
            case.result,
        );
    }

    assert!(free_form > 50, "the corpus holds free-form date text");
    assert!(golden.plans.len() > 2000 && golden.resets.len() > 2000);
    report.finish("usage normalization");
}
