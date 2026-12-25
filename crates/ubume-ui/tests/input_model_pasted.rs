//! Replays the chip goldens dumped by `parity/ui/input_model_pasted.ts`.

use indexmap::IndexMap;

use serde::Deserialize;
use ubume_core::provider_runtime::types::{ImageMediaType, ProviderImageAttachment};
use ubume_testkit::{Report, load_golden};
use ubume_ui::input::pasted_content::{
    AtomicTokenIds, ContentSpan, DeleteDirection, HorizontalDirection, PastedContentRegistry,
    assert_attached_content, create_pasted_content_label, delete_adjacent_pasted_content,
    expand_pasted_content, find_pasted_content_span, is_large_paste, move_across_pasted_content,
    select_image_attachments,
};

const PINNED_NOW: f64 = 1_765_000_000_000.0;

#[derive(Deserialize)]
struct LabelCase {
    length: usize,
    sample: Option<String>,
    label: String,
    large: bool,
}

#[derive(Deserialize)]
struct TokenCase {
    kind: String,
    input: String,
    token: String,
}

#[derive(Deserialize, Debug, PartialEq, Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

#[derive(Deserialize, Debug, PartialEq, Clone)]
#[serde(rename_all = "camelCase")]
struct Deleted {
    value: String,
    cursor_offset: usize,
}

#[derive(Deserialize)]
struct SpanCase {
    value: String,
    offsets: Vec<usize>,
    span: Vec<Option<Span>>,
    left: Vec<Option<usize>>,
    right: Vec<Option<usize>>,
    backward: Vec<Option<Deleted>>,
    forward: Vec<Option<Deleted>>,
}

#[derive(Deserialize)]
struct RegistryCase {
    value: String,
    pastes: Vec<(String, Vec<String>)>,
    images: Vec<(String, String)>,
    files: Vec<(String, String)>,
    expanded: String,
    error: Option<String>,
    selected: Vec<String>,
}

#[derive(Deserialize)]
struct Golden {
    labels: Vec<LabelCase>,
    tokens: Vec<TokenCase>,
    spans: Vec<SpanCase>,
    registries: Vec<RegistryCase>,
}

fn label_value(case: &LabelCase) -> String {
    match &case.sample {
        Some(sample) => sample.clone(),
        None => "y".repeat(case.length),
    }
}

fn image(name: &str) -> ProviderImageAttachment {
    ProviderImageAttachment {
        path: format!("/tmp/{name}"),
        media_type: ImageMediaType::Png,
        name: name.to_string(),
        bytes: 7,
    }
}

#[test]
fn chips_match_the_reference() {
    let golden: Golden = load_golden("ui", "input_model_pasted.json");
    let mut report = Report::default();

    for case in &golden.labels {
        let value = label_value(case);
        report.check(
            || format!("label of {} characters", case.length),
            create_pasted_content_label(&value),
            case.label.clone(),
        );
        report.check(
            || format!("large paste of {} characters", case.length),
            is_large_paste(&value),
            case.large,
        );
    }

    let mut ids = AtomicTokenIds::new(PINNED_NOW);
    for case in &golden.tokens {
        let token = match case.kind.as_str() {
            "atomic" => ids.create_atomic_content_token(&case.input),
            "paste" => ids.create_pasted_content_token(&case.input),
            _ => ids.create_image_attachment_token(&image(&case.input)),
        };
        report.check(
            || format!("{} token for {:?}", case.kind, case.input),
            token,
            case.token.clone(),
        );
    }

    for case in &golden.spans {
        for (index, &offset) in case.offsets.iter().enumerate() {
            let what = |name: &str| format!("{name} {:?} at {offset}", case.value);
            report.check(
                || what("span"),
                find_pasted_content_span(&case.value, offset)
                    .map(|ContentSpan { start, end }| Span { start, end }),
                case.span[index],
            );
            report.check(
                || what("move left"),
                move_across_pasted_content(&case.value, offset, HorizontalDirection::Left),
                case.left[index],
            );
            report.check(
                || what("move right"),
                move_across_pasted_content(&case.value, offset, HorizontalDirection::Right),
                case.right[index],
            );
            let deleted = |direction| {
                delete_adjacent_pasted_content(&case.value, offset, direction).map(|edit| Deleted {
                    value: edit.value,
                    cursor_offset: edit.cursor_offset,
                })
            };
            report.check(
                || what("delete backward"),
                deleted(DeleteDirection::Backward),
                case.backward[index].clone(),
            );
            report.check(
                || what("delete forward"),
                deleted(DeleteDirection::Forward),
                case.forward[index].clone(),
            );
        }
    }

    for case in &golden.registries {
        let pastes: PastedContentRegistry = case.pastes.iter().cloned().collect();
        let images: IndexMap<String, ProviderImageAttachment> = case
            .images
            .iter()
            .map(|(token, name)| (token.clone(), image(name)))
            .collect();
        let files: IndexMap<String, String> = case.files.iter().cloned().collect();
        report.check(
            || format!("expand {:?}", case.value),
            expand_pasted_content(&case.value, &pastes),
            case.expanded.clone(),
        );
        report.check(
            || format!("validate {:?}", case.value),
            assert_attached_content(&case.value, &pastes, &images, &files).err(),
            case.error.clone(),
        );
        report.check(
            || format!("select images {:?}", case.value),
            select_image_attachments(&case.value, &images)
                .into_iter()
                .map(|attachment| attachment.name)
                .collect::<Vec<_>>(),
            case.selected.clone(),
        );
    }

    report.finish("chips");
}
