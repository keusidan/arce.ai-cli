//! ARCE.AI in the terminal.
//!
//! The pure core (conversation shape, providers, secrets, permissions, prompts, compaction,
//! delegation, plan graphs, agents, the settings schema) lives in the shared `arce_base` crate
//! (`keusidan/arce.ai-base`). It is re-exported here so the rest of the CLI keeps using
//! `crate::llm`, `crate::secrets`, and the like.

pub use arce_base::{agents, clip_middle, compaction, delegation, llm, plan_graph, prompt, provider, segmenter, settings_spec};

pub mod app;
pub mod controller;
pub mod hooks;
pub mod markdown;
pub mod mcp;
pub mod permissions;
pub mod repl;
pub mod secrets;
pub mod session;
pub mod settings;
pub mod theme;
pub mod tools;
pub mod ui;
