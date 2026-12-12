use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineProfileOrigin {
    Home,
    Pack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineProfileRelation {
    Parent,
    TeamSeat,
    Subagent,
    TaskTarget,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct MachineProfileRef {
    pub name: String,
    pub origin: MachineProfileOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
    pub relation: MachineProfileRelation,
    pub runs_with_profile_powers_and_env: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProfilePrivilege {
    pub agent_kind: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_mode: Option<String>,
    pub isolation: String,
    pub allowed_tools: Vec<String>,
    pub env_keys: Vec<String>,
    pub machine_profiles: Vec<MachineProfileRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TeamSeatPrivilege {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(flatten)]
    pub privilege: ProfilePrivilege,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorkflowEmbeddedPrivilege {
    pub name: String,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privilege: Option<ProfilePrivilege>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncomputed_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TaskTailFlags {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub subagent_profile: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub passthrough: Vec<String>,
}

impl TaskTailFlags {
    pub fn is_empty(&self) -> bool {
        self.mode.is_none()
            && self.isolation.is_none()
            && self.account.is_none()
            && self.harness.is_none()
            && self.model.is_none()
            && self.tier.is_none()
            && !self.subagent_profile
            && self.verify.is_none()
            && self.passthrough.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TaskPrivilege {
    pub launch_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<Vec<String>>,
    #[serde(skip_serializing_if = "TaskTailFlags::is_empty")]
    pub tail_flags: TaskTailFlags,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub seats: Vec<TeamSeatPrivilege>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_origin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemPrivilege {
    Profile(ProfilePrivilege),
    Team {
        seats: Vec<TeamSeatPrivilege>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        commands: Vec<Vec<String>>,
    },
    Trait {
        summary: String,
    },
    Workflow {
        script: String,
        embedded_profiles: Vec<WorkflowEmbeddedPrivilege>,
    },
    Task(TaskPrivilege),
    Lsp {
        command: Vec<String>,
    },
    Env {
        agent_kind: String,
        env_keys: Vec<String>,
    },
    Account {
        provider: String,
        account: String,
    },
    Uncomputed {
        reason: String,
    },
}
