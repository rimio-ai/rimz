use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic;
use crate::disk::lock::{self, WorkspaceLock};
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, AskId, MuxClientId};

const AUTO_APPROVE_VERSION: u32 = 1;
const CLAIM_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Debug, thiserror::Error)]
pub enum AutoApproveStoreErr {
    #[error(transparent)]
    Lock(#[from] lock::LockErr),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error("reading auto-approve claims at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("corrupt auto-approve claims at {path}: {source}")]
    Corrupt {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported auto-approve claims version {version} at {path}")]
    UnsupportedVersion { path: PathBuf, version: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoApproveClaim {
    pub ask_id: AskId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub claimed_at: Timestamp,
    /// Set under the pane write lock immediately before the first keystroke
    /// (and cleared if a post-`mark_sent` check aborts or the first keystroke
    /// fails with nothing typed). Hook transcript writers attribute RimZ origin
    /// only when this marker is true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keys_sent: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoApproveRestart {
    pub at: Timestamp,
    pub viewers: Option<BTreeSet<MuxClientId>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutoApproveState {
    pub claims: Vec<AutoApproveClaim>,
    pub restarts: BTreeMap<AskId, Timestamp>,
    pub restart_viewers: BTreeMap<AskId, BTreeSet<MuxClientId>>,
}

#[derive(Serialize, Deserialize)]
struct AutoApproveRecord {
    version: u32,
    claims: Vec<AutoApproveClaim>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    restarts: BTreeMap<AskId, Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    restart_viewers: BTreeMap<AskId, BTreeSet<MuxClientId>>,
}

fn write_record(paths: &StatePaths, state: AutoApproveState) -> Result<(), AutoApproveStoreErr> {
    atomic::write_temp_then_rename(
        &paths.auto_approve_claims,
        &AutoApproveRecord {
            version: AUTO_APPROVE_VERSION,
            claims: state.claims,
            restarts: state.restarts,
            restart_viewers: state.restart_viewers,
        },
    )?;
    Ok(())
}

fn prune_restarts(
    restarts: &mut BTreeMap<AskId, Timestamp>,
    restart_viewers: &mut BTreeMap<AskId, BTreeSet<MuxClientId>>,
    now: Timestamp,
) {
    let retention_secs = CLAIM_RETENTION.as_secs() as i64;
    restarts.retain(|_, at| now.duration_since(*at).as_secs() < retention_secs);
    restart_viewers.retain(|ask_id, _| restarts.contains_key(ask_id));
}

/// Strict lock-free read of durable auto-approve claims and restart floors.
/// Absent file reads as empty; unreadable, corrupt, or unknown-version files
/// fail closed.
pub fn read_strict(paths: &StatePaths) -> Result<AutoApproveState, AutoApproveStoreErr> {
    let path = &paths.auto_approve_claims;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(AutoApproveState::default()),
        Err(source) => {
            return Err(AutoApproveStoreErr::Io {
                path: path.clone(),
                source,
            });
        }
    };
    let record: AutoApproveRecord =
        serde_json::from_slice(&bytes).map_err(|source| AutoApproveStoreErr::Corrupt {
            path: path.clone(),
            source,
        })?;
    if record.version != AUTO_APPROVE_VERSION {
        return Err(AutoApproveStoreErr::UnsupportedVersion {
            path: path.clone(),
            version: record.version,
        });
    }
    Ok(AutoApproveState {
        claims: record.claims,
        restarts: record.restarts,
        restart_viewers: record.restart_viewers,
    })
}

/// Whether `ask_id` carries a durable auto-approve claim whose keys were sent.
/// Hook transcript writers call this best-effort so a claim whose press sent
/// nothing leaves the user's later answer attributed to the user; callers
/// guarding pane sends must use [`read_strict`] or [`claim`] so unreadable
/// records fail closed.
pub fn is_sent(paths: &StatePaths, ask_id: &AskId) -> bool {
    match read_strict(paths) {
        Ok(state) => state
            .claims
            .iter()
            .any(|claim| claim.ask_id == *ask_id && claim.keys_sent),
        Err(error) => {
            tracing::warn!(
                %error,
                path = %paths.auto_approve_claims.display(),
                "auto-approve claims unreadable",
            );
            false
        }
    }
}

/// Drop a provisional (unsettled) reservation for `ask_id` before any keystroke
/// is sent, optionally recording `restart` (a monotonic restart floor and, on a
/// viewer-change hold, the live viewer set) in the same atomic write. Refuses
/// to drop or restart an already-settled (`!provisional`) claim. Callers must
/// never invoke this once a keystroke may have reached the pane.
pub fn release(
    paths: &StatePaths,
    ask_id: &AskId,
    restart: Option<AutoApproveRestart>,
) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut state = read_strict(paths)?;
    if state
        .claims
        .iter()
        .any(|claim| claim.ask_id == *ask_id && !claim.provisional)
    {
        return Ok(false);
    }
    let before = state.claims.len();
    state.claims.retain(|claim| claim.ask_id != *ask_id);
    let dropped = state.claims.len() != before;
    if let Some(restart) = restart {
        let at = restart.at;
        prune_restarts(&mut state.restarts, &mut state.restart_viewers, at);
        state
            .restarts
            .entry(ask_id.clone())
            .and_modify(|prev| *prev = (*prev).max(at))
            .or_insert(at);
        if let Some(viewers) = restart.viewers {
            state.restart_viewers.insert(ask_id.clone(), viewers);
        }
        write_record(paths, state)?;
        return Ok(true);
    }
    if !dropped {
        return Ok(false);
    }
    write_record(paths, state)?;
    Ok(true)
}

/// Mark an existing claim for `ask_id` as sending keys, persisted immediately
/// before the post-lock hold re-sample and first keystroke so racing hook
/// transcript writers attribute RimZ origin. Preserves `provisional` so a
/// racing host fold cannot cache the reservation before the re-sample commits.
pub fn mark_sent(paths: &StatePaths, ask_id: &AskId) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut state = read_strict(paths)?;
    let Some(claim) = state
        .claims
        .iter_mut()
        .find(|claim| claim.ask_id == *ask_id)
    else {
        return Ok(false);
    };
    if claim.keys_sent {
        return Ok(true);
    }
    claim.keys_sent = true;
    write_record(paths, state)?;
    Ok(true)
}

pub fn settle(
    paths: &StatePaths,
    ask_id: &AskId,
    keys_sent: bool,
) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut state = read_strict(paths)?;
    let Some(claim) = state
        .claims
        .iter_mut()
        .find(|claim| claim.ask_id == *ask_id)
    else {
        return Ok(false);
    };
    let restart_removed =
        state.restarts.remove(ask_id).is_some() | state.restart_viewers.remove(ask_id).is_some();
    if claim.keys_sent == keys_sent && !claim.provisional && !restart_removed {
        return Ok(true);
    }
    claim.keys_sent = keys_sent;
    claim.provisional = false;
    write_record(paths, state)?;
    Ok(true)
}

/// Record a durable once mark for `claim.ask_id` under the workspace lock.
/// Returns `Ok(true)` when this caller won the claim, `Ok(false)` when already
/// claimed, and `Err` when the lock or claim record cannot be read or written.
pub fn claim(paths: &StatePaths, claim: AutoApproveClaim) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut state = read_strict(paths)?;
    if state
        .claims
        .iter()
        .any(|existing| existing.ask_id == claim.ask_id)
    {
        return Ok(false);
    }
    let retention_secs = CLAIM_RETENTION.as_secs() as i64;
    state.claims.retain(|existing| {
        claim
            .claimed_at
            .duration_since(existing.claimed_at)
            .as_secs()
            < retention_secs
    });
    prune_restarts(
        &mut state.restarts,
        &mut state.restart_viewers,
        claim.claimed_at,
    );
    if !claim.provisional {
        state.restarts.remove(&claim.ask_id);
        state.restart_viewers.remove(&claim.ask_id);
    }
    state.claims.push(claim);
    write_record(paths, state)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use super::*;
    use crate::disk::paths::RuntimePaths;
    use crate::ids::WorkspaceId;
    use crate::store::Store;

    fn test_paths(dir: &std::path::Path) -> (StatePaths, RuntimePaths) {
        let ws = WorkspaceId::from_project_root(dir);
        let state = StatePaths::under(ws.clone(), &dir.join("state")).expect("state paths");
        let runtime = RuntimePaths::under(ws, &dir.join("runtime")).expect("runtime paths");
        (state, runtime)
    }

    fn ask_id(hex16: &str) -> AskId {
        AskId::parse(&format!("ask_{hex16}")).expect("ask id")
    }

    fn restart_at(at: Timestamp) -> AutoApproveRestart {
        AutoApproveRestart { at, viewers: None }
    }

    fn make_claim(hex16: &str, at: Timestamp) -> AutoApproveClaim {
        AutoApproveClaim {
            ask_id: ask_id(hex16),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("sess-1"),
            claimed_at: at,
            keys_sent: false,
            provisional: false,
        }
    }

    #[test]
    fn claim_wins_once_survives_reload_and_second_claim_returns_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let now = Timestamp::from_second(1_700_000_000).expect("ts");
        let ask = ask_id("0000000000000001");

        let empty = read_strict(&paths).expect("missing reads empty");
        assert!(empty.claims.is_empty() && empty.restarts.is_empty());
        assert!(!is_sent(&paths, &ask));

        assert!(
            claim(&paths, make_claim("0000000000000001", now)).expect("first claim"),
            "first claim must win"
        );
        assert!(!is_sent(&paths, &ask), "unsent reservation is not sent");
        assert_eq!(
            read_strict(&paths).expect("reload").claims,
            vec![make_claim("0000000000000001", now)]
        );

        let before = std::fs::read(&paths.auto_approve_claims).expect("file exists");
        assert!(
            !std::str::from_utf8(&before)
                .expect("utf8")
                .contains("restarts"),
            "empty restarts map is omitted on disk"
        );
        assert!(
            !claim(
                &paths,
                make_claim("0000000000000001", now + Duration::from_secs(5))
            )
            .expect("second claim"),
            "second claim for same ask must return false"
        );
        assert_eq!(
            std::fs::read(&paths.auto_approve_claims).expect("file unchanged"),
            before
        );
    }

    #[test]
    fn release_mark_sent_settle_and_restart_clock_preserve_invariants() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let now = Timestamp::from_second(1_700_000_000).expect("ts");
        let ask = ask_id("0000000000000009");

        let mut prov = make_claim("0000000000000009", now);
        prov.provisional = true;
        assert!(claim(&paths, prov.clone()).expect("claim"));
        assert!(!is_sent(&paths, &ask));
        assert!(release(&paths, &ask, None).expect("release unsent"));
        assert!(
            read_strict(&paths)
                .expect("empty after release")
                .claims
                .is_empty()
        );

        // Re-claiming provisionally: `mark_sent` sets `keys_sent` while keeping `provisional: true`
        // until `settle` commits.
        assert!(claim(&paths, prov).expect("provisional claim"));
        assert!(mark_sent(&paths, &ask).expect("mark sent"));
        assert!(is_sent(&paths, &ask));
        let state = read_strict(&paths).expect("read");
        assert_eq!(state.claims.len(), 1);
        assert!(state.claims[0].keys_sent && state.claims[0].provisional);

        // `settle(..., true)` clears `provisional` while keeping `keys_sent: true`, and `release`
        // refuses once settled.
        assert!(settle(&paths, &ask, true).expect("settle sent"));
        let state = read_strict(&paths).expect("read after settle(true)");
        assert!(state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(
            !release(&paths, &ask, None).expect("settled claim must not be released"),
            "settled claim must remain durable"
        );
        assert!(
            !release(
                &paths,
                &ask,
                Some(restart_at(now + Duration::from_secs(10)))
            )
            .expect("restart refused"),
            "release must refuse a settled sent claim"
        );

        // `settle(..., false)` clears `keys_sent` without dropping the durable settled claim.
        assert!(settle(&paths, &ask, false).expect("settle unsent"));
        assert!(!is_sent(&paths, &ask));
        let state = read_strict(&paths).expect("read after settle(false)");
        assert_eq!(state.claims.len(), 1);
        assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(
            !release(
                &paths,
                &ask,
                Some(restart_at(now + Duration::from_secs(10)))
            )
            .expect("restart refused on settled"),
            "release must refuse an already-settled unsent claim"
        );

        // `release(..., Some(at))` drops a provisional claim (before or after `mark_sent`) and
        // records a monotonic restart floor; `settle` removes the floor on settlement.
        let ask2 = ask_id("000000000000000a");
        let mut prov2 = make_claim("000000000000000a", now);
        prov2.provisional = true;
        assert!(claim(&paths, prov2.clone()).expect("prov2 claim"));
        let t1 = now + Duration::from_secs(30);
        assert!(release(&paths, &ask2, Some(restart_at(t1))).expect("release with restart"));
        let state = read_strict(&paths).expect("read after restart");
        assert!(state.claims.iter().all(|c| c.ask_id != ask2));
        assert_eq!(state.restarts.get(&ask2), Some(&t1));

        // Older timestamp does not regress the restart floor.
        assert!(release(&paths, &ask2, Some(restart_at(now))).expect("older restart"));
        assert_eq!(
            read_strict(&paths).expect("read").restarts.get(&ask2),
            Some(&t1)
        );

        // Post-`mark_sent` focus hold drops the claim and advances the floor atomically.
        let t2 = now + Duration::from_secs(400);
        assert!(claim(&paths, prov2.clone()).expect("reclaim prov2"));
        assert!(mark_sent(&paths, &ask2).expect("mark sent ask2"));
        assert!(is_sent(&paths, &ask2));
        assert!(release(&paths, &ask2, Some(restart_at(t2))).expect("restart before send"));
        assert!(!is_sent(&paths, &ask2));
        let state = read_strict(&paths).expect("read after post-mark_sent restart");
        assert!(state.claims.iter().all(|c| c.ask_id != ask2));
        assert_eq!(state.restarts.get(&ask2), Some(&t2));

        // Transient post-`mark_sent` hold (`release(..., None)`) keeps the prior restart floor.
        assert!(claim(&paths, prov2.clone()).expect("reclaim prov2 again"));
        assert!(mark_sent(&paths, &ask2).expect("mark sent ask2 again"));
        assert!(release(&paths, &ask2, None).expect("release before send"));
        assert!(!is_sent(&paths, &ask2));
        let state = read_strict(&paths).expect("read after post-mark_sent release");
        assert!(state.claims.iter().all(|c| c.ask_id != ask2));
        assert_eq!(state.restarts.get(&ask2), Some(&t2));

        // Settling via `settle(..., true)` removes the restart floor.
        assert!(claim(&paths, prov2).expect("reclaim prov2 final"));
        assert!(mark_sent(&paths, &ask2).expect("mark sent final"));
        assert!(settle(&paths, &ask2, true).expect("settle sent final"));
        let state = read_strict(&paths).expect("read after final settle");
        assert!(!state.restarts.contains_key(&ask2));
    }

    #[test]
    fn corrupt_or_unknown_version_claim_store_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let now = Timestamp::from_second(1_700_000_000).expect("ts");
        std::fs::create_dir_all(paths.auto_approve_claims.parent().expect("parent")).expect("dir");

        std::fs::write(&paths.auto_approve_claims, b"{not valid json").expect("corrupt write");
        assert!(matches!(
            read_strict(&paths),
            Err(AutoApproveStoreErr::Corrupt { .. })
        ));
        assert!(matches!(
            claim(&paths, make_claim("0000000000000002", now)),
            Err(AutoApproveStoreErr::Corrupt { .. })
        ));

        std::fs::write(
            &paths.auto_approve_claims,
            br#"{"version": 99, "claims": []}"#,
        )
        .expect("future version write");
        assert!(matches!(
            read_strict(&paths),
            Err(AutoApproveStoreErr::UnsupportedVersion { version: 99, .. })
        ));
        assert!(matches!(
            claim(&paths, make_claim("0000000000000003", now)),
            Err(AutoApproveStoreErr::UnsupportedVersion { version: 99, .. })
        ));

        // Legacy version-1 files without a `restarts` key decode with empty restarts.
        std::fs::write(
            &paths.auto_approve_claims,
            br#"{"version": 1, "claims": []}"#,
        )
        .expect("legacy v1 write");
        let legacy = read_strict(&paths).expect("legacy v1 reads cleanly");
        assert!(legacy.claims.is_empty() && legacy.restarts.is_empty());
    }

    #[test]
    fn expired_claims_and_restarts_are_pruned_on_subsequent_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let old = Timestamp::from_second(1_700_000_000).expect("old");
        let fresh = old + Duration::from_secs(31 * 24 * 60 * 60);

        assert!(claim(&paths, make_claim("0000000000000004", old)).expect("claim old"));
        assert!(
            release(&paths, &ask_id("0000000000000008"), Some(restart_at(old)))
                .expect("restart old")
        );
        assert!(claim(&paths, make_claim("0000000000000005", fresh)).expect("claim fresh"));
        let state = read_strict(&paths).expect("read");
        assert_eq!(state.claims, vec![make_claim("0000000000000005", fresh)]);
        assert!(state.restarts.is_empty(), "expired restart must be pruned");
    }

    #[test]
    fn concurrent_claims_for_same_ask_award_at_most_one_winner() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let now = Timestamp::from_second(1_700_000_000).expect("ts");
        let threads = 6usize;
        let barrier = Arc::new(Barrier::new(threads));

        let winners: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|_| {
                    let paths = paths.clone();
                    let barrier = Arc::clone(&barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        claim(&paths, make_claim("0000000000000006", now)).expect("claim")
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("thread"))
                .filter(|&won| won)
                .count()
        });
        assert_eq!(winners, 1, "exactly one racer may win the once mark");
        assert_eq!(read_strict(&paths).expect("read").claims.len(), 1);
    }

    #[test]
    fn store_reset_clears_auto_approve_claims_and_restarts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, runtime) = test_paths(dir.path());
        let store = Store::open(paths.clone(), runtime).expect("store");
        let now = Timestamp::from_second(1_700_000_000).expect("ts");

        assert!(claim(&paths, make_claim("0000000000000007", now)).expect("claim"));
        assert!(
            release(&paths, &ask_id("000000000000000b"), Some(restart_at(now))).expect("restart")
        );
        assert!(paths.auto_approve_claims.exists());

        store.reset_records(false).expect("reset");
        assert!(!paths.auto_approve_claims.exists());
        assert!(!is_sent(&paths, &ask_id("0000000000000007")));
        let after = read_strict(&paths).expect("empty after reset");
        assert!(
            after.claims.is_empty()
                && after.restarts.is_empty()
                && after.restart_viewers.is_empty()
        );
    }

    #[test]
    fn restart_viewers_persist_with_floor_clear_on_settle_claim_and_prune_and_stay_legacy_readable()
    {
        #[derive(Deserialize)]
        struct OlderBinaryRecord {
            version: u32,
            claims: Vec<AutoApproveClaim>,
            #[serde(default)]
            restarts: BTreeMap<AskId, Timestamp>,
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let now = Timestamp::from_second(1_700_000_000).expect("ts");
        let ask_settle = ask_id("00000000000000c1");
        let ask_claim = ask_id("00000000000000c2");
        let ask_prune = ask_id("00000000000000c3");
        let c1 = MuxClientId::Tmux("c1".to_owned());
        let z1 = MuxClientId::Zellij(1);
        let c1_set: BTreeSet<_> = [c1.clone()].into_iter().collect();
        let z1_set: BTreeSet<_> = [z1.clone()].into_iter().collect();

        let mut prov = make_claim("00000000000000c1", now);
        prov.provisional = true;
        assert!(claim(&paths, prov.clone()).expect("claim"));
        let t1 = now + Duration::from_secs(30);
        assert!(
            release(
                &paths,
                &ask_settle,
                Some(AutoApproveRestart {
                    at: t1,
                    viewers: Some(c1_set.clone()),
                }),
            )
            .expect("release with viewers")
        );
        let state = read_strict(&paths).expect("read");
        assert_eq!(state.restarts.get(&ask_settle), Some(&t1));
        assert_eq!(state.restart_viewers.get(&ask_settle), Some(&c1_set));

        let raw = std::fs::read(&paths.auto_approve_claims).expect("read raw");
        let older: OlderBinaryRecord =
            serde_json::from_slice(&raw).expect("older binary ignores restart_viewers");
        assert_eq!(older.version, AUTO_APPROVE_VERSION);
        assert!(older.claims.is_empty());
        assert_eq!(older.restarts.get(&ask_settle), Some(&t1));

        let t2 = now + Duration::from_secs(60);
        assert!(release(&paths, &ask_settle, Some(restart_at(t2))).expect("input restart"));
        let state = read_strict(&paths).expect("read after input restart");
        assert_eq!(state.restarts.get(&ask_settle), Some(&t2));
        assert_eq!(state.restart_viewers.get(&ask_settle), Some(&c1_set));

        let t3 = now + Duration::from_secs(90);
        assert!(
            release(
                &paths,
                &ask_settle,
                Some(AutoApproveRestart {
                    at: t3,
                    viewers: Some(BTreeSet::new()),
                }),
            )
            .expect("empty viewer set on leave")
        );
        assert_eq!(
            read_strict(&paths)
                .expect("read empty viewer set")
                .restart_viewers
                .get(&ask_settle),
            Some(&BTreeSet::new())
        );

        assert!(claim(&paths, prov).expect("reclaim"));
        assert!(settle(&paths, &ask_settle, true).expect("settle"));
        let after_settle = read_strict(&paths).expect("read after settle");
        assert!(!after_settle.restarts.contains_key(&ask_settle));
        assert!(!after_settle.restart_viewers.contains_key(&ask_settle));
        assert!(
            !std::fs::read_to_string(&paths.auto_approve_claims)
                .expect("read json")
                .contains("restart_viewers")
        );

        assert!(
            release(
                &paths,
                &ask_claim,
                Some(AutoApproveRestart {
                    at: t1,
                    viewers: Some(z1_set.clone()),
                }),
            )
            .expect("release ask_claim")
        );
        assert!(claim(&paths, make_claim("00000000000000c2", t2)).expect("settled claim"));
        let after_claim = read_strict(&paths).expect("read after settled claim");
        assert!(!after_claim.restarts.contains_key(&ask_claim));
        assert!(!after_claim.restart_viewers.contains_key(&ask_claim));

        assert!(
            release(
                &paths,
                &ask_prune,
                Some(AutoApproveRestart {
                    at: now,
                    viewers: Some(z1_set),
                }),
            )
            .expect("release ask_prune")
        );
        let fresh = now + Duration::from_secs(31 * 24 * 60 * 60);
        assert!(claim(&paths, make_claim("00000000000000c4", fresh)).expect("prune on claim"));
        let after_prune = read_strict(&paths).expect("read after prune");
        assert!(after_prune.restarts.is_empty());
        assert!(after_prune.restart_viewers.is_empty());

        std::fs::write(
            &paths.auto_approve_claims,
            format!(r#"{{"version": 1, "claims": [], "restarts": {{"{ask_prune}": "{fresh}"}}}}"#),
        )
        .expect("write legacy");
        let legacy = read_strict(&paths).expect("read legacy");
        assert_eq!(legacy.restarts.get(&ask_prune), Some(&fresh));
        assert!(legacy.restart_viewers.is_empty());
    }
}
