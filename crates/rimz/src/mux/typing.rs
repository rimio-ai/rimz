//! Per-pane terminal-input timing and non-typing exclusions shared by sends and sidebar pens.
//!
//! tmux and Zellij forward outer-terminal focus reports to a pane that enabled `?1004`, with no
//! pane change. A rule that reads a pane's terminal input (tty atime, bytes read) as human typing
//! is probed, on both backends, against focus-out/in and against a popup or floating pane opened
//! over the pane.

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

// Linux `tty_update_time` updates pty atime only when `(now ^ old) & ~7 != 0`
// (crossing an 8-second aligned block) and zeroes nanoseconds, so an observed
// atime can lag behind a real keypress by up to 8 seconds.
const STEP_MS: u64 = 8_000;
// Non-Linux client clocks carry whole-second precision (tmux `client_activity`
// in seconds, Zellij plugin `UserAction` 1-second publish floor).
const CLIENT_CLOCK_GRANULARITY_MS: u64 = 1_000;
// Allow the plugin's one-second publish floor plus its wake.
const CORROBORATION_GRACE_MS: u64 = 2_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct TypingRecord {
    // The host prunes absent panes once their hold and exclusion have expired.
    panes: HashMap<PaneId, PaneInput>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
struct PaneInput {
    tty: Option<PathBuf>,
    atime_s: Option<u64>,
    viewers: BTreeSet<MuxClientId>,
    quiet_until_ms: u64,
    /// Quiet window raised only by RimZ's own pane sends/popups (`sent`),
    /// never by viewer arrival, so `unexcluded_input_ms` excludes RimZ writes
    /// without swallowing a user keypress right after arrival.
    #[serde(default)]
    sent_quiet_until_ms: u64,
    input_ms: Option<u64>,
    /// Latest tty `atime` (Unix ms) not excluded by `sent_quiet_until_ms`,
    /// recorded regardless of live viewer presence or corroboration grace so a
    /// brief user visit with a keypress is still caught after departure.
    #[serde(default)]
    unexcluded_input_ms: Option<u64>,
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

/// Pane input timing sampled by [`InputSource::observe_input`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ObservedInput {
    /// Latest corroborated human typing instant (Unix ms) for `typing_hold`.
    typing_ms: Option<u64>,
    /// Latest pane input instant (Unix ms) not excluded as a RimZ send.
    pane_input_ms: Option<u64>,
    /// Granularity margin (ms) by which `pane_input_ms` can lag behind an
    /// actual keypress on this platform's input source.
    granularity_ms: u64,
}

impl ObservedInput {
    pub(crate) fn deadline(self, hold: Option<Duration>) -> Option<u64> {
        let hold_ms = u64::try_from(hold?.as_millis()).unwrap_or(u64::MAX);
        Some(self.typing_ms?.saturating_add(hold_ms))
    }

    /// Whether observed pane input could have landed at or after `since_ms`
    /// (Unix ms), widened by [`Self::granularity_ms`] so an advance whose
    /// coarse stamp straddles `since_ms` fails safe toward holding.
    pub(crate) fn input_at_or_after(self, since_ms: i64) -> bool {
        self.pane_input_ms.is_some_and(|input_ms| {
            i128::from(input_ms) + i128::from(self.granularity_ms) >= i128::from(since_ms)
        })
    }
}

/// Errors from reading or updating a pane's typing-hold state.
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

    pub(crate) fn update<T>(
        runtime: &RuntimePaths,
        change: impl FnOnce(&mut Self) -> T,
    ) -> atomic::Result<T> {
        let path = runtime.typing_lock_path();
        let _lock = WorkspaceLock::acquire_with_timeout(&path, Duration::from_millis(250))
            .map_err(|error| atomic::AtomicErr::Io {
                path,
                source: io::Error::other(error),
            })?;
        let mut record = Self::load(runtime);
        let prior = record.clone();
        let result = change(&mut record);
        if record != prior {
            atomic::write_temp_then_rename_cache(&runtime.typing_path(), &record)?;
        }
        Ok(result)
    }

    pub(crate) fn set_tty(&mut self, pane: &PaneId, tty: PathBuf) {
        let entry = self.panes.entry(pane.clone()).or_default();
        if entry.tty.as_ref() != Some(&tty) {
            *entry = PaneInput {
                tty: Some(tty),
                quiet_until_ms: entry.quiet_until_ms,
                sent_quiet_until_ms: entry.sent_quiet_until_ms,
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
            let sample_ms = sample.atime_s.saturating_mul(1_000);
            if sample_ms >= entry.sent_quiet_until_ms {
                entry.unexcluded_input_ms = Some(
                    entry
                        .unexcluded_input_ms
                        .map_or(sample_ms, |prev| prev.max(sample_ms)),
                );
            }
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
        if input_ms >= entry.sent_quiet_until_ms {
            entry.unexcluded_input_ms = Some(
                entry
                    .unexcluded_input_ms
                    .map_or(input_ms, |prev| prev.max(input_ms)),
            );
        }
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
        entry.sent_quiet_until_ms = entry.sent_quiet_until_ms.max(until);
    }
}

fn tty_deadline(entry: &PaneInput, hold: Option<Duration>) -> Option<u64> {
    let hold_ms = u64::try_from(hold?.as_millis()).unwrap_or(u64::MAX);
    Some(entry.input_ms?.saturating_add(hold_ms))
}

fn tty_observed_input(entry: Option<&PaneInput>) -> ObservedInput {
    let typing_ms = entry.and_then(|entry| entry.input_ms);
    let pane_input_ms = entry.and_then(|entry| match (entry.input_ms, entry.unexcluded_input_ms) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    });
    ObservedInput {
        typing_ms,
        pane_input_ms,
        granularity_ms: STEP_MS,
    }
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
                crate::pane::attended_until(clients, input_ms, pane, hold?)
            }
        }
    }

    /// Sample any recorded tty for `pane`, observe it against `read_view` when a
    /// live client view is needed, and return both the corroborated typing
    /// instant (for `typing_hold`) and the latest non-RimZ-send pane input
    /// instant with its platform granularity margin.
    ///
    /// On Linux (`Self::uses_tty()`), the recorded `/dev/pts/N` tty is sampled
    /// before `read_view` so `TypingRecord::observe` sees
    /// `view_started_at >= sample.taken_at`. Because the pty inode's `atime`
    /// outlives a brief visit, Linux catches user input even after the viewer
    /// leaves or when `typing_hold` is off, while excluding RimZ's own writes
    /// via `sent_quiet_until_ms` and widening comparisons by `STEP_MS` (8 s)
    /// for Linux's `tty_update_time` granularity. When `pane` has no recorded
    /// tty (including a missing `typing.json`), `read_view` is skipped and any
    /// previously recorded instants in `typing.json` are returned directly.
    ///
    /// Outside Linux (`!Self::uses_tty()`), no per-pane tty `atime` is sampled:
    /// this reads attached-client activity clocks (tmux `client_activity`,
    /// Zellij plugin `UserAction`, 1 s granularity) for clients currently
    /// viewing `pane`. It therefore observes live viewers' input, and cannot
    /// detect input sent to `pane` after the viewer has already left or
    /// detached.
    pub(crate) fn observe_input(
        runtime: &RuntimePaths,
        pane: &PaneId,
        now_ms: u64,
        read_view: impl FnOnce() -> Result<super::ClientView, super::MuxErr>,
    ) -> Result<ObservedInput, TypingDeadlineErr> {
        if Self::uses_tty() {
            let record = TypingRecord::load_strict(runtime).map_err(TypingDeadlineErr::Record)?;
            if !record.has_tty(pane) {
                return Ok(tty_observed_input(record.panes.get(pane)));
            }
            let sample = record.sample(pane).map_err(TypingDeadlineErr::Sample)?;
            let started_at = Instant::now();
            let view = read_view().map_err(TypingDeadlineErr::View)?;
            let clients = view.typing_clients();
            let typing_view =
                TypingView::for_mux(pane.mux(), &clients, &view.presence.client_input_ms);
            TypingRecord::update(runtime, |record| {
                record.observe(pane, &sample, &typing_view, Some(started_at), now_ms);
                tty_observed_input(record.panes.get(pane))
            })
            .map_err(TypingDeadlineErr::Update)
        } else {
            let view = read_view().map_err(TypingDeadlineErr::View)?;
            let input_ms =
                crate::pane::attended_input_ms(&view.clients, &view.presence.client_input_ms, pane);
            Ok(ObservedInput {
                typing_ms: input_ms,
                pane_input_ms: input_ms,
                granularity_ms: CLIENT_CLOCK_GRANULARITY_MS,
            })
        }
    }

    /// Sample any recorded tty for `pane`, observe it against `read_view` when a
    /// live client view is needed, and return the pane's typing-hold deadline in
    /// Unix milliseconds.
    pub(crate) fn observe_deadline(
        runtime: &RuntimePaths,
        pane: &PaneId,
        hold: Duration,
        now_ms: u64,
        read_view: impl FnOnce() -> Result<super::ClientView, super::MuxErr>,
    ) -> Result<Option<u64>, TypingDeadlineErr> {
        Self::observe_input(runtime, pane, now_ms, read_view)
            .map(|observed| observed.deadline(Some(hold)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane() -> PaneId {
        PaneId::from_parts(MuxName::Tmux, "%1")
    }

    fn clients() -> Vec<ClientPaneView> {
        vec![ClientPaneView {
            client_id: MuxClientId::Tmux("human".into()),
            pane_id: pane(),
        }]
    }

    fn sample(atime_s: u64) -> TtySample {
        TtySample {
            tty: "/dev/pts/1".into(),
            atime_s,
            taken_at: Instant::now(),
            taken_at_ms: atime_s * 1_000,
        }
    }

    fn record() -> TypingRecord {
        TypingRecord {
            panes: HashMap::from([(
                pane(),
                PaneInput {
                    tty: Some("/dev/pts/1".into()),
                    atime_s: Some(10),
                    viewers: BTreeSet::from([clients()[0].client_id.clone()]),
                    ..Default::default()
                },
            )]),
        }
    }

    fn observe(record: &mut TypingRecord, atime_s: u64, clients: &[ClientPaneView], now_ms: u64) {
        let sample = sample(atime_s);
        record.observe(
            &pane(),
            &sample,
            &TypingView::Focused(clients),
            Some(sample.taken_at),
            now_ms,
        );
    }

    #[test]
    fn baseline_records_atime_and_viewers_without_counting_input() {
        let mut record = TypingRecord::default();
        record.set_tty(&pane(), "/dev/pts/1".into());
        observe(&mut record, 10, &clients(), 10_000);
        assert_eq!(
            record.panes.get(&pane()).map(|entry| (
                entry.atime_s,
                entry.viewers.clone(),
                entry.input_ms
            )),
            Some((
                Some(10),
                BTreeSet::from([clients()[0].client_id.clone()]),
                None
            ))
        );
    }

    #[test]
    fn samples_do_not_apply_after_the_tty_changes_or_the_entry_disappears() {
        let sample = sample(20);
        for mut record in [record(), TypingRecord::default()] {
            if record.panes.contains_key(&pane()) {
                record.set_tty(&pane(), "/dev/pts/2".into());
            }
            let prior = record.clone();
            let pending = record.observe(
                &pane(),
                &sample,
                &TypingView::Focused(&clients()),
                Some(sample.taken_at),
                20_000,
            );
            assert_eq!((pending, record == prior), (false, true));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unfocused_client_does_not_count_an_advance() {
        let mut record = record();
        let mut view = crate::mux::ClientView {
            clients: clients(),
            ..Default::default()
        };
        view.presence
            .unfocused_clients
            .insert(clients()[0].client_id.clone());
        observe(&mut record, 20, &view.typing_clients(), 20_000);
        let entry = &record.panes[&pane()];
        assert_eq!((entry.viewers.is_empty(), entry.input_ms), (true, None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_focus_return_is_an_arrival_without_a_pane_change() {
        let mut record = record();
        let mut view = crate::mux::ClientView {
            clients: clients(),
            ..Default::default()
        };
        view.presence
            .unfocused_clients
            .insert(clients()[0].client_id.clone());
        observe(&mut record, 10, &view.typing_clients(), 10_000);
        view.presence.unfocused_clients.clear();
        observe(&mut record, 20, &view.typing_clients(), 20_000);
        let entry = &record.panes[&pane()];
        assert_eq!((entry.quiet_until_ms, entry.input_ms), (28_000, None));
    }

    #[test]
    fn unreported_focus_needs_a_viewing_clients_clock_at_the_atime_minus_one_second() {
        let clients = clients();
        let actual = [None, Some(18_999), Some(19_000), Some(20_000)].map(|clock| {
            let mut record = record();
            let mut clocks = BTreeMap::from([(MuxClientId::Tmux("elsewhere".into()), 20_000)]);
            if let Some(clock) = clock {
                clocks.insert(clients[0].client_id.clone(), clock);
            }
            let sample = TtySample {
                taken_at_ms: 23_000,
                ..sample(20)
            };
            let pending = record.observe(
                &pane(),
                &sample,
                &TypingView::for_mux(MuxName::Zellij, &clients, &clocks),
                Some(sample.taken_at),
                23_000,
            );
            (pending, record.panes[&pane()].input_ms)
        });
        assert_eq!(
            actual,
            [
                (false, None),
                (false, None),
                (false, Some(20_000)),
                (false, Some(20_000))
            ]
        );
    }

    #[test]
    fn unreported_focus_waits_for_a_late_clock_only_within_the_stat_grace() {
        let clients = clients();
        let actual = [false, true].map(|late_clock| {
            let mut record = record();
            let mut clocks = BTreeMap::from([(clients[0].client_id.clone(), 18_999)]);
            let mut sample = TtySample {
                taken_at_ms: 21_999,
                ..sample(20)
            };
            let pending = record.observe(
                &pane(),
                &sample,
                &TypingView::for_mux(MuxName::Zellij, &clients, &clocks),
                Some(sample.taken_at),
                99_000,
            );
            let deferred = (
                pending,
                record.panes[&pane()].atime_s,
                record.panes[&pane()].input_ms,
            );
            if late_clock {
                clocks.insert(clients[0].client_id.clone(), 19_000);
            } else {
                sample.taken_at_ms = 22_000;
            }
            let pending = record.observe(
                &pane(),
                &sample,
                &TypingView::for_mux(MuxName::Zellij, &clients, &clocks),
                Some(sample.taken_at),
                100_000,
            );
            (
                deferred,
                pending,
                record.panes[&pane()].atime_s,
                record.panes[&pane()].input_ms,
            )
        });
        assert_eq!(
            actual,
            [
                ((true, Some(10), None), false, Some(20), None),
                ((true, Some(10), None), false, Some(20), Some(20_000)),
            ]
        );
    }

    #[test]
    fn viewed_advance_at_or_past_the_exclusion_counts() {
        let actual = [20, 21].map(|atime| {
            let mut record = record();
            record.panes.get_mut(&pane()).unwrap().quiet_until_ms = 20_000;
            observe(&mut record, atime, &clients(), 22_000);
            record.panes[&pane()].input_ms
        });
        assert_eq!(actual, [Some(20_000), Some(21_000)]);
    }

    #[test]
    fn departure_consumes_the_advance_without_counting_focus_out() {
        let mut record = record();
        observe(&mut record, 20, &[], 20_000);
        let entry = &record.panes[&pane()];
        assert_eq!(
            (entry.atime_s, entry.viewers.is_empty(), entry.input_ms),
            (Some(20), true, None)
        );
    }

    #[test]
    fn send_excludes_an_advance_below_the_raised_deadline() {
        let mut record = record();
        record.sent(&pane(), 20_000);
        record.sent(&pane(), 19_000);
        observe(&mut record, 27, &clients(), 27_000);
        let entry = &record.panes[&pane()];
        assert_eq!(
            (entry.atime_s, entry.quiet_until_ms, entry.input_ms),
            (Some(27), 28_000, None)
        );
    }

    #[test]
    fn arrival_excludes_the_same_observations_advance() {
        let mut record = record();
        record.panes.get_mut(&pane()).unwrap().viewers.clear();
        observe(&mut record, 20, &clients(), 20_000);
        let entry = &record.panes[&pane()];
        assert_eq!(
            (entry.atime_s, entry.quiet_until_ms, entry.input_ms),
            (Some(20), 28_000, None)
        );
    }

    #[test]
    fn pre_stat_view_leaves_an_advance_pending_until_a_fresh_read() {
        let mut record = record();
        let sample = sample(20);
        let pending = record.observe(
            &pane(),
            &sample,
            &TypingView::Focused(&clients()),
            Some(sample.taken_at - Duration::from_secs(1)),
            20_000,
        );
        let deferred = (
            pending,
            record.panes[&pane()].atime_s,
            record.panes[&pane()].input_ms,
        );
        let pending = record.observe(
            &pane(),
            &sample,
            &TypingView::Focused(&clients()),
            Some(sample.taken_at),
            20_000,
        );
        assert_eq!(
            (deferred, pending, record.panes[&pane()].input_ms),
            ((true, Some(10), None), false, Some(20_000))
        );
    }

    #[test]
    fn reapplying_a_view_does_not_move_its_arrival_exclusion() {
        let mut record = record();
        record.panes.get_mut(&pane()).unwrap().viewers.clear();
        observe(&mut record, 10, &clients(), 20_000);
        let prior = record.clone();
        observe(&mut record, 10, &clients(), 21_000);
        assert_eq!(
            (record.panes[&pane()].quiet_until_ms, record == prior),
            (28_000, true)
        );
    }

    #[test]
    fn counted_input_outlives_the_viewer_leaving() {
        let mut record = record();
        observe(&mut record, 20, &clients(), 20_000);
        observe(&mut record, 21, &[], 21_000);
        assert_eq!(
            InputSource::Tty(&record).deadline(&pane(), Some(Duration::from_secs(30))),
            Some(50_000)
        );
    }

    #[test]
    fn both_sources_share_the_hold_setting_but_not_the_input_rule() {
        let mut record = record();
        observe(&mut record, 20, &clients(), 20_000);
        let clients = clients();
        let clocks = BTreeMap::from([(clients[0].client_id.clone(), 25_000)]);
        let actual = [
            InputSource::Tty(&record),
            InputSource::ClientClocks {
                clients: &clients,
                input_ms: &clocks,
            },
        ]
        .map(|source| {
            [
                source.deadline(&pane(), Some(Duration::from_secs(30))),
                source.deadline(&pane(), None),
            ]
        });
        assert_eq!(actual, [[Some(50_000), None], [Some(55_000), None]]);
    }

    #[test]
    fn load_strict_treats_missing_as_empty_and_refuses_corrupt_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = RuntimePaths::under(
            crate::ids::WorkspaceId::from_project_root(dir.path()),
            dir.path(),
        )
        .expect("runtime");

        assert_eq!(
            TypingRecord::load_strict(&runtime).expect("missing is empty"),
            TypingRecord::default()
        );
        std::fs::create_dir_all(runtime.typing_path().parent().expect("parent")).expect("dir");
        std::fs::write(runtime.typing_path(), b"{broken").expect("write");
        assert!(
            TypingRecord::load_strict(&runtime).is_err(),
            "corrupt typing.json must fail strict load"
        );
    }

    #[test]
    fn has_tty_reflects_recorded_pane_tty() {
        let mut record = TypingRecord::default();
        assert!(!record.has_tty(&pane()));
        record.set_tty(&pane(), PathBuf::from("/dev/pts/42"));
        assert!(record.has_tty(&pane()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn observe_deadline_returns_recorded_deadline_without_tty_and_classifies_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = RuntimePaths::under(
            crate::ids::WorkspaceId::from_project_root(dir.path()),
            dir.path(),
        )
        .expect("runtime");
        let hold = Duration::from_secs(30);
        let mut view_calls = 0usize;
        let fail_view = || -> Result<crate::mux::ClientView, crate::mux::MuxErr> {
            Err(crate::mux::MuxErr::Command {
                program: "mux".to_owned(),
                args: "list-clients".to_owned(),
                stderr: "down".to_owned(),
            })
        };

        // Missing typing.json: Ok(None), no client_view read.
        let deadline = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
            view_calls += 1;
            Ok(crate::mux::ClientView::default())
        })
        .expect("missing record is ok");
        assert_eq!((deadline, view_calls), (None, 0));

        // Recorded input_ms without a tty: returns stored deadline without reading client_view.
        std::fs::create_dir_all(runtime.typing_path().parent().expect("parent")).expect("dir");
        let raw = serde_json::json!({
            "panes": {
                pane().to_string(): {
                    "tty": null, "atime_s": null, "viewers": [],
                    "quiet_until_ms": 0, "input_ms": 40_000
                }
            }
        });
        std::fs::write(
            runtime.typing_path(),
            serde_json::to_vec(&raw).expect("json"),
        )
        .expect("write");
        let deadline = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
            view_calls += 1;
            Ok(crate::mux::ClientView::default())
        })
        .expect("stored deadline");
        assert_eq!((deadline, view_calls), (Some(70_000), 0));

        // Corrupt typing.json -> Record error without reading client_view.
        std::fs::write(runtime.typing_path(), b"{broken").expect("corrupt");
        let err = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
            view_calls += 1;
            Ok(crate::mux::ClientView::default())
        })
        .unwrap_err();
        assert!(matches!(err, TypingDeadlineErr::Record(_)), "{err:?}");
        assert_eq!(view_calls, 0);

        // Missing tty path -> Sample error without reading client_view.
        TypingRecord::update(&runtime, |record| {
            record.set_tty(&pane(), dir.path().join("no-such-tty"));
        })
        .expect("write missing tty");
        let err = InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, || {
            view_calls += 1;
            Ok(crate::mux::ClientView::default())
        })
        .unwrap_err();
        assert!(matches!(err, TypingDeadlineErr::Sample(_)), "{err:?}");
        assert_eq!(view_calls, 0);

        // Existing tty path + failing read_view -> View error.
        let tty = dir.path().join("pane-tty");
        std::fs::write(&tty, b"").expect("tty");
        TypingRecord::update(&runtime, |record| {
            record.set_tty(&pane(), tty);
        })
        .expect("write tty");
        let err =
            InputSource::observe_deadline(&runtime, &pane(), hold, 50_000, fail_view).unwrap_err();
        assert!(matches!(err, TypingDeadlineErr::View(_)), "{err:?}");
    }

    #[test]
    fn unexcluded_input_tracks_unviewed_and_arrival_advances_while_excluding_rimz_sends() {
        // Departure / unviewed advance records unexcluded_input_ms without counting typing hold.
        let mut rec = record();
        observe(&mut rec, 20, &[], 20_000);
        let entry = &rec.panes[&pane()];
        assert_eq!(entry.input_ms, None);
        assert_eq!(entry.unexcluded_input_ms, Some(20_000));

        // Arrival quiet window suppresses `input_ms`, NOT `unexcluded_input_ms`.
        let mut arrived = record();
        arrived.panes.get_mut(&pane()).unwrap().viewers.clear();
        observe(&mut arrived, 20, &clients(), 20_000);
        assert_eq!(arrived.panes[&pane()].input_ms, None);
        assert_eq!(arrived.panes[&pane()].unexcluded_input_ms, Some(20_000));

        // RimZ's own `sent()` excludes both `input_ms` and `unexcluded_input_ms`.
        let mut sent = record();
        sent.sent(&pane(), 20_000);
        observe(&mut sent, 27, &clients(), 27_000);
        assert_eq!(sent.panes[&pane()].input_ms, None);
        assert_eq!(sent.panes[&pane()].unexcluded_input_ms, None);
        observe(&mut sent, 28, &[], 28_000);
        assert_eq!(sent.panes[&pane()].unexcluded_input_ms, Some(28_000));
    }

    #[test]
    fn observed_input_widens_ask_since_comparison_by_granularity_margin() {
        let observed = ObservedInput {
            typing_ms: None,
            pane_input_ms: Some(100_000),
            granularity_ms: STEP_MS,
        };
        assert!(observed.input_at_or_after(100_000));
        assert!(observed.input_at_or_after(107_999));
        assert!(observed.input_at_or_after(108_000));
        assert!(!observed.input_at_or_after(108_001));
    }
}
