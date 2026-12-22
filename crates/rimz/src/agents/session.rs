use std::collections::BTreeSet;
use std::path::PathBuf;

use jiff::Timestamp;

use crate::ids::AgentSessionId;

use super::{AgentTurnError, ProviderCapacity};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneSessionDemand {
    pub(crate) workspace: PathBuf,
    pub(crate) panes: Vec<PaneSessionNeed>,
    pub(crate) recorded: Vec<NamedSession>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaneSessionNeed {
    pub(crate) own: Vec<NamedSession>,
    pub(crate) named: Vec<NamedSession>,
    pub(crate) fresh_since: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NamedSession {
    pub(crate) id: AgentSessionId,
    pub(crate) transcript_path: Option<PathBuf>,
}

impl PaneSessionDemand {
    pub(crate) fn fresh_window(
        &self,
        found: impl Fn(&AgentSessionId) -> bool,
    ) -> Option<Timestamp> {
        self.panes
            .iter()
            .filter(|pane| !pane.own.iter().any(|session| found(&session.id)))
            .filter_map(|pane| pane.fresh_since)
            .min()
    }
}

#[derive(Debug)]
pub enum LocalSessionLookup {
    Unsupported,
    NotFound,
    Found(Box<super::LocalSessionObservation>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonSessionEvidence {
    pub(crate) pids: BTreeSet<u32>,
    pub(crate) loaded_session_ids: Option<BTreeSet<String>>,
}

pub(crate) fn daemon_session_evidence(
    kind: &str,
    login_env: &std::collections::BTreeMap<String, String>,
) -> DaemonSessionEvidence {
    super::find_definition(kind).map_or_else(DaemonSessionEvidence::default, |definition| {
        definition.daemon_session_evidence(login_env)
    })
}

pub fn turn_death_needs_pane_confirmation(kind: &str, error: &AgentTurnError) -> bool {
    super::find_definition(kind)
        .is_some_and(|definition| definition.turn_death_needs_pane_confirmation(error))
}

pub(crate) fn refine_turn_death_from_frame(kind: &str, error: &mut AgentTurnError, frame: &str) {
    if let Some(definition) = super::find_definition(kind) {
        definition.refine_turn_death_from_frame(error, frame);
    }
}

pub(crate) fn infer_turn_death_from_spent_window(
    kind: &str,
    error: &mut AgentTurnError,
    capacity: Option<&ProviderCapacity>,
    now: Timestamp,
) {
    if let Some(definition) = super::find_definition(kind) {
        definition.infer_turn_death_from_spent_window(error, capacity, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_window_tracks_only_unsettled_panes() {
        let early = Timestamp::from_second(10).unwrap();
        let late = Timestamp::from_second(20).unwrap();
        let named = |id| NamedSession {
            id: AgentSessionId::from(id),
            transcript_path: None,
        };
        let mut demand = PaneSessionDemand {
            workspace: PathBuf::from("/repo"),
            panes: vec![
                PaneSessionNeed {
                    own: vec![named("root"), named("launch")],
                    named: vec![named("co-resident")],
                    fresh_since: Some(early),
                },
                PaneSessionNeed {
                    own: vec![named("other")],
                    named: Vec::new(),
                    fresh_since: Some(late),
                },
                PaneSessionNeed {
                    own: Vec::new(),
                    named: vec![named("resumed")],
                    fresh_since: None,
                },
            ],
            recorded: vec![named("recorded-only")],
        };
        assert_eq!(demand.fresh_window(|_| false), Some(early));
        for id in ["root", "launch"] {
            assert_eq!(demand.fresh_window(|found| found == id), Some(late));
        }
        assert_eq!(demand.fresh_window(|id| id == "other"), Some(early));
        assert_eq!(demand.fresh_window(|id| id == "co-resident"), Some(early));
        assert_eq!(demand.fresh_window(|id| id == "resumed"), Some(early));
        assert_eq!(demand.fresh_window(|id| id == "recorded-only"), Some(early));
        assert_eq!(demand.fresh_window(|_| true), None);
        demand.panes.clear();
        assert_eq!(demand.fresh_window(|_| false), None);
    }
}
