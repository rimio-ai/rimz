use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::disk::{atomic, lock::WorkspaceLock, paths::RuntimePaths};
use crate::ids::{MuxClientId, MuxName, PaneId};
use crate::pane::ClientPaneView;

const STEP_MS: u64 = 8_000;
const CORROBORATION_GRACE_MS: u64 = 2_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct TypingRecord {
    panes: HashMap<PaneId, PaneInput>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
struct PaneInput {
    tty: Option<PathBuf>,
    atime_s: Option<u64>,
    viewers: BTreeSet<MuxClientId>,
    quiet_until_ms: u64,
    input_ms: Option<u64>,
}

pub(crate) struct TtySample {
    tty: PathBuf,
    atime_s: u64,
    taken_at: Instant,
    taken_at_ms: u64,
}

pub(crate) enum TypingView<'a> {
    Focused(&'a [ClientPaneView]),
    Unreported {
        clients: &'a [ClientPaneView],
        input_ms: &'a BTreeMap<MuxClientId, u64>,
    },
}

impl<'a> TypingView<'a> {
    pub(crate) fn for_mux(
        mux: MuxName,
        clients: &'a [ClientPaneView],
        input_ms: &'a BTreeMap<MuxClientId, u64>,
    ) -> Self {
        match mux {
            MuxName::Tmux => Self::Focused(clients),
            MuxName::Zellij => Self::Unreported { clients, input_ms },
        }
    }
}

pub(crate) enum InputSource<'a> {
    Tty(&'a TypingRecord),
    ClientClocks {
        clients: &'a [ClientPaneView],
        input_ms: &'a BTreeMap<MuxClientId, u64>,
    },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum TypingDeadlineErr {
    #[error("reading typing record: {0}")]
    Record(io::Error),
    #[error("sampling pane tty: {0}")]
    Sample(io::Error),
    #[error("reading client view: {0}")]
    View(super::MuxErr),
    #[error("updating typing record: {0}")]
    Update(atomic::AtomicErr),
}

impl TypingRecord {
    pub(crate) fn load(runtime: &RuntimePaths) -> Self {
        let path = runtime.typing_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    debug!(%error, path = %path.display(), "typing record unreadable");
                }
                return Self::default();
            }
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            debug!(%error, path = %path.display(), "typing record invalid");
            Self::default()
        })
    }

    fn load_strict(runtime: &RuntimePaths) -> io::Result<Self> {
        let path = runtime.typing_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    fn has_tty(&self, pane: &PaneId) -> bool {
        self.panes
            .get(pane)
            .and_then(|entry| entry.tty.as_ref())
            .is_some()
    }

    fn update_with<T, E>(
        runtime: &RuntimePaths,
        load: impl FnOnce(&RuntimePaths) -> Result<Self, E>,
        map_atomic: impl Fn(atomic::AtomicErr) -> E,
        change: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, E> {
        let path = runtime.typing_lock_path();
        let _lock = WorkspaceLock::acquire_with_timeout(&path, Duration::from_millis(250))
            .map_err(|error| {
                map_atomic(atomic::AtomicErr::Io {
                    path,
                    source: io::Error::other(error),
                })
            })?;
        let mut record = load(runtime)?;
        let prior = record.clone();
        let result = change(&mut record);
        if record != prior {
            atomic::write_temp_then_rename_cache(&runtime.typing_path(), &record)
                .map_err(&map_atomic)?;
        }
        Ok(result)
    }

    pub(crate) fn update<T>(
        runtime: &RuntimePaths,
        change: impl FnOnce(&mut Self) -> T,
    ) -> atomic::Result<T> {
        Self::update_with(runtime, |rt| Ok(Self::load(rt)), |err| err, change)
    }

    fn update_strict<T>(
        runtime: &RuntimePaths,
        change: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, TypingDeadlineErr> {
        Self::update_with(
            runtime,
            |rt| Self::load_strict(rt).map_err(TypingDeadlineErr::Record),
            TypingDeadlineErr::Update,
            change,
        )
    }

    pub(crate) fn set_tty(&mut self, pane: &PaneId, tty: PathBuf) {
        let entry = self.panes.entry(pane.clone()).or_default();
        if entry.tty.as_ref() != Some(&tty) {
            *entry = PaneInput {
                tty: Some(tty),
                quiet_until_ms: entry.quiet_until_ms,
                ..Default::default()
            };
        }
    }

    pub(crate) fn sample(&self, pane: &PaneId) -> io::Result<TtySample> {
        let tty = self
            .panes
            .get(pane)
            .and_then(|entry| entry.tty.as_ref())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no recorded pane tty"))?;
        let taken_at = Instant::now();
        let taken_at_ms = crate::utils::time::unix_now_ms();
        let atime_s = fs::metadata(tty)?
            .accessed()?
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        Ok(TtySample {
            tty: tty.clone(),
            atime_s,
            taken_at,
            taken_at_ms,
        })
    }

    pub(crate) fn panes(&self) -> impl Iterator<Item = &PaneId> {
        self.panes.keys()
    }

    pub(crate) fn prune(&mut self, listed: &HashSet<PaneId>, hold: Option<Duration>, now_ms: u64) {
        self.panes.retain(|pane, entry| {
            listed.contains(pane)
                || entry.quiet_until_ms > now_ms
                || tty_deadline(entry, hold).is_some_and(|until| until > now_ms)
        });
    }

    pub(crate) fn observe(
        &mut self,
        pane: &PaneId,
        sample: &TtySample,
        view: &TypingView<'_>,
        view_started_at: Option<Instant>,
        now_ms: u64,
    ) -> bool {
        let Some(entry) = self.panes.get_mut(pane) else {
            return false;
        };
        if entry.tty.as_ref() != Some(&sample.tty) {
            return false;
        }
        let clients = match view {
            TypingView::Focused(clients) | TypingView::Unreported { clients, .. } => clients,
        };
        let viewers: BTreeSet<_> = clients
            .iter()
            .filter(|client| client.pane_id == *pane)
            .map(|client| client.client_id.clone())
            .collect();
        if entry.atime_s.is_none() {
            entry.atime_s = Some(sample.atime_s);
            entry.viewers = viewers;
            return false;
        }
        if !viewers.is_subset(&entry.viewers) {
            entry.quiet_until_ms = entry.quiet_until_ms.max(now_ms.saturating_add(STEP_MS));
        }
        entry.viewers = viewers;
        if entry.atime_s >= Some(sample.atime_s) {
            return false;
        }
        let input_ms = sample.atime_s.saturating_mul(1_000);
        if view_started_at.is_none_or(|started| started < sample.taken_at) {
            return true;
        }
        let eligible = !entry.viewers.is_empty() && input_ms >= entry.quiet_until_ms;
        let corroborated = match view {
            TypingView::Focused(_) => true,
            TypingView::Unreported {
                input_ms: clocks, ..
            } => entry
                .viewers
                .iter()
                .filter_map(|client| clocks.get(client))
                .any(|clock| *clock >= input_ms.saturating_sub(1_000)),
        };
        if eligible
            && !corroborated
            && sample.taken_at_ms < input_ms.saturating_add(CORROBORATION_GRACE_MS)
        {
            return true;
        }
        entry.atime_s = Some(sample.atime_s);
        if eligible && corroborated {
            entry.input_ms = Some(input_ms);
        }
        false
    }

    pub(super) fn sent(&mut self, pane: &PaneId, now_ms: u64) {
        let entry = self.panes.entry(pane.clone()).or_default();
        let until = now_ms.saturating_add(STEP_MS);
        entry.quiet_until_ms = entry.quiet_until_ms.max(until);
    }
}

fn tty_deadline(entry: &PaneInput, hold: Option<Duration>) -> Option<u64> {
    let hold_ms = u64::try_from(hold?.as_millis()).unwrap_or(u64::MAX);
    Some(entry.input_ms?.saturating_add(hold_ms))
}

fn attended_until(
    clients: &[ClientPaneView],
    client_input_ms: &BTreeMap<MuxClientId, u64>,
    pane: &PaneId,
    hold: Duration,
) -> Option<u64> {
    let hold_ms = u64::try_from(hold.as_millis()).unwrap_or(u64::MAX);
    clients
        .iter()
        .filter(|client| client.pane_id == *pane)
        .filter_map(|client| client_input_ms.get(&client.client_id))
        .copied()
        .max()
        .map(|input| input.saturating_add(hold_ms))
}

impl<'a> InputSource<'a> {
    pub(crate) const fn uses_tty() -> bool {
        cfg!(target_os = "linux")
    }

    pub(crate) fn for_platform(
        record: &'a TypingRecord,
        clients: &'a [ClientPaneView],
        input_ms: &'a BTreeMap<MuxClientId, u64>,
    ) -> Self {
        if Self::uses_tty() {
            Self::Tty(record)
        } else {
            Self::ClientClocks { clients, input_ms }
        }
    }

    pub(crate) fn deadline(&self, pane: &PaneId, hold: Option<Duration>) -> Option<u64> {
        match self {
            Self::Tty(record) => tty_deadline(record.panes.get(pane)?, hold),
            Self::ClientClocks { clients, input_ms } => {
                attended_until(clients, input_ms, pane, hold?)
            }
        }
    }

    pub(crate) fn observe_deadline(
        runtime: &RuntimePaths,
        pane: &PaneId,
        hold: Duration,
        now_ms: u64,
        read_view: impl FnOnce() -> Result<super::ClientView, super::MuxErr>,
    ) -> Result<Option<u64>, TypingDeadlineErr> {
        if Self::uses_tty() {
            let record = TypingRecord::load_strict(runtime).map_err(TypingDeadlineErr::Record)?;
            if !record.has_tty(pane) {
                return Ok(record
                    .panes
                    .get(pane)
                    .and_then(|entry| tty_deadline(entry, Some(hold))));
            }
            let sample = record.sample(pane).map_err(TypingDeadlineErr::Sample)?;
            let started_at = Instant::now();
            let view = read_view().map_err(TypingDeadlineErr::View)?;
            let clients = view.typing_clients();
            let typing_view =
                TypingView::for_mux(pane.mux(), &clients, &view.presence.client_input_ms);
            TypingRecord::update_strict(runtime, |record| {
                let pending = record.observe(pane, &sample, &typing_view, Some(started_at), now_ms);
                let recorded = record
                    .panes
                    .get(pane)
                    .and_then(|entry| tty_deadline(entry, Some(hold)));
                if pending {
                    let hold_ms = u64::try_from(hold.as_millis()).unwrap_or(u64::MAX);
                    let pending_until = sample
                        .atime_s
                        .saturating_mul(1_000)
                        .saturating_add(CORROBORATION_GRACE_MS.min(hold_ms));
                    Some(recorded.map_or(pending_until, |deadline| deadline.max(pending_until)))
                } else {
                    recorded
                }
            })
        } else {
            let view = read_view().map_err(TypingDeadlineErr::View)?;
            Ok(attended_until(
                &view.clients,
                &view.presence.client_input_ms,
                pane,
                hold,
            ))
        }
    }
}

#[cfg(test)]
mod tests;
