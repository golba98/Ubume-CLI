//! The reference's colocated tests for the composer's editing model, ported case by case:
//! `inputBuffer.test.ts`, `pastedContent.test.ts`, `slashCommands.test.ts`,
//! `composerEditing.test.ts`, `composerKeymap.test.ts`, `historySearch.test.ts`,
//! `pasteAssembler.test.ts` and `useStdinRawModeLease.test.tsx`.

use indexmap::IndexMap;
use std::time::Instant;

use ubume_core::provider_runtime::types::{ImageMediaType, ProviderImageAttachment};
use ubume_text::{BreakType, js, split_at_column, width};
use ubume_ui::chrome::composer::composer_editing::{
    DraftState, KilledDraft, SubmitContext, SubmitResolution, complete_slash_command,
    delete_draft_backward, delete_draft_forward, insert_file_token, kill_draft_text,
    move_draft_left, move_draft_right, resolve_submit,
};
use ubume_ui::chrome::composer::composer_keymap::{
    ComposerAction, ComposerKeyContext, DeleteIntent, Key, PASTE_CHUNK_CANDIDATE_MIN,
    PASTE_CHUNK_SETTLE_MS, composer_keymap,
};
use ubume_ui::chrome::composer::history_search::{
    HistorySearchState, HistorySearchStep, step_history_search,
};
use ubume_ui::chrome::composer::paste_assembler::{PasteAssembler, PasteOutput};
use ubume_ui::input::input_buffer::{
    COMPOSER_ROW_CHROME, CursorLocation, InputEdit, InputRowWindow, InputViewport,
    InputViewportParams, clamp_scroll_to_cursor, create_input_row_window, create_input_viewport,
    delete_input_backward, delete_input_forward, get_composer_row_layout, insert_input_text,
    locate_cursor, move_cursor_left, move_cursor_right, normalize_input_text, strip_mouse_escapes,
    wrap_input_rows,
};
use ubume_ui::input::pasted_content::{
    AtomicTokenIds, DeleteDirection, HorizontalDirection, PastedContentRegistry,
    assert_attached_content, create_pasted_content_label, delete_adjacent_pasted_content,
    expand_pasted_content, is_large_paste, move_across_pasted_content,
};
use ubume_ui::input::slash_commands::{SLASH_COMMANDS, get_slash_command_suggestions};
use ubume_ui::input::use_stdin_raw_mode_lease::{
    RawModeEffect, RawModeRefCount, StdinRawModeLease,
};

fn ids() -> AtomicTokenIds {
    AtomicTokenIds::new(1_765_000_000_000.0)
}

fn edit(value: &str, cursor_offset: usize) -> InputEdit {
    InputEdit {
        value: value.to_string(),
        cursor_offset,
    }
}

fn draft(value: &str, cursor: usize) -> DraftState {
    DraftState {
        value: value.to_string(),
        cursor,
    }
}

fn window(before: &str, current: &str, after: &str, cursor_column: usize) -> InputRowWindow {
    InputRowWindow {
        before: before.to_string(),
        current: current.to_string(),
        after: after.to_string(),
        cursor_column,
    }
}

fn viewport(text: &str, cursor: usize, width: usize, rows: usize) -> InputViewport {
    create_input_viewport(InputViewportParams {
        text,
        cursor_offset: cursor,
        width,
        max_visible_rows: rows,
        scroll_row: None,
    })
}

fn texts(viewport_rows: &[ubume_text::WrappedRow]) -> Vec<&str> {
    viewport_rows.iter().map(|row| row.text.as_str()).collect()
}

fn image(name: &str) -> ProviderImageAttachment {
    ProviderImageAttachment {
        path: "/tmp/a.png".to_string(),
        media_type: ImageMediaType::Png,
        name: name.to_string(),
        bytes: 1,
    }
}

// ─── inputBuffer.test.ts ─────────────────────────────────────────────────────────────────

#[test]
fn normalizes_windows_line_endings_for_the_composer_buffer() {
    assert_eq!(normalize_input_text("a\r\nb\rc"), "a\nb\nc");
}

#[test]
fn wraps_multiline_input_into_stable_viewport_rows() {
    let rows = wrap_input_rows("alpha\nbeta gamma", 5);
    assert_eq!(texts(&rows), ["alpha", "beta", "gamma"]);
    assert_eq!(
        rows.iter().map(|row| row.break_type).collect::<Vec<_>>(),
        [BreakType::Hard, BreakType::Soft, BreakType::End]
    );
}

#[test]
fn keeps_the_cursor_visible_by_scrolling_the_composer_viewport() {
    assert_eq!(clamp_scroll_to_cursor(0, 7, 4, None), 4);
}

#[test]
fn keeps_cursor_mapping_stable_at_hard_newlines_and_soft_wrap_boundaries() {
    let multiline = wrap_input_rows("alpha\nbeta", 20);
    assert_eq!(
        locate_cursor(&multiline, 5),
        CursorLocation { row: 0, column: 5 }
    );
    assert_eq!(
        locate_cursor(&multiline, 6),
        CursorLocation { row: 1, column: 0 }
    );
    let wrapped = wrap_input_rows("alpha beta", 5);
    assert_eq!(
        locate_cursor(&wrapped, 5),
        CursorLocation { row: 0, column: 5 }
    );
    assert_eq!(
        locate_cursor(&wrapped, 6),
        CursorLocation { row: 1, column: 0 }
    );
}

#[test]
fn keeps_words_intact_and_maps_skipped_wrap_whitespace_to_the_continuation_row() {
    let rows = wrap_input_rows("say was", 6);
    assert_eq!(texts(&rows), ["say", "was"]);
    assert_eq!(
        locate_cursor(&rows, 4),
        CursorLocation { row: 1, column: 0 }
    );
    assert_eq!(
        locate_cursor(&rows, 7),
        CursorLocation { row: 1, column: 3 }
    );
}

#[test]
fn uses_code_point_safe_cursor_movement_and_deletion() {
    let text = "A😀B";
    assert_eq!(move_cursor_right(text, 0), 1);
    assert_eq!(move_cursor_right(text, 1), 3);
    assert_eq!(move_cursor_left(text, 3), 1);
    assert_eq!(insert_input_text("A", 1, "\nB"), edit("A\nB", 3));
    assert_eq!(delete_input_backward(text, 3), edit("AB", 1));
    assert_eq!(delete_input_forward(text, 1), edit("AB", 1));
}

#[test]
fn creates_a_bounded_input_viewport_for_large_pasted_content() {
    let text = (1..=12)
        .map(|index| format!("line-{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let view = viewport(&text, js::utf16_len(&text), 20, 4);
    assert_eq!(view.visible_rows.len(), 4);
    assert_eq!(view.visible_rows[0].text, "line-9");
    assert_eq!(view.visible_rows[3].text, "line-12");
}

#[test]
fn reclamps_scroll_state_when_resize_reduces_the_wrapped_row_count() {
    let text = "alpha beta gamma delta epsilon";
    let narrow = viewport(text, text.len(), 5, 2);
    let wide = create_input_viewport(InputViewportParams {
        text,
        cursor_offset: text.len(),
        width: 40,
        max_visible_rows: 2,
        scroll_row: Some(narrow.scroll_row),
    });
    assert!(narrow.scroll_row > 0);
    assert_eq!(wide.scroll_row, 0);
    assert_eq!(texts(&wide.visible_rows), [text]);
}

#[test]
fn strips_leaked_sgr_mouse_escape_sequence_fragments_from_input() {
    assert_eq!(normalize_input_text("[<0;26;24M[<0;26;24m"), "");
    assert_eq!(normalize_input_text("text[<0;26;24Mmore"), "textmore");
}

#[test]
fn strip_mouse_escapes_removes_complete_sgr_sequences() {
    assert_eq!(strip_mouse_escapes("\x1b[<0;83;19M"), "");
    assert_eq!(strip_mouse_escapes("\x1b[<64;83;19M"), "");
    assert_eq!(strip_mouse_escapes("\x1b[<64;83;19m"), "");
}

#[test]
fn strip_mouse_escapes_removes_leaked_sgr_fragments() {
    assert_eq!(strip_mouse_escapes("[<0;83;19M"), "");
}

#[test]
fn strip_mouse_escapes_strips_mouse_sequences_embedded_in_surrounding_text() {
    assert_eq!(strip_mouse_escapes("hello\x1b[<0;83;19M"), "hello");
    assert_eq!(strip_mouse_escapes("\x1b[<0;83;19Mhello"), "hello");
    assert_eq!(strip_mouse_escapes("hello[<64;83;19Mworld"), "helloworld");
}

#[test]
fn strip_mouse_escapes_preserves_normal_text() {
    for text in ["hello world", "git status", "", "I", "yes"] {
        assert_eq!(strip_mouse_escapes(text), text);
    }
}

#[test]
fn robustness_rapid_sequential_typing_and_deletion() {
    let mut state = edit("", 0);
    for char in ["h", "e", "l", "l", "o"] {
        state = insert_input_text(&state.value, state.cursor_offset, char);
    }
    assert_eq!(state, edit("hello", 5));
    state = delete_input_backward(&state.value, state.cursor_offset);
    state = delete_input_backward(&state.value, state.cursor_offset);
    assert_eq!(state, edit("hel", 3));
    state.cursor_offset = 2;
    state = insert_input_text(&state.value, state.cursor_offset, "p");
    assert_eq!(state, edit("hepl", 3));
    state = delete_input_forward(&state.value, state.cursor_offset);
    assert_eq!(state, edit("hep", 3));
}

#[test]
fn cursor_highlight_tracks_the_real_character_when_moving_right_past_an_image_token() {
    let token = ids().create_image_attachment_token(&image("clipboard-image.png"));
    let value = format!("look at {token} please");
    let mut cursor = "look at ".len();
    let mut highlighted = Vec::new();
    while cursor < js::utf16_len(&value) {
        cursor = move_across_pasted_content(&value, cursor, HorizontalDirection::Right)
            .unwrap_or_else(|| move_cursor_right(&value, cursor));
        let view = viewport(&value, cursor, 80, 5);
        let row = &view.visible_rows[view.cursor_row - view.scroll_row];
        let current = split_at_column(&row.text, view.cursor_column)
            .current
            .to_string();
        assert_eq!(
            current,
            js::slice(&value, cursor as i64, cursor as i64 + 1),
            "cursor {cursor}"
        );
        highlighted.push(current);
    }
    assert_eq!(highlighted, [" ", "p", "l", "e", "a", "s", "e", ""]);
}

#[test]
fn composer_geometry_accounts_for_the_border_padding_and_measured_prompt() {
    let chrome = COMPOSER_ROW_CHROME;
    for total in [20, 80, 115, 120, 240] {
        let row = get_composer_row_layout(total);
        assert_eq!(
            row.editor_width
                + row.prompt_width
                + chrome.padding_left
                + chrome.padding_right
                + chrome.border_left
                + chrome.border_right,
            total
        );
        assert_eq!(row.prompt_width, width(chrome.prompt));
    }
    assert_eq!(get_composer_row_layout(115).editor_width, 109);
    assert_eq!(get_composer_row_layout(5).editor_width, 0);
}

#[test]
fn row_windows_reserve_the_cursor_at_full_width_boundaries_without_losing_its_character() {
    assert_eq!(
        create_input_row_window("", 4, Some(0.0)),
        window("", " ", "", 0)
    );
    assert_eq!(
        create_input_row_window("abcd", 4, Some(4.0)),
        window("bcd", " ", "", 3)
    );
    assert_eq!(
        create_input_row_window("abcdefgh", 4, Some(0.0)),
        window("", "a", "bcd", 0)
    );
    assert_eq!(
        create_input_row_window("abcdefgh", 4, Some(4.0)),
        window("bcd", "e", "", 3)
    );
    assert_eq!(
        create_input_row_window("abcdefgh", 4, Some(8.0)),
        window("fgh", " ", "", 3)
    );
    assert_eq!(create_input_row_window("abcdefgh", 4, None).before, "abcd");
}

#[test]
fn pasted_content_and_following_input_share_the_bounded_viewport_at_every_cursor_position() {
    let token = ids().create_atomic_content_token("[Pasted Content 22,703 chars]");
    let token_length = js::utf16_len(&token);
    for total in [20, 40, 80, 115, 120] {
        let editor_width = get_composer_row_layout(total).editor_width;
        let values = [
            String::new(),
            "hello".to_string(),
            format!("{token} short"),
            format!("{token} {}", "abcdefghij".repeat(20)),
        ];
        for value in &values {
            let length = js::utf16_len(value);
            for cursor in [0, token_length, length / 2, length] {
                let view = viewport(value, cursor.min(length), editor_width, 5);
                for (index, row) in view.visible_rows.iter().enumerate() {
                    let active = index == view.cursor_row - view.scroll_row;
                    let cursor_column = active.then_some(view.cursor_column as f64);
                    let window = create_input_row_window(&row.text, editor_width, cursor_column);
                    let drawn = format!("{}{}{}", window.before, window.current, window.after);
                    assert!(width(&drawn) <= editor_width);
                    if active {
                        assert!(width(&window.current) > 0);
                        assert!(window.cursor_column + width(&window.current) <= editor_width);
                        let split = split_at_column(&row.text, view.cursor_column).current;
                        let expected = if split.is_empty() { " " } else { split };
                        assert_eq!(window.current, expected);
                    }
                }
            }
        }
    }
}

#[test]
fn deleting_a_pasted_token_immediately_restores_room_for_editable_text() {
    let token = ids().create_atomic_content_token("[Pasted Content 22,703 chars]");
    let value = format!("{token} hello");
    let editor_width = get_composer_row_layout(40).editor_width;
    let initial = viewport(&value, js::utf16_len(&value), editor_width, 5);
    let deleted =
        delete_adjacent_pasted_content(&value, js::utf16_len(&token), DeleteDirection::Backward)
            .expect("the token is deleted");
    let next = viewport(
        &deleted.value,
        js::utf16_len(&deleted.value),
        editor_width,
        5,
    );
    assert!(initial.rows.len() > next.rows.len());
    assert_eq!(next.rows[0].text, " hello");
    assert_eq!(
        create_input_row_window(
            &next.rows[0].text,
            editor_width,
            Some(next.cursor_column as f64)
        )
        .before,
        " hello"
    );
}

#[test]
fn row_windows_handle_display_cells_and_indivisible_graphemes() {
    for text in [
        "字字字",
        "e\u{301}e\u{301}e\u{301}",
        "👩‍💻👩‍💻👩‍💻",
        "😀abc",
        "\u{2063}\u{FE01}\u{2063}abc",
    ] {
        for window_width in [1, 2, 3, 4, 8] {
            let full = width(text) as f64;
            for cursor in [0.0, full / 2.0, full] {
                let window = create_input_row_window(text, window_width, Some(cursor));
                let drawn = format!("{}{}{}", window.before, window.current, window.after);
                assert!(width(&drawn) <= window_width);
                assert!(window.cursor_column + width(&window.current) <= window_width);
                assert!(width(&window.current) > 0);
            }
        }
    }
    assert_eq!(
        create_input_row_window("字", 1, Some(0.0)),
        window("", " ", "", 0)
    );
    assert_eq!(
        create_input_row_window("e\u{301}x", 2, Some(0.0)).current,
        "e\u{301}"
    );
    assert_eq!(create_input_row_window("👩‍💻x", 3, Some(0.0)).current, "👩‍💻");
}

#[test]
fn resize_reclamps_rendered_cursor_windows_and_vertical_scrolling_together() {
    let value = format!(
        "{} {}",
        ids().create_atomic_content_token("[Pasted Content 22,703 chars]"),
        "abcdefghij".repeat(20)
    );
    let mut scroll_row = 0;
    for total in [120, 20, 80, 40, 240] {
        let editor_width = get_composer_row_layout(total).editor_width;
        let view = create_input_viewport(InputViewportParams {
            text: &value,
            cursor_offset: js::utf16_len(&value),
            width: editor_width,
            max_visible_rows: 5,
            scroll_row: Some(scroll_row),
        });
        scroll_row = view.scroll_row;
        let row = &view.visible_rows[view.cursor_row - scroll_row];
        let window =
            create_input_row_window(&row.text, editor_width, Some(view.cursor_column as f64));
        assert_eq!(window.current, " ");
        assert!(window.cursor_column < editor_width);
        let drawn = format!("{}{}{}", window.before, window.current, window.after);
        assert!(width(&drawn) <= editor_width);
    }
    assert_eq!(scroll_row, 0);
}

// ─── pastedContent.test.ts ───────────────────────────────────────────────────────────────

#[test]
fn large_paste_labels_use_unicode_character_counts_and_the_1000_character_threshold() {
    assert!(!is_large_paste(&"x".repeat(999)));
    assert!(is_large_paste(&"😀".repeat(1_000)));
    assert_eq!(
        create_pasted_content_label(&"😀".repeat(1_000)),
        "[Pasted Content 1,000 chars]"
    );
}

#[test]
fn pasted_labels_expand_to_raw_provider_content_in_occurrence_order() {
    let mut ids = ids();
    let first = ids.create_pasted_content_token(&"x".repeat(1_000));
    let second = ids.create_pasted_content_token(&"y".repeat(1_000));
    let registry: PastedContentRegistry = IndexMap::from([
        (first.clone(), vec!["first raw paste".to_string()]),
        (second.clone(), vec!["second raw paste".to_string()]),
    ]);
    assert_ne!(first, second);
    assert_eq!(
        expand_pasted_content(&format!("before {first} between {second} after"), &registry),
        "before first raw paste between second raw paste after"
    );
}

#[test]
fn cursor_movement_and_deletion_treat_a_pasted_label_as_an_atomic_span() {
    let label = "[Pasted Content 1,000 chars]";
    let value = format!("a{label}b");
    assert_eq!(
        move_across_pasted_content(&value, 5, HorizontalDirection::Right),
        Some(1 + label.len())
    );
    assert_eq!(
        move_across_pasted_content(&value, 5, HorizontalDirection::Left),
        Some(1)
    );
    assert_eq!(
        delete_adjacent_pasted_content(&value, 1 + label.len(), DeleteDirection::Backward),
        Some(edit("ab", 1))
    );
    assert_eq!(
        delete_adjacent_pasted_content(&value, 1, DeleteDirection::Forward),
        Some(edit("ab", 1))
    );
}

#[test]
fn cursor_movement_and_deletion_treat_image_attachment_chips_atomically() {
    let token = "[Image: clipboard-image.png]\u{2063}\u{FE01}\u{2063}";
    let value = format!("before {token} after");
    let token_start = "before ".len();
    let token_end = token_start + js::utf16_len(token);
    assert_eq!(
        move_across_pasted_content(&value, token_start + 3, HorizontalDirection::Left),
        Some(token_start)
    );
    assert_eq!(
        move_across_pasted_content(&value, token_start + 3, HorizontalDirection::Right),
        Some(token_end)
    );
    assert_eq!(
        delete_adjacent_pasted_content(&value, token_end, DeleteDirection::Backward),
        Some(edit("before  after", token_start))
    );
}

#[test]
fn unresolved_attachments_are_rejected_before_expansion_while_attached_literal_labels_remain_valid()
{
    let token = ids().create_atomic_content_token("[File: example.ts]");
    let none: IndexMap<String, ()> = IndexMap::new();
    let error = assert_attached_content(&token, &IndexMap::new(), &none, &none)
        .expect_err("the file is unresolved");
    assert!(error.contains("unresolved"));
    let files = IndexMap::from([(token.clone(), "[File: literal]".to_string())]);
    assert_eq!(
        assert_attached_content(&token, &IndexMap::new(), &none, &files),
        Ok(())
    );
    let error = assert_attached_content("[Image: missing.png]", &IndexMap::new(), &none, &none)
        .expect_err("the image is unresolved");
    assert!(error.contains("image attachment"));
}

#[test]
fn large_pastes_expand_byte_for_byte_at_every_size_with_unicode_and_line_breaks_intact() {
    let unit = "line \u{e9}\u{301} \u{10eeee}\u{305}\u{30d} 👩🏽‍💻\r\n\tindented — 日本\n";
    let unit_chars: Vec<char> = unit.chars().collect();
    let mut ids = ids();
    for size in [1_000_usize, 10_000, 22_704, 50_000, 100_000] {
        let content: String = unit_chars.iter().cycle().take(size).collect();
        assert_eq!(content.chars().count(), size);
        assert!(is_large_paste(&content));
        let token = ids.create_pasted_content_token(&content);
        let label = format!(
            "[Pasted Content {} chars]",
            js::to_locale_string_en_us(size as f64)
        );
        assert!(token.starts_with(&label));
        let registry: PastedContentRegistry =
            IndexMap::from([(token.clone(), vec![content.clone()])]);
        let started = Instant::now();
        let expanded = expand_pasted_content(&format!("before {token} after"), &registry);
        let elapsed = started.elapsed();
        assert_eq!(
            expanded.as_bytes(),
            format!("before {content} after").as_bytes(),
            "paste of {size} chars changed"
        );
        // Expansion is a single pass; a generous bound catches accidental quadratic work.
        assert!(
            elapsed.as_millis() < 250,
            "expanding {size} chars took {elapsed:?}"
        );
    }
}

#[test]
fn two_identical_large_pastes_keep_separate_payloads() {
    let mut ids = ids();
    let first = "a".repeat(22_704);
    let second = "b".repeat(22_704);
    let first_token = ids.create_pasted_content_token(&first);
    let second_token = ids.create_pasted_content_token(&second);
    assert_ne!(first_token, second_token);
    let registry: PastedContentRegistry = IndexMap::from([
        (first_token.clone(), vec![first.clone()]),
        (second_token.clone(), vec![second.clone()]),
    ]);
    assert_eq!(
        expand_pasted_content(&format!("{second_token}|{first_token}"), &registry),
        format!("{second}|{first}")
    );
}

// ─── slashCommands.test.ts ───────────────────────────────────────────────────────────────

fn suggested(prefix: &str) -> Vec<&'static str> {
    get_slash_command_suggestions(prefix)
        .iter()
        .map(|command| command.cmd)
        .collect()
}

#[test]
fn usage_is_in_the_slash_command_menu() {
    assert!(SLASH_COMMANDS.iter().any(|command| command.cmd == "/usage"));
    assert_eq!(suggested("/us"), ["/usage"]);
}

#[test]
fn preferences_is_suggested_from_the_slash_command_menu() {
    assert!(
        SLASH_COMMANDS
            .iter()
            .any(|command| command.cmd == "/preferences")
    );
    assert_eq!(suggested("/pref"), ["/preferences"]);
}

// ─── composerEditing.test.ts ─────────────────────────────────────────────────────────────

#[test]
fn cursor_moves_and_deletes_treat_a_pasted_content_token_as_one_unit() {
    let token = ids().create_atomic_content_token("[Pasted Content 3,000 chars]");
    let value = format!("a{token}b");
    let after_token = 1 + js::utf16_len(&token);
    assert_eq!(move_draft_left(&value, after_token), 1);
    assert_eq!(move_draft_right(&value, 1), after_token);
    assert_eq!(
        move_draft_left(&value, 1),
        0,
        "plain characters still move one step"
    );
    assert_eq!(
        delete_draft_backward(&draft(&value, after_token)),
        draft("ab", 1)
    );
    assert_eq!(
        delete_draft_forward(&draft(&value, 1), None),
        draft("ab", 1)
    );
}

#[test]
fn a_raw_backspace_byte_reported_as_delete_removes_the_previous_character() {
    assert_eq!(
        delete_draft_forward(&draft("abc", 2), Some(DeleteIntent::Backspace)),
        draft("ac", 1)
    );
    assert_eq!(
        delete_draft_forward(&draft("abc", 2), Some(DeleteIntent::Delete)),
        draft("ab", 2)
    );
}

#[test]
fn readline_kills_return_the_removed_text_for_yank() {
    let state = draft("one two three", 8);
    let killed = |value: &str, cursor: usize, killed: &str| KilledDraft {
        value: value.to_string(),
        cursor,
        killed: killed.to_string(),
    };
    assert_eq!(kill_draft_text(&state, "w"), killed("one three", 4, "two "));
    assert_eq!(kill_draft_text(&state, "u"), killed("three", 0, "one two "));
    assert_eq!(kill_draft_text(&state, "k"), killed("one two ", 8, "three"));
}

#[test]
fn accepting_a_file_replaces_the_query_with_the_token_and_a_space() {
    let token = ids().create_atomic_content_token("[File: src/a.ts]");
    assert_eq!(
        insert_file_token(&draft("see @sr now", 7), "sr", &token),
        draft(&format!("see {token}  now"), 4 + js::utf16_len(&token) + 1)
    );
    assert_eq!(complete_slash_command("/model"), draft("/model ", 7));
}

/// DIVERGENCES.md: the composer always passes the text typed after `@`, so the query never
/// reaches back past the start of the draft. If it did, the reference would count the
/// negative start from the end of the text; here the token goes at the start.
#[test]
fn a_file_query_longer_than_the_text_before_the_cursor_inserts_at_the_start() {
    let token = ids().create_atomic_content_token("[File: src/a.ts]");
    assert_eq!(
        insert_file_token(&draft("abcdefgh", 1), "xyz", &token),
        draft(&format!("{token} bcdefgh"), js::utf16_len(&token) + 1)
    );
}

fn submit(
    value: &str,
    cursor: usize,
    show_suggestions: bool,
    suggestions: &[&'static ubume_ui::input::slash_commands::SlashCommand],
) -> SubmitResolution {
    resolve_submit(SubmitContext {
        draft: &draft(value, cursor),
        show_suggestions,
        suggestions,
        selected_index: 0,
    })
}

#[test]
fn enter_continues_a_line_after_a_trailing_backslash() {
    assert_eq!(
        submit("first\\rest", 6, false, &[]),
        SubmitResolution::ContinueLine(draft("first\nrest", 6))
    );
}

#[test]
fn enter_completes_a_partial_slash_command_but_submits_an_exact_one() {
    let partial = get_slash_command_suggestions("/mo");
    assert!(!partial.is_empty());
    match submit("/mo", 3, true, &partial) {
        SubmitResolution::CompleteCommand(next) => {
            assert_eq!(next.value, format!("{} ", partial[0].cmd));
        }
        other => panic!("expected a completed command, got {other:?}"),
    }
    let exact = partial[0].cmd;
    assert_eq!(
        submit(
            exact,
            exact.len(),
            true,
            &get_slash_command_suggestions(exact)
        ),
        SubmitResolution::Submit
    );
}

#[test]
fn an_alias_counts_as_an_exact_command() {
    let with_alias = get_slash_command_suggestions("/")
        .into_iter()
        .find(|command| !command.aliases.is_empty())
        .expect("a suggested command has an alias");
    let alias = with_alias.aliases[0];
    assert_eq!(
        submit(
            alias,
            alias.len(),
            true,
            &get_slash_command_suggestions(alias)
        ),
        SubmitResolution::Submit
    );
}

#[test]
fn enter_on_a_blank_draft_does_nothing() {
    assert_eq!(submit("   ", 3, false, &[]), SubmitResolution::Ignore);
}

// ─── composerKeymap.test.ts ──────────────────────────────────────────────────────────────

fn ctrl() -> Key {
    Key {
        ctrl: true,
        ..Key::default()
    }
}

fn idle(input: &str, key: Key) -> ComposerAction {
    composer_keymap(input, &key, &ComposerKeyContext::default())
}

#[test]
fn ctrl_o_opens_the_model_picker() {
    assert_eq!(idle("o", ctrl()), ComposerAction::ModelPicker);
}

#[test]
fn ctrl_o_never_opens_the_transcript() {
    assert_ne!(idle("o", ctrl()), ComposerAction::Transcript);
}

#[test]
fn alt_p_remains_a_model_picker_alias() {
    let meta = Key {
        meta: true,
        ..Key::default()
    };
    assert_eq!(idle("p", meta), ComposerAction::ModelPicker);
}

#[test]
fn ctrl_t_opens_the_transcript() {
    assert_eq!(idle("t", ctrl()), ComposerAction::Transcript);
}

#[test]
fn plain_o_and_t_are_still_typed_as_text() {
    assert_eq!(idle("o", Key::default()), ComposerAction::Text);
    assert_eq!(idle("t", Key::default()), ComposerAction::Text);
}

// ─── historySearch.test.ts ───────────────────────────────────────────────────────────────

const HISTORY: [&str; 4] = ["git status", "npm test", "git log --oneline", "ship it 🚀"];

fn search(query: &str, offset: usize) -> HistorySearchState {
    HistorySearchState {
        query: query.to_string(),
        offset,
    }
}

fn update(query: &str, offset: usize, found: Option<&str>) -> HistorySearchStep {
    HistorySearchStep::Update {
        state: search(query, offset),
        found: found.map(str::to_string),
    }
}

#[test]
fn typing_extends_the_query_and_previews_the_first_match() {
    assert_eq!(
        step_history_search(&search("gi", 3), "t", &Key::default(), &HISTORY),
        update("git", 0, Some("git status"))
    );
}

#[test]
fn ctrl_r_steps_to_the_next_match_for_the_same_query() {
    assert_eq!(
        step_history_search(&search("git", 0), "r", &ctrl(), &HISTORY),
        update("git", 1, Some("git log --oneline"))
    );
    assert_eq!(
        step_history_search(&search("git", 1), "r", &ctrl(), &HISTORY),
        update("git", 2, None)
    );
}

#[test]
fn backspace_removes_a_whole_code_point() {
    let backspace = Key {
        backspace: true,
        ..Key::default()
    };
    assert_eq!(
        step_history_search(&search("🚀🚀", 0), "", &backspace, &HISTORY),
        update("🚀", 0, Some("ship it 🚀"))
    );
}

#[test]
fn esc_cancels_enter_accepts_other_chords_are_ignored() {
    let state = search("npm", 0);
    let escape = Key {
        escape: true,
        ..Key::default()
    };
    let enter = Key {
        return_key: true,
        ..Key::default()
    };
    let meta = Key {
        meta: true,
        ..Key::default()
    };
    assert_eq!(
        step_history_search(&state, "", &escape, &HISTORY),
        HistorySearchStep::Cancel
    );
    assert_eq!(
        step_history_search(&state, "", &enter, &HISTORY),
        HistorySearchStep::Accept
    );
    assert_eq!(
        step_history_search(&state, "x", &ctrl(), &HISTORY),
        HistorySearchStep::Ignore
    );
    assert_eq!(
        step_history_search(&state, "x", &meta, &HISTORY),
        HistorySearchStep::Ignore
    );
}

// ─── pasteAssembler.test.ts ──────────────────────────────────────────────────────────────

fn text(value: &str) -> PasteOutput {
    PasteOutput::Text(value.to_string())
}

fn paste(value: &str) -> PasteOutput {
    PasteOutput::Paste(value.to_string())
}

#[test]
fn short_typed_chunks_are_inserted_immediately_as_text() {
    let mut assembler = PasteAssembler::new();
    assert_eq!(assembler.feed("hi", 0.0), [text("hi")]);
    assert_eq!(assembler.deadline(), None);
}

#[test]
fn a_bracketed_paste_split_across_chunks_is_emitted_once() {
    let mut assembler = PasteAssembler::new();
    let mut events = assembler.feed("before \u{1b}[200~part one ", 0.0);
    events.extend(assembler.feed("part two\r\n", 0.0));
    assert_eq!(events, [text("before ")]);
    events.extend(assembler.feed("end\u{1b}[201~ after", 0.0));
    assert_eq!(
        events,
        [
            text("before "),
            paste("part one part two\nend"),
            text(" after")
        ]
    );
}

#[test]
fn bracket_markers_without_esc_still_work() {
    let mut assembler = PasteAssembler::new();
    assert_eq!(assembler.feed("[200~x[201~", 0.0), [paste("x")]);
}

#[test]
fn an_unbracketed_burst_is_coalesced_until_the_settle_timer_fires() {
    let mut assembler = PasteAssembler::new();
    let big = "y".repeat(PASTE_CHUNK_CANDIDATE_MIN);
    assert_eq!(
        assembler.feed(&big, 100.0),
        [],
        "large chunk waits for more"
    );
    assert_eq!(assembler.deadline(), Some(100.0 + PASTE_CHUNK_SETTLE_MS));
    assert_eq!(
        assembler.feed("tail", 105.0),
        [],
        "small chunk joins a burst in progress"
    );
    assert_eq!(
        assembler.poll(116.0),
        [],
        "the timer restarted with the new chunk"
    );
    assert_eq!(assembler.poll(117.0), [paste(&format!("{big}tail"))]);
    assert_eq!(
        assembler.feed("ok", 200.0),
        [text("ok")],
        "typing resumes normally after the burst"
    );
}

#[test]
fn a_chunk_after_the_settle_time_flushes_the_burst_first() {
    let mut assembler = PasteAssembler::new();
    let big = "y".repeat(PASTE_CHUNK_CANDIDATE_MIN);
    assert_eq!(assembler.feed(&big, 0.0), []);
    assert_eq!(assembler.feed("ok", 50.0), [paste(&big), text("ok")]);
}

#[test]
fn dispose_cancels_a_pending_burst_without_emitting_it() {
    let mut assembler = PasteAssembler::new();
    assert_eq!(
        assembler.feed(&"z".repeat(PASTE_CHUNK_CANDIDATE_MIN + 1), 0.0),
        []
    );
    assembler.dispose();
    assert_eq!(assembler.deadline(), None);
    assert_eq!(assembler.poll(1_000.0), []);
    assert_eq!(assembler.fire(), []);
}

// ─── useStdinRawModeLease.test.tsx ───────────────────────────────────────────────────────

/// Counts reader detachments while a consumer is swapped out and back in twice in one
/// update, as the composer moving between shells on overlay exit does.
fn swap_scenario(lease: bool) -> (usize, usize) {
    let mut counter = RawModeRefCount::new(true);
    let mut effects = Vec::new();
    let held = lease.then(|| {
        let (held, acquired) = StdinRawModeLease::acquire(&mut counter);
        effects.extend(acquired);
        held
    });
    effects.extend(counter.set_raw_mode(true).expect("raw mode is supported"));
    effects.extend(counter.settle());
    effects.clear();

    for _ in 0..2 {
        effects.extend(counter.set_raw_mode(false).expect("raw mode is supported"));
        effects.extend(counter.set_raw_mode(true).expect("raw mode is supported"));
    }
    effects.extend(counter.settle());
    let detached = effects
        .iter()
        .filter(|effect| **effect == RawModeEffect::DetachReader)
        .count();
    let disabled = effects
        .iter()
        .filter(|effect| **effect == RawModeEffect::DisableRawMode)
        .count();
    assert!(counter.count() > 0, "the consumer still holds a reference");
    if let Some(held) = held {
        assert!(held.is_held());
    }
    (detached, disabled)
}

#[test]
fn raw_mode_lease_keeps_the_reader_attached_across_composer_shell_swaps() {
    assert_eq!(
        swap_scenario(true),
        (0, 0),
        "the reader must never detach while the app runs"
    );
}

#[test]
fn without_the_lease_a_shell_swap_plus_key_bump_detaches_the_reader() {
    let (detached, disabled) = swap_scenario(false);
    assert!(detached >= 2, "expected >= 2 detachments, got {detached}");
    assert_eq!(disabled, 0, "raw mode itself survives a same-update swap");
}

#[test]
fn raw_mode_lease_is_a_no_op_when_raw_mode_is_unsupported() {
    let mut counter = RawModeRefCount::new(false);
    let (lease, effects) = StdinRawModeLease::acquire(&mut counter);
    assert!(effects.is_empty());
    assert!(!lease.is_held());
    assert!(lease.release(&mut counter).is_empty());
    assert_eq!(counter.count(), 0);
    assert!(counter.set_raw_mode(true).is_err());
}

#[test]
fn releasing_the_lease_restores_cooked_mode_after_the_update() {
    let mut counter = RawModeRefCount::new(true);
    let (lease, effects) = StdinRawModeLease::acquire(&mut counter);
    assert_eq!(
        effects,
        [RawModeEffect::EnableRawMode, RawModeEffect::AttachReader]
    );
    assert_eq!(lease.release(&mut counter), [RawModeEffect::DetachReader]);
    assert_eq!(counter.settle(), [RawModeEffect::DisableRawMode]);
    assert_eq!(counter.settle(), []);
}
