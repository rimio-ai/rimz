use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;

use super::model_refusal::{CONFIRM_WINDOW, parsed_model_key};
use super::{AgentState, AgentStatus, AgentTurnError, ProviderCapacity, TurnErrorClass};
use crate::ids::{AgentKind, AgentSessionId, LoginKey};

#[derive(Default)]
pub struct ParkDemotion {
    exhausted_resumes: BTreeSet<(AgentKind, AgentSessionId)>,
    windows: RateLimitKindSummary,
    capacities: BTreeMap<LoginKey, ProviderCapacity>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "hold", rename_all = "snake_case")]
pub enum ModelHold {
    Refused {
        model: String,
        login: LoginKey,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    RefusedLast {
        model: String,
        login: LoginKey,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Unconfirmed {
        until: Timestamp,
    },
}

impl std::fmt::Display for ModelHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused {
                model,
                login,
                label,
            } => {
                write!(f, "the provider refuses {model} on {login}")?;
                if let Some(label) = label {
                    write!(f, ": \"{label}\"")?;
                }
                f.write_str(
                    "; it goes in once the agent's model changes or a turn on that model and \
                     account succeeds",
                )
            }
            Self::RefusedLast {
                model,
                login,
                label,
            } => {
                write!(
                    f,
                    "the provider refused the receiver's last request on {model} on {login}"
                )?;
                if let Some(label) = label {
                    write!(f, ": \"{label}\"")?;
                }
                f.write_str(
                    "; it goes in once the agent's model changes or after the agent's own next \
                     turn",
                )
            }
            Self::Unconfirmed { .. } => f.write_str(
                "the provider refused the receiver's last request; RimZ is waiting for the \
                 account's usage read",
            ),
        }
    }
}

impl ProviderCapacity {
    pub(crate) fn refused<'a>(
        &'a self,
        agent: &'a AgentState,
        status: AgentStatus,
        now: Timestamp,
    ) -> Option<Option<&'a str>> {
        if !rests_outside_a_budget_park(agent, status) {
            return None;
        }
        let model = agent.current_model()?;
        let record = self.refusal(Some(model));
        if let Some(record) = record.filter(|record| record.stands()) {
            return Some(record.label.as_deref());
        }
        let marker = agent.newest_limit_marker(now)?;
        let confirmed = record.is_some_and(|record| marker.at <= record.refused_at)
            || self.confirms_refusal(model, marker);
        (marker_on(marker, model) && confirmed).then_some(marker.label.as_deref())
    }
}

impl ParkDemotion {
    pub fn new(
        provider_capacities: &BTreeMap<LoginKey, ProviderCapacity>,
        exhausted_resumes: BTreeSet<(AgentKind, AgentSessionId)>,
        now: Timestamp,
    ) -> Self {
        Self {
            exhausted_resumes,
            windows: rate_limit_window_kinds(provider_capacities, now),
            capacities: provider_capacities.clone(),
        }
    }

    pub fn refused<'a>(
        &'a self,
        agent: &'a AgentState,
        status: AgentStatus,
        now: Timestamp,
    ) -> Option<Option<&'a str>> {
        if !rests_outside_a_budget_park(agent, status) || agent.current_model().is_none() {
            return None;
        }
        self.capacities
            .get(&agent.login_key())?
            .refused(agent, status, now)
    }

    pub(crate) fn left_model(&self, agent: &AgentState, now: Timestamp) -> bool {
        if agent.ended_at.is_some() {
            return false;
        }
        let Some((class, marker)) = agent.displayed_turn_error(now) else {
            return false;
        };
        let (Some(current), Some(refused)) = (agent.current_model(), marker.model.as_deref())
        else {
            return false;
        };
        class.is_limit()
            && !marker_on(marker, current)
            && self
                .capacities
                .get(&agent.login_key())
                .and_then(|capacity| capacity.refusal(Some(refused)))
                .is_some_and(|record| marker.at <= record.refused_at)
    }

    pub(crate) fn held(
        &self,
        agent: &AgentState,
        status: AgentStatus,
        now: Timestamp,
    ) -> Option<ModelHold> {
        if let Some(label) = self.refused(agent, status, now) {
            let current = agent.current_model()?;
            let model = super::model_display::display_model_for_kind(
                super::account::launch_model_id(current.trim()),
                Some(agent.kind.as_str()),
            );
            let login = agent.login_key();
            let label = label.map(str::to_owned);
            let stands = self
                .capacities
                .get(&login)
                .and_then(|capacity| capacity.refusal(Some(current)))
                .is_some_and(super::model_refusal::ModelRefusal::stands);
            return Some(if stands {
                ModelHold::Refused {
                    model,
                    login,
                    label,
                }
            } else {
                ModelHold::RefusedLast {
                    model,
                    login,
                    label,
                }
            });
        }
        if !rests_outside_a_budget_park(agent, status) {
            return None;
        }
        let marker = agent.newest_limit_marker(now)?;
        let current = agent.current_model()?;
        let until = marker.at.checked_add(CONFIRM_WINDOW).ok()?;
        let read_since = self
            .capacities
            .get(&agent.login_key())?
            .read_since(Some(current), marker.at)?;
        (marker.refill_at.is_none() && marker_on(marker, current) && now < until && !read_since)
            .then_some(ModelHold::Unconfirmed { until })
    }

    pub(crate) fn is_spent(&self, agent: &AgentState, class: TurnErrorClass) -> bool {
        let resume_exhausted = self
            .exhausted_resumes
            .contains(&(agent.kind.clone(), agent.agent_id.clone()));
        let login = agent.login_key();
        let reset_without_budget = class.is_limit()
            && self.windows.reset.contains(&login)
            && !self.windows.spent.contains(&login);
        resume_exhausted || reset_without_budget
    }

    pub(super) fn window_spent(&self, login: &LoginKey) -> bool {
        self.windows.spent.contains(login)
    }
}

fn rests_outside_a_budget_park(agent: &AgentState, status: AgentStatus) -> bool {
    agent.ended_at.is_none()
        && match status {
            AgentStatus::Idle | AgentStatus::Success | AgentStatus::Sleeping => true,
            AgentStatus::Paused => agent.budget_park.is_none(),
            _ => false,
        }
}

fn marker_on(marker: &AgentTurnError, model: &str) -> bool {
    marker.model.as_deref().is_none_or(|stamp| {
        parsed_model_key(stamp)
            .zip(parsed_model_key(model))
            .is_some_and(|(stamp, model)| stamp.covers(&model))
    })
}

#[derive(Default)]
struct RateLimitKindSummary {
    spent: BTreeSet<LoginKey>,
    reset: BTreeSet<LoginKey>,
}

fn rate_limit_window_kinds(
    provider_capacities: &BTreeMap<LoginKey, ProviderCapacity>,
    now: Timestamp,
) -> RateLimitKindSummary {
    let mut summary = RateLimitKindSummary::default();
    for (kind, capacity) in provider_capacities {
        let mut has_spent = false;
        let mut has_reset = false;
        for window in capacity.projected_windows(now) {
            if window.scope.is_some() && window.duration_mins.is_some() {
                continue;
            }
            if !window.is_spent() {
                continue;
            }
            if window.resets_at.is_none_or(|reset| reset > now) {
                has_spent = true;
            } else {
                has_reset = true;
            }
        }
        if has_spent {
            summary.spent.insert(kind.clone());
        }
        if has_reset {
            summary.reset.insert(kind.clone());
        }
    }
    summary
}
