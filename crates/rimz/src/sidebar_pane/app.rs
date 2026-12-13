//! Runtime loop for the native sidebar process.
//!
//! `attachment` owns one pane's fixed-timestep loop, `plane` the data plane every pane of the host
//! shares, and `loop_state` renderer transitions and loop-lifetime context. This module keeps their
//! shared configuration, error type, panic diagnostics, and runtime-file cleanup.

use std::cell::Cell;
use std::io;
use std::path::PathBuf;
#[cfg(test)]
use std::time::{Duration, Instant};

use crate::config::NotificationsPrefs;
use crate::disk::paths::PathErr;
use crate::{MuxName, SidebarInstanceId, WorkspaceId};
use tracing::warn;

mod attachment;
mod backend;
mod cache_refresh;
mod card_commands;
mod clock;
mod fetch;
#[cfg(test)]
pub(super) mod fixtures;
mod focus;
mod focus_push;
mod gate;
mod health;
mod hidden_views;
mod image_permit;
mod inbox;
mod input;
mod key_spawn;
mod layout_freeze;
mod lifecycle;
mod loop_state;
mod mirror_queue;
mod notify;
mod paint;
mod plane;
#[cfg(feature = "testkit")]
mod play;
mod remind;
mod selection;
mod socket;
mod state;
mod timing;
mod tmux_watch;
mod transcript_watch;
mod view_effects;
mod view_state;
mod views;
mod width_control;

pub(super) use self::attachment::{Attachment, AttachmentExit, CloseHandle};
pub(super) use self::backend::PaneBackend;
#[cfg(test)]
pub(super) use self::backend::tests::Pty;
pub(super) use self::focus_push::PAINT_WAIT;
pub(super) use self::input::{Wakeup, decode_wakeup};
pub(super) use self::plane::{DataPlane, RoomEvents};
pub(super) use self::socket::{EventForwarder, ForwarderEnd};

#[cfg(feature = "testkit")]
pub use fetch::{ConcurrentFanout, FanoutThread, IdleCycleFixture};
#[cfg(feature = "testkit")]
pub use hidden_views::testkit::{HiddenViewSweep, start_hidden_view_sweep};
#[cfg(feature = "testkit")]
pub use play::{PlayError, PlayOptions, play};

#[cfg(feature = "testkit")]
pub fn fire_timers(
    runtime: &crate::RuntimePaths,
    mux: MuxName,
    now: &jiff::ZonedDateTime,
    last_message_sweep: &mut Option<(jiff::Timestamp, jiff::Timestamp)>,
) {
    cache_refresh::fire_timers(runtime, mux, now, last_message_sweep);
}

/// Send a pane-addressed left-button press through the host's room socket.
#[cfg(feature = "testkit")]
pub fn send_click(
    wakeup_socket: &std::path::Path,
    instance_id: &SidebarInstanceId,
    column: u16,
    row: u16,
) -> io::Result<()> {
    let wire = format!("click:{instance_id}:{column}:{row}");
    std::os::unix::net::UnixDatagram::unbound()?.send_to(wire.as_bytes(), wakeup_socket)?;
    Ok(())
}

thread_local! {
    static PRODUCE_PANIC_DIAGNOSTIC_SUPPRESSED: Cell<bool> = const { Cell::new(false) };
}

/// One session's settings, built by the host for its data plane and pane attachments.
#[derive(Clone, Debug)]
pub struct RoomConfig {
    pub workspace_id: WorkspaceId,
    pub mux: MuxName,
    pub session_name: String,
    pub tick_seconds: u64,
    pub timezone: jiff::tz::TimeZone,
    pub notification_prefs: NotificationsPrefs,
}

#[derive(Clone, Debug)]
pub struct ServeConfig {
    pub room: RoomConfig,
    pub instance_id: SidebarInstanceId,
    pub tick_seconds: u64,
    /// One-shot render-cadence override from the launch argv. It is applied to
    /// this renderer's folded snapshots only; shared producer caches stay
    /// config-shaped so recovery can fall back to `[sidebar].refresh_ms`.
    pub refresh_ms_override: Option<u16>,
    /// The sidebar's own mux pane, resolved once from the per-pane env at
    /// launch (`crate::mux::own_pane_id`) — the fold's self-exclusion and the
    /// heartbeat's pane claim. Carried here rather than re-read ambiently so
    /// the fetch worker stays hermetic: a test (or any embedder) folds exactly
    /// the panes it published, regardless of the env the process inherited.
    pub own_pane: crate::ids::PaneId,
}

#[derive(Debug, thiserror::Error)]
pub enum SidebarAppErr {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Paths(#[from] PathErr),
    #[error("heartbeat write failed: {0}")]
    Heartbeat(String),
}

pub(super) type Result<T> = std::result::Result<T, SidebarAppErr>;

pub(super) fn install_panic_diagnostic_hook(diag: crate::diag::DiagSink) {
    let prior = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if produce_panic_diagnostic_suppressed() {
            prior(info);
            return;
        }
        diag.emit_unlimited(crate::diag::record::DiagEvent::RendererPanic {
            message: panic_payload_message(info.payload(), "renderer panicked"),
            backtrace: Some(std::backtrace::Backtrace::force_capture().to_string()),
        });
        prior(info);
    }));
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send), fallback: &str) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        fallback.to_owned()
    }
}

fn with_produce_panic_diagnostic_suppressed<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);

    impl Drop for Reset {
        fn drop(&mut self) {
            PRODUCE_PANIC_DIAGNOSTIC_SUPPRESSED.with(|suppressed| suppressed.set(self.0));
        }
    }

    let previous = PRODUCE_PANIC_DIAGNOSTIC_SUPPRESSED.with(|suppressed| {
        let previous = suppressed.get();
        suppressed.set(true);
        previous
    });
    let _reset = Reset(previous);
    f()
}

fn produce_panic_diagnostic_suppressed() -> bool {
    PRODUCE_PANIC_DIAGNOSTIC_SUPPRESSED.with(Cell::get)
}

#[cfg(test)]
pub(crate) static PANIC_HOOK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Removes a per-instance heartbeat
/// when the sidebar exits, so a later `rimz` launch sees an honest "no sidebar
/// here" and rebirths one rather than trusting a stale artifact.
struct RuntimeFileGuard {
    path: PathBuf,
}

impl Drop for RuntimeFileGuard {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                warn!(path = %self.path.display(), error = %err, "sidebar runtime file cleanup failed")
            }
        }
    }
}

#[cfg(test)]
mod tests;
