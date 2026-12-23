//! Machine-global user prompt ledger for spend-session boundaries.
//!
//! Lifecycle hooks append one record when a human prompt starts a turn. Spend
//! aggregation reads the current and rotated files so only user input opens or
//! bridges the five-hour session window; every priced entry inside that window
//! still contributes to the tally.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::paths::logs_dir;
use crate::disk::rotating::IncrementalFold;
use crate::ids::AgentKind;

const NAME: &str = "user-inputs.log.jsonl";
const MAX_BYTES: u64 = 1_048_576;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UserInputRecord {
    pub at: Timestamp,
    pub kind: AgentKind,
    /// The agent's worktree/project root at prompt time, normalized lexical
    /// absolute — matched against [`super::SpendScope`] for the cockpit tally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PathBuf>,
}

pub(crate) fn append(record: &UserInputRecord) {
    append_in(&logs_dir(), record);
}

pub(crate) fn append_in(state_root: &Path, record: &UserInputRecord) {
    let mut record = record.clone();
    record.origin = record.origin.as_deref().and_then(|origin| {
        let origin = crate::utils::path::normalize_path_lexical(origin);
        origin.is_absolute().then_some(origin)
    });
    crate::disk::rotating::append(&log_path(state_root), MAX_BYTES, &record);
}

pub(super) struct UserInputLedger {
    fold: IncrementalFold<Arc<Vec<UserInputRecord>>>,
}

impl UserInputLedger {
    pub(super) fn new(state_root: &Path) -> Self {
        Self {
            fold: IncrementalFold::new(log_path(state_root)),
        }
    }

    pub(super) fn refresh(&mut self) -> Arc<Vec<UserInputRecord>> {
        Arc::clone(self.fold.refresh(|records, record| {
            Arc::make_mut(records).push(record);
        }))
    }
}

#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub fn load_in(state_root: &Path) -> Vec<UserInputRecord> {
    let mut ledger = UserInputLedger::new(state_root);
    let records = ledger.refresh();
    drop(ledger);
    Arc::unwrap_or_clone(records)
}

fn log_path(state_root: &Path) -> PathBuf {
    state_root.join(NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(at: i64, origin: Option<&str>) -> UserInputRecord {
        UserInputRecord {
            at: Timestamp::from_second(at).expect("timestamp"),
            kind: AgentKind::new_unchecked("codex"),
            origin: origin.map(PathBuf::from),
        }
    }

    #[test]
    fn append_load_round_trip_normalizes_absolute_origin() {
        let dir = tempfile::tempdir().expect("tempdir");

        append_in(dir.path(), &record(10, Some("/tmp/repo/../repo/worktree")));
        append_in(dir.path(), &record(20, Some("relative/worktree")));

        assert!(dir.path().join("user-inputs.log.jsonl").is_file());
        let mut ledger = UserInputLedger::new(dir.path());
        assert_eq!(
            ledger.refresh().as_slice(),
            &[record(10, Some("/tmp/repo/worktree")), record(20, None)]
        );
    }

    #[test]
    fn load_folds_rotated_then_current_and_skips_bad_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = log_path(dir.path());
        std::fs::create_dir_all(path.parent().expect("log parent")).expect("mkdir log parent");
        std::fs::write(
            crate::disk::rotating::rotated_path(&path),
            serde_json::to_string(&record(10, Some("/tmp/one"))).expect("json") + "\n",
        )
        .expect("write rotated");
        std::fs::write(
            path,
            "not json\n".to_owned()
                + &serde_json::to_string(&record(20, Some("/tmp/two"))).expect("json")
                + "\n",
        )
        .expect("write current");

        let mut ledger = UserInputLedger::new(dir.path());
        assert_eq!(
            ledger.refresh().as_slice(),
            &[record(10, Some("/tmp/one")), record(20, Some("/tmp/two"))]
        );
    }

    #[test]
    fn ledger_unchanged_avoids_reopen_and_append_reads_only_new_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = record(10, Some("/tmp/one"));
        let second = record(20, Some("/tmp/two"));
        append_in(dir.path(), &first);

        let mut ledger = UserInputLedger::new(dir.path());
        let before = crate::testkit::rotating_log_opens();
        assert_eq!(ledger.refresh().as_slice(), std::slice::from_ref(&first));
        assert_eq!(crate::testkit::rotating_log_opens() - before, 1);

        let unchanged_before = crate::testkit::rotating_log_opens();
        assert_eq!(ledger.refresh().as_slice(), std::slice::from_ref(&first));
        assert_eq!(crate::testkit::rotating_log_opens() - unchanged_before, 0);

        append_in(dir.path(), &second);
        let append_before = crate::testkit::rotating_log_opens();
        assert_eq!(
            ledger.refresh().as_slice(),
            &[first.clone(), second.clone()]
        );
        assert_eq!(crate::testkit::rotating_log_opens() - append_before, 1);

        let after_before = crate::testkit::rotating_log_opens();
        assert_eq!(ledger.refresh().as_slice(), &[first, second]);
        assert_eq!(crate::testkit::rotating_log_opens() - after_before, 0);
    }

    #[test]
    fn ledger_rotation_preserves_order_and_truncation_resets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = log_path(dir.path());
        let first = record(10, Some("/tmp/one"));
        let second = record(20, Some("/tmp/two"));
        let third = record(30, Some("/tmp/three"));
        append_in(dir.path(), &first);

        let mut ledger = UserInputLedger::new(dir.path());
        assert_eq!(ledger.refresh().as_slice(), std::slice::from_ref(&first));

        std::fs::rename(&path, crate::disk::rotating::rotated_path(&path)).expect("rotate");
        append_in(dir.path(), &second);
        assert_eq!(ledger.refresh().as_slice(), &[first.clone(), second]);

        let unchanged_before = crate::testkit::rotating_log_opens();
        assert_eq!(ledger.refresh().len(), 2);
        assert_eq!(crate::testkit::rotating_log_opens() - unchanged_before, 0);

        std::fs::write(&path, "").expect("truncate");
        assert_eq!(ledger.refresh().as_slice(), std::slice::from_ref(&first));

        append_in(dir.path(), &third);
        assert_eq!(ledger.refresh().as_slice(), &[first, third]);
    }
}
