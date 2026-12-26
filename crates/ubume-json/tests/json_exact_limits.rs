//! What the reader does where a [`ubume_json::Value`] cannot hold what JavaScript holds.

use ubume_json::{TOO_LARGE_NUMBER, Value, json, parse, parse_slice, validate};

#[test]
fn a_number_javascript_reads_as_infinity_is_refused_with_our_message() {
    // DIVERGENCES.md, entry 5.
    for document in ["1e999", "[-1e999]", r#"{"a":{"b":[1e309]}}"#] {
        assert_eq!(
            parse(document),
            Err(TOO_LARGE_NUMBER.to_owned()),
            "{document}"
        );
        assert_eq!(validate(document), Ok(()), "JSON.parse reads {document}");
    }
    assert_eq!(
        parse("1.7976931348623157e308").map(|v| v.is_f64()),
        Ok(true)
    );
}

#[test]
fn an_infinite_number_replaced_by_a_repeated_key_is_not_part_of_the_value() {
    assert_eq!(parse(r#"{"a":1e999,"a":1}"#), Ok(json!({ "a": 1 })));
    assert_eq!(
        parse(r#"{"a":[1e999],"b":2,"a":{}}"#),
        Ok(json!({ "a": {}, "b": 2 }))
    );
    assert_eq!(
        parse(r#"{"a":1,"a":1e999}"#),
        Err(TOO_LARGE_NUMBER.to_owned())
    );
}

#[test]
fn a_fault_after_an_infinite_number_gets_the_engine_message() {
    assert_eq!(
        parse("[1e999,]"),
        Err("JSON Parse error: Unexpected comma at the end of array expression".to_owned())
    );
}

#[test]
fn half_of_a_character_quoted_in_a_message_is_u_fffd() {
    // The engine quotes one UTF-16 unit: the first half of a character outside the Basic
    // Multilingual Plane.
    assert_eq!(
        parse("😀"),
        Err("JSON Parse error: Unrecognized token '\u{FFFD}'".to_owned())
    );
    assert_eq!(
        parse(r#""\😀""#),
        Err("JSON Parse error: Invalid escape character \u{FFFD}".to_owned())
    );
    assert_eq!(
        parse(r#""\u123😀""#),
        Err("JSON Parse error: \"\\u123\u{FFFD}\" is not a valid unicode escape".to_owned())
    );
    assert_eq!(
        parse(r#""\u12😀""#),
        Err("JSON Parse error: \"\\u12😀\" is not a valid unicode escape".to_owned())
    );
}

#[test]
fn a_byte_order_mark_is_refused_as_read_file_sync_delivers_it() {
    let message = "JSON Parse error: Unrecognized token '\u{feff}'";
    assert_eq!(parse_slice(b"\xef\xbb\xbf{}"), Err(message.to_owned()));
    assert_eq!(parse("\u{feff}{}"), Err(message.to_owned()));
}

#[test]
fn proto_is_an_ordinary_key_and_repeated_keys_keep_their_first_place() {
    let value = parse(r#"{"b":1,"__proto__":{"x":1},"a":2,"b":3,"2":0,"1":0}"#).expect("valid");
    assert_eq!(
        ubume_json::stringify(&value),
        r#"{"1":0,"2":0,"b":3,"__proto__":{"x":1},"a":2}"#
    );
}

/// A small seeded generator, so the documents below are the same on every run.
struct Seeded(u64);

impl Seeded {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % bound
    }
}

#[test]
fn random_text_never_panics_and_parse_agrees_with_validate() {
    // Fragments of JSON and of what is often mistaken for it.
    let fragments = [
        "{", "}", "[", "]", ",", ":", "\"", "\"a\"", "\\", "\\u", "\\ud83d", "0", "1", "-", ".",
        "e", "E", "+", "true", "fals", "null", " ", "\n", "x", "é", "😀", "\u{feff}", "\u{0}",
        "1e999", "'", "/", "\u{2028}",
    ];
    let mut random = Seeded(0x5eed_1e55);
    for _ in 0..50_000 {
        let mut text = String::new();
        for _ in 0..1 + random.below(12) {
            text.push_str(fragments[random.below(fragments.len())]);
        }
        let parsed = parse(&text);
        let validated = validate(&text);
        match &parsed {
            Ok(_) => assert_eq!(validated, Ok(()), "{text:?}"),
            Err(message) if message == TOO_LARGE_NUMBER => {
                assert_eq!(validated, Ok(()), "{text:?}");
            }
            Err(message) => {
                assert_eq!(validated, Err(message.clone()), "{text:?}");
                assert!(message.starts_with("JSON Parse error: "), "{message}");
            }
        }
        // serde_json reads the same grammar; it differs only on numbers out of range and on
        // escapes for half a character.
        if !text.contains("1e999") && !text.contains("\\u") {
            assert_eq!(
                parsed.is_ok(),
                serde_json::from_str::<Value>(&text).is_ok(),
                "{text:?}"
            );
        }
    }
}

#[test]
fn random_bytes_never_panic() {
    const ALPHABET: &[u8] = b"{}[],:\"\\0123456789-+.eEtrufalsn \n\t";
    let mut random = Seeded(0x000b_17e5);
    for _ in 0..20_000 {
        let bytes: Vec<u8> = (0..random.below(24))
            .map(|_| {
                // Mostly the bytes JSON is made of, sometimes any byte.
                let pick = random.below(4);
                if pick == 0 {
                    random.below(256) as u8
                } else {
                    ALPHABET[random.below(ALPHABET.len())]
                }
            })
            .collect();
        let _ = parse_slice(&bytes);
        let _ = validate(&String::from_utf8_lossy(&bytes));
    }
}
