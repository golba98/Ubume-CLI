//! The import confirmation overlay (`import-confirmation` screen) for copying files that live
//! outside the workspace into the attachments folder before they are attached to a prompt.
//!
//! It shows each source file and its destination, a warning when images are imported for a
//! model known not to support vision, and the buttons "Import once" and "Cancel". It owns only
//! the highlighted button; the pending list belongs to the application, which copies the files
//! when [`AttachmentImportAction::Confirm`] arrives. The destination is shown relative to the
//! workspace, or with the home folder abbreviated when it lies outside it.
//!
//! Keys, while focused: Left selects Import, Right and Tab select Cancel, Enter takes the
//! highlighted button, Esc cancels.

use ubume_core::path::Flavor;
use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, FlexDirection, TextNode};
use ubume_term::input::Key;

use crate::theme::{Theme, ThemeToken};

/// A file outside the workspace that a prompt mentions, to be copied into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingImportFile {
    /// Where the file is.
    pub src_path: String,
    /// The path as the prompt has it; the application replaces it with the copy's path.
    pub raw_path: String,
    /// The name the copy gets in the attachments folder.
    pub dest_filename: String,
    /// Whether the file is an image.
    pub is_image: bool,
}

/// What the panel is drawn from.
#[derive(Clone, Copy)]
pub struct AttachmentImportProps<'a> {
    /// The files to import.
    pub files: &'a [PendingImportFile],
    /// The attachments folder they are copied into.
    pub attachments_dir: &'a str,
    /// The workspace root the folder is shown relative to.
    pub workspace_root: &'a str,
    /// The home folder that is abbreviated to `~` for a folder outside the workspace.
    pub home_dir: &'a str,
    /// The working directory relative paths are worked out from.
    pub cwd: &'a str,
    /// The path rules of the machine.
    pub flavor: Flavor,
    /// `Some(false)` shows the image warning; `None` (unknown) does not.
    pub model_supports_vision: Option<bool>,
    /// Whether the panel holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the panel asks the application to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentImportAction {
    /// Copy the files in.
    Confirm,
    /// Leave them where they are.
    Cancel,
}

/// The panel's own state: which button is highlighted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AttachmentImportState {
    selected: usize,
}

impl AttachmentImportState {
    /// The state when the panel opens: "Import once" is highlighted.
    pub fn new() -> AttachmentImportState {
        AttachmentImportState { selected: 0 }
    }

    /// The highlighted button, 0 for "Import once" and 1 for "Cancel".
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Handles one key. `rendered` is the state as last drawn: Enter acts on the button that
    /// was highlighted on screen, even when an earlier key of the same chunk moved the
    /// highlight.
    pub fn input(
        &mut self,
        rendered: &AttachmentImportState,
        key: &Key,
        props: &AttachmentImportProps<'_>,
    ) -> Vec<AttachmentImportAction> {
        if !props.focused {
            return Vec::new();
        }
        if key.escape {
            return vec![AttachmentImportAction::Cancel];
        }
        if key.return_key {
            return vec![if rendered.selected == 0 {
                AttachmentImportAction::Confirm
            } else {
                AttachmentImportAction::Cancel
            }];
        }
        if key.left_arrow {
            self.selected = 0;
        }
        if key.right_arrow || key.tab {
            self.selected = 1;
        }
        Vec::new()
    }
}

/// Display helper: separators become `/` and a leading home folder becomes `~`. A path outside
/// home, or equal to it, is returned with normalized separators only.
pub fn compact_home_path(value: &str, home_dir: &str) -> String {
    let value = value.replace('\\', "/");
    let home = home_dir.replace('\\', "/");
    let home = home.strip_suffix('/').unwrap_or(&home);
    if home.is_empty() || value == home {
        return value;
    }
    match value
        .strip_prefix(home)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        Some(rest) => format!("~/{rest}"),
        None => value,
    }
}

fn text(content: impl Into<String>, theme: &Theme, token: ThemeToken) -> TextNode {
    let node = TextNode::new(content.into());
    match theme.raw(token) {
        Some(color) => node.color(color),
        None => node,
    }
}

fn framed(theme: &Theme) -> BoxNode {
    let node = BoxNode::new()
        .border_style(BorderStyle::Round)
        .padding_x(2)
        .padding_y(1)
        .width(Dimension::percent(100));
    match theme.raw(ThemeToken::Border) {
        Some(color) => node.border_color(color),
        None => node,
    }
}

/// The panel as a layout element.
pub fn view(
    props: &AttachmentImportProps<'_>,
    state: &AttachmentImportState,
    theme: &Theme,
) -> Element {
    let relative = props
        .flavor
        .relative(props.cwd, props.workspace_root, props.attachments_dir)
        .replace('\\', "/");
    let shown = if relative.starts_with("..") {
        compact_home_path(props.attachments_dir, props.home_dir)
    } else {
        relative
    };
    let has_images = props.files.iter().any(|file| file.is_image);
    let warn = has_images && props.model_supports_vision == Some(false);
    let label = if props.files.len() == 1 {
        "file"
    } else {
        "files"
    };

    let header = framed(theme)
        .child(text("IMPORT FILE ", theme, ThemeToken::Accent).bold(true))
        .child(text(
            format!(
                "Copy {} outside-workspace {label} into {shown}?",
                props.files.len()
            ),
            theme,
            ThemeToken::TextMuted,
        ));

    let mut body = framed(theme)
        .margin_top(1)
        .flex_direction(FlexDirection::Column);
    for (i, file) in props.files.iter().enumerate() {
        body = body.child(
            BoxNode::new()
                .margin_bottom(usize::from(i + 1 < props.files.len()))
                .child(text(
                    format!("{} ", props.flavor.basename(&file.src_path, None)),
                    theme,
                    ThemeToken::Text,
                ))
                .child(text(
                    format!("\u{2192} {shown}/{}", file.dest_filename),
                    theme,
                    ThemeToken::TextDim,
                )),
        );
    }
    if warn {
        body = body.child(BoxNode::new().margin_top(1).child(text(
            "Note: active model may not support images.",
            theme,
            ThemeToken::Warning,
        )));
    }
    let button = |index: usize, name: &str| {
        let selected = state.selected == index;
        text(
            format!("{}{name}", if selected { "\u{203a} " } else { "  " }),
            theme,
            if selected {
                ThemeToken::Accent
            } else {
                ThemeToken::TextMuted
            },
        )
        .bold(selected)
    };
    body = body
        .child(
            BoxNode::new()
                .margin_top(1)
                .child(button(0, "Import once"))
                .child(text(" · ", theme, ThemeToken::TextDim))
                .child(button(1, "Cancel")),
        )
        .child(BoxNode::new().margin_top(1).child(text(
            format!(
                "This copies only the listed {label}; it does not grant folder or workspace access."
            ),
            theme,
            ThemeToken::TextMuted,
        )))
        .child(BoxNode::new().margin_top(1).child(text(
            "\u{2190}/\u{2192} to navigate · Enter to select · Esc to cancel",
            theme,
            ThemeToken::TextDim,
        )));

    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(Dimension::percent(100))
        .margin_top(1)
        .child(header)
        .child(body)
        .into()
}
