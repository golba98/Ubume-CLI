//! Decoding terminal input into key and paste events, with no I/O and no clock of its own.
//!
//! The pipeline the reference runs on every stdin read, in order:
//!
//! 1. [`TerminalQueryInput`] decodes the raw bytes as UTF-8 and takes out replies to Ubume's
//!    terminal probes; it yields text chunks for the key parser.
//! 2. Each text chunk goes to [`RawStdinSignals::on_raw_chunk`] (and the raw arrow fallback)
//!    of any component that watches raw input, then to [`InputParser::push_text`].
//! 3. [`InputParser`] splits the chunk into [`InputEvent`]s: key sequences, text runs and
//!    bracketed pastes, holding an incomplete escape sequence for the next chunk.
//! 4. [`parse_input`] turns each event's text into the `(input, key)` pair Ink's `useInput`
//!    hands to handlers, through [`parse_keypress`].
//!
//! Timers become deadlines: the caller asks each stage for its next deadline and calls its
//! flush or poll method with the current time once it has passed.

pub mod keypress;
pub mod kitty_keyboard;
mod lower_case;
pub mod parser;
pub mod raw_arrow_keys;
pub mod raw_stdin_signals;
pub mod string_decoder;
pub mod terminal_query_input;
pub mod use_input;

pub use keypress::{EventType, Keypress, parse_keypress};
pub use parser::{InputEvent, InputParser};
pub use raw_stdin_signals::{RawStdinSignalSpec, RawStdinSignals};
pub use string_decoder::Utf8Decoder;
pub use terminal_query_input::{TerminalQueryInput, TerminalReplyFilter};
pub use use_input::{Key, KeyInput, key_input, parse_input};
