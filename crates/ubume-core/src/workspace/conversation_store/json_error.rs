//! Reading a stored file as the reference's `JSON.parse` does, with the runtime's own message
//! when the text is refused, such as `JSON Parse error: Unexpected identifier "invalid"`.
//! The stores put that message into what they report, so it is part of their behaviour.

/// Parses `text`; on failure the error is the reference runtime's message.
pub(crate) fn parse_json(text: &str) -> Result<ubume_json::Value, String> {
    ubume_json::parse(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_match_the_runtime() {
        for (text, reason) in [
            ("", "Unexpected EOF"),
            ("invalid", "Unexpected identifier \"invalid\""),
            ("{\"version\":1,\"rev", "Unterminated string"),
            ("[1,]", "Unexpected comma at the end of array expression"),
            ("{\"a\":1,}", "Property name must be a string literal"),
            ("[1e+]", "Expected ']'"),
            ("1 @", "Unrecognized token '@'"),
            ("truex", "Unable to parse JSON string"),
            ("\"\\u00zz\"", "\"\\u00zz\" is not a valid unicode escape"),
            ("{'a':1}", "Single quotes (') are not allowed in JSON"),
        ] {
            assert_eq!(
                parse_json(text).unwrap_err(),
                format!("JSON Parse error: {reason}"),
                "{text:?}"
            );
        }
    }
}
