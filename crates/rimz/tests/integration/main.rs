//! Single integration-test binary for `rimz`.
//!
//! Per `docs/contributing/rust-conventions.md`, every integration test is a
//! module of this one binary rather than a separate `tests/*.rs` target: the
//! shared harness in `common` is declared once, and the workspace links a
//! single test executable instead of one per file. Related suites group under
//! a subdirectory module (`backend`, `examples`, `store`).

mod common;

mod accounts;
mod agent_launch;
mod agent_plugin;
mod agent_selector;
mod asks;
mod attribution;
mod backend;
mod budget;
mod channel;
mod codex_broker;
mod complete;
mod config;
mod coverage;
#[cfg(target_os = "linux")]
mod daemon_content;
mod doctor;
mod events;
mod examples;
mod gc;
mod hooks;
#[cfg(unix)]
mod install_script;
mod journey;
#[cfg(unix)]
mod launch_answers;
mod list;
mod list_pets;
mod list_themes;
mod loop_schedule;
mod lsp;
mod mcp_server;
mod message;
mod middleware;
mod mux_command;
mod notes;
mod oauth_usage;
mod output_files;
mod packs;
mod palette;
mod paths;
mod performance;
mod presence_wake;
mod pricing_refresh;
mod proc;
mod reload;
mod remote_attach;
mod reset;
mod resume;
mod run;
#[cfg(target_os = "linux")]
mod sandbox;
#[cfg(target_os = "linux")]
mod sandbox_containment;
mod sessions;
mod sidebar_cards;
mod sidebar_snapshot;
mod sidebar_split;
mod sidebar_supervisor;
mod sidebar_unread;
mod sidebar_wakeup;
mod start;
mod stats;
mod store;
mod teams_flip;
mod teams_wait;
mod transcript;
mod transcript_watch;
mod trust;
mod uninstall;
#[cfg(unix)]
mod update_homebrew;
mod wait;
mod wakeup_pipe;
mod web;
mod workflow;
mod workspace;
mod worktree;
mod zellij_health;
mod zellij_socket;
