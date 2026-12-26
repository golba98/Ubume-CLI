//! JavaScriptCore's JSON parser: a loop over parser states with its own stack, so no document
//! can exhaust the call stack, and the same message as the engine for the first fault.

use serde_json::{Map, Number, Value};

use super::lexer::{Lexer, Tok};
use super::{MAX_DEPTH, is_array_index_key, js_key_order};

/// Why a read stopped.
pub(super) enum Stop {
    /// The text is not JSON; the message is the engine's, prefix included.
    Syntax(String),
    /// The text is JSON, but its value is past what a [`Value`] holds or what the port nests.
    Limit,
}

/// What the parser does with the tokens it accepts: builds a value, or nothing.
pub(super) trait Sink {
    /// Whether string and number tokens need their values.
    const DECODE: bool;
    /// What a finished read returns.
    type Output;
    /// Opens an array or an object.
    fn open(&mut self, array: bool) -> Result<(), ()>;
    /// Whether the innermost open container is an array; `None` at the top level.
    fn top_is_array(&self) -> Option<bool>;
    /// Takes the current string token as the key of the next member.
    fn key(&mut self, lexer: &mut Lexer<'_>);
    /// Takes the current string, number, `true`, `false` or `null` token as the finished value.
    fn scalar(&mut self, lexer: &mut Lexer<'_>) -> Result<(), ()>;
    /// Adds the finished value to the innermost open container.
    fn attach(&mut self);
    /// Closes the innermost container, which becomes the finished value.
    fn close(&mut self);
    /// The finished top-level value, or `Err` when it is past a limit.
    fn finish(self) -> Result<Self::Output, ()>;
}

/// Reads `text` as `JSON.parse` does, handing what it accepts to `sink`.
pub(super) fn run<S: Sink>(text: &str, mut sink: S) -> Result<S::Output, Stop> {
    let mut lexer = Lexer::new(text, S::DECODE);
    // A fault is the lexer's when the current token is one it could not read, otherwise the
    // parser's.
    let fail = |lexer: &mut Lexer<'_>, message: &str| {
        let message = if lexer.tok == Tok::Error {
            lexer.error_message()
        } else {
            message.to_owned()
        };
        Stop::Syntax(format!("JSON Parse error: {message}"))
    };
    lexer.next();
    'value: loop {
        match lexer.tok {
            Tok::LBracket => {
                sink.open(true).map_err(|()| Stop::Limit)?;
                if lexer.next() != Tok::RBracket {
                    continue 'value;
                }
                lexer.next();
                sink.close();
            }
            Tok::LBrace => {
                sink.open(false).map_err(|()| Stop::Limit)?;
                match lexer.next() {
                    Tok::Str => {
                        sink.key(&mut lexer);
                        if lexer.next() != Tok::Colon {
                            return Err(fail(
                                &mut lexer,
                                "Expected ':' before value in object property definition",
                            ));
                        }
                        lexer.next();
                        continue 'value;
                    }
                    Tok::RBrace => {
                        lexer.next();
                        sink.close();
                    }
                    _ => return Err(fail(&mut lexer, "Expected '}'")),
                }
            }
            Tok::Str | Tok::Num | Tok::True | Tok::False | Tok::Null => {
                sink.scalar(&mut lexer).map_err(|()| Stop::Limit)?;
                lexer.next();
            }
            Tok::Ident => {
                let message = lexer.identifier_message();
                return Err(fail(&mut lexer, &message));
            }
            other => {
                let message = match other {
                    Tok::RBracket => "Unexpected token ']'",
                    Tok::RBrace => "Unexpected token '}'",
                    Tok::Colon => "Unexpected token ':'",
                    Tok::LParen => "Unexpected token '('",
                    Tok::RParen => "Unexpected token ')'",
                    Tok::Comma => "Unexpected token ','",
                    Tok::Dot => "Unexpected token '.'",
                    Tok::Assign => "Unexpected token '='",
                    Tok::Semi => "Unexpected token ';'",
                    Tok::End => "Unexpected EOF",
                    _ => "Could not parse value expression",
                };
                return Err(fail(&mut lexer, message));
            }
        }
        // A value is finished: add it to its container and read what follows it.
        loop {
            match sink.top_is_array() {
                None => {
                    if lexer.tok != Tok::End {
                        return Err(fail(&mut lexer, "Unable to parse JSON string"));
                    }
                    return sink.finish().map_err(|()| Stop::Limit);
                }
                Some(true) => {
                    sink.attach();
                    match lexer.tok {
                        Tok::Comma => {
                            if lexer.next() == Tok::RBracket {
                                return Err(fail(
                                    &mut lexer,
                                    "Unexpected comma at the end of array expression",
                                ));
                            }
                            continue 'value;
                        }
                        Tok::RBracket => {
                            lexer.next();
                            sink.close();
                        }
                        _ => return Err(fail(&mut lexer, "Expected ']'")),
                    }
                }
                Some(false) => {
                    sink.attach();
                    match lexer.tok {
                        Tok::Comma => {
                            if lexer.next() != Tok::Str {
                                return Err(fail(
                                    &mut lexer,
                                    "Property name must be a string literal",
                                ));
                            }
                            sink.key(&mut lexer);
                            if lexer.next() != Tok::Colon {
                                return Err(fail(
                                    &mut lexer,
                                    "Expected ':' before value in object property definition",
                                ));
                            }
                            lexer.next();
                            continue 'value;
                        }
                        Tok::RBrace => {
                            lexer.next();
                            sink.close();
                        }
                        _ => return Err(fail(&mut lexer, "Expected '}'")),
                    }
                }
            }
        }
    }
}

/// A sink that keeps nothing: the accept-or-refuse decision alone, stopping only past a
/// nesting limit.
pub(super) struct Check {
    /// One entry per open container: whether it is an array.
    open: Vec<bool>,
    limit: usize,
}

impl Check {
    pub(super) fn new(limit: usize) -> Self {
        Check {
            open: Vec::new(),
            limit,
        }
    }
}

impl Sink for Check {
    const DECODE: bool = false;
    type Output = ();

    fn open(&mut self, array: bool) -> Result<(), ()> {
        if self.open.len() >= self.limit {
            return Err(());
        }
        self.open.push(array);
        Ok(())
    }

    fn top_is_array(&self) -> Option<bool> {
        self.open.last().copied()
    }

    fn key(&mut self, _lexer: &mut Lexer<'_>) {}

    fn scalar(&mut self, _lexer: &mut Lexer<'_>) -> Result<(), ()> {
        Ok(())
    }

    fn attach(&mut self) {}

    fn close(&mut self) {
        self.open.pop();
    }

    fn finish(self) -> Result<Self::Output, ()> {
        Ok(())
    }
}

/// An open container while a value is built.
enum Frame {
    Array {
        items: Vec<Value>,
        /// Whether an item holds a number JavaScript reads as Infinity.
        infinite: bool,
    },
    Object {
        map: Map<String, Value>,
        key: String,
        /// Whether a key is an array index, so the keys need JavaScript's order.
        indexed: bool,
        /// The keys whose value holds a number JavaScript reads as Infinity. A later member
        /// with the same key can replace such a value.
        infinite: Vec<String>,
    },
}

/// A sink that builds the [`Value`] JavaScript would hold.
///
/// A number too large for a double has no [`Value`]. It is held as `null` and remembered, so
/// that the read is refused only when the number is still part of the final value (a repeated
/// key can replace it).
pub(super) struct Build {
    open: Vec<Frame>,
    finished: Value,
    finished_infinite: bool,
}

impl Build {
    pub(super) fn new() -> Self {
        Build {
            open: Vec::new(),
            finished: Value::Null,
            finished_infinite: false,
        }
    }
}

impl Sink for Build {
    const DECODE: bool = true;
    type Output = Value;

    fn open(&mut self, array: bool) -> Result<(), ()> {
        if self.open.len() >= MAX_DEPTH {
            return Err(());
        }
        self.open.push(if array {
            Frame::Array {
                items: Vec::new(),
                infinite: false,
            }
        } else {
            Frame::Object {
                map: Map::new(),
                key: String::new(),
                indexed: false,
                infinite: Vec::new(),
            }
        });
        Ok(())
    }

    fn top_is_array(&self) -> Option<bool> {
        self.open
            .last()
            .map(|frame| matches!(frame, Frame::Array { .. }))
    }

    fn key(&mut self, lexer: &mut Lexer<'_>) {
        if let Some(Frame::Object { key, indexed, .. }) = self.open.last_mut() {
            *key = lexer.take_string();
            if !*indexed && is_array_index_key(key) {
                *indexed = true;
            }
        }
    }

    fn scalar(&mut self, lexer: &mut Lexer<'_>) -> Result<(), ()> {
        self.finished = match lexer.tok {
            Tok::Str => Value::String(lexer.take_string()),
            Tok::Num => match js_number(lexer.number) {
                Some(number) => number,
                None => {
                    self.finished_infinite = true;
                    Value::Null
                }
            },
            Tok::True => Value::Bool(true),
            Tok::False => Value::Bool(false),
            _ => Value::Null,
        };
        Ok(())
    }

    fn attach(&mut self) {
        let value = std::mem::take(&mut self.finished);
        let value_infinite = std::mem::take(&mut self.finished_infinite);
        match self.open.last_mut() {
            Some(Frame::Array { items, infinite }) => {
                items.push(value);
                *infinite |= value_infinite;
            }
            Some(Frame::Object {
                map, key, infinite, ..
            }) => {
                let key = std::mem::take(key);
                if value_infinite {
                    if !infinite.contains(&key) {
                        infinite.push(key.clone());
                    }
                } else if !infinite.is_empty() {
                    infinite.retain(|held| *held != key);
                }
                // A repeated key keeps its first place and takes the last value, as a
                // JavaScript property does.
                map.insert(key, value);
            }
            None => {}
        }
    }

    fn close(&mut self) {
        (self.finished, self.finished_infinite) = match self.open.pop() {
            Some(Frame::Array { items, infinite }) => (Value::Array(items), infinite),
            Some(Frame::Object {
                mut map,
                indexed,
                infinite,
                ..
            }) => {
                if indexed {
                    js_key_order(&mut map);
                }
                (Value::Object(map), !infinite.is_empty())
            }
            None => (Value::Null, false),
        };
    }

    fn finish(self) -> Result<Value, ()> {
        if self.finished_infinite {
            return Err(());
        }
        Ok(self.finished)
    }
}

/// 2^53: the largest magnitude at which every integer is a distinct double.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_992.0;

/// A double as a [`Value`]: an integer when it is one (so `-0` is `0`, as JavaScript writes
/// it), `None` when it is not finite.
pub(super) fn js_number(value: f64) -> Option<Value> {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
        return Some(Value::Number(Number::from(value as i64)));
    }
    Number::from_f64(value).map(Value::Number)
}
