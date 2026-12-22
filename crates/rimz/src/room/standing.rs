//! Account standing: which account a launch at one project root uses for each
//! provider kind, and which layers make each account a default. `rimz accounts
//! list` and `rimz doctor` both read it, so they say the same.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};

use crate::agents::AgentStatus;
use crate::config::MachineConfig;
use crate::ids::{AgentKind, LoginKey, LoginName, RoomLogins};
use crate::store::hibernate::Entry as HibernatedEntry;
use crate::store::runtime::AgentLiveness;
use crate::{RuntimePaths, StatePaths, Store};

/// One layer that makes an account a default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    ThisRoom,
    ThisProject,
    NewRooms,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThisRoom => "this room",
            Self::ThisProject => "this project",
            Self::NewRooms => "new rooms",
        }
    }
}

/// The layers an account is the default for; serializes as an array of
/// snake_case words in display order.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(transparent)]
pub struct Scopes(BTreeSet<Scope>);

impl Scopes {
    /// Whether the account is `scope`'s default.
    pub fn contains(&self, scope: Scope) -> bool {
        self.0.contains(&scope)
    }

    /// The words joined in the order `this room`, `this project`, `new
    /// rooms`; `-` when the account is no layer's default.
    pub fn label(&self) -> String {
        if self.0.is_empty() {
            return "-".to_owned();
        }
        self.0
            .iter()
            .map(|scope| scope.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The layer whose selection a launch at the position follows for one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deciding {
    /// The room recorded at the position; `rimz accounts use` moves it.
    Room,
    /// The granted project `[accounts]` item.
    Project,
    /// The machine's `[accounts.use]`, or `default` when it names nothing;
    /// `rimz accounts use --global` moves it.
    Machine,
}

/// The account layers at one project root: the room recorded there, the
/// project's own selection, and the machine's, plus the named accounts the
/// machine declares.
#[derive(Debug)]
pub struct AccountStanding {
    accounts: Result<crate::agents::RoomAccounts, String>,
    machine: RoomLogins,
}

impl AccountStanding {
    /// The standing at `project_root` under the live pin-or-inherit selection.
    pub fn at(project_root: &Path, machine: &MachineConfig) -> Result<Self> {
        let state = StatePaths::for_project_root(project_root).context("preparing store paths")?;
        let accounts =
            crate::agents::room_accounts(&state.workspace_record, Some(project_root), machine)?;
        Ok(Self {
            accounts: Ok(accounts),
            machine: machine.accounts.use_accounts.clone(),
        })
    }

    /// The standing with no room and no project: the machine layer alone.
    pub fn machine_only(machine: &MachineConfig) -> Self {
        Self {
            accounts: Ok(crate::agents::RoomAccounts::machine(machine)),
            machine: machine.accounts.use_accounts.clone(),
        }
    }

    /// An unreadable position has no active account; machine scopes remain known.
    pub fn unread(machine: &MachineConfig, error: String) -> Self {
        Self {
            accounts: Err(error),
            machine: machine.accounts.use_accounts.clone(),
        }
    }

    /// The kind's current account, or none when that kind cannot launch here.
    pub fn active(&self, kind: &AgentKind) -> Option<LoginName> {
        self.accounts.as_ref().ok()?.name(kind).ok()
    }

    pub fn selection(&self, account: &LoginKey) -> AccountSelection {
        AccountSelection::of(self.accounts.as_ref(), account)
    }

    /// The layer a launch of this kind follows.
    pub fn deciding(&self, kind: &AgentKind) -> Option<Deciding> {
        Some(match self.accounts.as_ref().ok()?.source(kind).ok()? {
            crate::agents::LoginSource::Pinned => Deciding::Room,
            crate::agents::LoginSource::Project => Deciding::Project,
            crate::agents::LoginSource::Machine | crate::agents::LoginSource::Provider => {
                Deciding::Machine
            }
        })
    }

    /// The layers that explicitly select `name` for `kind`.
    pub fn scopes(&self, kind: &AgentKind, name: &LoginName) -> Scopes {
        let mut scopes = BTreeSet::new();
        if self
            .accounts
            .as_ref()
            .ok()
            .and_then(|accounts| accounts.pin(kind))
            == Some(name)
        {
            scopes.insert(Scope::ThisRoom);
        }
        if self
            .accounts
            .as_ref()
            .ok()
            .and_then(crate::agents::RoomAccounts::project)
            .and_then(|project| project.applied(kind))
            == Some(name)
        {
            scopes.insert(Scope::ThisProject);
        }
        if self.machine.get(kind).cloned().unwrap_or_default() == *name {
            scopes.insert(Scope::NewRooms);
        }
        Scopes(scopes)
    }

    /// Every account a layer names, declared or not.
    pub fn selected(&self) -> BTreeSet<LoginKey> {
        let pins = self
            .accounts
            .as_ref()
            .ok()
            .map(crate::agents::RoomAccounts::pinned_names)
            .unwrap_or_default();
        let project = self
            .accounts
            .as_ref()
            .ok()
            .and_then(crate::agents::RoomAccounts::project)
            .into_iter()
            .flat_map(crate::trust::ProjectLogins::applied_entries);
        pins.iter()
            .chain(project)
            .chain(self.machine.iter())
            .map(|(kind, name)| LoginKey::new(kind.clone(), name.clone()))
            .collect()
    }

    /// Whether the machine selects `name`, for source-specific diagnostics.
    pub fn machine_selects(&self, kind: &AgentKind, name: &LoginName) -> bool {
        self.machine.get(kind) == Some(name)
    }

    /// The kind-specific refusals, without hiding other kinds' active accounts.
    pub fn blocked(&self) -> Option<String> {
        let accounts = self.accounts.as_ref().ok()?;
        let mut problems: BTreeSet<_> = crate::agents::known_kinds()
            .filter_map(|kind| {
                accounts
                    .account(&AgentKind::new_unchecked(kind))
                    .err()
                    .map(|error| error.to_string())
            })
            .collect();
        if let Some(warning) = accounts
            .project()
            .and_then(|project| project.warning.as_ref())
        {
            problems.insert(warning.clone());
        }
        (!problems.is_empty()).then(|| problems.into_iter().collect::<Vec<_>>().join("; "))
    }
}

/// Live agents on one account by state. The counts are disjoint: a hibernated
/// agent counts as hibernated whatever its status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct AgentStateCounts {
    /// Mid-turn, including a turn parked on a provider limit.
    pub running: usize,
    /// Blocked on the user.
    pub waiting: usize,
    /// At rest: idle, finished, failed, or sleeping on a wait.
    pub idle: usize,
    /// Frozen by hibernation; a wake for idle compaction or keep-warm can
    /// still spend.
    pub hibernated: usize,
}

impl AgentStateCounts {
    pub fn total(&self) -> usize {
        self.running + self.waiting + self.idle + self.hibernated
    }
}

/// Non-hibernated live state of an awake agent counted on an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AwakeAgentState {
    /// Mid-turn, including a turn parked on a provider limit.
    Running,
    /// Blocked on the user.
    Waiting,
    /// At rest: idle, finished, failed, or sleeping on a wait.
    Idle,
}

/// One awake (non-hibernated) live agent counted on an account.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct AwakeAgent {
    pub id: crate::ids::AgentSessionId,
    pub name: Option<String>,
    pub workspace_id: crate::ids::WorkspaceId,
    pub state: AwakeAgentState,
    pub last_activity: jiff::Timestamp,
}

/// Live agent counts and awake-agent inventory for one account, collected in
/// one walk so `awake.len() == counts.running + counts.waiting + counts.idle`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoginLiveAgents {
    pub counts: AgentStateCounts,
    pub awake: Vec<AwakeAgent>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct AccountSelection {
    pub active: bool,
    pub active_source: Option<crate::agents::LoginSource>,
    pub active_error: Option<String>,
}

impl AccountSelection {
    pub(crate) fn of(
        accounts: Result<&crate::agents::RoomAccounts, impl std::fmt::Display>,
        account: &LoginKey,
    ) -> Self {
        let selected = accounts
            .map_err(|error| error.to_string())
            .and_then(|accounts| {
                accounts
                    .account(&account.kind)
                    .map_err(|error| error.to_string())
            });
        match selected {
            Ok(selected) if selected.name == account.name => Self {
                active: true,
                active_source: Some(selected.source),
                active_error: None,
            },
            Ok(_) => Self::default(),
            Err(error) => Self {
                active_error: Some(error),
                ..Self::default()
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct AccountAgents {
    pub agents: Option<usize>,
    pub agent_states: Option<AgentStateCounts>,
    pub awake_agents: Option<Vec<AwakeAgent>>,
}

impl AccountAgents {
    pub fn of(inventory: Option<&BTreeMap<LoginKey, LoginLiveAgents>>, account: &LoginKey) -> Self {
        let Some(inventory) = inventory else {
            return Self::default();
        };
        let live = inventory.get(account).cloned().unwrap_or_default();
        Self {
            agents: Some(live.counts.total()),
            agent_states: Some(live.counts),
            awake_agents: Some(live.awake),
        }
    }
}

/// Agents per account whose provider can be writing, across every live room,
/// each room read without creating its store, split by state and awake-agent
/// inventory: for every account, `counts.total()` is the number
/// [`other_live_agents_on`] answers with nothing launching.
pub fn live_agents_by_login() -> Result<BTreeMap<LoginKey, LoginLiveAgents>, super::LiveRoomErr> {
    Ok(agents_by_login(
        &live_room_agents(None)?,
        jiff::Timestamp::now(),
    ))
}

/// Running agents on an account in rooms that follow its machine default.
pub fn live_agents_on_machine_default(
    account: &LoginKey,
    machine: &MachineConfig,
) -> Result<usize, super::LiveRoomErr> {
    Ok(live_room_agents(Some((&account.kind, machine)))?
        .iter()
        .map(|(_, agents)| count_others_on(agents, account, &[]))
        .sum())
}

/// Agents on `account` whose provider can be writing, across every live room,
/// besides the `launching` one. A row counts once a pane is attached to it: a
/// seat of a batch that has not started and a row a rebirth recovered have
/// none. Every producer of the launch wrapper places it in a pane, a
/// supervised headless run included (held by the `deep` journey's
/// `tmux_supervised_run_holds_its_account_history_link_until_it_dies` and its
/// Zellij twin), and the wrapper links the account before it binds that pane
/// and starts the provider. A row whose recorded owner process is dead does
/// not count: a room's published rollup can still hold it when the launch
/// failed or was killed after its pane was bound. A session a remote-control
/// daemon serves has no pane of its own and stays out: the account-link
/// reconciler asks the provider for the daemon itself.
pub fn other_live_agents_on(
    account: &LoginKey,
    launching: &[crate::ids::AgentSessionId],
) -> Result<usize, super::LiveRoomErr> {
    Ok(live_room_agents(None)?
        .iter()
        .map(|(_, agents)| count_others_on(agents, account, launching))
        .sum())
}

fn live_room_agents(
    machine_default: Option<(&AgentKind, &MachineConfig)>,
) -> Result<Vec<(StatePaths, Vec<crate::agents::AgentState>)>, super::LiveRoomErr> {
    let mut rooms = Vec::new();
    for room in super::session::room_inventory()?.live {
        let unreadable = || super::LiveRoomErr::RoomAgents {
            session_name: room.session_name.clone(),
            project_root: room.project_root.clone(),
        };
        let paths =
            StatePaths::for_workspace(room.workspace_id.clone()).map_err(|_| unreadable())?;
        if let Some((kind, machine)) = machine_default {
            let accounts = crate::agents::room_accounts(&paths.workspace_record, None, machine)
                .map_err(|_| unreadable())?;
            if !matches!(
                accounts.source(kind).map_err(|_| unreadable())?,
                crate::agents::LoginSource::Machine | crate::agents::LoginSource::Provider
            ) {
                continue;
            }
        }
        // An unreadable live room could hold any account: do not undercount it.
        let runtime = RuntimePaths::for_workspace(room.workspace_id).map_err(|_| unreadable())?;
        let agents = room_agents(&paths, runtime)
            .ok()
            .flatten()
            .ok_or_else(unreadable)?;
        rooms.push((paths, agents));
    }
    Ok(rooms)
}

pub fn known_agents_by_login(
    now: jiff::Timestamp,
) -> Result<BTreeMap<LoginKey, LoginLiveAgents>, super::LiveRoomErr> {
    known_agents_by_login_under(
        &crate::disk::paths::rimz_home(),
        &crate::disk::paths::runtime_home(),
        now,
    )
}

fn known_agents_by_login_under(
    home: &Path,
    runtime_home: &Path,
    now: jiff::Timestamp,
) -> Result<BTreeMap<LoginKey, LoginLiveAgents>, super::LiveRoomErr> {
    let known = crate::workspace::known_workspaces_read_only_under(
        &crate::disk::paths::workspaces_dir_under(home),
    )
    .map_err(|source| super::LiveRoomErr::WorkspaceRecords { source })?;
    let mut rooms = Vec::new();
    for room in known {
        let paths = StatePaths::under_named(room.workspace_id, room.dir_name, home);
        let runtime = RuntimePaths::for_state_under(&paths, runtime_home);
        let agents =
            room_agents(&paths, runtime).map_err(|source| super::LiveRoomErr::KnownRoomAgents {
                session_name: room.session_name,
                project_root: room.project_root,
                source: Box::new(source),
            })?;
        if let Some(agents) = agents {
            rooms.push((paths, agents));
        }
    }
    Ok(agents_by_login(&rooms, now))
}

fn room_agents(
    paths: &StatePaths,
    runtime: RuntimePaths,
) -> Result<Option<Vec<crate::agents::AgentState>>, crate::store::StoreErr> {
    let Some(store) = Store::open_existing(paths.clone(), runtime) else {
        return Ok(None);
    };
    let snapshot = store.snapshot_cached()?;
    Ok(Some(std::sync::Arc::unwrap_or_clone(snapshot.agents)))
}

fn agents_by_login(
    rooms: &[(StatePaths, Vec<crate::agents::AgentState>)],
    now: jiff::Timestamp,
) -> BTreeMap<LoginKey, LoginLiveAgents> {
    let mut by_login = BTreeMap::new();
    for (paths, agents) in rooms {
        count_live_logins(
            &mut by_login,
            &paths.workspace_id,
            agents,
            &crate::store::hibernate::read_cached(paths),
            now,
        );
    }
    sort_awake_agents(&mut by_login);
    by_login
}

fn count_live_logins(
    by_login: &mut BTreeMap<LoginKey, LoginLiveAgents>,
    workspace_id: &crate::ids::WorkspaceId,
    agents: &[crate::agents::AgentState],
    hibernated: &[HibernatedEntry],
    now: jiff::Timestamp,
) {
    for agent in agents.iter().filter(|agent| can_write(agent)) {
        let entry = by_login.entry(agent.login_key()).or_default();
        if hibernated
            .iter()
            .any(|frozen| frozen.kind == agent.kind && frozen.agent_id == agent.agent_id)
        {
            entry.counts.hibernated += 1;
        } else {
            let state = match agent.effective_status(now) {
                AgentStatus::Running | AgentStatus::Paused => {
                    entry.counts.running += 1;
                    AwakeAgentState::Running
                }
                AgentStatus::Waiting => {
                    entry.counts.waiting += 1;
                    AwakeAgentState::Waiting
                }
                AgentStatus::Idle
                | AgentStatus::Success
                | AgentStatus::Failed
                | AgentStatus::Sleeping => {
                    entry.counts.idle += 1;
                    AwakeAgentState::Idle
                }
            };
            entry.awake.push(AwakeAgent {
                id: agent.agent_id.clone(),
                name: agent.name.clone(),
                workspace_id: workspace_id.clone(),
                state,
                last_activity: agent.last_activity,
            });
        }
    }
}

fn sort_awake_agents(by_login: &mut BTreeMap<LoginKey, LoginLiveAgents>) {
    for entry in by_login.values_mut() {
        entry.awake.sort_by(|a, b| {
            b.last_activity
                .cmp(&a.last_activity)
                .then_with(|| a.workspace_id.cmp(&b.workspace_id))
                .then_with(|| a.id.cmp(&b.id))
        });
    }
}

/// Whether a provider behind this row can be writing its account's history.
fn can_write(agent: &crate::agents::AgentState) -> bool {
    agent.ended_at.is_none()
        && agent.pane.is_some()
        && !agent.is_provider_subagent()
        && crate::store::runtime::agent_liveness(agent) != AgentLiveness::Dead
}

fn count_others_on(
    agents: &[crate::agents::AgentState],
    account: &LoginKey,
    launching: &[crate::ids::AgentSessionId],
) -> usize {
    agents
        .iter()
        .filter(|agent| {
            can_write(agent)
                && agent.login_key() == *account
                && !launching.contains(&agent.agent_id)
        })
        .count()
}

#[cfg(test)]
mod tests;
