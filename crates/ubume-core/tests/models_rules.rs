//! Replays the small model rules against the reference (`parity/core/models_rules.ts`):
//! reasoning support and budget steps over every control in a grid crossed with hostile values,
//! and catalog lookups over a seeded corpus of catalogs.

use serde::Deserialize;
use ubume_core::models::model_selection::{is_catalog_model_unavailable, resolve_catalog_model};
use ubume_core::models::reasoning_control::{
    BudgetStep, is_supported_reasoning, step_reasoning_budget,
};
use ubume_core::provider_runtime::types::{ProviderModelDiscoveryResult, ReasoningControl};
use ubume_testkit::{Report, load_golden};

/// Whether a value is supported, and the budget one step down and up.
type ReasoningOutcome = (bool, Option<(String, String)>);

#[derive(Deserialize)]
struct ReasoningCase {
    control: Option<ReasoningControl>,
    values: Vec<ReasoningOutcome>,
}

#[derive(Deserialize)]
struct SelectionCase {
    catalog: ProviderModelDiscoveryResult,
    results: Vec<(String, Option<usize>, bool)>,
}

#[derive(Deserialize)]
struct Golden {
    values: Vec<String>,
    reasoning: Vec<ReasoningCase>,
    selection: Vec<SelectionCase>,
}

#[test]
fn reasoning_rules_match_the_reference_for_every_control_and_value() {
    let golden: Golden = load_golden("core", "models_rules.json");
    let mut report = Report::default();
    for case in &golden.reasoning {
        let control = case.control.as_ref();
        for (value, (supported, steps)) in golden.values.iter().zip(&case.values) {
            let what = || format!("{control:?} with {value:?}");
            report.check(what, is_supported_reasoning(control, value), *supported);
            let got = control.and_then(|control| {
                Some((
                    step_reasoning_budget(control, value, BudgetStep::Down)?,
                    step_reasoning_budget(control, value, BudgetStep::Up)?,
                ))
            });
            report.check(what, got, steps.clone());
        }
    }
    report.finish("models_rules reasoning");
}

#[test]
fn catalog_lookups_match_the_reference() {
    let golden: Golden = load_golden("core", "models_rules.json");
    let mut report = Report::default();
    for (index, case) in golden.selection.iter().enumerate() {
        for (query, found, unavailable) in &case.results {
            let what = || format!("catalog {index} query {query:?}");
            let got = resolve_catalog_model(&case.catalog.models, query).map(|model| {
                case.catalog
                    .models
                    .iter()
                    .position(|candidate| std::ptr::eq(candidate, model))
                    .unwrap()
            });
            report.check(what, got, *found);
            report.check(
                what,
                is_catalog_model_unavailable(&case.catalog, query),
                *unavailable,
            );
        }
    }
    report.finish("models_rules selection");
}
