//! Requests to the browser worker and what it answers, shared with the local harness.
//!
//! A request says which session and call it belongs to; the policy it runs under travels
//! separately. Browser state and element references last only as long as the session and are
//! never saved with a conversation.

use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ubume_json::Object;

use crate::provider_runtime::types::ImageMediaType;

crate::string_enum! {
    /// A browser action the local harness can ask for.
    pub enum BrowserToolName {
        BrowserOpen = "browser_open",
        BrowserNavigate = "browser_navigate",
        BrowserInspect = "browser_inspect",
        BrowserClick = "browser_click",
        BrowserType = "browser_type",
        BrowserPress = "browser_press",
        BrowserSelect = "browser_select",
        BrowserScroll = "browser_scroll",
        BrowserBack = "browser_back",
        BrowserForward = "browser_forward",
        BrowserReload = "browser_reload",
        BrowserScreenshot = "browser_screenshot",
        BrowserWait = "browser_wait",
        BrowserClose = "browser_close",
    }
}

/// One browser action to carry out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseRequest {
    pub session_id: String,
    pub call_id: String,
    pub tool: BrowserToolName,
    pub arguments: Object,
}

/// The limits a browser action runs under. The cancellation signal is passed separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUsePolicy {
    pub network_access: bool,
    /// The local harness's home folder.
    pub dsh_home: String,
}

/// The page a browser session is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserPageInfo {
    pub url: String,
    pub title: String,
    pub load_state: String,
}

/// Whether a checkbox-like element is checked: yes, no, or partly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserChecked {
    /// Partly checked, written as the text `mixed`.
    Mixed,
    /// Checked or not, written as a plain `true` or `false`.
    #[serde(untagged)]
    Flag(bool),
}

/// One element of a page, as an inspection reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserElement {
    /// The reference later actions use to name this element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<BrowserChecked>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    /// The heading level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A width and height in pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageDimensions {
    pub width: u64,
    pub height: u64,
}

/// A lasting reference to one stored image, as the local harness's attachment store issues it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachmentRef {
    /// The store's own identifier; never a file path or a link.
    pub attachment_id: String,
    pub media_type: ImageMediaType,
    /// The size of the stored image in bytes.
    pub bytes: u64,
    pub width: u64,
    pub height: u64,
    /// A display name with no folder in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The size before the store scaled the image down; present only when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_dimensions: Option<ImageDimensions>,
}

/// What a browser action produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseValue {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserPageInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elements: Option<Vec<BrowserElement>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_text: Option<String>,
    /// Whether the elements or text were cut short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    /// A screenshot, held in the attachment store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageAttachmentRef>,
    /// A file the action saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
}

/// Why a browser action failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseError {
    pub code: String,
    pub message: String,
}

/// The outcome of a browser action. It is written with an `ok` flag beside either `value` or
/// `error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputerUseResult {
    Success { value: Box<ComputerUseValue> },
    Failure { error: ComputerUseError },
}

impl Serialize for ComputerUseResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        match self {
            ComputerUseResult::Success { value } => {
                map.serialize_entry("ok", &true)?;
                map.serialize_entry("value", value)?;
            }
            ComputerUseResult::Failure { error } => {
                map.serialize_entry("ok", &false)?;
                map.serialize_entry("error", error)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for ComputerUseResult {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            ok: bool,
            value: Option<Box<ComputerUseValue>>,
            error: Option<ComputerUseError>,
        }

        let fields = Fields::deserialize(deserializer)?;
        match (fields.ok, fields.value, fields.error) {
            (true, Some(value), _) => Ok(ComputerUseResult::Success { value }),
            (false, _, Some(error)) => Ok(ComputerUseResult::Failure { error }),
            (true, None, _) => Err(serde::de::Error::missing_field("value")),
            (false, _, None) => Err(serde::de::Error::missing_field("error")),
        }
    }
}
