use std::path::{Path, PathBuf};

use jiff::Timestamp;

pub const TARGET_SLOT: &str = "{target}";

#[derive(Clone, Debug, PartialEq)]
pub struct CommandUse {
    pub argv: Vec<String>,
    pub count: u64,
    pub first_used: Timestamp,
    pub last_used: Timestamp,
    pub current_score: f64,
}

impl CommandUse {
    pub fn has_target_slot(&self) -> bool {
        self.argv.iter().any(|word| word == TARGET_SLOT)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CommandHistoryErr {
    #[error("reading command history {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("decoding command history {path}: {source}")]
    Decode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid command history {path}: {reason}")]
    Invalid { path: PathBuf, reason: String },
    #[error(
        "command history {path} has format version {found}; this binary supports up to {supported}"
    )]
    Newer {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error("locking command history {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: crate::disk::lock::LockErr,
    },
    #[error("writing command history {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: crate::disk::atomic::AtomicErr,
    },
}

impl CommandHistoryErr {
    pub fn path(&self) -> &Path {
        match self {
            Self::Read { path, .. }
            | Self::Decode { path, .. }
            | Self::Invalid { path, .. }
            | Self::Newer { path, .. }
            | Self::Lock { path, .. }
            | Self::Write { path, .. } => path,
        }
    }
}

pub fn normalize_argv(argv: &[String], target: Option<&str>) -> Vec<String> {
    let target = target.filter(|target| !target.is_empty());
    argv.iter()
        .map(|word| match target {
            Some(target) if word == target => TARGET_SLOT.to_owned(),
            _ => word.clone(),
        })
        .collect()
}

pub fn record(
    _argv: &[String],
    _target: Option<&str>,
    _now: Timestamp,
) -> Result<(), CommandHistoryErr> {
    todo!("command_history::record implemented in T2")
}

pub fn view(_now: Timestamp) -> Result<Vec<CommandUse>, CommandHistoryErr> {
    todo!("command_history::view implemented in T2")
}

pub fn forget(_argv: &[String]) -> Result<bool, CommandHistoryErr> {
    todo!("command_history::forget implemented in T2")
}
