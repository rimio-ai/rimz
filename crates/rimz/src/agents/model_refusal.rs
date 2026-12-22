use std::collections::BTreeMap;
use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{AgentState, AgentStatus, AgentTurnError, ProviderCapacity};
use crate::ids::LoginKey;

pub(super) const CONFIRM_WINDOW: jiff::SignedDuration = jiff::SignedDuration::from_mins(10);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ModelRefusal {
    pub(crate) refused_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) succeeded_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) label: Option<String>,
}

impl ModelRefusal {
    pub(crate) fn stands(&self) -> bool {
        self.succeeded_at
            .is_none_or(|succeeded| self.refused_at >= succeeded)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ModelRefusals {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) logins: BTreeMap<LoginKey, BTreeMap<String, ModelRefusal>>,
}

impl ModelRefusals {
    pub(crate) fn read(path: &Path) -> Self {
        crate::disk::atomic::read_json_cache(path)
    }

    pub(crate) fn login(&self, login: &LoginKey) -> BTreeMap<String, ModelRefusal> {
        self.logins.get(login).cloned().unwrap_or_default()
    }

    pub(crate) fn observe(
        &mut self,
        agents: &[AgentState],
        capacities: &BTreeMap<LoginKey, ProviderCapacity>,
        now: Timestamp,
    ) -> bool {
        let agents = agents.iter().filter(|agent| !agent.is_provider_subagent());
        let mut raised = false;
        for agent in agents.clone().filter(|agent| agent.ended_at.is_none()) {
            let Some(marker) = agent.newest_limit_marker(now) else {
                continue;
            };
            let Some(model) = marker.model.as_deref().or(agent.current_model()) else {
                continue;
            };
            let Some(parsed_key) = parsed_model_key(model) else {
                continue;
            };
            let login = agent.login_key();
            let key = model_key(model);
            let stands = self.logins.get(&login).is_some_and(|models| {
                models.iter().any(|(recorded, refusal)| {
                    refusal.stands()
                        && super::model_display::ParsedModel::parse(recorded)
                            .match_key()
                            .is_some_and(|recorded| recorded.same_model(&parsed_key))
                })
            });
            let confirmed = stands
                || capacities
                    .get(&login)
                    .is_some_and(|capacity| capacity.confirms_refusal(model, marker));
            if confirmed {
                raised |= self.raise_refused(&login, &key, marker.at, marker.label.as_deref());
            }
        }
        for agent in agents {
            let (Some(opened), Some(model)) =
                (clean_request_opened_at(agent), agent.model.as_deref())
            else {
                continue;
            };
            raised |= self.raise_succeeded(&agent.login_key(), &model_key(model), opened);
        }
        raised
    }

    pub(super) fn raise_refused(
        &mut self,
        login: &LoginKey,
        model_key: &str,
        at: Timestamp,
        label: Option<&str>,
    ) -> bool {
        let models = self.logins.entry(login.clone()).or_default();
        let parsed = parsed_model_key(model_key);
        let existing_key = if models.contains_key(model_key) {
            Some(model_key.to_owned())
        } else {
            parsed.as_ref().and_then(|key| {
                models.keys().find_map(|recorded| {
                    super::model_display::ParsedModel::parse(recorded)
                        .match_key()
                        .filter(|recorded_key| recorded_key.same_model(key))
                        .map(|_| recorded.clone())
                })
            })
        };
        if let Some(existing_key) = existing_key
            && let Some(refusal) = models.get_mut(&existing_key)
        {
            if refusal.refused_at >= at {
                return false;
            }
            refusal.refused_at = at;
            refusal.label = label.map(str::to_owned);
            return true;
        }
        models.insert(
            model_key.to_owned(),
            ModelRefusal {
                refused_at: at,
                succeeded_at: None,
                label: label.map(str::to_owned),
            },
        );
        true
    }

    pub(super) fn raise_succeeded(
        &mut self,
        login: &LoginKey,
        model_key: &str,
        started: Timestamp,
    ) -> bool {
        let Some(models) = self.logins.get_mut(login) else {
            return false;
        };
        let parsed = parsed_model_key(model_key);
        let mut raised = false;
        for (_, refusal) in models.iter_mut().filter(|(recorded, _)| {
            *recorded == model_key
                || parsed.as_ref().is_some_and(|key| {
                    super::model_display::ParsedModel::parse(recorded)
                        .match_key()
                        .is_some_and(|recorded| key.clears_refusal(&recorded))
                })
        }) {
            if started <= refusal.refused_at || refusal.succeeded_at.is_some_and(|at| at >= started)
            {
                continue;
            }
            refusal.succeeded_at = Some(started);
            raised = true;
        }
        raised
    }
}

fn clean_request_opened_at(agent: &AgentState) -> Option<Timestamp> {
    let clean = match agent.status {
        AgentStatus::Success => true,
        AgentStatus::Running => agent.phase == super::TurnPhase::Parked,
        _ => false,
    };
    let opened = agent.turn_started_at.max(agent.last_prompt_at)?;
    (clean && agent.turn_ended_at? >= opened).then_some(opened)
}

pub(super) fn parsed_model_key(model: &str) -> Option<super::model_display::ModelMatchKey> {
    super::model_display::ParsedModel::parse(super::account::launch_model_id(model.trim()))
        .match_key()
}

pub(super) fn model_key(model: &str) -> String {
    super::model_display::ParsedModel::parse(super::account::launch_model_id(model.trim()))
        .refusal_key()
}

impl AgentState {
    pub(super) fn newest_limit_marker(&self, now: Timestamp) -> Option<&AgentTurnError> {
        if let Some((class, marker)) = self.displayed_turn_error(now) {
            return class.is_limit().then_some(marker);
        }
        if !matches!(
            self.status,
            AgentStatus::Idle | AgentStatus::Success | AgentStatus::Sleeping
        ) {
            return None;
        }
        let marker = self.context.as_ref()?.turn_error.as_ref()?;
        let after_ping = self
            .ping_opened_at
            .is_some_and(|opened| marker.at >= opened);
        (marker.class.is_limit() && after_ping && marker.at > self.last_activity).then_some(marker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AgentContext, RateLimitWindow, TurnErrorClass};
    use crate::ids::{AgentKind, AgentSessionId};

    fn ts(secs: i64) -> Timestamp {
        Timestamp::from_second(secs).unwrap()
    }

    fn read_capacities(login: &LoginKey) -> BTreeMap<LoginKey, ProviderCapacity> {
        BTreeMap::from([(
            login.clone(),
            ProviderCapacity::from_windows(vec![RateLimitWindow {
                used_percentage: Some(10),
                duration_mins: Some(300),
                observed_at: Some(ts(150)),
                ..Default::default()
            }]),
        )])
    }

    fn refused_row(model: &str) -> AgentState {
        let mut refused = crate::testkit::agent_state("claude", "row-refused", ts(50));
        refused.status = AgentStatus::Success;
        refused.model = Some(model.to_owned());
        refused.ping_opened_at = Some(ts(100));
        refused.context = Some(AgentContext {
            model_id: Some(model.to_owned()),
            turn_error: Some(AgentTurnError {
                model: Some(model.to_owned()),
                ended_turn: false,
                class: TurnErrorClass::PausedRateLimit,
                at: ts(120),
                label: Some("model unavailable".to_owned()),
                refill_at: None,
            }),
            ..AgentContext::new("claude", ts(120))
        });
        refused
    }

    #[test]
    fn observe_records_no_refusal_for_a_model_that_names_nothing() {
        let login = LoginKey::default_for(AgentKind::new_unchecked("claude"));
        for model in ["", "  ", "[1m]"] {
            let mut refusals = ModelRefusals::default();
            assert!(
                !refusals.observe(&[refused_row(model)], &read_capacities(&login), ts(160)),
                "{model:?}"
            );
            assert!(refusals.login(&login).is_empty(), "{model:?}");
        }
    }

    #[test]
    fn observe_skips_provider_native_subagent_rows_for_refusal_and_success() {
        let login = LoginKey::default_for(AgentKind::new_unchecked("claude"));
        let model = "claude-fable-5-2";
        let capacities = read_capacities(&login);
        let refused = refused_row(model);

        let mut subagent_refused = refused.clone();
        subagent_refused.parent_agent_id = Some(AgentSessionId::from("parent"));
        subagent_refused.launch_depth = None;
        assert!(subagent_refused.is_provider_subagent());

        let mut refusals = ModelRefusals::default();
        assert!(!refusals.observe(&[subagent_refused], &capacities, ts(160)));
        assert!(refusals.login(&login).is_empty());

        assert!(refusals.observe(&[refused], &capacities, ts(160)));
        let recorded = refusals.login(&login);
        let entry = recorded.get(&model_key(model)).expect("root refusal");
        assert!(entry.stands());

        let mut clean = crate::testkit::agent_state("claude", "row-clean", ts(210));
        clean.status = AgentStatus::Success;
        clean.model = Some(model.to_owned());
        clean.turn_started_at = Some(ts(200));
        clean.turn_ended_at = Some(ts(210));

        let mut subagent_clean = clean.clone();
        subagent_clean.parent_agent_id = Some(AgentSessionId::from("parent"));
        subagent_clean.launch_depth = None;
        assert!(subagent_clean.is_provider_subagent());

        assert!(!refusals.observe(&[subagent_clean], &capacities, ts(220)));
        assert!(
            refusals.login(&login)[&model_key(model)].stands(),
            "provider-native subagent must not clear a standing refusal"
        );

        assert!(refusals.observe(&[clean], &capacities, ts(220)));
        assert!(!refusals.login(&login)[&model_key(model)].stands());
    }
}
