//! The local agent runtime: what the DeepSeek Harness does for Ubume's Local provider, without
//! Node.
//!
//! It runs as a process of its own and speaks the harness bridge's messages over its standard
//! input and output, so the interface cannot tell the two apart. The reference is
//! `bin/ubume-local-harness-bridge.js`, `bin/ubume-local-llm-policy.js` and the
//! `@deepseek-ai/dsh-*` 0.1.2-rc.1 packages; model requests follow `@earendil-works/pi-ai`.
//!
//! - [`message`], [`stream`] and [`event`] are the shared data: conversation messages, pieces of
//!   a model's answer, and the entries of a session's log.
//! - [`model`] talks to the model server.
//! - [`tool`] declares what a tool is; [`fs`] and [`sandbox`] decide what a tool may write.
//! - [`session`] keeps the log on disk, in the harness's own format.
//! - [`context`] decides what a model is told besides the conversation, and shortens it when it
//!   no longer fits.
//! - [`agent`] runs a session's turns: it asks the model and runs the tools it calls.
//! - [`runtime`] holds what all agents share and puts them together.
//! - [`browser`] is the program behind the browser tools; Ubume starts it on its own.
//! - [`mcp`] talks to MCP servers, and [`hooks`] runs the programs a person wants run at certain
//!   moments.
//! - [`server`] answers Ubume.

pub mod agent;
pub mod browser;
pub mod config;
pub mod context;
pub mod event;
pub mod fs;
pub mod hooks;
pub mod jobs;
pub mod mcp;
pub mod message;
pub mod model;
pub mod runtime;
pub mod sandbox;
pub mod server;
pub mod session;
pub mod stream;
pub mod tool;
pub mod tools;
