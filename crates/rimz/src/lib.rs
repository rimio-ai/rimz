//! RimZ core library — domain model, store, multiplexer trait, agent hooks.
//!
//! Read [`crate::agents`] for normalized agent state and [`crate::store`] for
//! durability rules. The product contract lives in the repo's `DESIGN.md`;
//! this crate is its implementation.
//!
//! # Internal API
//!
//! RimZ ships as a binary, and this library target exists so that binary, the
//! test suite, and the benches can link the domain modules. Its items are
//! public to each other, not to dependents: names, signatures, and module
//! layout move with the implementation and every release, without a
//! deprecation cycle or a major version bump.
//!
//! What RimZ supports is the binary's surface — commands and flags, `--json`
//! output, exit codes, config keys, and persisted formats — on the terms
//! `CHANGELOG.md` states. Build against `rimz` the command; treat `cargo add
//! rimz` as unsupported.

#![deny(clippy::print_stdout)]
#![deny(clippy::print_stderr)]

pub mod address;
pub mod agent_activity;
pub mod agents;
pub mod blocker;
pub mod build_id;
pub mod child_process;
pub mod config;
pub mod daemon_content;
pub mod daemon_view;
pub mod diag;
pub mod disk;
pub mod forge;
mod fs_watch;
pub mod harness;
pub mod hook_drain;
pub mod ids;
pub mod lane;
pub mod launch_history;
pub mod launcher;
pub mod lsp;
pub mod mcp;
pub mod mcp_tools;
pub mod message;
pub mod mux;
pub mod observability;
pub mod osc;
pub mod packs;
pub mod pane;
mod pixel_wire;
pub mod proc;
pub mod prompt_history;
pub mod reload;
pub mod remote;
pub mod remote_control;
pub mod room;
pub mod sandbox;
pub mod sidebar;
pub mod sidebar_pane;
pub mod sock;
pub mod store;
#[cfg(feature = "testkit")]
#[doc(hidden)]
pub mod testkit;
pub mod theme;
pub mod transcript;
pub mod trust;
pub mod tui;
pub mod uninstall;
pub mod update;
pub mod utils;
pub mod wakeup;
pub mod web;
pub mod workspace;
pub mod worktree;

pub use crate::agents::{
    AccountUsageSnapshot, ExtraCredits, HeadlineSpec, ProviderAccountScope, ResetCredits,
    SpendTally, SpendWindow, SpendWindowMode,
};
pub use crate::disk::paths::{RuntimePaths, StatePaths};
pub use crate::ids::{
    AskId, EventId, MessageId, MuxName, PaneId, RunId, SidebarInstanceId, ViewKind, WorkspaceId,
};
pub use crate::pane::{ElevatedAgent, RuntimeOwner, RuntimeOwnerKind, command_is_launch_chrome};
pub use crate::store::event::EventEnvelope;
pub use crate::store::{RuntimeProjection, RuntimeScope, Store};
pub use crate::workspace::{ResolvedWorkspace, WorkspaceResolver};
