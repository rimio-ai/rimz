//! The answer of every tool that starts something, and the one place an id is built and
//! parsed.

use serde::Serialize;

use crate::ids::{AskId, AskToken};
use crate::mcp::Failure;
use crate::mcp::catalog::StartedKind;

const ASK_TOKEN_PREFIX: &str = "ask_";

/// The MCP id (`ask:<8 chars>`) for a raised ask, from its [`AskId`].
pub(super) fn ask_id(id: &AskId) -> String {
    let shown = id.shown();
    // `AskId::shown` always formats with the `ask_` prefix (`shown_short_id`).
    let name = shown
        .strip_prefix(ASK_TOKEN_PREFIX)
        .expect("AskId::shown begins with ask_");
    TaskKind::Ask.id(name)
}

/// The [`AskToken`] named by the `<name>` part of an `ask:<name>` id.
pub(super) fn parse_ask_name(name: &str, id: &str) -> Result<AskToken, Failure> {
    AskToken::parse(&format!("{ASK_TOKEN_PREFIX}{name}")).map_err(|_| {
        Failure::new(format!("invalid ask id `{id}`"))
            .with_hint("an ask id is `ask:` and the 8 characters `ask` returned")
    })
}

/// A thing a tool starts, or an ask raised through `ask`, named in an id by its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskKind {
    Subagent,
    Agent,
    Team,
    Workflow,
    Schedule,
    Shell,
    Watch,
    Ask,
}

impl TaskKind {
    const ALL: [Self; 8] = [
        Self::Subagent,
        Self::Agent,
        Self::Team,
        Self::Workflow,
        Self::Schedule,
        Self::Shell,
        Self::Watch,
        Self::Ask,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subagent => "subagent",
            Self::Agent => "agent",
            Self::Team => "team",
            Self::Workflow => "workflow",
            Self::Schedule => "schedule",
            Self::Shell => "shell",
            Self::Watch => "watch",
            Self::Ask => "ask",
        }
    }

    /// The id of the thing of this kind named `name`: the kind, a colon, the name.
    pub fn id(self, name: &str) -> String {
        format!("{}:{name}", self.as_str())
    }

    /// The kind and name an id holds. An id of another shape, such as a provider's own task
    /// id, is refused with the tool that ends it.
    pub fn parse(id: &str) -> Result<(Self, &str), Failure> {
        id.split_once(':')
            .and_then(|(kind, name)| {
                let kind = Self::ALL.into_iter().find(|known| known.as_str() == kind)?;
                (!name.is_empty()).then_some((kind, name))
            })
            .ok_or_else(|| {
                Failure::new(format!("`{id}` is no RimZ task or ask id")).with_hint(
                    "an id is a kind (subagent, agent, team, workflow, schedule, shell, watch, \
                     or ask), a colon, and a name, as `tasks` or `ask` gives it; end a task or \
                     subagent your provider started with your provider's own tool",
                )
            })
    }

    /// The call that stops the thing `id` names.
    pub fn stop_call(id: &str) -> String {
        format!("stop({{id: \"{id}\"}})")
    }
}

impl From<StartedKind> for TaskKind {
    fn from(kind: StartedKind) -> Self {
        match kind {
            StartedKind::Subagent => Self::Subagent,
            StartedKind::Agent => Self::Agent,
            StartedKind::Team => Self::Team,
            StartedKind::Workflow => Self::Workflow,
            StartedKind::Schedule => Self::Schedule,
            StartedKind::Shell => Self::Shell,
            StartedKind::Watch => Self::Watch,
        }
    }
}

/// What a start answers: the thing's id, that it runs, the exact call that
/// stops it, and how its result reaches an agent that does not block.
#[derive(Debug, Serialize)]
pub struct Start {
    pub id: String,
    pub status: &'static str,
    pub stop: String,
    pub report: String,
    /// What the launch changed or skipped of what was asked, each as the command prints it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Start {
    pub fn running(kind: TaskKind, name: &str, report: impl Into<String>) -> Self {
        let id = kind.id(name);
        Self {
            stop: TaskKind::stop_call(&id),
            id,
            status: "running",
            report: report.into(),
            warnings: Vec::new(),
        }
    }
}
