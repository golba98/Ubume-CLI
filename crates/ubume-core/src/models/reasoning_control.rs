//! Which reasoning values a model's advertised control accepts, and what becomes of a picked
//! level that the model does not offer.
//!
//! A value is a level id (`"high"`), `"auto"`, a token budget written `budget:<digits>`, or
//! empty. Empty is **Default**: nothing is sent, so the provider's own default or the user's
//! setting in that provider's tool applies.

use ubume_text::js;

use crate::config::settings::format_reasoning_label;
use crate::models::codex_model_capabilities::{CodexModelCapability, ReasoningEffortCapability};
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

/// The value a control's model uses when none is sent.
pub fn default_reasoning(control: &ReasoningControl) -> Option<String> {
    let value = match control {
        ReasoningControl::Levels { r#default, .. } => r#default.clone(),
        ReasoningControl::Budget {
            r#default: -1,
            auto: true,
            ..
        } => "auto".to_string(),
        ReasoningControl::Budget { r#default, .. } => format!("budget:{default}"),
        _ => return None,
    };
    Some(value).filter(|value| !value.is_empty())
}

/// What is known about the reasoning of one model.
#[derive(Debug, Clone, Copy)]
pub struct KnownReasoning<'a> {
    /// `None` also where the provider says it does not know.
    control: Option<&'a ReasoningControl>,
    /// The levels to choose from: the control's, else those listed without a control.
    levels: &'a [ReasoningEffortCapability],
    /// The default level named without a control.
    listed_default: Option<&'a str>,
}

impl<'a> KnownReasoning<'a> {
    fn new(
        control: Option<&'a ReasoningControl>,
        listed: Option<&'a [ReasoningEffortCapability]>,
        listed_default: Option<&'a str>,
    ) -> KnownReasoning<'a> {
        let control = control.filter(|control| !matches!(control, ReasoningControl::Unknown));
        let levels = match control {
            Some(ReasoningControl::Levels { levels, .. }) => levels,
            Some(_) => &[][..],
            None => listed.unwrap_or_default(),
        };
        KnownReasoning {
            control,
            levels,
            listed_default: listed_default.filter(|level| !level.is_empty()),
        }
    }

    /// What a control alone says.
    pub fn of(control: &'a ReasoningControl) -> KnownReasoning<'a> {
        KnownReasoning::new(Some(control), None, None)
    }

    /// The provider's control, where it has one that says something.
    pub fn control(&self) -> Option<&'a ReasoningControl> {
        self.control
    }

    /// The value the model uses when none is sent, where the provider says so.
    pub fn default_value(&self) -> Option<String> {
        match self.control {
            Some(control) => default_reasoning(control),
            None => self.listed_default.map(str::to_string),
        }
    }

    /// Whether nothing is known.
    pub fn is_unknown(&self) -> bool {
        self.control.is_none() && self.levels.is_empty()
    }

    /// Whether the level is part of the model's name, so that there is no Default.
    pub fn in_the_name(&self) -> bool {
        matches!(
            self.control,
            Some(ReasoningControl::Levels {
                transport: ReasoningTransport::Variant,
                ..
            })
        )
    }

    /// The levels the model lists. A budget and a fixed control list none.
    pub fn levels(&self) -> &'a [ReasoningEffortCapability] {
        self.levels
    }

    /// The values a list or a slider offers: Default, then the levels in the provider's order.
    pub fn choices(&self) -> Vec<&'a str> {
        (!self.in_the_name())
            .then_some("")
            .into_iter()
            .chain(self.levels.iter().map(|level| level.id.as_str()))
            .collect()
    }

    /// The words for a value: "Default (Medium)" where the provider names its default,
    /// "Default", "High", and for budgets "8,192 tokens" and "Off".
    pub fn label(&self, value: &str) -> String {
        if !value.is_empty() {
            return value_words(value);
        }
        match self.default_value() {
            Some(default) => format!("Default ({})", value_words(&default)),
            None => "Default".to_string(),
        }
    }

    /// Why there is nothing to choose for `model`, or `None` when there is. `tool` is what was
    /// asked about its models, and `sent` the level a prompt goes with now; empty for none.
    pub fn no_choice(&self, tool: ReasoningTool, model: &str, sent: &str) -> Option<String> {
        let takes_none = || format!("{model} takes no reasoning level.");
        match self.control {
            Some(ReasoningControl::Budget { .. }) => None,
            Some(ReasoningControl::Fixed { label }) if !label.is_empty() => {
                Some(format!("The reasoning of {model} is fixed: {label}."))
            }
            Some(ReasoningControl::Fixed { .. }) => {
                Some(format!("The reasoning of {model} cannot be changed."))
            }
            Some(ReasoningControl::Unsupported) => Some(takes_none()),
            None if self.levels.is_empty() => {
                let goes = if sent.is_empty() {
                    "its default is used".to_string()
                } else {
                    format!("{} is sent as it is", self.label(sent))
                };
                Some(format!(
                    "{} has not said which reasoning levels {model} offers, so {goes}.",
                    tool.name()
                ))
            }
            _ if self.levels.is_empty() => Some(takes_none()),
            _ => match self.choices()[..] {
                [only] => Some(format!(
                    "The reasoning of {model} is fixed: {}.",
                    self.label(only)
                )),
                _ => None,
            },
        }
    }

    /// The value meant by what somebody typed, in lower case: a level of the model, `default`,
    /// another spelling of XHigh, the model's own word for off, or a number of tokens for a
    /// budget. Anything else comes back as typed, for [`Self::refusal`] to answer.
    pub fn read(&self, typed: &str) -> String {
        let listed = |id: &str| {
            self.levels
                .iter()
                .find(|level| level.id.to_lowercase() == id)
                .map(|level| level.id.clone())
        };
        if typed == "default" {
            return String::new();
        }
        if let Some(level) = listed(typed) {
            return level;
        }
        if matches!(typed, "extra high" | "extra-high" | "x-high") {
            return "xhigh".to_string();
        }
        if let Some(ReasoningControl::Budget { can_disable, .. }) = self.control {
            if matches!(typed, "off" | "none") && *can_disable {
                return "budget:0".to_string();
            }
            if let Some(tokens) = typed_tokens(typed) {
                return format!("budget:{}", js::number_to_string(tokens));
            }
        }
        match typed {
            "off" => listed("none"),
            "none" => listed("off"),
            _ => None,
        }
        .unwrap_or_else(|| typed.to_string())
    }

    /// What the model takes for a picked value. What nobody described stays as picked.
    fn offered(&self, picked: &str) -> String {
        match self.control {
            Some(control) => reconcile_reasoning(Some(control), picked),
            None if !self.levels.is_empty() => nearest_level(self.levels, picked),
            None => picked.to_string(),
        }
    }

    /// The value one step from the picked one, through the choices. A budget moves by 1024
    /// tokens and has Default below its smallest step. `None` where the step changes nothing
    /// that is shown, so that the pick stays.
    pub fn step(&self, picked: &str, direction: BudgetStep) -> Option<String> {
        let shown = self.offered(picked);
        self.beside(&shown, direction).filter(|next| *next != shown)
    }

    fn beside(&self, shown: &str, direction: BudgetStep) -> Option<String> {
        if let Some(control @ ReasoningControl::Budget { min, .. }) = self.control {
            let smallest = budget_value(shown).is_some_and(|tokens| tokens <= *min as f64);
            return match direction {
                BudgetStep::Down if shown.is_empty() || smallest => Some(String::new()),
                BudgetStep::Up if shown.is_empty() => Some(format!("budget:{min}")),
                _ => step_reasoning_budget(control, shown, direction),
            };
        }
        let choices = self.choices();
        // With one thing to pick, or none known, an arrow must not throw a pick away.
        if choices.len() < 2 {
            return None;
        }
        let at = choices.iter().position(|id| *id == shown).unwrap_or(0);
        let next = match direction {
            BudgetStep::Down => at.saturating_sub(1),
            BudgetStep::Up => (at + 1).min(choices.len() - 1),
        };
        choices.get(next).map(|next| next.to_string())
    }

    /// The value a prompt goes with for the one that was picked: the same, else the nearest
    /// thing the model offers.
    ///
    /// About a model the provider has not described, the tools of Codex, Claude and Google judge
    /// a level themselves, so they get the pick as it is. The others, Anthropic's API among them,
    /// get none: a level that a server does not know can fail the whole request.
    pub fn settle(&self, tool: ReasoningTool, picked: &str) -> String {
        if self.is_unknown() && !tool.judges_levels() {
            String::new()
        } else {
            self.offered(picked)
        }
    }

    /// Why `level` cannot be picked for `model`, or `None` when it can. Default always can,
    /// unless the level is part of the model's name. About a model the provider has not
    /// described, a tool that judges levels itself is asked with any common one.
    pub fn refusal(&self, tool: ReasoningTool, model: &str, level: &str) -> Option<String> {
        if (level.is_empty() && !self.in_the_name())
            || is_supported_reasoning(self.control, level)
            || self.levels.iter().any(|offered| offered.id == level)
        {
            return None;
        }
        match self.control {
            Some(ReasoningControl::Fixed { .. } | ReasoningControl::Unsupported) => {
                Some(format!("The reasoning of {model} cannot be changed."))
            }
            Some(ReasoningControl::Budget { min, max, .. }) => Some(format!(
                "{model} takes a budget from {} to {} tokens.",
                js::to_locale_string_en_us(*min as f64),
                js::to_locale_string_en_us(*max as f64)
            )),
            _ if self.levels.is_empty() => {
                let asked = tool.judges_levels() && is_common_reasoning_level(level);
                (!asked).then(|| format!("{model} does not say which reasoning levels it offers."))
            }
            _ => {
                let offered: Vec<String> = self
                    .levels
                    .iter()
                    .map(|level| self.label(&level.id))
                    .collect();
                Some(format!(
                    "{model} does not offer {} reasoning. It offers {}.",
                    // Refused only where there is no Default, so it has no level behind it.
                    format_reasoning_label(level),
                    offered.join(", ")
                ))
            }
        }
    }

    /// What to say when `model` gets other reasoning than was picked for it. `None` when it gets
    /// what was picked, and while nothing is known about the model.
    pub fn moved_notice(&self, model: &str, picked: &str, used: &str) -> Option<String> {
        if picked.is_empty() || picked == used || self.is_unknown() {
            return None;
        }
        let used = if used.is_empty() {
            "its default".to_string()
        } else {
            self.label(used)
        };
        let asked = if budget_value(picked).is_some_and(|tokens| tokens > 0.0) {
            format!("a budget of {}", self.label(picked))
        } else {
            format!("{} reasoning", self.label(picked))
        };
        Some(format!(
            "{model} does not offer {asked}, so {used} is used."
        ))
    }
}

impl<'a> From<Option<&'a ProviderModel>> for KnownReasoning<'a> {
    fn from(model: Option<&'a ProviderModel>) -> KnownReasoning<'a> {
        KnownReasoning::new(
            model.and_then(|model| model.reasoning_control.as_ref()),
            model.and_then(|model| model.supported_reasoning_levels.as_deref()),
            model.and_then(|model| model.default_reasoning_level.as_deref()),
        )
    }
}

impl<'a> From<Option<&'a CodexModelCapability>> for KnownReasoning<'a> {
    fn from(model: Option<&'a CodexModelCapability>) -> KnownReasoning<'a> {
        KnownReasoning::new(
            model.and_then(|model| model.reasoning_control.as_ref()),
            model.and_then(|model| model.supported_reasoning_levels.as_deref()),
            model.and_then(|model| model.default_reasoning_level.as_deref()),
        )
    }
}

/// The words for one value; see [`KnownReasoning::label`] for Default.
fn value_words(value: &str) -> String {
    match budget_value(value) {
        Some(0.0) => "Off".to_string(),
        Some(tokens) => format!("{} tokens", js::to_locale_string_en_us(tokens)),
        None => format_reasoning_label(value),
    }
}

/// A number of tokens as people write one: `8000`, `8,000` or `8k`.
fn typed_tokens(typed: &str) -> Option<f64> {
    let (number, thousands) = match typed.strip_suffix('k') {
        Some(number) => (number, 1000.0),
        None => (typed, 1.0),
    };
    let digits = |group: &str| !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit());
    let mut groups = number.split(',');
    let first = groups.next().filter(|group| digits(group))?;
    let mut all = first.to_string();
    for group in groups {
        if group.len() != 3 || !digits(group) {
            return None;
        }
        all.push_str(group);
    }
    all.parse::<f64>().ok().map(|tokens| tokens * thousands)
}

/// What a route's prompts go to, as far as reasoning levels go. Claude has two: Claude Code and,
/// with a key, Anthropic's API (see [`ProviderRegistry::reasoning_tool`]).
///
/// [`ProviderRegistry::reasoning_tool`]: crate::provider_runtime::registry::ProviderRegistry::reasoning_tool
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningTool {
    Codex,
    ClaudeCode,
    AnthropicApi,
    Antigravity,
    MistralVibe,
    LmStudio,
    Unsloth,
    CodexaNative,
}

impl ReasoningTool {
    /// The name a message says.
    pub fn name(self) -> &'static str {
        match self {
            ReasoningTool::Codex => "Codex",
            ReasoningTool::ClaudeCode => "Claude Code",
            ReasoningTool::AnthropicApi => "Anthropic's API",
            ReasoningTool::Antigravity => "Antigravity",
            ReasoningTool::MistralVibe => "Mistral Vibe",
            ReasoningTool::LmStudio => "LM Studio",
            ReasoningTool::Unsloth => "Unsloth",
            ReasoningTool::CodexaNative => "Codexa Native",
        }
    }

    /// Whether the tool deals itself with a level its model may not offer.
    pub fn judges_levels(self) -> bool {
        matches!(
            self,
            ReasoningTool::Codex | ReasoningTool::ClaudeCode | ReasoningTool::Antigravity
        )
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

    fn level(id: &str) -> ReasoningEffortCapability {
        ReasoningEffortCapability {
            id: id.to_string(),
            label: id.to_string(),
            description: None,
        }
    }

    fn levels(ids: &[&str]) -> ReasoningControl {
        ReasoningControl::Levels {
            levels: ids.iter().map(|id| level(id)).collect(),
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
            let offered: Vec<ReasoningEffortCapability> = ids.iter().map(|id| level(id)).collect();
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
                .map(|(_, id)| level(id))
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
    fn a_pick_for_a_model_nobody_described_goes_only_to_tools_that_judge_it() {
        let unknown = ReasoningControl::Unknown;
        let only_low = [level("low")];
        for (tool, sent) in [
            (ReasoningTool::Codex, "high"),
            (ReasoningTool::ClaudeCode, "high"),
            (ReasoningTool::AnthropicApi, ""),
            (ReasoningTool::Antigravity, "high"),
            (ReasoningTool::MistralVibe, ""),
            (ReasoningTool::LmStudio, ""),
        ] {
            let settle = |control, listed, picked: &str| {
                KnownReasoning::new(control, listed, None).settle(tool, picked)
            };
            for control in [None, Some(&unknown)] {
                for listed in [None, Some(&[][..])] {
                    assert_eq!(settle(control, listed, "high"), sent);
                    assert_eq!(settle(control, listed, ""), "");
                }
                // What is known counts for everyone.
                assert_eq!(settle(control, Some(&only_low[..]), "high"), "low");
            }
            let unsupported = Some(&ReasoningControl::Unsupported);
            assert_eq!(settle(unsupported, Some(&only_low[..]), "high"), "");
        }
    }

    fn known(control: &ReasoningControl) -> KnownReasoning<'_> {
        KnownReasoning::new(Some(control), None, None)
    }

    #[test]
    fn a_model_has_the_default_its_provider_names() {
        let budget = |default, auto| ReasoningControl::Budget {
            min: 0,
            max: 9,
            default,
            auto,
            can_disable: false,
        };
        for (control, listed, value) in [
            (Some(levels(&["low", "high"])), Some("high"), Some("low")),
            (Some(budget(4096, true)), None, Some("budget:4096")),
            (Some(budget(-1, true)), None, Some("auto")),
            (Some(ReasoningControl::Unsupported), Some("high"), None),
            (Some(ReasoningControl::Unknown), Some("high"), Some("high")),
            (None, Some("high"), Some("high")),
            (None, Some(""), None),
            (None, None, None),
        ] {
            let known = KnownReasoning::new(control.as_ref(), None, listed);
            assert_eq!(known.default_value().as_deref(), value, "{control:?}");
        }
    }

    #[test]
    fn a_level_is_refused_only_with_a_reason_the_user_can_act_on() {
        let listed = levels(&["low", "high"]);
        let as_codex_lists_them = [level("low"), level("high")];
        let fixed = ReasoningControl::Fixed {
            label: "Thinking".to_string(),
        };
        let budget = ReasoningControl::Budget {
            min: 1024,
            max: 32768,
            r#default: 4096,
            auto: false,
            can_disable: false,
        };
        // A level that is part of the model's name cannot be left out.
        let in_the_name = ReasoningControl::Levels {
            levels: vec![level("low")],
            r#default: "low".to_string(),
            transport: ReasoningTransport::Variant,
        };
        use ReasoningTool::{Antigravity, ClaudeCode, Codex, LmStudio, MistralVibe as Mistral};
        let nothing = KnownReasoning::new(None, None, None);
        let unknown = known(&ReasoningControl::Unknown);
        let unsupported = known(&ReasoningControl::Unsupported);
        let codex = KnownReasoning::new(None, Some(&as_codex_lists_them), None);
        let (listed, fixed) = (known(&listed), known(&fixed));
        let (budget, in_the_name) = (known(&budget), known(&in_the_name));
        let no_choice = Some("The reasoning of m cannot be changed.");
        let says_nothing = Some("m does not say which reasoning levels it offers.");
        let two_levels = Some("m does not offer XHigh reasoning. It offers Low, High.");
        for (tool, known, level, refusal) in [
            (Mistral, listed, "high", None),
            (Mistral, listed, "", None),
            (Mistral, listed, "xhigh", two_levels),
            (Codex, codex, "low", None),
            (Codex, codex, "xhigh", two_levels),
            (LmStudio, fixed, "high", no_choice),
            (LmStudio, fixed, "", None),
            (LmStudio, unsupported, "high", no_choice),
            (LmStudio, budget, "budget:2048", None),
            (
                LmStudio,
                budget,
                "high",
                Some("m takes a budget from 1,024 to 32,768 tokens."),
            ),
            (
                Antigravity,
                in_the_name,
                "",
                Some("m does not offer Default reasoning. It offers Low."),
            ),
            // Nothing is known: Codex and Claude Code can be asked, a server cannot.
            (Codex, nothing, "xhigh", None),
            (ClaudeCode, unknown, "xhigh", None),
            (Codex, nothing, "hihg", says_nothing),
            (LmStudio, nothing, "high", says_nothing),
            (LmStudio, unknown, "high", says_nothing),
            (LmStudio, unknown, "", None),
        ] {
            assert_eq!(
                known.refusal(tool, "m", level).as_deref(),
                refusal,
                "{tool:?} {level:?}"
            );
        }
    }

    #[test]
    fn only_a_known_model_that_gets_something_else_is_worth_a_notice() {
        let listed = levels(&["low", "high"]);
        let listed = known(&listed);
        let unsupported = known(&ReasoningControl::Unsupported);
        let unknown = known(&ReasoningControl::Unknown);
        for (known, picked, used, notice) in [
            (listed, "high", "high", None),
            (listed, "", "", None),
            (
                listed,
                "max",
                "high",
                Some("m does not offer Max reasoning, so High is used."),
            ),
            (
                unsupported,
                "low",
                "",
                Some("m does not offer Low reasoning, so its default is used."),
            ),
            (unknown, "low", "", None),
        ] {
            assert_eq!(
                known.moved_notice("m", picked, used).as_deref(),
                notice,
                "{picked:?} {used:?}"
            );
        }
    }

    #[test]
    fn every_value_has_its_words() {
        let listed = levels(&["medium", "high"]);
        let budget = ReasoningControl::Budget {
            min: 1024,
            max: 32768,
            r#default: 8192,
            auto: false,
            can_disable: true,
        };
        let unsupported = ReasoningControl::Unsupported;
        for (control, value, words) in [
            (&listed, "", "Default (Medium)"),
            (&listed, "xhigh", "XHigh"),
            (&unsupported, "", "Default"),
            (&budget, "", "Default (8,192 tokens)"),
            (&budget, "budget:12000", "12,000 tokens"),
            (&budget, "budget:0", "Off"),
        ] {
            assert_eq!(known(control).label(value), words, "{control:?} {value:?}");
        }
    }

    #[test]
    fn what_is_typed_becomes_the_models_own_value() {
        let as_listed = levels(&["none", "high", "XHigh"]);
        let switch = levels(&["off", "on"]);
        let can_disable = budget(true);
        let cannot = budget(false);
        for (control, typed, value) in [
            (&as_listed, "default", ""),
            (&as_listed, "off", "none"),
            (&as_listed, "xhigh", "XHigh"),
            (&as_listed, "x-high", "xhigh"),
            (&as_listed, "extra high", "xhigh"),
            (&as_listed, "hihg", "hihg"),
            (&as_listed, "8000", "8000"),
            (&switch, "none", "off"),
            (&switch, "on", "on"),
            (&can_disable, "off", "budget:0"),
            (&can_disable, "none", "budget:0"),
            (&can_disable, "auto", "auto"),
            (&can_disable, "8000", "budget:8000"),
            (&can_disable, "8,000", "budget:8000"),
            (&can_disable, "8k", "budget:8000"),
            (&can_disable, "1,000,000", "budget:1000000"),
            (&can_disable, "8,00", "8,00"),
            (&can_disable, "8.5k", "8.5k"),
            (&can_disable, "-1", "-1"),
            (&can_disable, "k", "k"),
            (&cannot, "off", "off"),
        ] {
            assert_eq!(known(control).read(typed), value, "{typed:?}");
        }
        let nothing = KnownReasoning::new(None, None, None);
        assert_eq!(nothing.read("off"), "off");
        assert_eq!(nothing.read("default"), "");
    }

    #[test]
    fn a_model_without_a_choice_says_why() {
        let fixed = ReasoningControl::Fixed {
            label: "Always on".to_string(),
        };
        let variant = |ids: &[&str]| ReasoningControl::Levels {
            levels: ids.iter().map(|id| level(id)).collect(),
            r#default: ids[0].to_string(),
            transport: ReasoningTransport::Variant,
        };
        let one = levels(&["high"]);
        let empty = ReasoningControl::Levels {
            levels: Vec::new(),
            r#default: String::new(),
            transport: ReasoningTransport::Parameter,
        };
        let why = |control: &ReasoningControl| {
            known(control).no_choice(ReasoningTool::MistralVibe, "m", "")
        };
        for (control, reason) in [
            (fixed, Some("The reasoning of m is fixed: Always on.")),
            (
                ReasoningControl::Unsupported,
                Some("m takes no reasoning level."),
            ),
            (
                ReasoningControl::Unknown,
                Some(
                    "Mistral Vibe has not said which reasoning levels m offers, so its default is used.",
                ),
            ),
            (
                variant(&["high"]),
                Some("The reasoning of m is fixed: High."),
            ),
            (variant(&["low", "high"]), None),
            (empty, Some("m takes no reasoning level.")),
            (one, None),
            (budget(false), None),
        ] {
            assert_eq!(why(&control).as_deref(), reason, "{control:?}");
        }
    }

    #[test]
    fn stepping_goes_through_default_and_the_levels() {
        use BudgetStep::{Down, Up};
        let listed = levels(&["low", "high"]);
        let budget = budget(true);
        for (control, from, direction, to) in [
            (&listed, "", Up, "low"),
            (&listed, "low", Down, ""),
            (&listed, "", Down, "same"),
            (&listed, "high", Up, "same"),
            // What is shown for a level the model lacks is what a step starts from.
            (&listed, "max", Down, "low"),
            (&budget, "", Up, "budget:128"),
            (&budget, "budget:128", Down, ""),
            (&budget, "budget:0", Down, ""),
            (&budget, "", Down, "same"),
            (&budget, "budget:2048", Down, "budget:1024"),
        ] {
            assert_eq!(
                known(control).step(from, direction).as_deref(),
                Some(to).filter(|to| *to != "same"),
                "{control:?} {from:?} {direction:?}"
            );
        }
        assert_eq!(known(&ReasoningControl::Unsupported).step("", Up), None);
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
