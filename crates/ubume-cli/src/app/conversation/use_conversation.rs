//! Port of `src/app/conversation/useConversation.ts`.
//!
//! The reference hook only composes the other conversation hooks and returns their handlers.
//! Here each of those is a module of its own that `app/hooks.rs` and the callers reach
//! directly, so there is nothing left to port in this file.
