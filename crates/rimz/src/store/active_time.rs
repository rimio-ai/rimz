use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::disk::atomic;
use crate::disk::paths::RuntimePaths;
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::sidecar;

const RELEASE_INTERVAL: SignedDuration = SignedDuration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReleaseWatermark {
    credited_ms: u64,
    at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveTimeRecord {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default)]
    pub credited_ms: u64,
    pub last_progress: Timestamp,
    #[serde(default)]
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release: Option<ReleaseWatermark>,
}

impl ActiveTimeRecord {
    pub(crate) fn display_secs(&self, now: Timestamp, grace_secs: u32) -> u64 {
        let live_ms = if self.active {
            bounded_elapsed_ms(now, self.last_progress, grace_secs)
        } else {
            0
        };
        self.credited_ms.saturating_add(live_ms) / 1_000
    }

    fn credit_open_span(&mut self, at: Timestamp, grace_secs: u32) {
        self.credited_ms =
            self.credited_ms
                .saturating_add(bounded_elapsed_ms(at, self.last_progress, grace_secs));
    }
}

impl sidecar::SidecarRecord for ActiveTimeRecord {
    const FILE_PREFIX: &'static str = "active";

    fn kind(&self) -> &str {
        self.kind.as_str()
    }

    fn agent_id(&self) -> &str {
        self.agent_id.as_str()
    }
}

pub fn record_progress(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    at: Timestamp,
    grace_secs: u32,
) -> Result<u64, atomic::AtomicErr> {
    update_record(runtime, kind, agent_id, at, false, |record, existed| {
        if !existed {
            record.active = true;
            return true;
        }
        if at <= record.last_progress {
            return false;
        }
        if record.active {
            record.credit_open_span(at, grace_secs);
        } else {
            record.active = true;
        }
        record.last_progress = at;
        true
    })
    .map(|(_, released)| released)
}

pub(crate) fn record_pulse(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    at: Timestamp,
    grace_secs: u32,
) -> Result<(bool, u64), atomic::AtomicErr> {
    update_record(runtime, kind, agent_id, at, false, |record, existed| {
        if !existed || !record.active || at <= record.last_progress {
            return false;
        }
        record.credit_open_span(at, grace_secs);
        record.last_progress = at;
        true
    })
}

pub fn record_stop(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    at: Timestamp,
    grace_secs: u32,
) -> Result<u64, atomic::AtomicErr> {
    update_record(runtime, kind, agent_id, at, true, |record, existed| {
        if !existed || !record.active {
            return false;
        }
        record.credit_open_span(at, grace_secs);
        record.active = false;
        record.last_progress = record.last_progress.max(at);
        true
    })
    .map(|(_, released)| released)
}

fn bounded_elapsed_ms(later: Timestamp, earlier: Timestamp, grace_secs: u32) -> u64 {
    if later <= earlier {
        return 0;
    }
    let elapsed_ms = u64::try_from(
        later
            .as_millisecond()
            .saturating_sub(earlier.as_millisecond()),
    )
    .unwrap_or(0);
    elapsed_ms.min(u64::from(grace_secs).saturating_mul(1_000))
}

fn update_record(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    at: Timestamp,
    release_on_stop: bool,
    update: impl FnOnce(&mut ActiveTimeRecord, bool) -> bool,
) -> Result<(bool, u64), atomic::AtomicErr> {
    let mut released = 0;
    let changed = sidecar::update(
        runtime,
        &runtime.active_time_dir,
        kind,
        agent_id,
        |prior: Option<ActiveTimeRecord>| {
            let existed = prior.is_some();
            let mut record = prior.unwrap_or_else(|| ActiveTimeRecord {
                kind: AgentKind::new_unchecked(kind),
                agent_id: agent_id.into(),
                credited_ms: 0,
                last_progress: at,
                active: false,
                release: Some(ReleaseWatermark { credited_ms: 0, at }),
            });
            let watermark = *record.release.get_or_insert(ReleaseWatermark {
                credited_ms: record.credited_ms,
                at: at.max(record.last_progress),
            });
            let fresh = at > record.last_progress;
            let changed = update(&mut record, existed);
            if release_on_stop || (fresh && at.duration_since(watermark.at) >= RELEASE_INTERVAL) {
                released = record.credited_ms.saturating_sub(watermark.credited_ms);
                if changed || released > 0 {
                    record.release = Some(ReleaseWatermark {
                        credited_ms: record.credited_ms,
                        at: at.max(watermark.at).max(record.last_progress),
                    });
                }
            }
            (changed || released > 0).then_some(record)
        },
    )?;
    Ok((changed, released))
}

thread_local! {
    static ACTIVE_TIME_PARSE_CACHE:
        sidecar::ParseCache<ActiveTimeRecord> = sidecar::ParseCache::default();
}

pub fn read_for_keys<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<ActiveTimeRecord> {
    ACTIVE_TIME_PARSE_CACHE
        .with(|cache| sidecar::read_for_keys(&runtime.active_time_dir, keys, cache))
}

pub fn display_secs_for_keys<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str)>,
    now: Timestamp,
    grace_secs: u32,
) -> crate::agents::attribution::ActiveSecs {
    read_for_keys(runtime, keys)
        .into_iter()
        .map(|record| {
            let seconds = record.display_secs(now, grace_secs);
            ((record.kind, record.agent_id), seconds)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;
    use crate::ids::WorkspaceId;

    const GRACE: u32 = 180;

    fn runtime() -> (tempfile::TempDir, RuntimePaths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace_id = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime");
        (dir, runtime)
    }

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(seconds).expect("fixed timestamp")
    }

    fn record(runtime: &RuntimePaths) -> ActiveTimeRecord {
        read_for_keys(runtime, [("claude", "sess-1")])
            .into_iter()
            .next()
            .expect("active-time record")
    }

    #[test]
    fn working_spans_exclude_the_idle_gap() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();
        record_stop(&runtime, "claude", "sess-1", at(10), GRACE).unwrap();
        record_progress(&runtime, "claude", "sess-1", at(30), GRACE).unwrap();
        record_stop(&runtime, "claude", "sess-1", at(45), GRACE).unwrap();

        let record = record(&runtime);
        assert_eq!(record.display_secs(at(100), GRACE), 25);
        assert!(!record.active);
    }

    #[test]
    fn live_span_counts_to_the_grace_then_freezes() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();

        assert_eq!(record(&runtime).display_secs(at(100), GRACE), 100);
        assert_eq!(record(&runtime).display_secs(at(300), GRACE), 180);
        assert_eq!(record(&runtime).display_secs(at(600), GRACE), 180);
    }

    #[test]
    fn progress_after_long_silence_resumes_without_bridging_it() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();
        record_progress(&runtime, "claude", "sess-1", at(300), GRACE).unwrap();
        record_stop(&runtime, "claude", "sess-1", at(310), GRACE).unwrap();

        assert_eq!(record(&runtime).display_secs(at(900), GRACE), 190);
    }

    #[test]
    fn pulse_requires_an_open_span() {
        let (_dir, runtime) = runtime();
        assert!(
            !record_pulse(&runtime, "claude", "sess-1", at(10), GRACE)
                .unwrap()
                .0
        );
        assert!(
            read_for_keys(&runtime, [("claude", "sess-1")])
                .into_iter()
                .next()
                .is_none()
        );

        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();
        record_stop(&runtime, "claude", "sess-1", at(5), GRACE).unwrap();
        assert!(
            !record_pulse(&runtime, "claude", "sess-1", at(10), GRACE)
                .unwrap()
                .0
        );
        assert_eq!(record(&runtime).credited_ms, 5_000);
    }

    #[test]
    fn pulse_credits_and_advances_an_open_span() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();

        assert!(
            record_pulse(&runtime, "claude", "sess-1", at(10), GRACE)
                .unwrap()
                .0
        );
        let record = record(&runtime);
        assert_eq!(record.credited_ms, 10_000);
        assert_eq!(record.last_progress, at(10));
        assert!(record.active);
    }

    #[test]
    fn stale_pulse_is_a_no_op() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(10), GRACE).unwrap();

        assert!(
            !record_pulse(&runtime, "claude", "sess-1", at(5), GRACE)
                .unwrap()
                .0
        );
        let record = record(&runtime);
        assert_eq!(record.credited_ms, 0);
        assert_eq!(record.last_progress, at(10));
    }

    #[test]
    fn stop_duplicates_and_stale_progress_do_not_change_credit() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(10), GRACE).unwrap();
        record_progress(&runtime, "claude", "sess-1", at(10), GRACE).unwrap();
        record_progress(&runtime, "claude", "sess-1", at(5), GRACE).unwrap();
        record_stop(&runtime, "claude", "sess-1", at(20), GRACE).unwrap();
        record_stop(&runtime, "claude", "sess-1", at(30), GRACE).unwrap();
        record_progress(&runtime, "claude", "sess-1", at(20), GRACE).unwrap();

        let record = record(&runtime);
        assert_eq!(record.display_secs(at(100), GRACE), 10);
        assert_eq!(record.last_progress, at(20));
        assert!(!record.active);
    }

    #[test]
    fn stale_stop_freezes_without_moving_the_clock_backwards() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(10), GRACE).unwrap();
        record_progress(&runtime, "claude", "sess-1", at(20), GRACE).unwrap();
        record_stop(&runtime, "claude", "sess-1", at(15), GRACE).unwrap();

        let record = record(&runtime);
        assert_eq!(record.credited_ms, 10_000);
        assert_eq!(record.last_progress, at(20));
        assert!(!record.active);
    }

    #[test]
    fn concurrent_progress_updates_keep_the_full_monotonic_span() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();
        let lock_name = format!("active.{}.lock", sidecar::digest("claude", "sess-1"));
        assert!(runtime.lock_path(&lock_name).exists());
        assert!(!runtime.active_time_dir.join(&lock_name).exists());
        let runtime = Arc::new(runtime);
        let barrier = Arc::new(Barrier::new(17));
        let threads = (1..=16)
            .map(|second| {
                let runtime = Arc::clone(&runtime);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    record_progress(&runtime, "claude", "sess-1", at(second), GRACE).unwrap()
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let released: u64 = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum();

        let record = record(&runtime);
        assert_eq!(record.credited_ms, 16_000);
        assert_eq!(record.last_progress, at(16));
        let released = released + record_stop(&runtime, "claude", "sess-1", at(17), GRACE).unwrap();
        assert_eq!(released, 17_000, "concurrent credit must be released once");
    }

    #[test]
    fn stop_releases_all_unreleased_credit_once() {
        let (_dir, runtime) = runtime();
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap(),
            0
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(10), GRACE).unwrap(),
            0
        );
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(15), GRACE).unwrap(),
            15_000
        );
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(20), GRACE).unwrap(),
            0
        );
    }

    #[test]
    fn progress_and_pulse_release_at_ten_minutes_and_reset_the_watermark() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), 1_000).unwrap();
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(599), 1_000).unwrap(),
            0
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(600), 1_000).unwrap(),
            600_000
        );
        assert_eq!(
            record_pulse(&runtime, "claude", "sess-1", at(1_199), 1_000).unwrap(),
            (true, 0)
        );
        assert_eq!(
            record_pulse(&runtime, "claude", "sess-1", at(1_201), 1_000).unwrap(),
            (true, 601_000)
        );
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(1_202), 1_000).unwrap(),
            1_000
        );
    }

    #[test]
    fn stale_progress_waits_but_a_stale_stop_releases_pending_credit() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();
        record_progress(&runtime, "claude", "sess-1", at(120), GRACE).unwrap();
        for second in [120, 60] {
            assert_eq!(
                record_progress(&runtime, "claude", "sess-1", at(second), GRACE).unwrap(),
                0
            );
            assert_eq!(
                record_pulse(&runtime, "claude", "sess-1", at(second), GRACE).unwrap(),
                (false, 0)
            );
        }
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(60), GRACE).unwrap(),
            120_000,
            "a stop stamped before the last progress still releases"
        );
        for second in [120, 130] {
            assert_eq!(
                record_stop(&runtime, "claude", "sess-1", at(second), GRACE).unwrap(),
                0
            );
        }
        assert_eq!(record(&runtime).credited_ms, 120_000);
    }

    #[test]
    fn legacy_sidecar_takes_prior_credit_as_already_released() {
        let (_dir, runtime) = runtime();
        std::fs::create_dir_all(&runtime.active_time_dir).unwrap();
        let path = sidecar::path(&runtime.active_time_dir, "active", "claude", "sess-1");
        std::fs::write(path, br#"{"kind":"claude","agent_id":"sess-1","credited_ms":600000,"last_progress":"1970-01-01T00:10:00Z","active":true}"#).unwrap();
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(610), GRACE).unwrap(),
            10_000
        );
        assert_eq!(record(&runtime).credited_ms, 610_000);
        record_progress(&runtime, "claude", "sess-1", at(620), GRACE).unwrap();
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(630), GRACE).unwrap(),
            10_000
        );
    }

    #[test]
    fn record_survives_a_fresh_read_and_ignores_unknown_fields() {
        let (_dir, runtime) = runtime();
        std::fs::create_dir_all(&runtime.active_time_dir).unwrap();
        let path = sidecar::path(
            &runtime.active_time_dir,
            <ActiveTimeRecord as sidecar::SidecarRecord>::FILE_PREFIX,
            "claude",
            "sess-1",
        );
        std::fs::write(
            path,
            br#"{"kind":"claude","agent_id":"sess-1","last_progress":"1970-01-01T00:00:10Z","legacy":true}"#,
        )
        .unwrap();

        let record = record(&runtime);
        assert_eq!(record.credited_ms, 0);
        assert!(!record.active);
        assert_eq!(record.last_progress, at(10));
    }

    #[test]
    fn keyed_read_uses_the_canonical_file_and_skips_temp_siblings() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();
        let orphan = runtime
            .active_time_dir
            .join("active.deadbeef.json.tmp.1234.5678");
        std::fs::write(
            orphan,
            br#"{"kind":"claude","agent_id":"sess-1","credited_ms":999000,"last_progress":"1970-01-01T00:00:00Z","active":false}"#,
        )
        .unwrap();

        assert_eq!(record(&runtime).credited_ms, 0);
    }

    #[test]
    fn out_of_order_stop_does_not_move_release_clock_backward() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), 1_000).unwrap();
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(600), 1_000).unwrap(),
            600_000
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(650), 1_000).unwrap(),
            0
        );
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(500), 1_000).unwrap(),
            50_000
        );
        assert_eq!(
            record(&runtime).release,
            Some(ReleaseWatermark {
                credited_ms: 650_000,
                at: at(650),
            })
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(700), 1_000).unwrap(),
            0
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(1_150), 1_000).unwrap(),
            0
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(1_250), 1_000).unwrap(),
            550_000
        );
    }

    #[test]
    fn no_op_pulse_on_legacy_record_does_not_rewrite_or_report_change() {
        let (_dir, runtime) = runtime();
        std::fs::create_dir_all(&runtime.active_time_dir).unwrap();
        let path = sidecar::path(&runtime.active_time_dir, "active", "claude", "sess-1");
        let raw = br#"{"kind":"claude","agent_id":"sess-1","credited_ms":600000,"last_progress":"1970-01-01T00:10:00Z","active":false}  "#;
        std::fs::write(&path, raw).unwrap();

        assert_eq!(
            record_pulse(&runtime, "claude", "sess-1", at(605), GRACE).unwrap(),
            (false, 0)
        );
        assert_eq!(std::fs::read(&path).unwrap(), raw);

        let active_raw = br#"{"kind":"claude","agent_id":"sess-1","credited_ms":600000,"last_progress":"1970-01-01T00:10:00Z","active":true}  "#;
        std::fs::write(&path, active_raw).unwrap();
        assert_eq!(
            record_pulse(&runtime, "claude", "sess-1", at(500), GRACE).unwrap(),
            (false, 0)
        );
        assert_eq!(std::fs::read(&path).unwrap(), active_raw);
    }

    #[test]
    fn progress_after_ten_idle_minutes_advances_release_watermark() {
        let (_dir, runtime) = runtime();
        record_progress(&runtime, "claude", "sess-1", at(0), GRACE).unwrap();
        assert_eq!(
            record_stop(&runtime, "claude", "sess-1", at(10), GRACE).unwrap(),
            10_000
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(700), GRACE).unwrap(),
            0
        );
        assert_eq!(
            record(&runtime).release,
            Some(ReleaseWatermark {
                credited_ms: 10_000,
                at: at(700),
            })
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(701), GRACE).unwrap(),
            0
        );
        assert_eq!(
            record_pulse(&runtime, "claude", "sess-1", at(702), GRACE).unwrap(),
            (true, 0)
        );
        assert_eq!(
            record_progress(&runtime, "claude", "sess-1", at(1_300), 1_000).unwrap(),
            600_000
        );
    }
}
