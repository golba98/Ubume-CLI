//! What a failure text means. References: `dsh-llm-pi-ai` `classifyPiAiError`, `dsh-llm`
//! `error.js` and pi-ai `utils/overflow.js`.
//!
//! The reference's expressions ignore the case of ASCII letters only, so the text is lowered in
//! ASCII and the patterns are written in lower case. `\b` and digits are ASCII there too.

use std::sync::LazyLock;

use regex::RegexSet;

fn set(patterns: &[&str]) -> RegexSet {
    // A pattern that does not compile is a mistake in this file; every test run builds them all.
    RegexSet::new(patterns).unwrap_or_else(|_| RegexSet::empty())
}

/// pi-ai's wording for a request that does not fit the context window.
static OVERFLOW: LazyLock<RegexSet> = LazyLock::new(|| {
    set(&[
        r"prompt is too long",
        r"request_too_large",
        r"input is too long for requested model",
        r"exceeds the context window",
        r"exceeds (?:the )?(?:model'?s )?maximum context length(?: of [0-9,]+ tokens?|\s*\([0-9,]+\))",
        r"input token count[^\n\r\u{2028}\u{2029}]*exceeds the maximum",
        r"maximum prompt length is [0-9]+",
        r"reduce the length of the messages",
        r"maximum context length is [0-9]+ tokens",
        r"exceeds (?:the )?maximum allowed input length of [0-9,]+ tokens?",
        r"input \([0-9]+ tokens\) is longer than the model'?s context length \([0-9]+ tokens\)",
        r"exceeds the limit of [0-9]+",
        r"exceeds the available context size",
        r"greater than the context length",
        r"context window exceeds limit",
        r"exceeded model token limit",
        r"too large for model with [0-9]+ maximum context length",
        r"prompt has [0-9,]+ tokens?, but the configured context size is [0-9,]+ tokens?",
        r"model_context_window_exceeded",
        r"prompt too long; exceeded (?:max )?context length",
        r"range of input length should be",
        r"context[_ ]length[_ ]exceeded",
        r"too many tokens",
        r"token limit exceeded",
        r"^4(?:00|13)\s*(?:status code)?\s*\(no body\)",
    ])
});

/// Throttling that reads like an overflow.
static NOT_OVERFLOW: LazyLock<RegexSet> = LazyLock::new(|| {
    set(&[
        r"^(throttling error|service unavailable):",
        r"rate limit",
        r"too many requests",
    ])
});

/// The harness's own wording for the same.
static CONTEXT_WINDOW: LazyLock<RegexSet> = LazyLock::new(|| {
    set(&[
        r"(?:^|[^a-z0-9])context[\s_-](?:length|window)[\s_-](?:exceed(?:ed|s)?|overflow(?:ed)?|limit[\s_-]exceeded)(?:$|[^a-z0-9])",
        r"(?-u:\b)(?:maximum|max)(?:\s+(?:allowed|supported))?\s+context\s+(?:length|window)(?-u:\b)",
        r"(?-u:\b)(?:request|prompt|input|messages?)\s+(?:is\s+|are\s+)?too\s+(?:large|long)\s+for\s+(?:(?:this|the)\s+)?(?:model(?:'s)?\s+)?context(?:\s+window)?(?-u:\b)",
        r"(?-u:\b)(?:input|prompt|request)\s+(?:is\s+)?too\s+(?:long|large)\s+for\s+(?:this|the)\s+model(?-u:\b)",
        r"(?-u:\b)(?:input|prompt|request|messages?)(?-u:\b)[^\n\r\u{2028}\u{2029}]{0,40}(?-u:\b)(?:exceed(?:s|ed)?|overflows?|is\s+larger\s+than)(?-u:\b)[^\n\r\u{2028}\u{2029}]{0,40}(?-u:\b)(?:the\s+)?(?:model(?:'s)?\s+)?context(?:\s+(?:length|window))?(?-u:\b)",
    ])
});

static QUOTA: LazyLock<RegexSet> = LazyLock::new(|| {
    set(&[
        r"(?-u:\b)insufficient[\s_-]+(?:quota|balance|credits?)(?-u:\b)",
        r"(?-u:\b)(?:quota|usage[\s_-]+limit)[\s_-]+(?:exceeded|exhausted|reached)(?-u:\b)",
        r"(?-u:\b)exceed(?:ed|s)?[\s_-]+(?:(?:your|the)[\s_-]+)?(?:current[\s_-]+)?quota(?-u:\b)",
        r"(?-u:\b)(?:balance|credits?)[\s_-]+(?:exhausted|depleted)(?-u:\b)",
        r"(?-u:\b)out[\s_-]+of[\s_-]+(?:credits?|budget)(?-u:\b)",
    ])
});

/// In the order they are tried; the first that fits names the code.
static CODES: LazyLock<RegexSet> = LazyLock::new(|| {
    set(&[
        r"(?-u:\b)(?:401|403)(?-u:\b)",
        r"(?-u:\b)429(?-u:\b)|rate[^\n\r\u{2028}\u{2029}]?limit",
        r"(?-u:\b)413(?-u:\b)|failed to buffer the request body:\s*length limit exceeded|payload too large|request body too large",
        r"(?-u:\b)400(?-u:\b)|invalid[^\n\r\u{2028}\u{2029}]?request",
        r"(?-u:\b)5[0-9][0-9](?-u:\b)",
        r"(?-u:\b)time(?:d)?\s*out(?-u:\b)|timeout",
        r"stream ended (?:before|without)(?-u:\b)",
        r"(?-u:\b)(?:network|connection|socket|fetch)(?-u:\b)|(?-u:\b)econn[a-z]+(?-u:\b)",
        r"(?-u:\b)(?:other side closed|http2 request did not get a response|websocket closed unexpectedly)(?-u:\b)",
        r"(?-u:\b)terminated(?-u:\b)|premature close",
    ])
});

const CODE_NAMES: [&str; 10] = [
    "AUTH",
    "RATE_LIMIT",
    "INVALID_REQUEST",
    "INVALID_REQUEST",
    "SERVER",
    "TIMEOUT",
    "TRANSPORT",
    "TRANSPORT",
    "TRANSPORT",
    "TRANSPORT",
];

/// The code of a failed answer, from its text.
pub(super) fn classify(message: &str) -> &'static str {
    let text = message.to_ascii_lowercase();
    let first = CODES.matches(&text).iter().next();
    // A spent quota is looked for after a refused key and before everything else.
    if first != Some(0) && QUOTA.is_match(&text) {
        return "QUOTA";
    }
    first.map_or("PI_AI_ERROR", |index| CODE_NAMES[index])
}

/// Whether an error text says the request did not fit the model's context window.
pub(super) fn is_context_overflow(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    (!NOT_OVERFLOW.is_match(&text) && OVERFLOW.is_match(&text)) || CONTEXT_WINDOW.is_match(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pattern_compiles() {
        assert_eq!(OVERFLOW.len(), 25);
        assert_eq!(NOT_OVERFLOW.len(), 3);
        assert_eq!(CONTEXT_WINDOW.len(), 5);
        assert_eq!(QUOTA.len(), 5);
        assert_eq!(CODES.len(), CODE_NAMES.len());
    }
}
