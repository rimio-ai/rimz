use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundShell {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub started_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum BackgroundShellReport {
    Started { shell: BackgroundShell },
    Snapshot { shells: Vec<BackgroundShell> },
    Finished { ids: Vec<String> },
}

impl BackgroundShellReport {
    pub(crate) fn apply(&self, shells: &mut Vec<BackgroundShell>) {
        match self {
            Self::Started { shell } => {
                if !shells.iter().any(|known| known.id == shell.id) {
                    shells.push(shell.clone());
                }
            }
            Self::Snapshot { shells: reported } => {
                let next = reported
                    .iter()
                    .map(|shell| {
                        let started_at = shells
                            .iter()
                            .find(|known| known.id == shell.id)
                            .map_or(shell.started_at, |known| known.started_at);
                        BackgroundShell {
                            started_at,
                            ..shell.clone()
                        }
                    })
                    .collect();
                *shells = next;
            }
            Self::Finished { ids } => shells.retain(|known| !ids.contains(&known.id)),
        }
    }
}

pub const BACKGROUND_SCRIPT_SHOWN_AFTER: SignedDuration = SignedDuration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundScript {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum BackgroundScriptReport {
    Started { script: BackgroundScript },
    Finished { id: String },
    NoneRunning,
}

impl BackgroundScriptReport {
    pub(crate) fn apply(&self, scripts: &mut Vec<BackgroundScript>) {
        match self {
            Self::Started { script } => {
                if !scripts.iter().any(|known| known.id == script.id) {
                    scripts.push(script.clone());
                }
            }
            Self::Finished { id } => scripts.retain(|known| known.id != *id),
            Self::NoneRunning => scripts.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(id: &str, started_at: i64) -> BackgroundShell {
        BackgroundShell {
            id: id.to_owned(),
            command: Some(format!("run {id}")),
            description: None,
            started_at: Timestamp::from_second(started_at).unwrap(),
        }
    }

    fn script(id: &str, started_at: i64) -> BackgroundScript {
        BackgroundScript {
            id: id.to_owned(),
            description: Some(format!("run {id}")),
            started_at: Timestamp::from_second(started_at).unwrap(),
            held_by: None,
        }
    }

    #[test]
    fn reports_fold_launch_snapshot_and_finish_keeping_first_sighting() {
        let mut shells = Vec::new();
        BackgroundShellReport::Started {
            shell: shell("a", 10),
        }
        .apply(&mut shells);
        BackgroundShellReport::Started {
            shell: shell("a", 20),
        }
        .apply(&mut shells);
        assert_eq!(shells, vec![shell("a", 10)]);

        BackgroundShellReport::Snapshot {
            shells: vec![shell("a", 30), shell("b", 30)],
        }
        .apply(&mut shells);
        assert_eq!(shells, vec![shell("a", 10), shell("b", 30)]);

        BackgroundShellReport::Finished {
            ids: vec!["a".to_owned()],
        }
        .apply(&mut shells);
        assert_eq!(shells, vec![shell("b", 30)]);

        BackgroundShellReport::Snapshot { shells: Vec::new() }.apply(&mut shells);
        assert!(shells.is_empty());
    }

    #[test]
    fn reports_fold_start_finish_and_none_running_keeping_first_sighting() {
        let mut scripts = Vec::new();
        for (id, at) in [("a", 10), ("a", 20), ("b", 30)] {
            BackgroundScriptReport::Started {
                script: script(id, at),
            }
            .apply(&mut scripts);
        }
        assert_eq!(scripts, vec![script("a", 10), script("b", 30)]);

        BackgroundScriptReport::Finished { id: "a".to_owned() }.apply(&mut scripts);
        assert_eq!(scripts, vec![script("b", 30)]);

        BackgroundScriptReport::NoneRunning.apply(&mut scripts);
        assert!(scripts.is_empty());
    }
}
