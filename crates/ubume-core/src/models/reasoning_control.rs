//! Which reasoning values a model's advertised control accepts, and how a saved preference is
//! brought back inside it.
//!
//! A value is either a level id (`"high"`), `"auto"`, or a token budget written
//! `budget:<digits>`.

use ubume_text::js;

use crate::provider_runtime::types::ReasoningControl;

/// The budget written in `value` when it is exactly `budget:` followed by ASCII digits, read
/// as JavaScript's `Number` reads them.
fn budget_value(value: &str) -> Option<f64> {
    let digits = value.strip_prefix("budget:")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // A run of digits always parses; a very long one becomes infinity, as `Number` gives.
    digits.parse::<f64>().ok()
}

/// Whether `value` is an advertised level, or a token budget (or `auto`, or zero to turn
/// reasoning off) that the control allows. Unknown, unsupported and fixed controls accept
/// nothing.
pub fn is_supported_reasoning(control: Option<&ReasoningControl>, value: &str) -> bool {
    match control {
        Some(ReasoningControl::Levels { levels, .. }) => {
            levels.iter().any(|level| level.id == value)
        }
        Some(ReasoningControl::Budget {
            min,
            max,
            auto,
            can_disable,
            ..
        }) => {
            if value == "auto" {
                return *auto;
            }
            let Some(budget) = budget_value(value) else {
                return false;
            };
            (budget == 0.0 && *can_disable)
                || (budget.is_finite()
                    && budget.fract() == 0.0
                    && budget >= *min as f64
                    && budget <= *max as f64)
        }
        _ => false,
    }
}

/// Keeps `value` when the control supports it; otherwise picks the control's own default
/// (the first level when the default is not one of them). Controls that offer no choice give
/// an empty value.
pub fn reconcile_reasoning(control: Option<&ReasoningControl>, value: &str) -> String {
    if is_supported_reasoning(control, value) {
        return value.to_string();
    }
    match control {
        Some(ReasoningControl::Levels {
            levels, r#default, ..
        }) => {
            if levels.iter().any(|level| level.id == *r#default) {
                r#default.clone()
            } else {
                levels
                    .first()
                    .map(|level| level.id.clone())
                    .unwrap_or_default()
            }
        }
        Some(ReasoningControl::Budget {
            r#default, auto, ..
        }) => {
            if *auto && *r#default == -1 {
                "auto".to_string()
            } else {
                format!("budget:{}", js::number_to_string(*r#default as f64))
            }
        }
        _ => String::new(),
    }
}

/// Which way a budget moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetStep {
    /// 1024 tokens fewer.
    Down,
    /// 1024 tokens more.
    Up,
}

/// Moves a budget by 1024 tokens and keeps it within the advertised range. A value that is
/// not a budget starts from the minimum. `None` when the control is not a budget.
pub fn step_reasoning_budget(
    control: &ReasoningControl,
    value: &str,
    direction: BudgetStep,
) -> Option<String> {
    let ReasoningControl::Budget { min, max, .. } = control else {
        return None;
    };
    let (min, max) = (*min as f64, *max as f64);
    let current = budget_value(value).unwrap_or(min);
    let delta = match direction {
        BudgetStep::Down => -1024.0,
        BudgetStep::Up => 1024.0,
    };
    // `Math.max(min, Math.min(max, x))`; `x` is never NaN here.
    let stepped = min.max(max.min(current + delta));
    Some(format!("budget:{}", js::number_to_string(stepped)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::codex_model_capabilities::ReasoningEffortCapability;
    use crate::provider_runtime::types::ReasoningTransport;

    fn levels(ids: &[&str]) -> ReasoningControl {
        ReasoningControl::Levels {
            levels: ids
                .iter()
                .map(|id| ReasoningEffortCapability {
                    id: (*id).to_string(),
                    label: (*id).to_string(),
                    description: None,
                })
                .collect(),
            r#default: ids[0].to_string(),
            transport: ReasoningTransport::Parameter,
        }
    }

    fn budget(can_disable: bool) -> ReasoningControl {
        ReasoningControl::Budget {
            min: 128,
            max: 32768,
            r#default: -1,
            auto: true,
            can_disable,
        }
    }

    #[test]
    fn exactly_the_advertised_levels_survive_reconciliation() {
        let all = ["minimal", "low", "medium", "high", "max"];
        for count in 1..=5 {
            let control = levels(&all[..count]);
            assert_eq!(reconcile_reasoning(Some(&control), "invalid"), all[0]);
            for level in &all[..count] {
                assert!(is_supported_reasoning(Some(&control), level));
            }
            assert!(!is_supported_reasoning(Some(&control), "unsupported"));
        }
    }

    #[test]
    fn unknown_unsupported_and_fixed_models_reject_adjustable_values() {
        for control in [
            ReasoningControl::Unknown,
            ReasoningControl::Unsupported,
            ReasoningControl::Fixed {
                label: "fixed".into(),
            },
        ] {
            assert!(!is_supported_reasoning(Some(&control), "high"));
            assert_eq!(reconcile_reasoning(Some(&control), "high"), "");
        }
        assert_eq!(reconcile_reasoning(None, "high"), "");
    }

    #[test]
    fn budget_validates_bounds_auto_disabling_and_step_saturation() {
        let control = budget(false);
        for value in ["auto", "budget:128", "budget:32768"] {
            assert!(is_supported_reasoning(Some(&control), value), "{value}");
        }
        for value in [
            "high",
            "budget:0",
            "budget:127",
            "budget:32769",
            "budget:NaN",
            "budget:128.5",
        ] {
            assert!(!is_supported_reasoning(Some(&control), value), "{value}");
        }
        assert_eq!(
            step_reasoning_budget(&control, "budget:32768", BudgetStep::Up).as_deref(),
            Some("budget:32768")
        );
        assert_eq!(
            step_reasoning_budget(&control, "budget:128", BudgetStep::Down).as_deref(),
            Some("budget:128")
        );
        assert_eq!(reconcile_reasoning(Some(&control), "high"), "auto");
        assert!(is_supported_reasoning(Some(&budget(true)), "budget:0"));
    }

    #[test]
    fn stepping_a_level_control_is_not_a_budget_step() {
        assert_eq!(
            step_reasoning_budget(&levels(&["low"]), "low", BudgetStep::Up),
            None
        );
    }
}
