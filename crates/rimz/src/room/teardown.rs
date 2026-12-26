use std::path::PathBuf;
use std::time::Duration;

use crate::disk::lock::RoomLock;
use crate::disk::paths::{PathErr, check_workspace_layout};
use crate::ids::{WorkspaceDirName, WorkspaceId};
use crate::mux::MuxBackend;
use crate::workspace::ResolvedWorkspace;
use crate::{RuntimePaths, StatePaths};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeardownReport {
    pub kill_error: Option<String>,
    pub cache_removed: Vec<PathBuf>,
    pub processes_swept: Vec<u32>,
}

pub struct ReplacedRoom {
    pub dir_name: WorkspaceDirName,
    pub layout: u32,
}

pub struct IncompatibleRoom {
    state: StatePaths,
    runtime: RuntimePaths,
    session_name: String,
    layout: u32,
    _claim: RoomLock,
}

impl IncompatibleRoom {
    pub fn claim(workspace: &ResolvedWorkspace) -> anyhow::Result<Option<Self>> {
        let state = StatePaths::for_project_root(&workspace.project_root)?;
        match check_workspace_layout(&state.root) {
            Err(PathErr::Layout { .. }) => {}
            Err(err) => return Err(err.into()),
            Ok(_) => return Ok(None),
        }
        let runtime = RuntimePaths::for_state(&state)?;
        let claim = super::session::claim_room(&runtime, &workspace.session_name, Duration::ZERO)?;
        let layout = match check_workspace_layout(&state.root) {
            Err(PathErr::Layout { layout, .. }) => layout,
            Err(err) => return Err(err.into()),
            Ok(_) => return Ok(None),
        };
        Ok(Some(Self {
            state,
            runtime,
            session_name: workspace.session_name.clone(),
            layout,
            _claim: claim,
        }))
    }

    pub fn replace(self, backend: &dyn MuxBackend) -> Result<ReplacedRoom, PathErr> {
        #[derive(serde::Deserialize)]
        struct RecordedSession {
            session_name: String,
        }
        let recorded = std::fs::read(&self.state.workspace_record)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RecordedSession>(&bytes).ok());
        teardown_room(
            backend,
            &self.state.workspace_id,
            &self.session_name,
            &self.runtime,
        );
        if let Some(recorded) = recorded
            && recorded.session_name != self.session_name
        {
            teardown_room(
                backend,
                &self.state.workspace_id,
                &recorded.session_name,
                &self.runtime,
            );
        }
        self.runtime.remove_root()?;
        self.state.remove_root()?;
        Ok(ReplacedRoom {
            dir_name: self.state.dir_name,
            layout: self.layout,
        })
    }
}

pub fn teardown_room(
    backend: &dyn MuxBackend,
    workspace_id: &WorkspaceId,
    session_name: &str,
    runtime: &RuntimePaths,
) -> TeardownReport {
    let paths = StatePaths::under_named(
        workspace_id.clone(),
        runtime.dir_name.clone(),
        &crate::disk::paths::rimz_home(),
    );
    let roster = crate::store::live_roster::read(&paths.live_roster);
    let server_socket_name = backend.server_socket_name(session_name);
    let kill_error = backend
        .kill_session(session_name)
        .err()
        .map(|err| err.to_string());
    let cache_removed = backend.purge_resurrection_cache(session_name);
    let processes_swept = crate::mux::recovery::sweep_orphan_processes(
        workspace_id.as_str(),
        session_name,
        server_socket_name.as_deref(),
        crate::mux::recovery::SweepScope::Teardown,
    )
    .signalled;
    if let Some(roster) = roster
        && let Err(err) = crate::store::live_roster::publish(&paths.live_roster, roster)
    {
        tracing::warn!(error = %err, "could not restore the pre-teardown live roster");
    }
    match crate::store::ingress::stop_drainer(runtime) {
        Ok(_drainer) => {
            if let Err(err) = runtime.remove_disposable_dirs() {
                tracing::warn!(error = %err, "room runtime removal failed");
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "could not stop hook drainer; retaining room runtime")
        }
    }
    TeardownReport {
        kill_error,
        cache_removed,
        processes_swept,
    }
}
