//! Per-agent activity liveness heartbeat.
//!
//! A latency hint, not store truth. Named or mutating tool observations can enter the durable log;
//! anonymous progress need not. Queued hooks touch this heartbeat on every progress-proving event
//! (sampled nested Claude tool hooks move it at one-second grain per class while a script runs),
//! and snapshots and message delivery fold the freshest touch onto the row via
//! `AgentState::apply_activity`. The separate `tool_at` clock records root tool observations and
//! survives turn-boundary touches, feeding `AgentState::last_tool_at`. Readers of the tool clock
//! include the cache-timer request anchor in `agents/state.rs` (shared by keepalive, idle
//! compaction, sidebar cache clocks, and message delivery's cache-warmth checks in
//! `message/send.rs` and `message/premise.rs`, where a lost touch can read a warm cache as cold
//! and cost a cache write), the no-request alert in `agents/state.rs` (`unrequested_turn_alert`,
//! which counts a root tool since turn start as progress, so a lost touch only leaves the alert
//! raised until another progress signal lands), and the auto-continue progress test in
//! `harness/auto_continue.rs` (which grants a nudged turn a fresh retry allowance only when a root
//! tool observation follows the nudge, where a lost touch fails toward the cap and never causes
//! endless nudging).
//!
//! Both `at` and `tool_at` use the caller's observation time (hook ingress, not apply time).
//! Out-of-order observations never move either clock backward, so delayed hook application cannot
//! hide a newer turn-error marker.
//!
//! The file is overwritten in place (one per `(kind, agent_id)`), so a live
//! agent's touch never grows the directory, and a stale touch left by a dead
//! session is simply ignored: the rollup no longer carries that agent, so there
//! is nothing to fold it onto. `rimz gc` reaps the files ended sessions leave
//! behind, like the other runtime liveness files.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::debug;

use crate::disk::atomic;
use crate::disk::parse_cache::FileStamp;
use crate::disk::paths::RuntimePaths;
use crate::ids::{AgentKind, AgentSessionId};

/// One agent's most recent progress timestamp. The identity rides inside the
/// file so the reader can fold it onto the rollup; the filename is a digest of
/// the same identity, which keeps it filesystem-safe and collision-free for
/// arbitrary agent session ids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivity {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<ToolRepeat>,
}

/// One open run of consecutive identical tool calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRepeat {
    pub digest: String,
    /// Display name carried into the sidebar and `agents show`.
    pub tool: String,
    /// Consecutive identical calls, counting the first.
    pub count: u32,
    pub since: Timestamp,
}

/// How a progress event affects the open identical-tool run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolRun<'a> {
    /// Extend a matching run or open a new run at one.
    Call { tool: &'a str, digest: &'a str },
    /// Close the run on any other progress event.
    Reset,
}

fn activity_path(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update([0u8]);
    hasher.update(agent_id.as_bytes());
    let digest = hasher.finalize();
    let name: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    runtime.agent_activity_dir.join(format!("{name}.json"))
}

/// Record progress at `observed_at` for `(kind, agent_id)` and update its consecutive
/// identical-tool run. Cache-class atomic rename, like every other runtime
/// liveness file: the sidecar is rewritten on the next heartbeat, so
/// crash-durability buys nothing. Best-effort: a failed write only degrades the
/// liveness hint, never correctness, so callers log and continue.
///
/// Parallel tool calls in one assistant message can race their hook processes
/// and lose an increment. That undercounts and delays detection, which matches
/// this sidecar's best-effort posture; no correctness path reads the run. Two
/// hooks can also observe the attention threshold concurrently and emit the
/// same escalation diagnostic twice; diagnostics remain best-effort evidence.
pub fn touch(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    run: ToolRun<'_>,
    tool_used: bool,
    observed_at: Timestamp,
) -> Result<u32, atomic::AtomicErr> {
    let path = activity_path(runtime, kind, agent_id);
    let prior = read_one(path.clone());
    let at = prior
        .as_ref()
        .map_or(observed_at, |record| record.at.max(observed_at));
    let tool_at = prior
        .as_ref()
        .and_then(|record| record.tool_at)
        .max(tool_used.then_some(observed_at));
    let repeat = match run {
        ToolRun::Call { tool, digest } => match prior.and_then(|record| record.repeat) {
            Some(mut repeat) if repeat.digest == digest => {
                repeat.count = repeat.count.saturating_add(1);
                repeat.tool = tool.to_owned();
                Some(repeat)
            }
            _ => Some(ToolRepeat {
                digest: digest.to_owned(),
                tool: tool.to_owned(),
                count: 1,
                since: observed_at,
            }),
        },
        ToolRun::Reset => None,
    };
    let count = repeat.as_ref().map_or(0, |repeat| repeat.count);
    let record = AgentActivity {
        kind: AgentKind::new_unchecked(kind),
        agent_id: agent_id.into(),
        at,
        tool_at,
        repeat,
    };
    atomic::write_temp_then_rename_cache(&path, &record)?;
    Ok(count)
}

/// Advance only the tool clock for a non-progress tool event (a pre-tool
/// hook), leaving `at` and the repeated-tool run as the last progress touch
/// wrote them. Uses `observed_at` without regressing the clock. Without a prior
/// touch there is nothing to carry, so it skips.
pub fn touch_tool_clock(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    observed_at: Timestamp,
) -> Result<(), atomic::AtomicErr> {
    let path = activity_path(runtime, kind, agent_id);
    let Some(mut record) = read_one(path.clone()) else {
        return Ok(());
    };
    record.tool_at = record.tool_at.max(Some(observed_at));
    atomic::write_temp_then_rename_cache(&path, &record)
}

fn read_one(path: PathBuf) -> Option<AgentActivity> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<AgentActivity>(&bytes).ok()
}

/// Read one agent's activity heartbeat straight from disk, without consulting or
/// pruning `TOUCH_PARSE_CACHE`. One-shot callers such as message delivery use
/// this so they never evict another agent's cached entry on a shared thread.
/// Missing, unreadable, corrupt, or identity-mismatched files return `None`.
pub(crate) fn read_direct(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
) -> Option<AgentActivity> {
    read_one(activity_path(runtime, kind, agent_id))
        .filter(|record| record.kind == kind && record.agent_id == agent_id)
}

/// One parsed touch, gated by the stat that validated it. `record` is `None`
/// for a file that read or parsed as garbage, so a corrupt touch costs one
/// parse attempt, not one per tick.
struct ParsedTouch {
    stamp: FileStamp,
    record: Option<AgentActivity>,
}

thread_local! {
    /// Per-thread parse cache for the keyed read. Every touch lands via atomic
    /// rename of a temp file created while the old version is still linked, so
    /// each rewrite brings a new inode and the full `FileStamp` validates
    /// content even when two equal-length writes share one timestamp tick.
    /// The residual is the stamp's own: two rewrites inside one tick, the
    /// second reusing the cached version's freed inode at equal length, stay
    /// hidden until the next touch. Normal reads cost one stat per key;
    /// deferred caller checks retain the parse without metadata IO.
    /// Pruned to the queried key set on every read, so it stays bounded by
    /// the live agent set.
    static TOUCH_PARSE_CACHE: RefCell<HashMap<PathBuf, ParsedTouch>> =
        RefCell::new(HashMap::new());
}

/// Read activity touches for the live agent identities the caller already has.
/// This is the sidebar hot path: runtime activity files are disposable and may
/// outlive their sessions until `rimz gc`, so a keyed read avoids parsing a
/// directory full of stale sidecars on every renderer tick — and the per-key
/// stat gate (`TOUCH_PARSE_CACHE`) caps the steady-state cost at one stat
/// per key, re-parsing only a file whose full file stamp moved.
pub fn read_for_keys<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<AgentActivity> {
    read_for_keys_with_holds(
        runtime,
        keys.into_iter().map(|(kind, id)| (kind, id, false)),
    )
}

/// Deferred keys retain the last touch without a stat; cadence belongs to the caller.
pub(crate) fn read_for_keys_with_holds<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
) -> Vec<AgentActivity> {
    let mut seen = BTreeSet::new();
    TOUCH_PARSE_CACHE.with_borrow_mut(|cache| {
        let touches: Vec<AgentActivity> = keys
            .into_iter()
            .filter_map(|(kind, agent_id, deferred)| {
                let path = activity_path(runtime, kind, agent_id);
                if !seen.insert(path.clone()) {
                    return None;
                }
                if deferred {
                    return cache.get(&path).and_then(|parsed| parsed.record.clone());
                }
                let Ok(meta) = fs::metadata(&path) else {
                    // A vanished touch drops out of the cache with its file.
                    cache.remove(&path);
                    return None;
                };
                let stamp = FileStamp::from_metadata(&meta);
                match cache.get(&path) {
                    Some(parsed) if parsed.stamp == stamp => parsed.record.clone(),
                    _ => {
                        let record = read_one(path.clone());
                        cache.insert(
                            path,
                            ParsedTouch {
                                stamp,
                                record: record.clone(),
                            },
                        );
                        record
                    }
                }
            })
            .collect();
        // A dead agent's key stops being queried, so without this prune its
        // entry would outlive it for the thread's lifetime. Retaining to the
        // keys just served keeps the cache bounded by the live agent set —
        // the same discipline as the context sidecar cache.
        cache.retain(|path, _| seen.contains(path));
        touches
    })
}

/// Read every recorded activity touch. A missing dir, an unreadable file, or
/// malformed JSON is skipped — a liveness hint never blocks a snapshot.
pub fn read_all(runtime: &RuntimePaths) -> Vec<AgentActivity> {
    let entries = match fs::read_dir(&runtime.agent_activity_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            debug!(path = %runtime.agent_activity_dir.display(), error = %err, "agent-activity dir unreadable");
            return Vec::new();
        }
    };
    entries
        .flatten()
        .filter(|entry| {
            // Read only the canonical `<digest>.json`; skip the
            // `<digest>.json.tmp.<pid>.<nonce>` sibling an interrupted atomic
            // write can leave, which would otherwise deserialize as a second,
            // possibly staler, touch for the same identity.
            entry.path().extension().is_some_and(|ext| ext == "json")
        })
        .filter_map(|entry| read_one(entry.path()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;
    use tempfile::TempDir;

    fn runtime() -> (TempDir, RuntimePaths) {
        let dir = TempDir::new().expect("tempdir");
        let workspace_id = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime");
        (dir, runtime)
    }

    #[test]
    fn touch_then_read_round_trips_the_identity() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch");
        let all = read_all(&runtime);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kind, "claude");
        assert_eq!(all[0].agent_id, "sess-1");
        assert_eq!(all[0].repeat, None);
    }

    #[test]
    fn touch_records_observation_time() {
        let (_dir, runtime) = runtime();
        let observed_at: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
        touch(
            &runtime,
            "codex",
            "child",
            ToolRun::Call {
                tool: "Bash",
                digest: "same",
            },
            true,
            observed_at,
        )
        .unwrap();
        let record = read_all(&runtime).pop().unwrap();
        assert_eq!(record.at, observed_at);
        assert_eq!(record.tool_at, Some(observed_at));
        assert_eq!(record.repeat.unwrap().since, observed_at);
    }

    #[test]
    fn touch_clocks_do_not_regress_on_out_of_order_observations() {
        let (_dir, runtime) = runtime();
        let newer: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
        let older = newer - std::time::Duration::from_secs(1);
        let call = ToolRun::Call {
            tool: "Bash",
            digest: "same",
        };
        touch(&runtime, "codex", "child", call, true, newer).unwrap();
        touch_tool_clock(&runtime, "codex", "child", older).unwrap();
        let record = read_all(&runtime).pop().unwrap();
        assert_eq!(record.tool_at, Some(newer));
        assert_eq!(record.at, newer);
        touch(&runtime, "codex", "child", call, true, older).unwrap();
        let record = read_all(&runtime).pop().unwrap();
        assert_eq!(record.at, newer);
        assert_eq!(record.tool_at, Some(newer));
        assert_eq!(record.repeat.unwrap().count, 2);
        touch(&runtime, "codex", "child", ToolRun::Reset, false, older).unwrap();
        let record = read_all(&runtime).pop().unwrap();
        assert_eq!(record.at, newer);
        assert_eq!(record.tool_at, Some(newer));
        assert_eq!(record.repeat, None);
    }

    #[test]
    fn pre_tool_clock_records_observation_time() {
        let (_dir, runtime) = runtime();
        let observed_at: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
        touch(
            &runtime,
            "codex",
            "child",
            ToolRun::Reset,
            false,
            observed_at,
        )
        .unwrap();
        let tool_at = observed_at + std::time::Duration::from_secs(1);
        touch_tool_clock(&runtime, "codex", "child", tool_at).unwrap();
        let record = read_all(&runtime).pop().unwrap();
        assert_eq!(record.tool_at, Some(tool_at));
        assert_eq!(record.at, observed_at);
        touch_tool_clock(&runtime, "codex", "child", observed_at).unwrap();
        assert_eq!(read_all(&runtime).pop().unwrap().tool_at, Some(tool_at));
    }

    #[test]
    fn tool_run_extends_restarts_and_resets() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        let call = ToolRun::Call {
            tool: "Bash",
            digest: "same",
        };
        assert_eq!(
            touch(&runtime, "claude", "sess-1", call, true, at).unwrap(),
            1
        );
        assert_eq!(
            touch(&runtime, "claude", "sess-1", call, true, at).unwrap(),
            2
        );
        let tool_at = read_all(&runtime).pop().unwrap().tool_at;
        assert!(tool_at.is_some());
        let repeated = read_all(&runtime).pop().unwrap().repeat.unwrap();
        assert_eq!(repeated.tool, "Bash");
        assert_eq!(repeated.digest, "same");
        assert_eq!(repeated.count, 2);

        assert_eq!(
            touch(
                &runtime,
                "claude",
                "sess-1",
                ToolRun::Call {
                    tool: "Read",
                    digest: "different",
                },
                true,
                at,
            )
            .unwrap(),
            1
        );
        let restarted = read_all(&runtime).pop().unwrap().repeat.unwrap();
        assert_eq!(restarted.tool, "Read");
        assert_eq!(restarted.count, 1);

        assert_eq!(
            touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).unwrap(),
            0
        );
        assert_eq!(read_all(&runtime).pop().unwrap().repeat, None);
        assert!(read_all(&runtime).pop().unwrap().tool_at >= tool_at);
    }

    #[test]
    fn pre_tool_clock_keeps_the_repeated_tool_run_and_activity() {
        let (_dir, runtime) = runtime();
        let call = ToolRun::Call {
            tool: "Bash",
            digest: "same",
        };
        touch_tool_clock(&runtime, "claude", "sess-1", Timestamp::now()).unwrap();
        assert!(read_all(&runtime).is_empty(), "no prior touch to carry");
        for expected in 1..=3 {
            touch_tool_clock(&runtime, "claude", "sess-1", Timestamp::now()).unwrap();
            assert_eq!(
                touch(&runtime, "claude", "sess-1", call, true, Timestamp::now()).unwrap(),
                expected
            );
        }
        let post = read_all(&runtime).pop().unwrap();
        touch_tool_clock(&runtime, "claude", "sess-1", Timestamp::now()).unwrap();
        let pre = read_all(&runtime).pop().unwrap();
        assert_eq!((pre.at, pre.repeat), (post.at, post.repeat));
        assert!(pre.tool_at > post.tool_at);
    }

    #[test]
    fn anonymous_tool_clock_survives_stop_and_legacy_records() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, true, at).unwrap();
        let tool = read_all(&runtime).pop().unwrap();
        assert_eq!(tool.tool_at, Some(tool.at));
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).unwrap();
        assert_eq!(read_all(&runtime).pop().unwrap().tool_at, tool.tool_at);
        let legacy: AgentActivity = serde_json::from_str(
            r#"{"kind":"claude","agent_id":"sess-1","at":"2026-05-30T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(legacy.tool_at, None);
    }

    #[test]
    fn legacy_posture_fields_are_ignored() {
        let (_dir, runtime) = runtime();
        // Records older binaries wrote may carry posture-ish fields. They are
        // ignored so old runtime files still deserialize as liveness hints.
        std::fs::create_dir_all(&runtime.agent_activity_dir).expect("create activity dir");
        std::fs::write(
            runtime.agent_activity_dir.join("legacy.json"),
            br#"{"kind":"claude","agent_id":"sess-1","at":"2026-05-30T00:00:00Z","plan_mode":true,"posture":"plan"}"#,
        )
        .expect("write legacy record");
        let all = read_all(&runtime);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kind, "claude");
        assert_eq!(all[0].agent_id, "sess-1");
        assert_eq!(all[0].repeat, None);
    }

    #[test]
    fn touch_overwrites_in_place_per_identity() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch");
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch again");
        // One file per (kind, agent_id): the second touch overwrites the first.
        assert_eq!(read_all(&runtime).len(), 1);
        // A different identity gets its own file.
        touch(&runtime, "codex", "sess-1", ToolRun::Reset, false, at).expect("touch codex");
        assert_eq!(read_all(&runtime).len(), 2);
    }

    #[test]
    fn read_for_keys_reads_only_requested_identities() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-live", ToolRun::Reset, false, at).expect("touch live");
        touch(&runtime, "claude", "sess-stale", ToolRun::Reset, false, at).expect("touch stale");
        touch(&runtime, "codex", "sess-stale", ToolRun::Reset, false, at)
            .expect("touch other stale");

        let all = read_for_keys(&runtime, [("claude", "sess-live")]);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kind, "claude");
        assert_eq!(all[0].agent_id, "sess-live");
    }

    #[test]
    fn keyed_read_serves_an_unchanged_stat_from_cache() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch");
        let first = read_for_keys(&runtime, [("claude", "sess-1")]);
        assert_eq!(first.len(), 1);
        let original_at = first[0].at;

        // Rewrite the touch in place with a different identity but identical
        // length, restoring the original mtime: an in-place write keeps the
        // inode, so the file stamp is unchanged and the stat gate serves the
        // cached parse. A real touch never does this; it renames a new inode in.
        let path = activity_path(&runtime, "claude", "sess-1");
        let bytes = std::fs::read(&path).unwrap();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let swapped = String::from_utf8(bytes)
            .unwrap()
            .replace("sess-1", "sess-9");
        std::fs::write(&path, swapped).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_modified(mtime).unwrap();
        drop(f);
        let cached = read_for_keys(&runtime, [("claude", "sess-1")]);
        assert_eq!(cached[0].at, original_at);
        assert_eq!(
            cached[0].agent_id, "sess-1",
            "an unchanged file stamp serves the cached parse — one stat, no read"
        );

        // A moved mtime invalidates: the rewrite is now visible.
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_modified(mtime + std::time::Duration::from_secs(3))
            .unwrap();
        drop(f);
        let fresh = read_for_keys(&runtime, [("claude", "sess-1")]);
        assert_eq!(fresh[0].agent_id, "sess-9");
    }

    #[test]
    fn keyed_read_sees_an_atomic_rewrite_inside_one_timestamp_tick() {
        let (_dir, runtime) = runtime();
        let path = activity_path(&runtime, "claude", "sess-1");
        touch(
            &runtime,
            "claude",
            "sess-1",
            ToolRun::Reset,
            false,
            Timestamp::from_second(100).unwrap(),
        )
        .expect("first touch");
        read_for_keys(&runtime, [("claude", "sess-1")]);
        // Holding the first version open keeps its inode from being handed to
        // the replacement, as a filesystem may do once it is freed.
        let _first = std::fs::File::open(&path).unwrap();
        let first = std::fs::metadata(&path).unwrap();

        touch(
            &runtime,
            "claude",
            "sess-1",
            ToolRun::Reset,
            false,
            Timestamp::from_second(101).unwrap(),
        )
        .expect("second touch");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), first.len());
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_modified(first.modified().unwrap()).unwrap();
        drop(f);
        let second = std::fs::metadata(&path).unwrap();
        assert_eq!(
            (second.modified().unwrap(), second.len()),
            (first.modified().unwrap(), first.len()),
            "the rewrite forges the cached (mtime, len), as two writes inside one tick do"
        );

        let reread = read_for_keys(&runtime, [("claude", "sess-1")]);
        assert_eq!(
            reread[0].at,
            Timestamp::from_second(101).unwrap(),
            "the replacement's new inode invalidates the cached parse"
        );
    }

    #[test]
    fn keyed_read_prunes_cache_entries_for_keys_no_longer_queried() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-dead", ToolRun::Reset, false, at).expect("touch dead");
        touch(&runtime, "claude", "sess-live", ToolRun::Reset, false, at).expect("touch live");
        // Prime the cache with both keys, then drop the dead one from the
        // queried set — a dead agent leaving the snapshot.
        read_for_keys(&runtime, [("claude", "sess-dead"), ("claude", "sess-live")]);
        read_for_keys(&runtime, [("claude", "sess-live")]);

        // Rewrite the dead touch in place under an unchanged file stamp — the
        // same gate `keyed_read_serves_an_unchanged_stat_from_cache` proves
        // would serve a *cached* entry. Seeing the rewrite proves the entry
        // was pruned when its key left the queried set.
        let path = activity_path(&runtime, "claude", "sess-dead");
        let bytes = std::fs::read(&path).unwrap();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let swapped = String::from_utf8(bytes)
            .unwrap()
            .replace("sess-dead", "sess-201x");
        std::fs::write(&path, swapped).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_modified(mtime).unwrap();
        drop(f);

        let reread = read_for_keys(&runtime, [("claude", "sess-dead")]);
        assert_eq!(
            reread[0].agent_id, "sess-201x",
            "the pruned key re-parses from disk instead of serving the stale cache"
        );
    }

    #[test]
    fn read_all_skips_interrupted_write_temp_siblings() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch");
        let canonical = read_all(&runtime);
        assert_eq!(canonical.len(), 1);
        // An interrupted atomic write can leave a fully-valid-JSON
        // `<digest>.json.tmp.<pid>.<nonce>` sibling. It must not read back as a
        // second (possibly staler) touch for the same identity.
        let orphan = runtime
            .agent_activity_dir
            .join("deadbeefdeadbeef.json.tmp.1234.5678");
        std::fs::write(
            &orphan,
            serde_json::to_vec(&canonical[0]).expect("serialize"),
        )
        .expect("write orphan temp sibling");
        assert_eq!(
            read_all(&runtime).len(),
            1,
            "the .tmp sibling is filtered out by extension"
        );
    }

    #[test]
    fn read_all_skips_unreadable_files() {
        let (_dir, runtime) = runtime();
        let at = Timestamp::now();
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch");
        std::fs::write(
            runtime.agent_activity_dir.join("garbage.json"),
            b"{ not json",
        )
        .expect("write garbage");
        // The valid touch still reads back; the garbage file is skipped.
        assert_eq!(read_all(&runtime).len(), 1);
    }

    #[test]
    fn absent_dir_reads_empty() {
        let (_dir, runtime) = runtime();
        assert!(read_all(&runtime).is_empty());
    }

    #[test]
    fn read_direct_bypasses_and_preserves_the_parse_cache() {
        let (_dir, runtime) = runtime();
        assert_eq!(read_direct(&runtime, "claude", "sess-live"), None);

        let t1 = Timestamp::from_second(1_700_000_100).unwrap();
        let t2 = Timestamp::from_second(1_700_000_200).unwrap();
        touch(&runtime, "claude", "sess-live", ToolRun::Reset, true, t1).expect("touch live");
        touch(&runtime, "claude", "sess-other", ToolRun::Reset, true, t1).expect("touch other");
        // Prime TOUCH_PARSE_CACHE with both keys.
        read_for_keys(
            &runtime,
            [("claude", "sess-live"), ("claude", "sess-other")],
        );

        // Rewrite `sess-live` in place under an unchanged file stamp: a cached
        // read would keep `t1`, while `read_direct` reads straight from disk.
        let live_path = activity_path(&runtime, "claude", "sess-live");
        let live_mtime = std::fs::metadata(&live_path).unwrap().modified().unwrap();
        let live_bytes = std::fs::read_to_string(&live_path)
            .unwrap()
            .replace(&t1.to_string(), &t2.to_string());
        std::fs::write(&live_path, live_bytes).unwrap();
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&live_path)
            .unwrap();
        f.set_modified(live_mtime).unwrap();
        drop(f);

        let direct = read_direct(&runtime, "claude", "sess-live").expect("direct read");
        assert_eq!(direct.at, t2);
        assert_eq!(direct.tool_at, Some(t2));

        // Rewrite `sess-other` in place under an unchanged file stamp and query
        // it through `read_for_keys`: seeing the cached `sess-other` proves
        // `read_direct` did not prune `TOUCH_PARSE_CACHE`.
        let other_path = activity_path(&runtime, "claude", "sess-other");
        let other_mtime = std::fs::metadata(&other_path).unwrap().modified().unwrap();
        let other_swapped = std::fs::read_to_string(&other_path)
            .unwrap()
            .replace("sess-other", "sess-99999");
        std::fs::write(&other_path, other_swapped).unwrap();
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&other_path)
            .unwrap();
        f.set_modified(other_mtime).unwrap();
        drop(f);

        let cached_other = read_for_keys(&runtime, [("claude", "sess-other")]);
        assert_eq!(cached_other[0].agent_id, "sess-other");

        // Identity mismatch inside the file and corrupt JSON both read as None.
        assert_eq!(read_direct(&runtime, "claude", "sess-other"), None);
        std::fs::write(&live_path, b"{ not json").unwrap();
        assert_eq!(read_direct(&runtime, "claude", "sess-live"), None);
    }
}
