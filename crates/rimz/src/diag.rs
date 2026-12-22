use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::diag::notify::NotifyTraceEvent;
use crate::diag::record::{DiagEnvelope, DiagEvent};
use crate::disk::retention::ROTATING_LOG_MAX_BYTES as DIAG_LOG_MAX_BYTES;
use crate::ids::{SidebarInstanceId, WorkspaceId};

pub(crate) mod binding;
pub mod focus_repair;
pub(crate) mod focus_trace;
pub(crate) mod hibernate;
pub mod hook_feed;
pub mod lsp;
pub(crate) mod notify;
pub mod plugin_presence;
pub mod record;

const DIAG_LOG_NAME: &str = "diag.log.jsonl";
const DIAG_FRAMES_DIR: &str = "diag-frames";
const DIAG_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(30);
const DIAG_KIND_CEILING: u32 = 120;

#[derive(Serialize, Deserialize)]
pub(crate) struct TraceEnvelope<E> {
    pub v: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    pub workspace_id: WorkspaceId,
    pub session_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<SidebarInstanceId>,
    pub at_ms: u64,
    pub event: E,
}

#[derive(Clone, Debug)]
pub struct DiagSink {
    inner: Option<Arc<Inner>>,
}

#[derive(Debug)]
struct Inner {
    state_root: PathBuf,
    workspace_id: WorkspaceId,
    session_name: String,
    instance_id: Option<SidebarInstanceId>,
    limiter: Arc<Mutex<Limiter>>,
    focus_edges: Mutex<focus_trace::Edges>,
}

#[derive(Clone, Debug, Default)]
struct Limiter {
    entries: HashMap<String, LimiterEntry>,
    kind_windows: HashMap<String, KindWindow>,
}

#[derive(Clone, Debug, Default)]
struct LimiterEntry {
    last_emit_ms: Option<u64>,
    suppressed: u32,
}

#[derive(Clone, Debug)]
struct KindWindow {
    window_start_ms: u64,
    emitted: u32,
    dropped: u32,
}

impl Limiter {
    fn allow(&mut self, key: &str, kind: &str, at_ms: u64) -> Option<u32> {
        let window_ms = DIAG_RATE_LIMIT_WINDOW.as_millis() as u64;
        self.gc(at_ms, window_ms, key);
        let suppressed = {
            let entry = self.entries.entry(key.to_owned()).or_default();
            if entry
                .last_emit_ms
                .is_some_and(|last| at_ms.saturating_sub(last) < window_ms)
            {
                entry.suppressed = entry.suppressed.saturating_add(1);
                return None;
            }
            entry.suppressed
        };
        let kind_dropped = self.allow_kind_emit(kind, at_ms, window_ms)?;
        let entry = self.entries.entry(key.to_owned()).or_default();
        entry.suppressed = 0;
        entry.last_emit_ms = Some(at_ms);
        Some(suppressed.saturating_add(kind_dropped))
    }

    fn allow_kind_only(&mut self, kind: &str, at_ms: u64) -> Option<u32> {
        let window_ms = DIAG_RATE_LIMIT_WINDOW.as_millis() as u64;
        self.gc(at_ms, window_ms, "");
        self.allow_kind_emit(kind, at_ms, window_ms)
    }

    fn gc(&mut self, at_ms: u64, window_ms: u64, key: &str) {
        self.entries.retain(|entry_key, entry| {
            entry_key == key
                || entry.suppressed > 0
                || entry
                    .last_emit_ms
                    .is_some_and(|last| at_ms.saturating_sub(last) < window_ms)
        });
        self.kind_windows.retain(|_, window| {
            window.dropped > 0 || at_ms.saturating_sub(window.window_start_ms) < window_ms
        });
    }

    fn allow_kind_emit(&mut self, kind: &str, at_ms: u64, window_ms: u64) -> Option<u32> {
        let window = self
            .kind_windows
            .entry(kind.to_owned())
            .or_insert_with(|| KindWindow {
                window_start_ms: at_ms,
                emitted: 0,
                dropped: 0,
            });
        if at_ms.saturating_sub(window.window_start_ms) >= window_ms {
            window.window_start_ms = at_ms;
            window.emitted = 0;
        }
        if window.emitted >= DIAG_KIND_CEILING {
            window.dropped = window.dropped.saturating_add(1);
            return None;
        }
        window.emitted = window.emitted.saturating_add(1);
        Some(std::mem::take(&mut window.dropped))
    }
}

impl DiagSink {
    pub(crate) fn trace_focus(
        &self,
        event: focus_trace::FocusTraceEvent,
        pane_ids: std::collections::HashSet<crate::ids::PaneId>,
    ) {
        self.trace_focus_at_ms(event, pane_ids, crate::utils::time::unix_now_ms());
    }

    fn trace_focus_at_ms(
        &self,
        event: focus_trace::FocusTraceEvent,
        pane_ids: std::collections::HashSet<crate::ids::PaneId>,
        at_ms: u64,
    ) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        let Ok(mut edges) = inner.focus_edges.lock() else {
            return;
        };
        if !edges.admit(&event, pane_ids) {
            return;
        }
        drop(edges);
        inner.append_trace(
            &focus_trace::log_path(&inner.state_root),
            focus_trace::SCHEMA_VERSION,
            at_ms,
            event,
        );
    }

    pub fn for_workspace(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        instance_id: Option<SidebarInstanceId>,
    ) -> Self {
        let state = match crate::StatePaths::for_workspace(workspace_id.clone()) {
            Ok(state) => state,
            Err(err) => {
                tracing::debug!(error = %err, "diagnostic sink unavailable");
                return Self::disabled();
            }
        };
        Self::under(state.root, workspace_id, session_name, instance_id)
    }

    pub fn under(
        state_root: PathBuf,
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        instance_id: Option<SidebarInstanceId>,
    ) -> Self {
        Self {
            inner: Some(Arc::new(Inner {
                state_root,
                workspace_id,
                session_name: session_name.into(),
                instance_id,
                limiter: Arc::new(Mutex::new(Limiter::default())),
                focus_edges: Mutex::new(focus_trace::Edges::default()),
            })),
        }
    }

    pub fn disabled() -> Self {
        Self { inner: None }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    pub(crate) fn for_renderer(&self, instance_id: crate::ids::SidebarInstanceId) -> Self {
        Self {
            inner: self.inner.as_ref().map(|inner| {
                Arc::new(Inner {
                    state_root: inner.state_root.clone(),
                    workspace_id: inner.workspace_id.clone(),
                    session_name: inner.session_name.clone(),
                    instance_id: Some(instance_id),
                    limiter: inner.limiter.clone(),
                    focus_edges: Mutex::new(focus_trace::Edges::default()),
                })
            }),
        }
    }

    pub fn log_path(&self) -> Option<PathBuf> {
        Some(self.inner.as_ref()?.log_path())
    }

    pub(crate) fn session_name(&self) -> &str {
        self.inner
            .as_ref()
            .map_or("", |inner| inner.session_name.as_str())
    }

    pub fn emit(&self, event: DiagEvent) {
        self.emit_at_ms(event, crate::utils::time::unix_now_ms());
    }

    pub(crate) fn emit_at_ms(&self, event: DiagEvent, at_ms: u64) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        let kind = event.kind_name();
        let Ok(mut limiter) = inner.limiter.lock() else {
            inner.append(event, at_ms, 0);
            return;
        };
        let admitted = if event.skips_identity_limit() {
            limiter.allow_kind_only(kind, at_ms)
        } else {
            limiter.allow(&event.identity_key(), kind, at_ms)
        };
        drop(limiter);
        let Some(suppressed_since_last) = admitted else {
            return;
        };
        inner.append(event, at_ms, suppressed_since_last);
    }

    pub(crate) fn trace_notify(&self, event: NotifyTraceEvent) {
        self.trace_notify_at_ms(event, crate::utils::time::unix_now_ms());
    }

    fn trace_notify_at_ms(&self, event: NotifyTraceEvent, at_ms: u64) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        inner.append_trace(
            &inner.audit_path(notify::LOG_NAME),
            notify::SCHEMA_VERSION,
            at_ms,
            event,
        );
    }

    pub(crate) fn capture_frame_pair<T: Serialize>(
        &self,
        kind: &str,
        prior: &T,
        offending: &T,
        at_ms: u64,
    ) -> Option<String> {
        let inner = self.inner.as_ref()?;
        let dir = inner.frames_dir();
        if let Err(err) = ensure_private_dir(&dir) {
            tracing::debug!(path = %dir.display(), error = %err, "diagnostic frame dir unavailable");
            return None;
        }
        let nonce = uuid::Uuid::now_v7().simple();
        let file_name = format!("frame.{at_ms}.{nonce}.{kind}.json");
        let path = dir.join(&file_name);
        let record = serde_json::json!({
            "prior": prior,
            "offending": offending,
        });
        if let Err(err) = crate::disk::atomic::write_temp_then_rename_cache(&path, &record) {
            tracing::debug!(path = %path.display(), error = %err, "diagnostic frame capture failed");
            return None;
        }
        Some(file_name)
    }
}

impl Inner {
    fn audit_path(&self, name: &str) -> PathBuf {
        crate::StatePaths::class_path(&self.state_root, crate::disk::paths::Class::Audit, name)
    }

    fn log_path(&self) -> PathBuf {
        self.audit_path(DIAG_LOG_NAME)
    }

    fn frames_dir(&self) -> PathBuf {
        frames_dir_under(&self.state_root)
    }

    fn append(&self, event: DiagEvent, at_ms: u64, suppressed_since_last: u32) {
        let mut envelope = DiagEnvelope::new(
            self.workspace_id.clone(),
            self.session_name.clone(),
            self.instance_id.clone(),
            at_ms,
            event,
        );
        envelope.suppressed_since_last = suppressed_since_last;
        crate::disk::rotating::append(&self.log_path(), DIAG_LOG_MAX_BYTES, &envelope);
    }

    fn append_trace<E: Serialize>(&self, path: &Path, version: &str, at_ms: u64, event: E) {
        let envelope = TraceEnvelope {
            v: version.to_owned(),
            build: crate::build_id::current().map(str::to_owned),
            workspace_id: self.workspace_id.clone(),
            session_name: self.session_name.clone(),
            instance_id: self.instance_id.clone(),
            at_ms,
            event,
        };
        crate::disk::rotating::append(path, DIAG_LOG_MAX_BYTES, &envelope);
    }
}

pub fn frames_dir_under(state_root: &Path) -> PathBuf {
    crate::StatePaths::class_path(
        state_root,
        crate::disk::paths::Class::Audit,
        DIAG_FRAMES_DIR,
    )
}

pub fn recent_records(state: &crate::StatePaths) -> (PathBuf, Vec<DiagEnvelope>) {
    let path = state.audit_path(DIAG_LOG_NAME);
    let mut records = Vec::new();
    crate::disk::rotating::visit_records(&path, |record: DiagEnvelope| {
        if record.is_current_version() {
            records.push(record);
        }
    });
    records.sort_by_key(|record| record.at_ms);
    (path, records)
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(path, perms)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::record::FrameRejectReason;
    use crate::ids::{MuxName, PaneId, SidebarInstanceId, WorkspaceId};

    fn workspace_id() -> WorkspaceId {
        WorkspaceId::from_project_root(Path::new("/repo"))
    }
    fn sink(dir: &Path) -> DiagSink {
        DiagSink::under(dir.to_path_buf(), workspace_id(), "s", None)
    }
    fn frame_rejected(prior_pane_count: usize) -> DiagEvent {
        DiagEvent::FrameRejected {
            reason: FrameRejectReason::Empty,
            prior_pane_count,
            fresh_pane_count: 0,
            frames_ref: None,
        }
    }
    fn duplicate_pane(raw: impl std::fmt::Display) -> DiagEvent {
        DiagEvent::DuplicatePaneId {
            pane_id: PaneId::from_parts(MuxName::Zellij, format!("terminal_{raw}")),
        }
    }
    fn diag_records(sink: &DiagSink) -> Vec<DiagEnvelope> {
        std::fs::read_to_string(sink.log_path().unwrap())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn notify_records(dir: &Path) -> Vec<TraceEnvelope<NotifyTraceEvent>> {
        std::fs::read_to_string(crate::StatePaths::class_path(
            dir,
            crate::disk::paths::Class::Audit,
            "notify.log.jsonl",
        ))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
    }

    #[test]
    fn rate_limit_uses_identity_key_and_flushes_suppressed_count() {
        let dir = tempfile::tempdir().unwrap();
        let sink = sink(dir.path());

        sink.emit_at_ms(frame_rejected(1), 1_000);
        sink.emit_at_ms(frame_rejected(2), 15_000);
        sink.emit_at_ms(duplicate_pane(1), 32_000);
        sink.emit_at_ms(frame_rejected(1), 33_000);

        let records = diag_records(&sink);
        assert_eq!(
            records
                .into_iter()
                .map(|record| (record.event, record.suppressed_since_last))
                .collect::<Vec<_>>(),
            vec![
                (frame_rejected(1), 0),
                (duplicate_pane(1), 0),
                (frame_rejected(1), 1),
            ]
        );
    }

    #[test]
    fn dropped_ingress_runs_obey_identity_and_kind_limits() {
        let dir = tempfile::tempdir().unwrap();
        let sink = sink(dir.path());
        let first = crate::ids::EventId::new();
        let run = |first| {
            let decoded = serde_json::from_value::<DiagEvent>(serde_json::json!({
                "kind": "hook_ingress_dropped", "dropped": 3500,
                "first_ingress": first, "last_ingress": crate::ids::EventId::new(),
            }));
            assert!(decoded.is_ok(), "drop run must decode: {decoded:?}");
            decoded.unwrap()
        };
        sink.emit_at_ms(run(first.clone()), 1_000);
        sink.emit_at_ms(run(first.clone()), 15_000);
        let records = diag_records(&sink);
        assert_eq!(
            records.len(),
            1,
            "repeated first ingress shares an identity"
        );
        sink.emit_at_ms(run(first), 32_000);
        assert_eq!(diag_records(&sink)[1].suppressed_since_last, 1);
        for _ in 0..DIAG_KIND_CEILING + 3 {
            sink.emit_at_ms(run(crate::ids::EventId::new()), 32_000);
        }
        assert_eq!(diag_records(&sink).len(), DIAG_KIND_CEILING as usize + 1);
        sink.emit_at_ms(run(crate::ids::EventId::new()), 63_000);
        let records = diag_records(&sink);
        assert_eq!(records.len(), DIAG_KIND_CEILING as usize + 2);
        assert_eq!(records.last().unwrap().suppressed_since_last, 4);
    }

    #[test]
    fn kind_ceiling_bounds_keyed_and_unlimited_storms() {
        let dir = tempfile::tempdir().unwrap();
        let sink = sink(dir.path());

        for i in 0..(DIAG_KIND_CEILING + 3) {
            sink.emit_at_ms(duplicate_pane(i), 1_000);
        }
        sink.emit_at_ms(duplicate_pane("window"), 32_000);
        sink.emit_at_ms(duplicate_pane("window"), 63_000);
        for _ in 0..(DIAG_KIND_CEILING + 1) {
            sink.emit(DiagEvent::RendererPanic {
                message: "boom".to_owned(),
                backtrace: None,
            });
        }

        let records = diag_records(&sink);
        let keyed_len = DIAG_KIND_CEILING as usize + 2;
        assert_eq!(records.len(), keyed_len + DIAG_KIND_CEILING as usize);
        assert_eq!(records[DIAG_KIND_CEILING as usize].suppressed_since_last, 3);
        assert_eq!(
            records[DIAG_KIND_CEILING as usize + 1].suppressed_since_last,
            0
        );
        assert!(
            records[..keyed_len]
                .iter()
                .all(|record| matches!(record.event, DiagEvent::DuplicatePaneId { .. }))
        );
        assert!(
            records[keyed_len..]
                .iter()
                .all(|record| matches!(record.event, DiagEvent::RendererPanic { .. }))
        );
    }

    #[test]
    fn trace_notify_writes_envelope_with_sink_identity() {
        let dir = tempfile::tempdir().unwrap();
        let instance_id = SidebarInstanceId::parse("sb_019e8c565bbd708097fce9514f79da04").unwrap();
        let sink = DiagSink::under(
            dir.path().to_path_buf(),
            workspace_id(),
            "s",
            Some(instance_id.clone()),
        );
        let event = NotifyTraceEvent::BellRing {
            notification_kind: "success".to_owned(),
            fired: true,
            recheck_unread: true,
            panes: Vec::new(),
            suppressed: None,
        };

        sink.trace_notify_at_ms(event.clone(), 1_000);
        sink.trace_notify_at_ms(event.clone(), 1_001);

        let records = notify_records(dir.path());
        assert_eq!(records.len(), 2);
        for (index, record) in records.iter().enumerate() {
            assert_eq!(record.v, "rimz.notify_trace.v1");
            assert_eq!(record.build.as_deref(), crate::build_id::current());
            assert!(record.build.is_some());
            assert_eq!(record.workspace_id, workspace_id());
            assert_eq!(record.session_name, "s");
            assert_eq!(record.instance_id.as_ref(), Some(&instance_id));
            assert_eq!(record.at_ms, 1_000 + index as u64);
            assert_eq!(record.event, event);
        }
    }

    #[test]
    fn notify_trace_line_keeps_wire_field_order_and_omits_absent_instance_id() {
        let dir = tempfile::tempdir().unwrap();
        let ws = workspace_id();
        let sink = DiagSink::under(dir.path().to_path_buf(), ws.clone(), "s", None);
        let event = NotifyTraceEvent::BellRing {
            notification_kind: "success".to_owned(),
            fired: true,
            recheck_unread: true,
            panes: Vec::new(),
            suppressed: None,
        };

        sink.trace_notify_at_ms(event.clone(), 1_000);

        let path = crate::StatePaths::class_path(
            dir.path(),
            crate::disk::paths::Class::Audit,
            "notify.log.jsonl",
        );
        let raw = std::fs::read_to_string(path).unwrap();
        let lines: Vec<_> = raw.lines().collect();
        assert_eq!(lines.len(), 1, "{raw}");
        let build = crate::build_id::current().unwrap();
        let expected = format!(
            r#"{{"v":"rimz.notify_trace.v1","build":{},"workspace_id":{},"session_name":"s","at_ms":1000,"event":{}}}"#,
            serde_json::to_string(build).unwrap(),
            serde_json::to_string(&ws).unwrap(),
            serde_json::to_string(&event).unwrap(),
        );
        assert_eq!(lines[0], expected);
    }

    #[test]
    fn focus_trace_line_keeps_wire_field_order_with_instance_id() {
        let dir = tempfile::tempdir().unwrap();
        let ws = workspace_id();
        let instance_id = SidebarInstanceId::parse("sb_019e8c565bbd708097fce9514f79da04").unwrap();
        let sink = DiagSink::under(
            dir.path().to_path_buf(),
            ws.clone(),
            "s",
            Some(instance_id.clone()),
        );
        let event = focus_trace::FocusTraceEvent::CardCommandRefused {
            reason: "busy".to_owned(),
        };

        sink.trace_focus_at_ms(event.clone(), std::collections::HashSet::new(), 1_000);

        let raw = std::fs::read_to_string(focus_trace::log_path(dir.path())).unwrap();
        let lines: Vec<_> = raw.lines().collect();
        assert_eq!(lines.len(), 1, "{raw}");
        let build = crate::build_id::current().unwrap();
        let expected = format!(
            r#"{{"v":"rimz.focus_trace.v1","build":{},"workspace_id":{},"session_name":"s","instance_id":{},"at_ms":1000,"event":{}}}"#,
            serde_json::to_string(build).unwrap(),
            serde_json::to_string(&ws).unwrap(),
            serde_json::to_string(&instance_id).unwrap(),
            serde_json::to_string(&event).unwrap(),
        );
        assert_eq!(lines[0], expected);
    }

    #[test]
    fn recent_records_merges_generations_filters_versions_and_sorts() {
        let workspace_id = WorkspaceId::from_project_root(Path::new("/diag-recent-records"));
        let state = crate::StatePaths::for_workspace(workspace_id.clone()).unwrap();
        let _ = std::fs::remove_dir_all(&state.root);
        std::fs::create_dir_all(state.audit_path("")).unwrap();
        let live_path = state.audit_path(DIAG_LOG_NAME);
        let record = |at_ms| {
            DiagEnvelope::new(
                workspace_id.clone(),
                "s".to_owned(),
                None,
                at_ms,
                frame_rejected(at_ms as usize),
            )
        };
        let mut stale = record(90);
        stale.v = "rimz.diag.v0".to_owned();
        let encode = |record: DiagEnvelope| serde_json::to_string(&record).unwrap();

        std::fs::write(
            crate::disk::rotating::rotated_path(&live_path),
            [
                encode(record(40)),
                "not-json".to_owned(),
                encode(stale),
                encode(record(10)),
            ]
            .join("\n"),
        )
        .unwrap();
        std::fs::write(
            &live_path,
            [encode(record(50)), encode(record(20)), encode(record(30))].join("\n"),
        )
        .unwrap();

        let (returned_path, records) = recent_records(&state);
        assert_eq!(returned_path, live_path);
        assert_eq!(
            records
                .iter()
                .map(|record| record.at_ms)
                .collect::<Vec<_>>(),
            vec![10, 20, 30, 40, 50]
        );
        std::fs::remove_dir_all(state.root).unwrap();
    }

    #[test]
    fn frame_capture_keeps_unique_private_frames_until_gc() {
        let dir = tempfile::tempdir().unwrap();
        let capture_sink = sink(dir.path());
        let first = capture_sink.capture_frame_pair("drop", &1, &2, 42).unwrap();
        let second = capture_sink.capture_frame_pair("drop", &3, &4, 42).unwrap();
        let frames_dir = frames_dir_under(dir.path());

        assert_ne!(first, second);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &std::fs::read_to_string(frames_dir.join(&first)).unwrap()
            )
            .unwrap(),
            serde_json::json!({ "prior": 1, "offending": 2 })
        );
        assert!(frames_dir.join(second).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            assert_eq!(
                std::fs::metadata(&frames_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }

        let ring_dir = tempfile::tempdir().unwrap();
        let ring_sink = sink(ring_dir.path());
        for i in 0..10 {
            ring_sink.capture_frame_pair("drop", &i, &(i + 1), i);
        }

        let frames = std::fs::read_dir(frames_dir_under(ring_dir.path()))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        assert_eq!(frames.len(), 10);

        let mut kept = Vec::new();
        for path in frames {
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            let prior = value["prior"].as_u64().unwrap();
            kept.push(prior);
            assert_eq!(value["offending"], prior + 1);
        }
        kept.sort_unstable();
        assert_eq!(kept, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn frame_capture_keeps_distinct_files_across_processes() {
        const STATE_ENV: &str = "RIMZ_TEST_FRAME_CAPTURE_STATE";
        const TAG_ENV: &str = "RIMZ_TEST_FRAME_CAPTURE_TAG";
        const REF_ENV: &str = "RIMZ_TEST_FRAME_CAPTURE_REF";

        if let Some(state_root) = std::env::var_os(STATE_ENV) {
            let tag: u64 = std::env::var(TAG_ENV)
                .expect("capture tag")
                .parse()
                .expect("numeric capture tag");
            let ref_path = PathBuf::from(std::env::var_os(REF_ENV).expect("capture ref path"));
            let capture_sink = sink(Path::new(&state_root));
            let file_name = capture_sink
                .capture_frame_pair("drop", &tag, &(tag + 100), 42)
                .expect("capture file name");
            std::fs::write(ref_path, file_name).expect("write capture ref");
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let mut refs = Vec::new();
        for tag in [1_u64, 2] {
            let ref_path = dir.path().join(format!("ref-{tag}.txt"));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "diag::tests::frame_capture_keeps_distinct_files_across_processes",
                    "--nocapture",
                ])
                .env(STATE_ENV, dir.path())
                .env(TAG_ENV, tag.to_string())
                .env(REF_ENV, &ref_path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "child capture {tag} failed: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            refs.push(std::fs::read_to_string(ref_path).unwrap());
        }

        let [first, second] = refs.as_slice() else {
            unreachable!("two child captures ran");
        };
        let frames_dir = frames_dir_under(dir.path());
        assert_ne!(
            first, second,
            "captures from separate processes must not share a file name"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &std::fs::read_to_string(frames_dir.join(first)).unwrap()
            )
            .unwrap(),
            serde_json::json!({ "prior": 1, "offending": 101 }),
            "first capture ({first}) was overwritten"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &std::fs::read_to_string(frames_dir.join(second)).unwrap()
            )
            .unwrap(),
            serde_json::json!({ "prior": 2, "offending": 102 }),
            "second capture ({second}) lost its payload"
        );
        let entries: Vec<_> = std::fs::read_dir(&frames_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(entries.len(), 2, "expected two capture files: {entries:?}");
    }
}
