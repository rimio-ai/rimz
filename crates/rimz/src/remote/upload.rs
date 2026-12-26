use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::RemoteTarget;
use crate::mux::CommandSpec;

const UPLOAD_SCHEMA_VERSION: &str = "rimz.upload.v1";
const UPLOAD_LANE_VERSION: &str = "rimz.upload-lane.v1";
const UPLOAD_LANE_FILE: &str = "upload.json";
const UPLOAD_RUNNING_STALE: Duration = Duration::from_secs(10);
pub const UPLOAD_FAILED_HOLD: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadFile {
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadHeader {
    pub v: String,
    pub limit: u64,
    pub files: Vec<UploadFile>,
}

impl UploadHeader {
    pub fn new(limit: u64, files: Vec<UploadFile>) -> Self {
        Self {
            v: UPLOAD_SCHEMA_VERSION.to_owned(),
            limit,
            files,
        }
    }

    pub fn version_ok(&self) -> bool {
        self.v == UPLOAD_SCHEMA_VERSION
    }

    pub fn total(&self) -> u64 {
        self.files
            .iter()
            .fold(0, |sum, file| sum.saturating_add(file.size))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadReply {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl UploadReply {
    pub fn ready() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }

    pub fn done(paths: Vec<String>) -> Self {
        Self {
            ok: true,
            paths: Some(paths),
            error: None,
        }
    }

    pub fn failed(reason: impl Into<String>) -> Self {
        Self {
            ok: false,
            paths: None,
            error: Some(reason.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadState {
    Running,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadLane {
    pub v: String,
    pub id: String,
    pub state: UploadState,
    pub received: u64,
    pub total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub updated_at_ms: u64,
}

impl UploadLane {
    pub fn running(id: String, received: u64, total: u64, updated_at_ms: u64) -> Self {
        Self {
            v: UPLOAD_LANE_VERSION.to_owned(),
            id,
            state: UploadState::Running,
            received,
            total,
            reason: None,
            updated_at_ms,
        }
    }

    pub fn failed(id: String, total: u64, reason: String, updated_at_ms: u64) -> Self {
        Self {
            state: UploadState::Failed,
            reason: Some(reason),
            ..Self::running(id, 0, total, updated_at_ms)
        }
    }

    pub(crate) fn live_at(&self, now_ms: u64) -> bool {
        let window = match self.state {
            UploadState::Running => UPLOAD_RUNNING_STALE,
            UploadState::Failed => UPLOAD_FAILED_HOLD,
        };
        self.v == UPLOAD_LANE_VERSION
            && now_ms
                .checked_sub(self.updated_at_ms)
                .is_some_and(|age_ms| age_ms <= window.as_millis() as u64)
    }
}

pub fn lane_path(runtime: &crate::RuntimePaths) -> PathBuf {
    runtime.lane_path(UPLOAD_LANE_FILE)
}

pub fn upload_stream_spec(target: &RemoteTarget, control_path: &Path) -> CommandSpec {
    super::control_helper(target, control_path, &["-T"], "upload")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upload_channel_runs_the_receiver_over_the_control_socket() {
        let target = RemoteTarget::parse("dev-box:/srv/app").expect("target");
        let spec = upload_stream_spec(&target, Path::new("/tmp/rimz-ctl"));
        let args = spec.args.iter().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "-S",
                "/tmp/rimz-ctl",
                "-o",
                "BatchMode=yes",
                "-T",
                "--",
                "dev-box",
                concat!(
                    "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; ",
                    "exec rimz remote upload --dir='/srv/app'",
                ),
            ]
        );
    }

    #[test]
    fn wire_lines_match_the_documented_shapes() {
        let header = UploadHeader::new(
            10,
            vec![UploadFile {
                name: "a.png".to_owned(),
                size: 3,
            }],
        );
        assert_eq!(
            serde_json::to_string(&header).unwrap(),
            r#"{"v":"rimz.upload.v1","limit":10,"files":[{"name":"a.png","size":3}]}"#
        );
        assert_eq!(header.total(), 3);
        assert_eq!(
            serde_json::to_string(&UploadReply::ready()).unwrap(),
            r#"{"ok":true}"#
        );
        assert_eq!(
            serde_json::to_string(&UploadReply::done(vec!["/r/a.png".to_owned()])).unwrap(),
            r#"{"ok":true,"paths":["/r/a.png"]}"#
        );
        assert_eq!(
            serde_json::to_string(&UploadReply::failed("full")).unwrap(),
            r#"{"error":"full"}"#
        );
    }

    #[test]
    fn unknown_fields_are_ignored_on_both_sides() {
        let header: UploadHeader = serde_json::from_str(
            r#"{"v":"rimz.upload.v1","limit":1,"files":[{"name":"a","size":1,"mode":1}],"x":2}"#,
        )
        .expect("header");
        assert!(header.version_ok());
        let reply: UploadReply = serde_json::from_str(r#"{"ok":true,"later":1}"#).expect("reply");
        assert_eq!(reply, UploadReply::ready());
    }

    #[test]
    fn lane_records_expire_by_state() {
        let running = UploadLane::running("t".to_owned(), 1, 2, 1_000);
        assert!(running.live_at(11_000));
        assert!(!running.live_at(11_001));
        let failed = UploadLane::failed("t".to_owned(), 2, "full".to_owned(), 1_000);
        assert!(failed.live_at(9_000));
        assert!(!failed.live_at(9_001));
        let unknown = UploadLane {
            v: "rimz.upload-lane.v9".to_owned(),
            ..running.clone()
        };
        assert!(!unknown.live_at(1_000));
        let parsed: UploadLane =
            serde_json::from_str(&serde_json::to_string(&running).unwrap()).unwrap();
        assert_eq!(parsed, running);
    }

    #[test]
    fn lane_records_stamped_ahead_of_clock_are_not_live() {
        let running = UploadLane::running("t".to_owned(), 1, 2, 10_000);
        assert!(!running.live_at(9_999));
        assert!(!running.live_at(0));

        let failed = UploadLane::failed("t".to_owned(), 2, "full".to_owned(), 10_000);
        assert!(!failed.live_at(9_999));
        assert!(!failed.live_at(0));
    }

    #[test]
    fn upload_channel_passes_leading_hyphen_sessions_with_equals() {
        let target = RemoteTarget::parse("dev-box:session:-app").expect("target");
        let spec = upload_stream_spec(&target, Path::new("/tmp/rimz-ctl"));
        assert_eq!(
            spec.args.last().map(String::as_str),
            Some(concat!(
                "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; ",
                "exec rimz remote upload --session='-app'",
            ))
        );
    }
}
