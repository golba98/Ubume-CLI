//! The workspace: its root, files, activity, stored conversations and app data.

pub mod app_data;
pub mod attachments;
pub mod checkpoints;
pub mod command_rules;
pub mod command_safety;
pub mod conversation_store;
pub mod launch_context;
pub mod legacy_data_migration;
pub mod ownership;
pub mod plan_storage;
pub mod project_instructions;
pub mod scratch_dir;
pub mod types;
pub mod workspace_activity;
pub mod workspace_files;
pub mod workspace_guard;
pub mod workspace_handoff;
pub mod workspace_root;
