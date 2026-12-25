//! What a model is told besides the conversation, and how the conversation is kept short enough.
//!
//! - [`prompt`] puts the system prompt and the runtime context together.
//! - [`instructions`] finds and sends `AGENTS.md` and `CLAUDE.md`.
//! - [`tokens`] estimates how much of the context window is used.
//! - [`compaction`] replaces the older part of a conversation by a summary, after [`prune`] has
//!   shortened old tool results.
//! - [`spill`] keeps long tool results in files.
//! - [`repeat`] tells a model that it repeats itself.

pub mod compaction;
pub mod instructions;
pub mod prompt;
pub mod prune;
pub mod repeat;
pub mod spill;
mod sys;
pub mod tokens;
