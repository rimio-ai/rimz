use std::collections::BTreeSet;
use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic;
use crate::ids::{AgentKind, AgentSessionId};

const LIVE_ROSTER_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct LiveRoster {
    version: u32,
    written_at: Timestamp,
    agents: BTreeSet<(AgentKind, AgentSessionId)>,
}

pub(crate) fn read(path: &Path) -> Option<BTreeSet<(AgentKind, AgentSessionId)>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "ignoring unreadable live roster");
            return None;
        }
    };
    match serde_json::from_slice::<LiveRoster>(&bytes) {
        Ok(roster) if roster.version == LIVE_ROSTER_VERSION => Some(roster.agents),
        Ok(roster) => {
            tracing::warn!(
                path = %path.display(),
                version = roster.version,
                expected = LIVE_ROSTER_VERSION,
                "ignoring live roster with unknown version",
            );
            None
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "ignoring corrupt live roster");
            None
        }
    }
}

pub fn publish(path: &Path, agents: BTreeSet<(AgentKind, AgentSessionId)>) -> atomic::Result<()> {
    atomic::write_temp_then_rename_cache(
        path,
        &LiveRoster {
            version: LIVE_ROSTER_VERSION,
            written_at: Timestamp::now(),
            agents,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_roster_round_trips_and_absent_is_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("live-roster.json");
        let agents = [(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("sess-a"),
        )]
        .into_iter()
        .collect();

        assert_eq!(read(&path), None);
        publish(&path, agents).expect("publish roster");

        let roster = read(&path).expect("read roster");
        assert_eq!(
            roster,
            [(
                AgentKind::new_unchecked("claude"),
                AgentSessionId::from("sess-a"),
            )]
            .into_iter()
            .collect()
        );
    }

    #[test]
    fn live_roster_ignores_bad_or_unknown_versions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("live-roster.json");

        std::fs::write(&path, b"not json").expect("write bad json");
        assert_eq!(read(&path), None);

        std::fs::write(
            &path,
            r#"{"version":999,"written_at":"1970-01-01T00:00:00Z","agents":[]}"#,
        )
        .expect("write unknown version");
        assert_eq!(read(&path), None);
    }

    #[test]
    fn unreadable_corrupt_and_unknown_version_warn_with_path_while_absent_is_silent() {
        let capture = |run: &dyn Fn()| {
            let logs = tempfile::NamedTempFile::new().expect("temp log");
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(std::sync::Arc::new(logs.reopen().expect("reopen log")))
                .finish();
            tracing::subscriber::with_default(subscriber, run);
            std::fs::read_to_string(logs.path()).expect("read logs")
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("live-roster.json");
        let path_text = path.display().to_string();

        let absent_logs = capture(&|| {
            assert_eq!(read(&path), None);
        });
        assert!(
            absent_logs.trim().is_empty(),
            "absent file must not warn: {absent_logs}"
        );

        std::fs::write(&path, b"not json").expect("write corrupt");
        let corrupt_logs = capture(&|| {
            assert_eq!(read(&path), None);
        });
        assert!(
            corrupt_logs.contains("WARN") && corrupt_logs.contains(&path_text),
            "corrupt file must warn with path: {corrupt_logs}"
        );

        std::fs::write(
            &path,
            r#"{"version":999,"written_at":"1970-01-01T00:00:00Z","agents":[]}"#,
        )
        .expect("write unknown version");
        let version_logs = capture(&|| {
            assert_eq!(read(&path), None);
        });
        assert!(
            version_logs.contains("WARN") && version_logs.contains(&path_text),
            "unknown version must warn with path: {version_logs}"
        );

        std::fs::remove_file(&path).expect("remove file");
        std::fs::create_dir(&path).expect("create unreadable directory");
        let io_logs = capture(&|| {
            assert_eq!(read(&path), None);
        });
        assert!(
            io_logs.contains("WARN") && io_logs.contains(&path_text),
            "unreadable file must warn with path: {io_logs}"
        );
    }
}
