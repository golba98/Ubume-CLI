//! Which reasoning values a model's advertised control accepts, and what becomes of a picked
//! level that the model does not offer.
//!
//! A value is a level id (`"high"`), `"auto"`, a token budget written `budget:<digits>`, or
//! empty. Empty is **Default**: nothing is sent, so the provider's own default or the user's
//! setting in that provider's tool applies.

use ubume_text::js;

use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::provider_runtime::types::{ProviderModel, ReasoningControl, ReasoningTransport};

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

/// How much thinking a level's name asks for, so that levels of different models can be
/// compared. `None` for a name that does not say, such as `on` or a provider's own word.
fn strength(level: &str) -> Option<u8> {
    Some(match level {
        "off" | "none" | "disabled" => 0,
        "minimal" => 1,
        "low" => 2,
        "medium" => 3,
        "high" => 4,
        "xhigh" => 5,
        "max" => 6,
        "ultra" => 7,
        "persistent" => 8,
        _ => return None,
    })
}

/// Whether a level's name is one that models of different providers share. A name that is not
/// can only be a model's own word, or a mistake.
pub fn is_common_reasoning_level(level: &str) -> bool {
    level == "on" || strength(level).is_some()
}

/// The level among `levels` that comes closest to the picked one: the same, else the next
/// lower one, else the lowest. Reasoning is switched off only when that was picked, and a model
/// that can only be switched on is. Default stays Default, and is also the answer when the
/// names cannot be compared.
pub fn nearest_level(levels: &[ReasoningEffortCapability], picked: &str) -> String {
    let offered = |id: &str| levels.iter().any(|level| level.id == id);
    if picked.is_empty() || offered(picked) {
        return picked.to_string();
    }
    let Some(wanted) = strength(picked) else {
        return String::new();
    };
    let graded = |keep: &dyn Fn(u8) -> bool| -> Vec<(u8, &str)> {
        let mut graded: Vec<(u8, &str)> = levels
            .iter()
            .filter_map(|level| Some((strength(&level.id)?, level.id.as_str())))
            .filter(|(strength, _)| keep(*strength))
            .collect();
        graded.sort_by_key(|(strength, _)| *strength);
        graded
    };
    let nearest = if wanted == 0 {
        graded(&|_| true).first().copied()
    } else {
        graded(&|strength| (1..=wanted).contains(&strength))
            .last()
            .or(graded(&|strength| strength > wanted).first())
            .copied()
    };
    match nearest {
        Some((_, id)) => id.to_string(),
        None if wanted > 0 && offered("on") => "on".to_string(),
        None => String::new(),
    }
}

/// The value to use on a model for the one that was picked. What the model does not offer
/// becomes the nearest thing it does offer (see [`nearest_level`]; a budget is brought into its
/// range). Where there is no choice, or nothing is known about the model, that is Default. A
/// model whose name contains its level always has one, so there Default is the level the control
/// names.
pub fn reconcile_reasoning(control: Option<&ReasoningControl>, value: &str) -> String {
    if is_supported_reasoning(control, value) {
        return value.to_string();
    }
    match control {
        Some(ReasoningControl::Levels {
            levels,
            r#default,
            transport,
        }) => {
            let nearest = nearest_level(levels, value);
            if !nearest.is_empty() || *transport == ReasoningTransport::Parameter {
                return nearest;
            }
            levels
                .iter()
                .find(|level| level.id == *r#default)
                .or(levels.first())
                .map(|level| level.id.clone())
                .unwrap_or_default()
        }
        Some(ReasoningControl::Budget {
            min,
            max,
            can_disable,
            ..
        }) => {
            let tokens = if strength(value) == Some(0) {
                0.0
            } else {
                match budget_value(value) {
                    Some(tokens) => tokens,
                    None => return String::new(),
                }
            };
            let tokens = if tokens == 0.0 && *can_disable {
                0.0
            } else {
                (*min as f64).max((*max as f64).min(tokens))
            };
            format!("budget:{}", js::number_to_string(tokens))
        }
        _ => String::new(),
    }
}

/// The value to use for the one that was picked, from what a provider says about its model:
/// its control, or else its list of levels. Default when it says neither.
pub fn reasoning_for_model(model: Option<&ProviderModel>, picked: &str) -> String {
    let Some(model) = model else {
        return String::new();
    };
    match (&model.reasoning_control, &model.supported_reasoning_levels) {
        (Some(control), _) => reconcile_reasoning(Some(control), picked),
        (None, Some(levels)) => nearest_level(levels, picked),
        (None, None) => String::new(),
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
            assert_eq!(reconcile_reasoning(Some(&control), "invalid"), "");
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
        assert!(is_supported_reasoning(Some(&budget(true)), "budget:0"));
    }

    /// The levels a model offers, and what each pick becomes there.
    type Nearest = (
        &'static [&'static str],
        &'static [(&'static str, &'static str)],
    );

    #[test]
    fn a_picked_level_becomes_the_nearest_one_the_model_offers() {
        let cases: &[Nearest] = &[
            // Codex: every level but the strongest.
            (
                &["low", "medium", "high"],
                &[
                    ("", ""),
                    ("high", "high"),
                    ("xhigh", "high"),
                    ("max", "high"),
                    ("persistent", "high"),
                    ("minimal", "low"),
                    ("none", "low"),
                    ("off", "low"),
                    ("on", ""),
                    ("auto", ""),
                    ("hihg", ""),
                ],
            ),
            // Claude Opus 4.6 has max, but not xhigh: lower, never stronger than asked.
            (
                &["low", "medium", "high", "max"],
                &[("xhigh", "high"), ("ultra", "max"), ("max", "max")],
            ),
            // A model that can only be switched on or off.
            (
                &["off", "on"],
                &[
                    ("low", "on"),
                    ("max", "on"),
                    ("on", "on"),
                    ("none", "off"),
                    ("", ""),
                    ("auto", ""),
                ],
            ),
            // A weaker pick never switches reasoning off.
            (
                &["none", "high"],
                &[("low", "high"), ("off", "none"), ("max", "high")],
            ),
            // The order a provider lists its levels in does not matter.
            (
                &["high", "none", "low"],
                &[("medium", "low"), ("off", "none")],
            ),
            // Only one level, and words of the provider's own.
            (&["high"], &[("low", "high"), ("none", "high")]),
            (&["fast", "deep"], &[("deep", "deep"), ("high", "")]),
            (&["fast", "deep", "low"], &[("high", "low")]),
            (&[], &[("high", ""), ("", ""), ("none", "")]),
        ];
        for (ids, expected) in cases {
            let offered: Vec<ReasoningEffortCapability> = ids
                .iter()
                .map(|id| ReasoningEffortCapability {
                    id: (*id).to_string(),
                    label: (*id).to_string(),
                    description: None,
                })
                .collect();
            let control = ReasoningControl::Levels {
                levels: offered.clone(),
                r#default: "medium".to_string(),
                transport: ReasoningTransport::Parameter,
            };
            for (picked, nearest) in *expected {
                assert_eq!(
                    nearest_level(&offered, picked),
                    *nearest,
                    "{ids:?} {picked}"
                );
                assert_eq!(
                    reconcile_reasoning(Some(&control), picked),
                    *nearest,
                    "{ids:?} {picked}"
                );
            }
        }
    }

    #[test]
    fn whatever_is_picked_the_result_is_offered_and_settled() {
        let ids = [
            "off",
            "none",
            "on",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
            "auto",
            "own",
        ];
        for mask in 0_u32..1 << ids.len() {
            let offered: Vec<ReasoningEffortCapability> = ids
                .iter()
                .enumerate()
                .filter(|(bit, _)| mask & (1 << bit) != 0)
                .map(|(_, id)| ReasoningEffortCapability {
                    id: (*id).to_string(),
                    label: (*id).to_string(),
                    description: None,
                })
                .collect();
            for picked in ids {
                let nearest = nearest_level(&offered, picked);
                assert!(
                    nearest.is_empty() || offered.iter().any(|level| level.id == nearest),
                    "{offered:?} {picked}: {nearest}"
                );
                assert_eq!(nearest_level(&offered, &nearest), nearest);
                assert!(
                    strength(&nearest) != Some(0) || strength(picked) == Some(0),
                    "{offered:?} {picked}: switched off"
                );
            }
        }
    }

    #[test]
    fn a_level_that_is_part_of_the_models_name_is_never_missing() {
        let control = |default: &str| ReasoningControl::Levels {
            levels: match levels(&["low", "high"]) {
                ReasoningControl::Levels { levels, .. } => levels,
                _ => unreachable!(),
            },
            r#default: default.to_string(),
            transport: ReasoningTransport::Variant,
        };
        for (default, picked, used) in [
            ("high", "", "high"),
            ("high", "low", "low"),
            ("low", "medium", "low"),
            ("low", "auto", "low"),
            ("gone", "", "low"),
        ] {
            assert_eq!(reconcile_reasoning(Some(&control(default)), picked), used);
        }
    }

    #[test]
    fn a_budget_is_brought_into_its_range_and_other_names_become_default() {
        for (can_disable, picked, used) in [
            (false, "budget:1", "budget:128"),
            (false, "budget:99999", "budget:32768"),
            (false, "budget:0", "budget:128"),
            (true, "budget:0", "budget:0"),
            (true, "off", "budget:0"),
            (false, "none", "budget:128"),
            (true, "auto", "auto"),
            (true, "high", ""),
            (true, "", ""),
            (true, "budget:x", ""),
        ] {
            assert_eq!(
                reconcile_reasoning(Some(&budget(can_disable)), picked),
                used,
                "{picked}"
            );
        }
        let without_auto = ReasoningControl::Budget {
            min: 128,
            max: 32768,
            r#default: 2048,
            auto: false,
            can_disable: false,
        };
        assert_eq!(reconcile_reasoning(Some(&without_auto), "auto"), "");
    }

    #[test]
    fn stepping_a_level_control_is_not_a_budget_step() {
        assert_eq!(
            step_reasoning_budget(&levels(&["low"]), "low", BudgetStep::Up),
            None
        );
    }
}
