use serde::{Deserialize, Serialize, Serializer};
use std::str::FromStr;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct WorktreeConfig {
    pub dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<WorktreeBase>,
    pub hooks: WorktreeHooks,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self {
            dir: "../{repo}-worktrees".to_owned(),
            base: None,
            hooks: WorktreeHooks::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct WorktreeHooks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("agents.worktree.hooks.{event} cannot be empty; set a command or remove the key")]
pub struct WorktreeHooksConfigErr {
    event: &'static str,
}

impl WorktreeHooks {
    pub(crate) fn validate(&self) -> Result<(), WorktreeHooksConfigErr> {
        for (event, command) in [("created", &self.created), ("removed", &self.removed)] {
            if command
                .as_ref()
                .is_some_and(|command| command.trim().is_empty())
            {
                return Err(WorktreeHooksConfigErr { event });
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorktreeBase {
    #[default]
    Head,
    Fresh,
    Explicit(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("worktree base cannot be empty")]
pub struct WorktreeBaseParseError;

impl Serialize for WorktreeBase {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_config_value())
    }
}

impl WorktreeBase {
    pub(crate) fn as_refspec(&self) -> &str {
        match self {
            Self::Head => "HEAD",
            Self::Fresh => "origin/HEAD",
            Self::Explicit(value) => value,
        }
    }

    fn as_config_value(&self) -> &str {
        match self {
            Self::Head => "head",
            Self::Fresh => "fresh",
            Self::Explicit(value) => value,
        }
    }
}

impl FromStr for WorktreeBase {
    type Err = WorktreeBaseParseError;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(WorktreeBaseParseError);
        }
        Ok(match trimmed {
            "head" => Self::Head,
            "fresh" => Self::Fresh,
            other => Self::Explicit(other.to_owned()),
        })
    }
}

impl<'de> Deserialize<'de> for WorktreeBase {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}
