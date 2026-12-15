//! Daemon-hooked session reap cache.
//!
//! The refresh lane probes daemon PIDs and each daemon-hooked adapter's loaded-session list when
//! daemon-hooked sessions need reaping or the remote-control badge needs a health signal. Readers
//! accept publications beyond the producer's re-probe TTL so replacement probes overlap the
//! previous evidence. The fold applies the published inputs without proc scans or app-server reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::RuntimePaths;
use crate::agents::AgentState;

use super::super::timing::{DAEMON_REAP_STALE, DAEMON_REAP_TTL};

/// Producer-published inputs for the daemon-hooked session ghost reaper. Consumers read
/// this cache so the fast lane can apply the same reap without proc scans or
/// app-server probes.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(in crate::sidebar) struct DaemonReap {
    pub produced_at_ms: u64,
    pub daemon_pids: BTreeSet<u32>,
    pub loaded: Option<BTreeSet<String>>,
}

pub(in crate::sidebar) fn daemon_reap_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("daemon-reap.json")
}

fn write_daemon_reap(
    runtime: &RuntimePaths,
    cache: &DaemonReap,
) -> crate::disk::atomic::Result<()> {
    crate::disk::atomic::write_temp_then_rename_cache(&daemon_reap_path(runtime), cache)
}

/// Read the publication within the reader's stale bound of `now_ms`; absent, unreadable, or stale
/// records return `None`, so readers keep every session. Saturating age treats a clock-ahead stamp
/// as fresh, like `snapshot_cache_is_fresh`.
pub(in crate::sidebar) fn read_daemon_reap(
    runtime: &RuntimePaths,
    now_ms: u64,
) -> Option<DaemonReap> {
    crate::disk::atomic::read_json_cache::<Option<DaemonReap>>(&daemon_reap_path(runtime)).filter(
        |cache| now_ms.saturating_sub(cache.produced_at_ms) <= DAEMON_REAP_STALE.as_millis() as u64,
    )
}

fn daemon_reap_due(cache: &Option<DaemonReap>, now_ms: u64) -> bool {
    cache.as_ref().is_none_or(|cache| {
        now_ms.saturating_sub(cache.produced_at_ms) > DAEMON_REAP_TTL.as_millis() as u64
    })
}

fn should_probe_daemon_reap(agents: &[AgentState], remote_control_health_wanted: bool) -> bool {
    remote_control_health_wanted
        || agents.iter().any(|agent| {
            let daemon_hooked = crate::agents::spec_by_kind(agent.kind.as_str())
                .is_some_and(|definition| definition.capabilities.daemon_hooked_sessions);
            daemon_hooked && !agent.is_provider_subagent()
        })
}

pub(super) fn refresh_daemon_reap_cache(
    agents: &[AgentState],
    runtime: &RuntimePaths,
    logins: &crate::agents::RoomLoginSet,
    now_ms: u64,
    remote_control_health_wanted: bool,
) {
    refresh_daemon_reap_cache_with(
        agents,
        runtime,
        logins,
        now_ms,
        remote_control_health_wanted,
        crate::agents::session::daemon_session_evidence,
    );
}

fn refresh_daemon_reap_cache_with(
    agents: &[AgentState],
    runtime: &RuntimePaths,
    logins: &crate::agents::RoomLoginSet,
    now_ms: u64,
    remote_control_health_wanted: bool,
    evidence: impl Fn(&str, &BTreeMap<String, String>) -> crate::agents::session::DaemonSessionEvidence,
) {
    // Re-probe before the reader's stale bound so replacement probes overlap the previous
    // publication.
    let current = crate::disk::atomic::read_json_cache(&daemon_reap_path(runtime));
    if !should_probe_daemon_reap(agents, remote_control_health_wanted)
        || !daemon_reap_due(&current, now_ms)
    {
        return;
    }
    let selected: Vec<_> = crate::agents::all_definitions()
        .filter(|definition| definition.spec().capabilities.daemon_hooked_sessions)
        .flat_map(|definition| {
            let kind = definition.spec().kind;
            logins
                .in_use(kind)
                .into_iter()
                .map(move |login| (kind, login))
        })
        .collect();
    if selected.is_empty() {
        return;
    }
    let mut inputs = DaemonReap {
        produced_at_ms: now_ms,
        daemon_pids: BTreeSet::new(),
        loaded: Some(BTreeSet::new()),
    };
    for (kind, login) in selected {
        let evidence = evidence(kind, &logins.env(&login));
        inputs.daemon_pids.extend(evidence.pids);
        match (&mut inputs.loaded, evidence.loaded_session_ids) {
            (Some(all), Some(loaded)) => all.extend(loaded),
            _ => inputs.loaded = None,
        }
    }
    if let Err(err) = write_daemon_reap(runtime, &inputs) {
        tracing::debug!(error = %err, "daemon reap cache write failed");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use jiff::Timestamp;

    use super::*;
    use crate::ids::WorkspaceId;
    use crate::sidebar::test_support::root_agent;
    use crate::store::snapshot::SidebarSnapshot;
    use crate::{RuntimeOwner, RuntimeOwnerKind};

    #[test]
    fn read_daemon_reap_expires_past_stale_bound() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let ttl_ms = DAEMON_REAP_TTL.as_millis() as u64;
        let stale_ms = DAEMON_REAP_STALE.as_millis() as u64;
        let produced_at_ms = ttl_ms * 2 + 10;

        assert!(read_daemon_reap(&runtime, produced_at_ms).is_none());
        write_daemon_reap(
            &runtime,
            &DaemonReap {
                produced_at_ms,
                ..Default::default()
            },
        )
        .unwrap();
        let due = read_daemon_reap(&runtime, produced_at_ms + ttl_ms + 1);
        assert!(due.is_some());
        assert!(daemon_reap_due(&due, produced_at_ms + ttl_ms + 1));
        assert!(read_daemon_reap(&runtime, produced_at_ms + stale_ms).is_some());
        assert!(read_daemon_reap(&runtime, produced_at_ms + stale_ms + 1).is_none());
        assert!(read_daemon_reap(&runtime, produced_at_ms - 1).is_some());
    }

    #[test]
    fn daemon_reap_due_tracks_cache_ttl() {
        let ttl_ms = DAEMON_REAP_TTL.as_millis() as u64;
        let produced_at_ms = ttl_ms * 2;
        let cache = Some(DaemonReap {
            produced_at_ms,
            ..Default::default()
        });
        assert!(daemon_reap_due(&None, produced_at_ms));
        assert!(!daemon_reap_due(&cache, produced_at_ms + ttl_ms));
        assert!(daemon_reap_due(&cache, produced_at_ms + ttl_ms + 1));
        assert!(!daemon_reap_due(&cache, produced_at_ms - 1));
    }

    #[test]
    fn daemon_reap_probe_source_includes_pane_stamped_roots() {
        let mut codex = root_agent("codex", "pane-stamped", None);
        codex.pane = Some(crate::pane::PaneRef::from_id(
            crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
        ));
        let mut sub = root_agent("codex", "sub", None);
        sub.parent_agent_id = Some("pane-stamped".into());

        assert!(should_probe_daemon_reap(&[codex], false));
        assert!(!should_probe_daemon_reap(&[sub], false));
    }

    #[test]
    fn daemon_reap_probe_source_includes_remote_control_health() {
        assert!(should_probe_daemon_reap(&[], true));
        assert!(!should_probe_daemon_reap(&[], false));
    }

    #[test]
    fn refresh_uses_pre_reap_daemon_probe_source() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();

        let mut agent = root_agent("codex", "live-thread", None);
        agent.runtime_owner = Some(RuntimeOwner::new(
            RuntimeOwnerKind::Agent,
            "live-thread",
            77,
            None,
        ));
        let pre_reap =
            SidebarSnapshot::build_with_agents(workspace.clone(), vec![agent], Timestamp::now());
        let produced_at_ms =
            crate::utils::time::unix_now_ms() - DAEMON_REAP_TTL.as_millis() as u64 - 1;
        write_daemon_reap(
            &runtime,
            &DaemonReap {
                produced_at_ms,
                daemon_pids: BTreeSet::from([77]),
                loaded: Some(BTreeSet::new()),
            },
        )
        .unwrap();

        let mut base = pre_reap.clone();
        let inputs = read_daemon_reap(&runtime, crate::utils::time::unix_now_ms())
            .expect("due publication still serves readers");
        base.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
            daemon_pids: &inputs.daemon_pids,
            loaded: inputs.loaded.as_ref(),
            frame_panes: None,
            exclude_pane: None,
        });
        assert!(
            base.agents.is_empty(),
            "due publication reaps the intermediate base"
        );

        let logins = crate::agents::RoomLoginSet::new(
            Some(crate::ids::RoomLogins::new().into()),
            None,
            Default::default(),
        );
        let probes = std::cell::Cell::new(0);
        let probe = |_: &str, _: &BTreeMap<String, String>| {
            probes.set(probes.get() + 1);
            crate::agents::session::DaemonSessionEvidence::default()
        };
        let now_ms = crate::utils::time::unix_now_ms();
        refresh_daemon_reap_cache_with(&base.agents, &runtime, &logins, now_ms, false, probe);
        assert_eq!(probes.get(), 0, "the reaped base alone never probes");
        refresh_daemon_reap_cache_with(&pre_reap.agents, &runtime, &logins, now_ms, false, probe);

        assert_eq!(probes.get(), 1);
        assert_ne!(
            read_daemon_reap(&runtime, crate::utils::time::unix_now_ms())
                .expect("daemon reap cache")
                .produced_at_ms,
            produced_at_ms,
            "the refresh probes from the unreaped CLI snapshot, not the reaped base"
        );
    }

    #[test]
    fn daemon_reap_probe_and_refresh_pin_every_adapter() {
        let _plugins = crate::agents::registry::overlay_standard_test_plugins();
        let kinds: Vec<&'static str> = crate::agents::all_definitions()
            .map(|definition| definition.spec().kind)
            .collect();
        assert!(kinds.contains(&"testbot"));

        let now_ms = crate::utils::time::unix_now_ms();
        for kind in kinds {
            let dir = tempfile::tempdir().unwrap();
            let workspace = WorkspaceId::from_project_root(dir.path());
            let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
            runtime.ensure_dirs().unwrap();

            let agent = root_agent(kind, "sess-1", None);
            let mut sub = root_agent(kind, "sub-1", None);
            sub.parent_agent_id = Some("sess-1".into());
            let expected = kind == "codex";

            assert_eq!(
                should_probe_daemon_reap(std::slice::from_ref(&agent), false),
                expected,
                "{kind} root"
            );
            assert!(!should_probe_daemon_reap(&[sub], false), "{kind} subagent");

            let logins = crate::agents::RoomLoginSet::new(
                Some(crate::ids::RoomLogins::new().into()),
                None,
                Default::default(),
            )
            .with_agents(std::slice::from_ref(&agent));
            let probed_kinds = std::cell::RefCell::new(Vec::new());
            refresh_daemon_reap_cache_with(
                std::slice::from_ref(&agent),
                &runtime,
                &logins,
                now_ms,
                false,
                |probed_kind, _| {
                    probed_kinds.borrow_mut().push(probed_kind.to_owned());
                    crate::agents::session::DaemonSessionEvidence {
                        pids: BTreeSet::from([42]),
                        loaded_session_ids: Some(BTreeSet::from(["sess-1".to_owned()])),
                    }
                },
            );
            let expected_probed: Vec<String> = if expected {
                vec![kind.to_owned()]
            } else {
                Vec::new()
            };
            assert_eq!(*probed_kinds.borrow(), expected_probed, "{kind} probes");
            let cached = read_daemon_reap(&runtime, now_ms);
            assert_eq!(cached.is_some(), expected, "{kind} cache");
            if let Some(cache) = cached {
                assert_eq!(cache.daemon_pids, BTreeSet::from([42]), "{kind} pids");
                assert_eq!(
                    cache.loaded,
                    Some(BTreeSet::from(["sess-1".to_owned()])),
                    "{kind} loaded"
                );
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let logins = crate::agents::RoomLoginSet::new(
            Some(crate::ids::RoomLogins::new().into()),
            None,
            Default::default(),
        );
        let rc_probed_kinds = std::cell::RefCell::new(Vec::new());
        refresh_daemon_reap_cache_with(&[], &runtime, &logins, now_ms, true, |probed_kind, _| {
            rc_probed_kinds.borrow_mut().push(probed_kind.to_owned());
            crate::agents::session::DaemonSessionEvidence {
                pids: BTreeSet::from([99]),
                loaded_session_ids: Some(BTreeSet::new()),
            }
        });
        assert_eq!(*rc_probed_kinds.borrow(), vec!["codex".to_owned()]);
        assert_eq!(
            read_daemon_reap(&runtime, now_ms)
                .expect("rc-triggered reap cache")
                .daemon_pids,
            BTreeSet::from([99])
        );
    }
}
