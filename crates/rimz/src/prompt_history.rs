use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::paths;

pub const MAX_ENTRIES: usize = 200;
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptEntry {
    #[serde(with = "jiff::fmt::serde::timestamp::second::required")]
    pub at: Timestamp,
    pub text: String,
    pub to: String,
}

#[derive(Debug, thiserror::Error)]
pub enum PromptHistoryErr {
    #[error("preparing prompt history directory {path}: {source}")]
    Dir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("reading prompt history {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("locking prompt history {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: crate::disk::lock::LockErr,
    },
    #[error("writing prompt history {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: crate::disk::atomic::AtomicErr,
    },
    #[error("deleting prompt history {path}: {source}")]
    Delete {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

pub fn load() -> Result<Vec<PromptEntry>, PromptHistoryErr> {
    load_under(&paths::rimz_home())
}

pub fn load_under(_home: &Path) -> Result<Vec<PromptEntry>, PromptHistoryErr> {
    Ok(Vec::new())
}

pub fn record(text: &str, to: &str, now: Timestamp) -> Result<bool, PromptHistoryErr> {
    record_under(&paths::rimz_home(), text, to, now)
}

pub fn record_under(
    _home: &Path,
    _text: &str,
    _to: &str,
    _now: Timestamp,
) -> Result<bool, PromptHistoryErr> {
    Ok(false)
}

pub fn forget(text: &str) -> Result<bool, PromptHistoryErr> {
    forget_under(&paths::rimz_home(), text)
}

pub fn forget_under(_home: &Path, _text: &str) -> Result<bool, PromptHistoryErr> {
    Ok(false)
}

pub fn delete() -> Result<bool, PromptHistoryErr> {
    delete_under(&paths::rimz_home())
}

pub fn delete_under(_home: &Path) -> Result<bool, PromptHistoryErr> {
    Ok(false)
}
