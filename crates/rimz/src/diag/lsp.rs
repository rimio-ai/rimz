//! Machine-level language-server refusals, queue timeouts, kills, and crashes.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const LSP_LOG_NAME: &str = "lsp.log.jsonl";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Record {
    pub at: jiff::Timestamp,
    pub root: PathBuf,
    pub server: String,
    pub event: String,
    pub details: serde_json::Value,
}

pub(crate) fn append(record: &Record) {
    crate::disk::rotating::append(
        &crate::disk::paths::logs_dir().join(LSP_LOG_NAME),
        4 * 1024 * 1024,
        record,
    );
}

pub fn recent() -> Vec<Record> {
    let mut records = Vec::new();
    crate::disk::rotating::visit_records(
        &crate::disk::paths::logs_dir().join(LSP_LOG_NAME),
        |record| records.push(record),
    );
    records
}
