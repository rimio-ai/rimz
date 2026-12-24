//! Live message queue store backed by one JSONL file per workspace.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tracing::warn;

use super::{MessageRecord, MessageStatus};
use crate::disk::atomic;
use crate::disk::buckets::{bucket_file_name, bucket_files};
use crate::disk::retention::TRANSCRIPT_FILE_DAYS;

const QUEUE_FILE: &str = "messages.jsonl";
const HISTORY_READ_LIMIT: usize = 500;

thread_local! {
    static PARSED_MESSAGES: crate::disk::parse_cache::KeyedParseCache<ParsedMessages> =
        crate::disk::parse_cache::KeyedParseCache::default();
}

/// Nontransactional projection reads only; queue writers keep using `read_queue`.
pub(crate) fn cached_messages(
    paths: &crate::StatePaths,
    include_history: bool,
) -> Vec<Arc<MessageRecord>> {
    let mut messages = Vec::new();
    if let Ok(Some(records)) = cached_file(&queue_path(&paths.messages_dir))
        && let Ok(records) = records.as_ref()
    {
        messages.extend(records.iter().cloned());
    }
    if !include_history {
        return messages;
    }
    let Ok(mut files) = bucket_files(&paths.message_history_dir) else {
        return messages;
    };
    files.sort();
    let mut history = Vec::new();
    for path in files.into_iter().rev() {
        let parsed = match cached_file(&path) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => continue,
            Err(_) => {
                history.clear();
                break;
            }
        };
        let Ok(records) = parsed.as_ref() else {
            // Match list_history's all-or-nothing error handling.
            history.clear();
            break;
        };
        history.extend(
            records
                .iter()
                .rev()
                .take(HISTORY_READ_LIMIT - history.len())
                .cloned(),
        );
        if history.len() == HISTORY_READ_LIMIT {
            break;
        }
    }
    history.sort_by(|a, b| a.message_id.as_str().cmp(b.message_id.as_str()));
    messages.extend(history);
    messages
}

type ParsedMessages = Result<Vec<Arc<MessageRecord>>>;

fn cached_file(path: &Path) -> io::Result<Option<Arc<ParsedMessages>>> {
    PARSED_MESSAGES.with(|cache| {
        cache.read_with(path, |bytes| {
            Some(
                parse_queue_bytes(path, bytes)
                    .map(|records| records.into_iter().map(Arc::new).collect()),
            )
        })
    })
}

#[derive(Debug, thiserror::Error)]
pub enum MessageStoreErr {
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("json parse error on {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

pub(super) type Result<T> = std::result::Result<T, MessageStoreErr>;

pub(in crate::store) fn append_history_many(
    messages_dir: &Path,
    messages: &[MessageRecord],
) -> Result<()> {
    let mut buckets = std::collections::BTreeMap::<PathBuf, Vec<u8>>::new();
    for message in messages {
        let path = messages_dir.join(bucket_file_name(message.updated_at, TRANSCRIPT_FILE_DAYS));
        let bytes = buckets.entry(path.clone()).or_default();
        serde_json::to_writer(&mut *bytes, message).map_err(|source| MessageStoreErr::Json {
            path: path.clone(),
            source,
        })?;
        bytes.push(b'\n');
    }
    for (path, bytes) in buckets {
        atomic::append_record_bytes(&path, &bytes)?;
    }
    Ok(())
}

pub(in crate::store) fn list_history(messages_dir: &Path) -> Result<Vec<MessageRecord>> {
    let mut files = bucket_files(messages_dir).map_err(|source| MessageStoreErr::Io {
        path: messages_dir.to_path_buf(),
        source,
    })?;
    files.sort();
    let mut messages = Vec::new();
    for path in files.into_iter().rev() {
        messages.extend(
            read_queue_file(&path)?
                .into_iter()
                .rev()
                .take(HISTORY_READ_LIMIT - messages.len()),
        );
        if messages.len() == HISTORY_READ_LIMIT {
            break;
        }
    }
    sort_messages(&mut messages);
    Ok(messages)
}

pub(in crate::store) fn list_pending(messages_dir: &Path) -> Result<Vec<MessageRecord>> {
    Ok(read_queue(messages_dir)?
        .into_iter()
        .filter(|message| message.status == MessageStatus::Queued)
        .collect())
}

pub(in crate::store) fn read_status(
    messages_dir: &Path,
    history_dir: &Path,
    message_id: &crate::ids::MessageId,
) -> Result<Option<MessageStatus>> {
    #[derive(serde::Deserialize)]
    struct StatusRow {
        message_id: crate::ids::MessageId,
        status: MessageStatus,
    }
    Ok(
        find_row(messages_dir, history_dir, message_id, |row: &StatusRow| {
            &row.message_id
        })?
        .map(|row| row.status),
    )
}

pub(in crate::store) fn read_record(
    messages_dir: &Path,
    history_dir: &Path,
    message_id: &crate::ids::MessageId,
) -> Result<Option<MessageRecord>> {
    find_row(
        messages_dir,
        history_dir,
        message_id,
        |row: &MessageRecord| &row.message_id,
    )
}

/// The row for `message_id`, decoded as `T`: the live queue first, then every history bucket,
/// newest first.
fn find_row<T: serde::de::DeserializeOwned>(
    messages_dir: &Path,
    history_dir: &Path,
    message_id: &crate::ids::MessageId,
    id: fn(&T) -> &crate::ids::MessageId,
) -> Result<Option<T>> {
    if let Some(row) = row_in_file(&queue_path(messages_dir), message_id, id)? {
        return Ok(Some(row));
    }
    let mut files = bucket_files(history_dir).map_err(|source| MessageStoreErr::Io {
        path: history_dir.to_path_buf(),
        source,
    })?;
    files.sort();
    for path in files.into_iter().rev() {
        if let Some(row) = row_in_file(&path, message_id, id)? {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

fn row_in_file<T: serde::de::DeserializeOwned>(
    path: &Path,
    message_id: &crate::ids::MessageId,
    id: fn(&T) -> &crate::ids::MessageId,
) -> Result<Option<T>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(MessageStoreErr::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    for row in serde_json::Deserializer::from_reader(io::BufReader::new(file)).into_iter::<T>() {
        let row = row.map_err(|source| MessageStoreErr::Json {
            path: path.to_path_buf(),
            source,
        })?;
        if id(&row) == message_id {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

pub(in crate::store) fn read_queue(messages_dir: &Path) -> Result<Vec<MessageRecord>> {
    let path = queue_path(messages_dir);
    if !path.exists() {
        return Ok(Vec::new());
    }
    read_queue_file(&path)
}

fn read_queue_file(path: &Path) -> Result<Vec<MessageRecord>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(MessageStoreErr::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    parse_queue_bytes(path, &bytes)
}

fn parse_queue_bytes(path: &Path, bytes: &[u8]) -> Result<Vec<MessageRecord>> {
    let tail_terminated = bytes.ends_with(b"\n");
    let lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    let last_non_empty = lines.iter().rposition(|line| !line.trim_ascii().is_empty());
    let mut messages = Vec::new();
    for (idx, line) in lines.into_iter().enumerate() {
        let line = line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<MessageRecord>(line) {
            Ok(message) => messages.push(message),
            Err(source) if Some(idx) == last_non_empty && !tail_terminated => {
                warn!(
                    path = %path.display(),
                    line = idx + 1,
                    error = %source,
                    "skipping torn trailing message queue record"
                );
                break;
            }
            Err(source) => {
                return Err(MessageStoreErr::Json {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }
    sort_messages(&mut messages);
    Ok(messages)
}

#[must_use = "durability barrier; check the result"]
pub(in crate::store) fn write_queue(messages_dir: &Path, messages: &[MessageRecord]) -> Result<()> {
    write_messages_file(&queue_path(messages_dir), messages)
}

fn write_messages_file(path: &Path, messages: &[MessageRecord]) -> Result<()> {
    let mut messages = messages.to_vec();
    sort_messages(&mut messages);
    let mut bytes = Vec::new();
    for message in &messages {
        serde_json::to_writer(&mut bytes, message).map_err(|source| MessageStoreErr::Json {
            path: path.to_path_buf(),
            source,
        })?;
        bytes.push(b'\n');
    }
    atomic::write_bytes_atomically(path, &bytes)?;
    Ok(())
}

fn queue_path(messages_dir: &Path) -> PathBuf {
    messages_dir.join(QUEUE_FILE)
}

fn sort_messages(messages: &mut [MessageRecord]) {
    messages.sort_by(|a, b| a.message_id.as_str().cmp(b.message_id.as_str()));
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::agents::AgentState;
    use crate::ids::{MessageId, WorkspaceId};
    use crate::store::message::DeliveryGate;

    #[test]
    fn missing_messages_dir_lists_empty() {
        let dir = tempdir().unwrap();
        assert!(
            list_pending(&dir.path().join("messages"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn single_file_queue_round_trips_and_removes_records() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let agent = agent();
        let mut first = MessageRecord::new(
            WorkspaceId::from_project_root(dir.path()),
            &agent,
            "first".to_owned(),
            DeliveryGate::Done,
        );
        let second = MessageRecord::new(
            WorkspaceId::from_project_root(dir.path()),
            &agent,
            "second".to_owned(),
            DeliveryGate::Done,
        );

        write_queue(&messages_dir, &[first.clone(), second.clone()]).unwrap();
        assert_eq!(list_pending(&messages_dir).unwrap().len(), 2);

        first.status = MessageStatus::Sent;
        write_queue(&messages_dir, &[first.clone(), second.clone()]).unwrap();

        let mut messages = read_queue(&messages_dir).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages
                .iter()
                .find(|message| message.message_id == first.message_id)
                .unwrap()
                .status,
            MessageStatus::Sent
        );
        assert_eq!(list_pending(&messages_dir).unwrap().len(), 1);
        assert!(queue_path(&messages_dir).exists());

        messages.retain(|message| message.message_id != first.message_id);
        write_queue(&messages_dir, &messages).unwrap();
        let messages = read_queue(&messages_dir).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].message_id, second.message_id);
    }

    #[test]
    fn queue_file_with_an_old_unnamed_lane_still_reads_whole() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let agent = agent();
        let record = |text: &str| {
            MessageRecord::new(
                WorkspaceId::from_project_root(dir.path()),
                &agent,
                text.to_owned(),
                DeliveryGate::Done,
            )
            .with_channel(Some(crate::ids::LaneName::dashed("docs")))
        };
        let (old, other) = (record("old"), record("other"));
        write_queue(&messages_dir, &[old.clone(), other.clone()]).unwrap();
        let path = queue_path(&messages_dir);
        let lines = std::fs::read_to_string(&path).unwrap();
        let lines = lines
            .lines()
            .map(|line| {
                let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
                if value["text"] == "old" {
                    value["channel"] = "feat x".into();
                }
                format!("{value}\n")
            })
            .collect::<String>();
        std::fs::write(&path, lines).unwrap();

        let messages = read_queue(&messages_dir).unwrap();

        assert_eq!(messages.len(), 2);
        let lane = |id: &MessageId| {
            let message = messages.iter().find(|message| &message.message_id == id);
            message
                .and_then(|message| message.channel.clone())
                .map(String::from)
        };
        assert_eq!(lane(&old.message_id).as_deref(), Some("feat-x"));
        assert_eq!(lane(&other.message_id).as_deref(), Some("docs"));
    }

    #[test]
    fn history_round_trips_terminal_text() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let agent = agent();
        let mut message = MessageRecord::new(
            WorkspaceId::from_project_root(dir.path()),
            &agent,
            "delivered body".to_owned(),
            DeliveryGate::Done,
        );
        message.status = MessageStatus::Delivered;

        append_history_many(&messages_dir, std::slice::from_ref(&message)).unwrap();

        let history = list_history(&messages_dir).unwrap();
        assert_eq!(history, vec![message]);
    }

    #[test]
    fn history_batch_preserves_append_order() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let agent = agent();
        let mut first = MessageRecord::new(
            WorkspaceId::from_project_root(dir.path()),
            &agent,
            "first".to_owned(),
            DeliveryGate::Done,
        );
        first.message_id = fixed_message_id(2);
        first.status = MessageStatus::Delivered;
        let mut second = first.clone();
        second.message_id = fixed_message_id(1);
        second.text = "second".to_owned();

        append_history_many(&messages_dir, &[first.clone(), second.clone()]).unwrap();

        let path = messages_dir.join(bucket_file_name(first.updated_at, TRANSCRIPT_FILE_DAYS));
        assert_eq!(list_history(&messages_dir).unwrap(), vec![second, first]);
        let raw = std::fs::read_to_string(path).unwrap();
        assert!(raw.find("first").unwrap() < raw.find("second").unwrap());
    }

    #[test]
    fn history_reads_newest_records_without_opening_older_buckets() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let agent = agent();
        for index in 0..=500 {
            let mut message = MessageRecord::new(
                WorkspaceId::from_project_root(dir.path()),
                &agent,
                "x".repeat(2048),
                DeliveryGate::Done,
            );
            message.message_id = fixed_message_id(index as u64);
            message.status = MessageStatus::Delivered;
            message.updated_at = jiff::Timestamp::from_second(if index == 0 {
                0
            } else if index < 251 {
                604800
            } else {
                1209600
            })
            .unwrap();
            append_history_many(&messages_dir, std::slice::from_ref(&message)).unwrap();
        }

        // An unreadable older bucket proves the reader stops at its bound.
        fs::write(messages_dir.join("1970-01-01.jsonl"), b"invalid json\n").unwrap();
        let history = list_history(&messages_dir).unwrap();
        assert_eq!(history.len(), HISTORY_READ_LIMIT);
        assert_eq!(history[0].message_id, fixed_message_id(1));
        assert_eq!(history[499].message_id, fixed_message_id(500));
        assert!(messages_dir.join("1970-01-01.jsonl").is_file());
        assert!(messages_dir.join("1970-01-08.jsonl").is_file());
    }

    #[test]
    fn unknown_harness_notice_round_trips() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let history_dir = dir.path().join("history");
        let message = MessageRecord::new(
            WorkspaceId::from_project_root(dir.path()),
            &agent(),
            "x".repeat(2048),
            DeliveryGate::Done,
        );
        let mut value = serde_json::to_value(message).unwrap();
        value["sender"] = serde_json::json!({"origin": "harness", "notice": "future_notice"});
        let message: MessageRecord = serde_json::from_value(value.clone()).unwrap();
        write_queue(&messages_dir, std::slice::from_ref(&message)).unwrap();
        let queued = read_queue(&messages_dir).unwrap();
        write_queue(&messages_dir, &queued).unwrap();
        assert_eq!(
            serde_json::to_value(&read_queue(&messages_dir).unwrap()[0]).unwrap(),
            value
        );

        for index in 0..=500 {
            let mut terminal = message.clone();
            terminal.message_id = fixed_message_id(index as u64);
            terminal.status = MessageStatus::Delivered;
            append_history_many(&history_dir, &[terminal]).unwrap();
        }
        let history = list_history(&history_dir).unwrap();
        assert_eq!(history.len(), HISTORY_READ_LIMIT);
        for record in history {
            assert_eq!(
                serde_json::to_value(record).unwrap()["sender"]["notice"],
                "future_notice"
            );
        }
        value["sender"]["notice"] = serde_json::json!(42);
        assert!(serde_json::from_value::<MessageRecord>(value).is_err());
    }

    /// Status has no catch-all, unlike a harness notice: a binary that
    /// predates a status fails the whole history read on one such record.
    #[test]
    fn unknown_status_in_history_fails_the_read() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let mut message = MessageRecord::new(
            WorkspaceId::from_project_root(dir.path()),
            &agent(),
            "settled".to_owned(),
            DeliveryGate::Done,
        );
        message.status = MessageStatus::Delivered;
        append_history_many(&messages_dir, std::slice::from_ref(&message)).unwrap();
        let mut newer = message.clone();
        newer.message_id = fixed_message_id(1);
        let mut value = serde_json::to_value(&newer).unwrap();
        value["status"] = serde_json::json!("future_status");
        let path = messages_dir.join(bucket_file_name(message.updated_at, TRANSCRIPT_FILE_DAYS));
        let mut bytes = fs::read(&path).unwrap();
        serde_json::to_writer(&mut bytes, &value).unwrap();
        bytes.push(b'\n');
        fs::write(&path, bytes).unwrap();

        let err = list_history(&messages_dir).unwrap_err();

        assert!(
            matches!(&err, MessageStoreErr::Json { path: failed, .. } if *failed == path),
            "{err}"
        );
        assert!(err.to_string().contains("future_status"), "{err}");
    }

    #[test]
    fn torn_trailing_line_is_ignored() {
        let dir = tempdir().unwrap();
        let messages_dir = dir.path().join("messages");
        let agent = agent();
        let message = MessageRecord::new(
            WorkspaceId::from_project_root(dir.path()),
            &agent,
            "queued".to_owned(),
            DeliveryGate::Done,
        );
        write_queue(&messages_dir, std::slice::from_ref(&message)).unwrap();
        let mut bytes = std::fs::read(queue_path(&messages_dir)).unwrap();
        bytes.extend_from_slice(b"{\"message_id\"");
        std::fs::write(queue_path(&messages_dir), bytes).unwrap();

        let messages = read_queue(&messages_dir).unwrap();

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].message_id, message.message_id);
    }

    #[test]
    fn cached_messages_clears_history_on_one_unreadable_bucket_and_keeps_live_records() {
        let dir = tempdir().unwrap();
        let paths =
            crate::StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
                .unwrap();
        let agent = agent();
        let mut live = MessageRecord::new(
            paths.workspace_id.clone(),
            &agent,
            "live".to_owned(),
            DeliveryGate::Done,
        );
        live.message_id = fixed_message_id(10);
        write_queue(&paths.messages_dir, std::slice::from_ref(&live)).unwrap();

        let mut archived = MessageRecord::new(
            paths.workspace_id.clone(),
            &agent,
            "history".to_owned(),
            DeliveryGate::Done,
        );
        archived.message_id = fixed_message_id(2);
        archived.status = MessageStatus::Delivered;
        archived.updated_at = jiff::Timestamp::from_second(604_800).unwrap();
        append_history_many(&paths.message_history_dir, std::slice::from_ref(&archived)).unwrap();

        let before = cached_messages(&paths, true);
        assert_eq!(
            before
                .iter()
                .map(|record| &record.message_id)
                .collect::<Vec<_>>(),
            vec![&live.message_id, &archived.message_id]
        );

        fs::write(
            paths.message_history_dir.join("1970-01-01.jsonl"),
            b"invalid json\n",
        )
        .unwrap();
        let after = cached_messages(&paths, true);
        assert_eq!(
            after
                .iter()
                .map(|record| &record.message_id)
                .collect::<Vec<_>>(),
            vec![&live.message_id]
        );
    }

    fn fixed_message_id(value: u64) -> MessageId {
        MessageId::parse(&format!("msg_{value:016}")).unwrap()
    }

    fn agent() -> AgentState {
        let now = jiff::Timestamp::now();
        crate::testkit::agent_state("claude", "sess-1", now)
    }
}
