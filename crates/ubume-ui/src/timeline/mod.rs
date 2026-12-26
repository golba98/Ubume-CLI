//! The transcript.
//!
//! The reference also holds an older, scrolling view (`Timeline.tsx`, `timelineViewport.ts`,
//! `useTimelineViewport.ts`). Its application never shows it: the main screen is drawn by
//! `TranscriptShell`, and `AppShell` is mounted for the other screens only. It is not ported.

pub mod action_required_block;
pub mod agent_block;
pub mod dash_card;
pub mod live_viewport_window;
pub mod measure;
pub mod progress_entries;
pub mod run_activity_view;
pub mod static_transcript_cache;
pub mod timeline_items;
pub mod timeline_measure;
pub mod transcript_reflow;
pub mod transcript_shell;
pub mod turn_group;
pub mod use_static_transcript;
