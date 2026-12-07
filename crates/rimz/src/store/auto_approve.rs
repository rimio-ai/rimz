//! Durable at-most-once auto-approve claim marks keyed by [`AskId`].
//!
//! Each detached `agents auto-approve` helper reserves an ask under the
//! workspace lock before draining ingress, rechecking the ask, and sampling
//! holds. A `Due` reservation starts `provisional: true` so a racing host fold
//! does not cache it while a transient decline may still release it. A user
//! viewing, jumping to, or having sent input to the pane at or after the ask
//! opened settles the claim via [`clear_sent`] (`provisional: false`,
//! `keys_sent: false`), leaving that ask to the user for good; any other
//! decline before a key is sent releases it so a later pass can retry. Once all
//! checks pass under the pane write lock, [`mark_sent`] persists
//! `keys_sent: true` immediately before the post-lock focus re-sample and first
//! keystroke so no racing hook can misattribute the press to the user; if that
//! re-sample finds a late user visit or the first keystroke fails with nothing
//! typed, [`clear_sent`] clears `keys_sent` while keeping the settled claim
//! durable so the ask is never pressed and a later human answer keeps human
//! origin (a transient hold on the post-`mark_sent` re-sample drops the unsent
//! reservation via [`release_before_send`]). Readers fail closed on unreadable
//! or unknown-version records.
//!
//! Claims are pruned by age alone (`CLAIM_RETENTION`, 30 days) when a later
//! claim is written. An ask left open for the user past 30 days therefore loses
//! its durable claim after the next write and, if the host has restarted since
//! the ask opened, becomes eligible for a fresh observation pass (or `Due` if
//! the host started before the ask opened).

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic;
use crate::disk::lock::{self, WorkspaceLock};
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, AskId};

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
    /// (and cleared if a post-`mark_sent` focus check aborts or the first
    /// keystroke fails with nothing typed). Hook transcript writers attribute
    /// RimZ origin only when this marker is true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keys_sent: bool,
    /// Set on a `Due` helper's pre-send reservation until the claim settles
    /// (user present, seen, or keys sent), so the room host caches only
    /// settled claims and never skips retries after a transient release.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
}

#[derive(Serialize, Deserialize)]
struct AutoApproveRecord {
    version: u32,
    claims: Vec<AutoApproveClaim>,
}

/// Strict lock-free read of durable auto-approve claims.
/// Absent file reads as empty; unreadable, corrupt, or unknown-version files
/// fail closed.
pub fn read_strict(paths: &StatePaths) -> Result<Vec<AutoApproveClaim>, AutoApproveStoreErr> {
    let path = &paths.auto_approve_claims;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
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
    Ok(record.claims)
}

/// Whether `ask_id` carries a durable auto-approve claim whose keys were sent.
/// Hook transcript writers call this best-effort so a claim whose press sent
/// nothing leaves the user's later answer attributed to the user; callers
/// guarding pane sends must use [`read_strict`] or [`claim`] so unreadable
/// records fail closed.
pub fn is_sent(paths: &StatePaths, ask_id: &AskId) -> bool {
    match read_strict(paths) {
        Ok(claims) => claims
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

/// Release a reserved claim for `ask_id` when no keystroke was sent, so a
/// later pass can retry once a transient hold clears. Never drops a claim with
/// `keys_sent` already set.
pub fn release(paths: &StatePaths, ask_id: &AskId) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut claims = read_strict(paths)?;
    let before = claims.len();
    claims.retain(|claim| claim.ask_id != *ask_id || claim.keys_sent);
    if claims.len() == before {
        return Ok(false);
    }
    atomic::write_temp_then_rename(
        &paths.auto_approve_claims,
        &AutoApproveRecord {
            version: AUTO_APPROVE_VERSION,
            claims,
        },
    )?;
    Ok(true)
}

/// Drop a claim for `ask_id` after [`mark_sent`] when a post-`mark_sent` check
/// declines for a transient hold before any keystroke has been sent. Callers
/// must never invoke this once a keystroke may have reached the pane.
pub fn release_before_send(
    paths: &StatePaths,
    ask_id: &AskId,
) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut claims = read_strict(paths)?;
    let before = claims.len();
    claims.retain(|claim| claim.ask_id != *ask_id);
    if claims.len() == before {
        return Ok(false);
    }
    atomic::write_temp_then_rename(
        &paths.auto_approve_claims,
        &AutoApproveRecord {
            version: AUTO_APPROVE_VERSION,
            claims,
        },
    )?;
    Ok(true)
}

/// Mark an existing claim for `ask_id` as sending keys, persisted immediately
/// before the post-lock focus re-sample and first keystroke so racing hook
/// transcript writers attribute RimZ origin.
pub fn mark_sent(paths: &StatePaths, ask_id: &AskId) -> Result<bool, AutoApproveStoreErr> {
    set_keys_sent(paths, ask_id, true)
}

/// Settle an existing claim for `ask_id` unsent (`keys_sent: false`,
/// `provisional: false`) when the user is found present, before or after
/// [`mark_sent`], or the first keystroke failed with nothing typed, keeping the
/// claim in place so the ask is not retried while the user's later answer
/// stays attributed to the user.
pub fn clear_sent(paths: &StatePaths, ask_id: &AskId) -> Result<bool, AutoApproveStoreErr> {
    set_keys_sent(paths, ask_id, false)
}

fn set_keys_sent(
    paths: &StatePaths,
    ask_id: &AskId,
    keys_sent: bool,
) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut claims = read_strict(paths)?;
    let Some(claim) = claims.iter_mut().find(|claim| claim.ask_id == *ask_id) else {
        return Ok(false);
    };
    if claim.keys_sent == keys_sent && !claim.provisional {
        return Ok(true);
    }
    claim.keys_sent = keys_sent;
    claim.provisional = false;
    atomic::write_temp_then_rename(
        &paths.auto_approve_claims,
        &AutoApproveRecord {
            version: AUTO_APPROVE_VERSION,
            claims,
        },
    )?;
    Ok(true)
}

/// Record a durable once mark for `claim.ask_id` under the workspace lock.
/// Returns `Ok(true)` when this caller won the claim, `Ok(false)` when already
/// claimed, and `Err` when the lock or claim record cannot be read or written.
pub fn claim(paths: &StatePaths, claim: AutoApproveClaim) -> Result<bool, AutoApproveStoreErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut claims = read_strict(paths)?;
    if claims
        .iter()
        .any(|existing| existing.ask_id == claim.ask_id)
    {
        return Ok(false);
    }
    let retention_secs = CLAIM_RETENTION.as_secs() as i64;
    claims.retain(|existing| {
        claim
            .claimed_at
            .duration_since(existing.claimed_at)
            .as_secs()
            < retention_secs
    });
    claims.push(claim);
    atomic::write_temp_then_rename(
        &paths.auto_approve_claims,
        &AutoApproveRecord {
            version: AUTO_APPROVE_VERSION,
            claims,
        },
    )?;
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

        assert!(read_strict(&paths).expect("missing reads empty").is_empty());
        assert!(!is_sent(&paths, &ask));

        assert!(
            claim(&paths, make_claim("0000000000000001", now)).expect("first claim"),
            "first claim must win"
        );
        assert!(!is_sent(&paths, &ask), "unsent reservation is not sent");
        assert_eq!(
            read_strict(&paths).expect("reload"),
            vec![make_claim("0000000000000001", now)]
        );

        let before = std::fs::read(&paths.auto_approve_claims).expect("file exists");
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
    fn release_drops_unsent_claim_and_mark_sent_locks_it_in() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let now = Timestamp::from_second(1_700_000_000).expect("ts");
        let ask = ask_id("0000000000000009");

        assert!(claim(&paths, make_claim("0000000000000009", now)).expect("claim"));
        assert!(!is_sent(&paths, &ask));
        assert!(release(&paths, &ask).expect("release unsent"));
        assert!(read_strict(&paths).expect("empty after release").is_empty());

        // Re-claiming after release succeeds; once marked sent, release refuses to drop it.
        assert!(claim(&paths, make_claim("0000000000000009", now)).expect("reclaim"));
        assert!(mark_sent(&paths, &ask).expect("mark sent"));
        assert!(is_sent(&paths, &ask));
        assert!(
            !release(&paths, &ask).expect("sent claim must not be released"),
            "sent claim must remain durable"
        );
        let claims = read_strict(&paths).expect("read");
        assert_eq!(claims.len(), 1);
        assert!(claims[0].keys_sent);

        // `clear_sent` clears the marker without dropping the durable claim.
        assert!(clear_sent(&paths, &ask).expect("clear sent"));
        assert!(!is_sent(&paths, &ask));
        let claims = read_strict(&paths).expect("read after clear_sent");
        assert_eq!(claims.len(), 1);
        assert!(!claims[0].keys_sent);
        assert!(!claims[0].provisional);

        // `clear_sent` settles a provisional reservation without marking keys_sent;
        // `release_before_send` drops a pre-send `mark_sent` claim atomically.
        let ask2 = ask_id("000000000000000a");
        let mut provisional = make_claim("000000000000000a", now);
        provisional.provisional = true;
        assert!(claim(&paths, provisional).expect("provisional claim"));
        assert!(clear_sent(&paths, &ask2).expect("settle held"));
        let claims = read_strict(&paths).expect("read after settling");
        let settled = claims.iter().find(|c| c.ask_id == ask2).expect("ask2");
        assert!(!settled.provisional && !settled.keys_sent);

        assert!(mark_sent(&paths, &ask2).expect("mark sent ask2"));
        assert!(is_sent(&paths, &ask2));
        assert!(release_before_send(&paths, &ask2).expect("release before send"));
        assert!(!is_sent(&paths, &ask2));
        assert!(
            read_strict(&paths)
                .expect("read after release_before_send")
                .iter()
                .all(|c| c.ask_id != ask2)
        );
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
    }

    #[test]
    fn expired_claims_are_pruned_on_subsequent_claim() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, _) = test_paths(dir.path());
        let old = Timestamp::from_second(1_700_000_000).expect("old");
        let fresh = old + Duration::from_secs(31 * 24 * 60 * 60);

        assert!(claim(&paths, make_claim("0000000000000004", old)).expect("claim old"));
        assert!(claim(&paths, make_claim("0000000000000005", fresh)).expect("claim fresh"));
        let claims = read_strict(&paths).expect("read");
        assert_eq!(claims, vec![make_claim("0000000000000005", fresh)]);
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
        assert_eq!(read_strict(&paths).expect("read").len(), 1);
    }

    #[test]
    fn store_reset_clears_auto_approve_claims() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, runtime) = test_paths(dir.path());
        let store = Store::open(paths.clone(), runtime).expect("store");
        let now = Timestamp::from_second(1_700_000_000).expect("ts");

        assert!(claim(&paths, make_claim("0000000000000007", now)).expect("claim"));
        assert!(paths.auto_approve_claims.exists());

        store.reset_records(false).expect("reset");
        assert!(!paths.auto_approve_claims.exists());
        assert!(!is_sent(&paths, &ask_id("0000000000000007")));
    }
}
