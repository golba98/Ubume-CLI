//! Port of `src/app/input/useComposerEditing.ts`: composer editing actions. Text changes,
//! pasted-content registration, clipboard images and prompt-history navigation.
//!
//! The reference reads the draft and the busy flag through refs that follow each render, so a
//! handler sees the draft as last drawn: here that is [`DrawnSession`](crate::app::state::session_cell::DrawnSession).

use std::sync::Arc;

use ubume_core::Platform;
use ubume_core::session::app_session::SessionAction;
use ubume_core::shared::clipboard::{ReadClipboardImageOptions, read_clipboard_image};
use ubume_core::workspace::app_data::resolve_ubume_attachment_dir;
use ubume_core::workspace::attachments::save_clipboard_image;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_input;

use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;
use ubume_core::provider_runtime::types::{ImageMediaType, ProviderImageAttachment};

/// Reads the clipboard through `run` instead of the machine's tools: how tests give the
/// application an image without touching the real clipboard.
pub type ClipboardBridge =
    Arc<dyn Fn(&str, &[String]) -> Result<Vec<u8>, String> + Send + Sync + 'static>;

/// Changes the draft. The cursor is a UTF-16 offset.
pub fn handle_change_input(app: &mut App, _cx: &mut Cx<App>, value: String, cursor: usize) {
    let safe = sanitize_terminal_input(&value);
    let length = js::utf16_len(&safe);
    app.dispatch(SessionAction::SetInput {
        cursor: Some(cursor.min(length) as i64),
        value: safe,
    });
}

/// Remembers the text behind a paste's label. A label pasted twice keeps both texts, in the
/// order they were pasted.
pub fn handle_register_paste(app: &mut App, _cx: &mut Cx<App>, label: String, content: String) {
    app.state
        .pasted_contents
        .entry(label)
        .or_default()
        .push(content);
}

/// Where an image's chip goes: the draft and cursor with the chip inserted at the cursor, and
/// a space before it unless the text before the cursor ends in whitespace (or there is none).
/// With `replace_command` the draft is empty: the chip replaces the command that asked for it.
pub fn insert_image_token(
    value: &str,
    cursor: usize,
    token: &str,
    replace_command: bool,
) -> (String, usize) {
    let (value, cursor) = if replace_command {
        ("", 0)
    } else {
        (value, cursor)
    };
    let before = js::slice(value, 0, cursor as i64);
    let ends_in_space = before.chars().next_back().is_some_and(js::is_whitespace);
    let separator = if !value.is_empty() && cursor > 0 && !ends_in_space {
        " "
    } else {
        ""
    };
    let inserted = format!("{separator}{token}");
    let next = format!(
        "{before}{inserted}{}",
        js::slice(value, cursor as i64, js::utf16_len(value) as i64)
    );
    (next, cursor + js::utf16_len(&inserted))
}

/// Saves the clipboard image into the attachments folder and inserts its chip at the cursor
/// (or replaces the composer text for `/paste-image`). Nothing happens while a run is going.
/// A failure is reported in the transcript.
pub fn handle_paste_image(app: &mut App, cx: &mut Cx<App>, replace_command: bool) {
    if app.busy() {
        return;
    }
    let host = Arc::clone(&app.services.host);
    let workspace = app.services.workspace_root.clone();
    let configured = app.derived.runtime().policy.attachment_dir.clone();
    let bridge = app.screen.composer.clipboard_bridge.clone();
    cx.spawn(
        "clipboard-image",
        move || -> Result<(String, usize, String), String> {
            let run = |file: &str, args: &[String]| match &bridge {
                Some(bridge) => bridge(file, args),
                None => ubume_core::shared::clipboard::run_buffer(file, args, &host),
            };
            let image = read_clipboard_image(
                ReadClipboardImageOptions {
                    // A stand-in answers the Linux tools' questions, whatever the machine.
                    platform: bridge.as_ref().map(|_| Platform::Linux),
                    run: Some(&run),
                    ..ReadClipboardImageOptions::default()
                },
                &host,
            )?;
            let dir = resolve_ubume_attachment_dir(&host, &workspace, &configured);
            let path = save_clipboard_image(&image.data, &dir, host.flavor())?;
            Ok((path, image.data.len(), image.media_type.to_string()))
        },
        move |app, _, saved| match saved {
            Ok((path, bytes, media_type)) => {
                let attachment = ProviderImageAttachment {
                    name: app.services.host.flavor().basename(&path, None).to_string(),
                    media_type: ImageMediaType::from_id(&media_type).unwrap_or(ImageMediaType::Png),
                    path,
                    bytes: bytes as u64,
                };
                let now = app.services.clock.now_ms();
                let token = app
                    .screen
                    .composer
                    .token_ids(now)
                    .create_image_attachment_token(&attachment);
                app.state
                    .image_attachments
                    .insert(token.clone(), attachment);
                let drawn = app.session.get();
                let (value, cursor) =
                    insert_image_token(&drawn.input_value, drawn.cursor, &token, replace_command);
                app.dispatch(SessionAction::SetInput {
                    value,
                    cursor: Some(cursor as i64),
                });
            }
            Err(message) => {
                let message = if message.is_empty() {
                    "Could not read an image from the clipboard.".to_string()
                } else {
                    message
                };
                app.append_event(Notice::Error, "Clipboard image unavailable", &message);
            }
        },
    );
}

/// Shows the previous prompt.
pub fn handle_history_up(app: &mut App, _cx: &mut Cx<App>) {
    app.dispatch(SessionAction::HistoryUp);
}

/// Shows the next prompt.
pub fn handle_history_down(app: &mut App, _cx: &mut Cx<App>) {
    app.dispatch(SessionAction::HistoryDown);
}

#[cfg(test)]
mod tests {
    use super::insert_image_token;

    #[test]
    fn a_chip_after_text_gets_a_space_and_one_after_whitespace_does_not() {
        assert_eq!(
            insert_image_token("look", 4, "[Image: a.png]", false),
            ("look [Image: a.png]".to_string(), 19)
        );
        assert_eq!(
            insert_image_token("look ", 5, "[Image: a.png]", false),
            ("look [Image: a.png]".to_string(), 19)
        );
        assert_eq!(
            insert_image_token("", 0, "[Image: a.png]", false),
            ("[Image: a.png]".to_string(), 14)
        );
        assert_eq!(
            insert_image_token("x", 0, "[Image: a.png]", false),
            ("[Image: a.png]x".to_string(), 14)
        );
    }

    #[test]
    fn a_chip_goes_at_the_cursor_and_the_text_after_it_stays() {
        assert_eq!(
            insert_image_token("ab cd", 2, "[T]", false),
            ("ab [T] cd".to_string(), 6)
        );
        // Offsets count UTF-16 units: the emoji is two.
        assert_eq!(
            insert_image_token("😀 z", 2, "[T]", false),
            ("😀 [T] z".to_string(), 6)
        );
    }

    #[test]
    fn the_command_that_asked_for_the_image_is_replaced() {
        assert_eq!(
            insert_image_token("/paste-image", 12, "[T]", true),
            ("[T]".to_string(), 3)
        );
    }
}
