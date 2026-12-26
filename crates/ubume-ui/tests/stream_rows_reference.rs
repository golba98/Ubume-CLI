//! Replays `parity/ui/stream_rows_reference.ts`: the scenarios of the reference's own tests
//! (`Timeline.test.ts`, `timelineMeasureCache.test.ts`, `streamingHeightStability.test.ts`)
//! that pin rules of the live transcript path. The reference tests drive snapshot builders that
//! only the dead `Timeline.tsx` reaches, so the scenarios were measured through
//! `buildNativeTranscriptParts`; every build must match the reference row for row, and the
//! assertions of the reference tests are checked again here on the Rust output.

mod stream_rows_support;

use serde_json::Value;
use stream_rows_support::{Config, decode_render_item, empty_env, encode_parts};
use ubume_testkit::{Report, load_golden};
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;
use ubume_ui::timeline::measure::native_transcript::build_native_transcript_parts;
use ubume_ui::timeline::measure::stable_snapshot::TimelineBuildOptions;

fn row_text(row: &Value) -> String {
    row[1]
        .as_array()
        .expect("spans")
        .iter()
        .map(|span| span[0].as_str().expect("span text"))
        .collect()
}

fn rows_of(parts: &Value) -> Vec<&Value> {
    let mut rows: Vec<&Value> = Vec::new();
    for item in parts["st"].as_array().expect("static items") {
        rows.extend(item[1].as_array().expect("item rows"));
    }
    rows.extend(parts["live"].as_array().expect("live rows"));
    rows
}

fn joined(parts: &Value) -> String {
    rows_of(parts)
        .iter()
        .map(|row| row_text(row))
        .collect::<Vec<_>>()
        .join("\n")
}

fn static_text(parts: &Value) -> String {
    parts["st"]
        .as_array()
        .expect("static items")
        .iter()
        .flat_map(|item| item[1].as_array().expect("item rows").iter())
        .map(row_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn live_text(parts: &Value) -> String {
    parts["live"]
        .as_array()
        .expect("live rows")
        .iter()
        .map(row_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn keys(parts: &Value) -> Vec<String> {
    rows_of(parts)
        .iter()
        .map(|row| row[0].as_str().expect("key").to_string())
        .collect()
}

fn live_keys(parts: &Value) -> Vec<String> {
    parts["live"]
        .as_array()
        .expect("live rows")
        .iter()
        .map(|row| row[0].as_str().expect("key").to_string())
        .collect()
}

fn static_keys(parts: &Value) -> Vec<String> {
    parts["st"]
        .as_array()
        .expect("static items")
        .iter()
        .flat_map(|item| item[1].as_array().expect("item rows").iter())
        .map(|row| row[0].as_str().expect("key").to_string())
        .collect()
}

fn position(parts: &Value, needle: &str) -> Option<usize> {
    keys(parts).iter().position(|key| key.contains(needle))
}

fn before(text: &str, a: &str, b: &str) -> bool {
    match (text.find(a), text.find(b)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

/// The assertions of the reference test of each scenario, on the Rust output of its builds.
fn assert_scenario(name: &str, outputs: &[Value], report: &mut Report) {
    let first = &outputs[0];
    let last = outputs.last().expect("a build");
    let text = joined(last);
    let mut expect = |label: &str, ok: bool| {
        report.check(|| format!("{name}: {label}"), ok, true);
    };
    match name {
        "thinking_grows" => {
            let action_rows = |parts: &Value| -> Vec<Value> {
                rows_of(parts)
                    .into_iter()
                    .filter(|row| row[0].as_str().is_some_and(|k| k.contains("-action-2-")))
                    .cloned()
                    .collect()
            };
            expect("action rows exist", !action_rows(first).is_empty());
            expect(
                "action rows do not move",
                action_rows(first) == action_rows(last),
            );
            expect(
                "thinking hidden while running",
                !joined(first)
                    .to_lowercase()
                    .contains("inspecting proof files"),
            );
            expect(
                "action shown",
                joined(first).to_lowercase().contains("read file"),
            );
        }
        "action_sequence_appends" => {
            let seq1 = |parts: &Value| -> Vec<String> {
                keys(parts)
                    .into_iter()
                    .filter(|k| k.contains("-action-1-"))
                    .collect()
            };
            expect("first action exists", !seq1(first).is_empty());
            for (index, output) in outputs.iter().enumerate().skip(1) {
                expect(
                    &format!("first action keys stable at {index}"),
                    seq1(output) == seq1(first),
                );
            }
            for index in [2, 3] {
                let a = position(&outputs[index], "-action-1-plain");
                let b = position(&outputs[index], "-action-2-plain");
                expect(
                    &format!("order at {index}"),
                    matches!((a, b), (Some(a), Some(b)) if a < b),
                );
            }
        }
        "later_action_completes_first" => {
            let a = position(last, "-action-1-plain");
            let b = position(last, "-action-2-plain");
            expect(
                "append-only order",
                matches!((a, b), (Some(a), Some(b)) if a < b),
            );
        }
        "burst_summarized_when_finalized" => {
            expect(
                "summary row",
                text.contains("3 repeated read activity summarized"),
            );
            for seq in [1, 2, 6, 7] {
                expect(
                    &format!("action {seq} kept"),
                    position(last, &format!("-action-{seq}-plain")).is_some(),
                );
            }
            for seq in [3, 5] {
                expect(
                    &format!("action {seq} folded"),
                    position(last, &format!("-action-{seq}-plain")).is_none(),
                );
            }
        }
        "burst_verbose_keeps_every_action" => {
            expect(
                "no summary in verbose",
                !text.contains("repeated read activity summarized"),
            );
            for seq in 1..=7 {
                expect(
                    &format!("action {seq} kept"),
                    position(last, &format!("-action-{seq}-plain")).is_some(),
                );
            }
        }
        "plan_empty_to_final" => {
            expect(
                "empty plan has no text",
                !joined(first).contains("Final architecture plan"),
            );
            expect("final plan text", text.contains("Final architecture plan"));
            expect(
                "final plan step",
                text.contains("Update the file tree renderer"),
            );
        }
        "native_plan_live_then_committed" => {
            expect(
                "running plan is not static",
                !static_text(first).contains("Final architecture plan"),
            );
            expect(
                "running plan is live",
                live_text(first).contains("Final architecture plan"),
            );
            expect(
                "completed plan is static",
                static_text(last).contains("Final architecture plan"),
            );
            expect(
                "completed plan is not live",
                !live_text(last).contains("Final architecture plan"),
            );
            let streams = last["st"]
                .as_array()
                .expect("static items")
                .iter()
                .filter(|item| item[0].as_str().is_some_and(|k| k.contains("-stream-")))
                .count();
            expect("one stream item", streams == 1);
        }
        "response_grows" => {
            let find = |parts: &Value| {
                rows_of(parts)
                    .into_iter()
                    .find(|row| {
                        row[0]
                            .as_str()
                            .is_some_and(|k| k.contains("-codex-response-1-content-0"))
                            && row_text(row).contains("Line one.")
                    })
                    .cloned()
            };
            let line = find(first);
            expect("first line exists", line.is_some());
            let key = line.as_ref().map(|row| row[0].clone());
            let again = rows_of(last)
                .into_iter()
                .find(|row| Some(&row[0]) == key.as_ref())
                .cloned();
            expect("first line unchanged as the answer grows", again == line);
        }
        "native_keeps_running_turn_live" | "running_placement" => {
            let st = static_keys(first);
            let live = live_keys(first);
            expect(
                "no user row in static",
                !st.iter().any(|k| k.contains("-user-")),
            );
            expect(
                "no action in static",
                !st.iter().any(|k| k.contains("-action-")),
            );
            expect("user row live", live.iter().any(|k| k.contains("-user-")));
            expect(
                "action 1 live",
                live.iter().any(|k| k.contains("-action-1-")),
            );
            expect(
                "action 2 live",
                live.iter().any(|k| k.contains("-action-2-")),
            );
            if name == "running_placement" {
                expect(
                    "no stream item static",
                    !first["st"]
                        .as_array()
                        .expect("st")
                        .iter()
                        .any(|i| i[0].as_str().is_some_and(|k| k.contains("-stream-"))),
                );
                expect(
                    "reasoning hidden",
                    !live.iter().any(|k| k.contains("-codex-thinking-")),
                );
            }
        }
        "completed_placement" => {
            let st: Vec<&str> = last["st"]
                .as_array()
                .expect("st")
                .iter()
                .map(|i| i[0].as_str().expect("key"))
                .collect();
            expect(
                "stream 1 static",
                st.iter().any(|k| k.contains("-stream-1")),
            );
            expect(
                "stream 2 static",
                st.iter().any(|k| k.contains("-stream-2")),
            );
            expect(
                "nothing live",
                last["live"].as_array().expect("live").is_empty(),
            );
        }
        "streaming_response_stays_live" => {
            expect(
                "not static",
                !static_text(last).contains("Line three is arriving"),
            );
            expect("live", live_text(last).contains("Line three is arriving"));
        }
        "gap_keys_use_stream_seq" => {
            let gaps: Vec<String> = static_keys(last)
                .into_iter()
                .filter(|k| k.contains("-stream-gap-"))
                .collect();
            expect("gap 7", gaps.iter().any(|k| k.contains("-stream-gap-7")));
            expect("gap 12", gaps.iter().any(|k| k.contains("-stream-gap-12")));
            expect(
                "no gap 1",
                !gaps.iter().any(|k| k.ends_with("-stream-gap-1")),
            );
            expect(
                "no gap 2",
                !gaps.iter().any(|k| k.ends_with("-stream-gap-2")),
            );
        }
        "measurement_through_the_lifecycle" => {
            let actions = |parts: &Value| -> Vec<String> {
                keys(parts)
                    .into_iter()
                    .filter(|k| k.contains("-action-"))
                    .collect()
            };
            expect("action rows exist", !actions(first).is_empty());
            for (index, output) in outputs.iter().enumerate().skip(1) {
                expect(
                    &format!("action keys stable at {index}"),
                    actions(output) == actions(first),
                );
            }
        }
        "contiguous_reasoning_coalesces" => {
            expect(
                "two reasoning blocks",
                text.matches("Reasoning").count() == 2,
            );
            let squeezed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            expect(
                "first group",
                squeezed.contains("first thought second thought third thought"),
            );
            expect("second group", squeezed.contains("after the tool one more"));
        }
        "response_layout_is_the_same_for_every_identity" => {
            let responses = |parts: &Value| -> String {
                rows_of(parts)
                    .into_iter()
                    .filter(|row| {
                        row[0]
                            .as_str()
                            .is_some_and(|k| k.contains("-codex-response-"))
                    })
                    .map(row_text)
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            for (index, output) in outputs.iter().enumerate() {
                expect(
                    &format!("identity {index} lays out the same"),
                    responses(output) == responses(first),
                );
            }
        }
        "whole_answer_is_kept" => {
            for index in 0..15 {
                expect(
                    &format!("running keeps part {index}"),
                    live_text(first).contains(&format!("Value {index}")),
                );
                expect(
                    &format!("finished keeps part {index}"),
                    static_text(last).contains(&format!("Value {index}")),
                );
            }
            expect(
                "nothing live after finalize",
                last["live"].as_array().expect("live").is_empty(),
            );
        }
        "event_wraps_to_several_rows" => {
            expect(
                "one static item",
                last["st"].as_array().expect("st").len() == 1,
            );
            expect(
                "wraps",
                last["st"][0][1].as_array().expect("rows").len() > 3,
            );
        }
        "intro_is_a_normal_item" => {
            let lines: Vec<String> = rows_of(last).iter().map(|r| row_text(r)).collect();
            let all = lines.join("\n");
            expect(
                "one static item",
                last["st"].as_array().expect("st").len() == 1,
            );
            expect("logo", all.contains("██████"));
            expect("auth", all.contains("Auth: Authenticated"));
            expect("workspace", all.contains("Workspace: 13-Custom-CLI-Normal"));
            expect("no model", !all.contains("Model:"));
            let version = lines.iter().position(|l| l.contains("Ubume v1.0.1"));
            expect("version line near the top", version.is_some_and(|v| v < 6));
        }
        "static_intro_is_padded" => {
            let rows = rows_of(last);
            let lines: Vec<String> = rows.iter().map(|r| row_text(r)).collect();
            let all = lines.join("\n");
            let width = lines[0].chars().count();
            expect("rows", rows.len() >= 7);
            expect(
                "keys",
                rows[0][0]
                    .as_str()
                    .is_some_and(|k| k.starts_with("ubume-intro-wrapped-")),
            );
            expect(
                "full width lines",
                lines.iter().all(|l| l.chars().count() == width),
            );
            expect("leading pad", lines[0].starts_with(' '));
            expect("logo", all.contains("██╗") && all.contains("╚██████╔╝"));
            expect("version", all.contains("Ubume v"));
        }
        "prompt_card_top_border_is_closed" => {
            let rows = rows_of(last);
            let top = row_text(rows[0]);
            let top = top.trim();
            expect("prompt title", top.contains("╭── PROMPT"));
            expect(
                "closed border",
                top.ends_with("──╮") && !top.ends_with(" ──╮"),
            );
        }
        "first_run_shows_no_stale_status" => {
            expect(
                "no stale status",
                !text.contains("Codex is working")
                    && !text.contains("Running...")
                    && !text.to_lowercase().contains("waiting for response"),
            );
        }
        "active_processing_text_is_omitted" => {
            expect("no Codex", !text.contains("Codex"));
            expect(
                "no progress text",
                !text.contains("Verifying generated file") && !text.contains("Todo 1/2"),
            );
            expect("tool shown", text.contains("python -m pytest"));
            expect("no activity path", !text.contains("Hello_World.py"));
        }
        "streaming_defers_processing_text" => {
            expect(
                "deferred",
                !text.contains("I inspected the renderer")
                    && !text.contains("Next I am separating"),
            );
            expect("answer label", text.contains("Ubume"));
            expect("no live bar", !text.contains('▌'));
            expect(
                "fits",
                rows_of(last)
                    .iter()
                    .all(|r| row_text(r).chars().count() <= 54),
            );
        }
        "completed_runs_coalesce_progress" => {
            expect("one Reasoning", text.matches("Reasoning").count() == 1);
            expect("first thought", text.contains("Checking the failing test"));
            expect("more lines marker", text.contains("… ("));
            expect("capped", !text.contains("Comparing expected behavior"));
        }
        "assistant_diffs_use_semantic_tones" => {
            let tone_of = |needle: &str| -> Option<String> {
                rows_of(last).iter().find_map(|row| {
                    row[1].as_array().expect("spans").iter().find_map(|span| {
                        if span[0].as_str().is_some_and(|t| t.contains(needle)) {
                            Some(
                                span.get(1)
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("")
                                    .split('|')
                                    .next()
                                    .unwrap_or("")
                                    .to_string(),
                            )
                        } else {
                            None
                        }
                    })
                })
            };
            expect(
                "header tone",
                tone_of("diff --git").as_deref() == Some("info"),
            );
            expect(
                "hunk tone",
                tone_of("@@ -1,3 +1,4 @@").as_deref() == Some("accent"),
            );
            expect(
                "removed tone",
                tone_of("-console.log(\"old\");").as_deref() == Some("error"),
            );
            expect(
                "added tone",
                tone_of("+console.log(\"new\");").as_deref() == Some("success"),
            );
        }
        "literal_paths_and_link_targets" => {
            for needle in [
                "src/App.tsx",
                "#L22",
                "README.md",
                "proof.md#L26",
                "OpenAI",
                "https://platform.openai.com/docs",
                "C:/Users",
                "C:\\Users",
                "file://",
            ] {
                expect(&format!("keeps {needle}"), text.contains(needle));
            }
            expect("no markdown link left", !text.contains("](C:"));
        }
        "plan_after_action_blocks" => {
            expect(
                "plan card",
                text.contains("╭── Plan")
                    && text.contains("│ 1. Inspect the current app structure")
                    && text.contains('╰'),
            );
            expect("action", text.contains("✓ Read file"));
            expect(
                "order",
                before(&text, "Read file", "Plan")
                    && before(&text, "Read file", "Render the generated plan visibly"),
            );
        }
        "pre_tool_prose_then_plan" => {
            expect(
                "prose",
                text.contains("Let me inspect the app first.")
                    && !text.contains("│ Let me inspect the app first."),
            );
            expect(
                "order",
                before(&text, "Let me inspect the app first.", "Read file")
                    && before(&text, "Read file", "╭── Plan"),
            );
        }
        "approved_plan_has_a_badge" => {
            expect(
                "card",
                text.contains("╭── Plan") && text.contains("approved"),
            );
            expect(
                "no other title",
                !text.contains("Review Plan") && !text.contains("Implementation Plan"),
            );
        }
        "plan_card_rows_carry_frame_metadata" => {
            let rows = rows_of(last);
            let framed: Vec<&&Value> = rows
                .iter()
                .filter(|r| r.get(2).is_some_and(|f| !f.is_null()))
                .collect();
            let top = framed
                .iter()
                .find(|r| row_text(r).contains("\u{256d}\u{2500}\u{2500} Plan"));
            expect("plan card frame", top.is_some());
            let id = top.map(|r| r[2][0].clone());
            let plan: Vec<&&&Value> = framed
                .iter()
                .filter(|r| Some(&r[2][0]) == id.as_ref())
                .collect();
            let role = |r: &Value| r[2][1].clone();
            expect("top first", plan.first().is_some_and(|r| role(r) == "top"));
            expect(
                "bottom last",
                plan.last().is_some_and(|r| role(r) == "bottom"),
            );
            expect(
                "content between",
                plan.len() > 2 && plan[1..plan.len() - 1].iter().all(|r| role(r) == "content"),
            );
        }
        "workspace_paths_are_hidden_in_plans" => {
            expect(
                "relative path",
                text.contains("src/app.tsx") && !text.contains("C:\\Development"),
            );
        }
        "long_plan_adds_rows" => {
            expect("many rows", rows_of(last).len() > 72);
            expect(
                "content",
                text.contains("Plan")
                    && text.contains("src/file-")
                    && text.contains("36. Complete step 36."),
            );
        }
        "action_before_response" => {
            expect("order", before(&text, "List files", "Purpose"));
            expect("labels", text.contains("Ubume"));
        }
        "thinking_action_response_order" => {
            expect(
                "order",
                before(&text, "I need to inspect", "Read file")
                    && before(&text, "Read file", "Purpose"),
            );
        }
        "response_action_response_interleaving" => {
            expect(
                "order",
                before(&text, "First segment", "Read file")
                    && before(&text, "Read file", "Second segment"),
            );
        }
        "text_stays_outside_compact_action_rows" => {
            let line = |needle: &str| {
                text.lines()
                    .find(|l| l.contains(needle))
                    .map(str::to_string)
            };
            let codex = line("I am checking the README.");
            let action = line("Read file");
            expect("Codex label", text.contains("Codex"));
            expect(
                "narration unframed",
                codex.is_some_and(|l| !l.contains('│')),
            );
            expect("action glyph", action.is_some_and(|l| l.contains('✓')));
        }
        "consecutive_actions_are_separate_rows" => {
            expect("two glyphs", text.matches("✓ ").count() == 2);
            expect(
                "labels",
                text.contains("List files") && text.contains("Read file"),
            );
        }
        "final_response_is_not_forced_above_actions" => {
            expect(
                "order",
                before(&text, "Check git status", "Done after checking status"),
            );
        }
        "read_file_rows_stay_before_the_final_response" => {
            expect("two reads", text.matches("✓ Read file").count() == 2);
            expect("order", before(&text, "Read file", "Final answer"));
        }
        "raw_stdout_is_not_thinking" => {
            expect(
                "hidden",
                !text.contains("thinking")
                    && !text.contains("Directory: C:\\Users")
                    && !text.contains("import { useMemo }"),
            );
        }
        "wrapper_powershell_full_path" => {
            expect(
                "friendly",
                text.contains("List files")
                    && !text.contains("Program Files")
                    && !text.contains("pwsh.exe")
                    && !text.contains("-Command"),
            );
        }
        "wrapper_pwsh" => expect(
            "friendly",
            text.contains("Check git status") && !text.contains("pwsh.exe"),
        ),
        "wrapper_cmd" => expect(
            "friendly",
            text.contains("List files") && !text.contains("cmd.exe"),
        ),
        "wrapper_bash" => expect(
            "friendly",
            text.contains("Inspect changes") && !text.contains("bash -lc"),
        ),
        "wrapper_no_friendly_label" => expect(
            "normalized",
            text.contains("python -m pytest") && !text.contains("pwsh.exe"),
        ),
        "action_inside_the_turn" => expect(
            "no card",
            text.contains("List files") && !text.contains("Processing"),
        ),
        "long_command_is_clipped" => {
            let rows: Vec<&Value> = rows_of(last)
                .into_iter()
                .filter(|r| row_text(r).contains("Write-Host"))
                .collect();
            expect("action rows", !rows.is_empty());
            expect(
                "clipped",
                rows.iter().all(|r| {
                    !row_text(r)
                        .contains("would overflow if not wrapped properly within the card border")
                }),
            );
            expect("no card border", !text.contains("╭── action"));
        }
        n if n.starts_with("long_action_command_") || n == "ansi_command_70" => {
            let width: usize = n
                .rsplit('_')
                .next()
                .and_then(|w| w.parse().ok())
                .expect("width");
            let rows: Vec<&Value> = rows_of(last)
                .into_iter()
                .filter(|r| r[0].as_str().is_some_and(|k| k.contains("-action-")))
                .collect();
            expect("action rows", !rows.is_empty());
            expect(
                "rows fit",
                rows.iter()
                    .all(|r| ubume_text::string_width(&row_text(r)) <= width),
            );
            let starts = row_text(rows[0]);
            expect(
                "status glyph",
                ['✓', '✕', '•'].iter().any(|g| starts.starts_with(*g))
                    && starts.chars().nth(1) == Some(' '),
            );
            if n == "long_action_command_80" {
                expect("shell kept", starts.contains("/usr/bin/zsh"));
            }
            if n == "long_action_command_60" {
                expect(
                    "timing once",
                    rows.iter().filter(|r| row_text(r).contains("1ms")).count() == 1
                        && starts.contains("1ms"),
                );
            }
            if n == "ansi_command_70" {
                expect(
                    "no escapes",
                    rows.iter().all(|r| !row_text(r).contains('\u{1b}')),
                );
            }
        }
        "clear_then_new_action" => {
            let rows: Vec<String> = keys(last)
                .into_iter()
                .filter(|k| k.contains("-action-"))
                .collect();
            expect("one action row", rows.len() == 1);
            expect(
                "no ghost",
                !text.contains("OLD-pre-clear-file") && text.contains("usr/bin/zsh"),
            );
        }
        "repeated_build_of_a_completed_turn" => {
            expect("same output twice", first == last);
        }
        _ => expect("a known scenario", false),
    }
}

#[test]
fn reference_scenarios_match_the_reference() {
    let mut report = Report::default();
    let env = empty_env();
    let golden: Value = load_golden("ui", "stream_rows_reference.json");
    let runtime = &golden["runRuntime"];
    for (name, builds) in golden["scenarios"].as_object().expect("scenarios") {
        let mut caches = TimelineMeasureCaches::new();
        let mut outputs: Vec<Value> = Vec::new();
        for (build_number, build) in builds.as_array().expect("builds").iter().enumerate() {
            let items: Vec<_> = build["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|item| decode_render_item(item, runtime))
                .collect();
            let config = Config::from_build(&build["options"]);
            let options = TimelineBuildOptions {
                total_width: config.width,
                verbose_mode: config.verbose,
                debug_label: Some("reference"),
                workspace_root: config.root.as_deref(),
            };
            let parts =
                build_native_transcript_parts(&items, &options, &mut caches, &env).expect("parts");
            let got = encode_parts(&parts);
            report.check(
                || format!("{name} build {build_number} at {config:?}"),
                got.clone(),
                build["parts"].clone(),
            );
            outputs.push(got);
        }
        assert_scenario(name, &outputs, &mut report);
    }
    report.finish("stream row reference scenarios");
}
