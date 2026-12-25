//! Which provider a saved record belongs to. A saved Google record needs evidence of its
//! backend; a model name is not evidence.

/// The provider a saved record names, or `None` when it names none that can be trusted.
/// `provider_id` and `backend_kind` are the record's values when they are strings; a value of
/// any other type is passed as `None`. A Google record without the Antigravity backend only
/// counts when the user selected it explicitly.
pub fn resolve_provider_identity(
    provider_id: Option<&str>,
    backend_kind: Option<&str>,
    explicit_selection: bool,
) -> Option<String> {
    if backend_kind == Some("agy") || provider_id == Some("antigravity") {
        return Some("google".to_string());
    }
    if provider_id == Some("google") {
        return (explicit_selection || backend_kind == Some("antigravity-cli-auth"))
            .then(|| "google".to_string());
    }
    provider_id.map(str::to_string)
}

/// Shown when a saved Google configuration still points at the removed Gemini command-line
/// tool.
pub const LEGACY_GOOGLE_MESSAGE: &str = "This saved Google configuration used the removed Gemini CLI. Its data is preserved. Select Google and an Antigravity model explicitly before sending.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_records_need_backend_evidence_or_an_explicit_choice() {
        assert_eq!(
            resolve_provider_identity(None, Some("agy"), false).as_deref(),
            Some("google")
        );
        assert_eq!(
            resolve_provider_identity(Some("antigravity"), None, false).as_deref(),
            Some("google")
        );
        assert_eq!(resolve_provider_identity(Some("google"), None, false), None);
        assert_eq!(
            resolve_provider_identity(Some("google"), None, true).as_deref(),
            Some("google")
        );
        assert_eq!(
            resolve_provider_identity(Some("google"), Some("antigravity-cli-auth"), false)
                .as_deref(),
            Some("google")
        );
        assert_eq!(
            resolve_provider_identity(Some("openai"), None, false).as_deref(),
            Some("openai")
        );
        assert_eq!(resolve_provider_identity(None, None, true), None);
    }
}
