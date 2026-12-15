//! Shared fixtures for the adapter unit tests: the exhaustive lifecycle-signal
//! enumeration the totality tests sweep, and the hook-decode accessors every
//! adapter suite drives its native payloads through.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

use crate::agents::capabilities::HookCapability;
use crate::agents::lifecycle::{LifecycleSignal, ToolEffect};
use crate::agents::{
    AgentLifecycleObservation, AskKind, BackgroundScriptReport, BackgroundShellReport, HookOutput,
};

/// Empty login environment for unit tests that build requests without account overrides.
pub(crate) static EMPTY_ENV: BTreeMap<String, String> = BTreeMap::new();

/// Two-home fixture for proving an adapter reads the passed `login_env` instead of the
/// process environment. Sets `env_key` in the process env to `ambient` and puts `named`
/// in `named_env`.
pub(crate) struct AccountHomes {
    _dir: tempfile::TempDir,
    pub(crate) ambient: PathBuf,
    pub(crate) named: PathBuf,
    pub(crate) ambient_env: BTreeMap<String, String>,
    pub(crate) named_env: BTreeMap<String, String>,
}

impl AccountHomes {
    pub(crate) fn new(env_key: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ambient = dir.path().join("ambient");
        let named = dir.path().join("named");
        std::fs::create_dir_all(&ambient).unwrap();
        std::fs::create_dir_all(&named).unwrap();
        let mut homes = Self {
            _dir: dir,
            ambient,
            named,
            ambient_env: BTreeMap::new(),
            named_env: BTreeMap::new(),
        };
        homes.bind_path(env_key, "");
        homes
    }

    /// Bind `env_key` in the process env and `ambient_env` to `ambient.join(rel)` and in
    /// `named_env` to `named.join(rel)`.
    pub(crate) fn bind_path(&mut self, env_key: &str, rel: &str) {
        let ambient = if rel.is_empty() {
            self.ambient.clone()
        } else {
            self.ambient.join(rel)
        };
        let named = if rel.is_empty() {
            self.named.clone()
        } else {
            self.named.join(rel)
        };
        self.ambient_env
            .insert(env_key.to_owned(), ambient.to_string_lossy().into_owned());
        self.named_env
            .insert(env_key.to_owned(), named.to_string_lossy().into_owned());
        #[expect(
            unsafe_code,
            reason = "nextest runs each test in its own process, so process env edits are isolated"
        )]
        unsafe {
            std::env::set_var(env_key, &ambient);
        }
    }

    pub(crate) fn unset(&self, env_key: &str) {
        #[expect(
            unsafe_code,
            reason = "nextest runs each test in its own process, so process env edits are isolated"
        )]
        unsafe {
            std::env::remove_var(env_key);
        }
    }

    /// Write `rel` inside both `ambient` and `named`, creating parent directories, and return
    /// the named file path.
    pub(crate) fn write_pair(&self, rel: &str, ambient: &str, named: &str) -> PathBuf {
        for (root, contents) in [(&self.ambient, ambient), (&self.named, named)] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
        }
        self.named.join(rel)
    }
}

pub(super) fn outdated_json_source(
    source: &super::managed_source::ManagedSource,
    catalog: &[super::hook_types::HookEventSpec],
    sync: super::managed_json_hooks::SyncEncoding,
    statusline_pointer: Option<&str>,
) {
    use super::managed_json_hooks::SyncEncoding;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    assert!(source.outdated_files_at(&path).is_empty());
    source.install_into(&path).unwrap();
    assert!(source.outdated_files_at(&path).is_empty());
    let canonical: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut with_user = canonical.clone();
    let (event, entries) = with_user["hooks"]
        .as_object_mut()
        .unwrap()
        .iter_mut()
        .next()
        .unwrap();
    let event = event.clone();
    let entries = entries.as_array_mut().unwrap();
    entries.insert(0, json!({"hooks":[{"command":"echo before"}]}));
    entries.push(json!({"hooks":[{"command":"echo after"}]}));
    with_user["theme"] = json!("user preference");
    std::fs::write(&path, with_user.to_string()).unwrap();
    assert!(
        source.outdated_files_at(&path).is_empty(),
        "user entries and formatting"
    );
    let sync_event = catalog.iter().find(|hook| !hook.synchronous).unwrap().event;
    for field in [
        "command",
        "timeout",
        "sync",
        "removed event",
        "missing event",
        "statusline",
    ] {
        if field == "statusline" && statusline_pointer.is_none() {
            continue;
        }
        let mut drift = canonical.clone();
        match field {
            "command" => drift["hooks"][&event][0]["hooks"][0]["command"] = json!("old command"),
            "timeout" => drift["hooks"][&event][0]["hooks"][0]["timeout"] = json!(999),
            "sync" => match sync {
                SyncEncoding::EntryMarker => {
                    drift["hooks"][sync_event][0]["_rimz_sync"] = json!(true)
                }
                SyncEncoding::HandlerAsync => {
                    drift["hooks"][sync_event][0]["hooks"][0]["async"] = json!(true)
                }
                SyncEncoding::None => continue,
            },
            "removed event" => {
                drift["hooks"]["RetiredEvent"] = json!([canonical["hooks"][&event][0]])
            }
            "missing event" => {
                drift["hooks"].as_object_mut().unwrap().remove(&event);
            }
            "statusline" => {
                *drift.pointer_mut(statusline_pointer.unwrap()).unwrap() = json!("old statusline");
            }
            _ => unreachable!(),
        }
        if field == "sync" {
            let pointer = match sync {
                SyncEncoding::EntryMarker => "/_rimz_sync",
                SyncEncoding::HandlerAsync => "/hooks/0/async",
                SyncEncoding::None => continue,
            };
            assert_eq!(
                drift["hooks"][sync_event][0]
                    .pointer(pointer)
                    .and_then(Value::as_bool),
                Some(true),
                "sync fixture must change the non-blocking hook's native encoding"
            );
        }
        std::fs::write(&path, drift.to_string()).unwrap();
        assert_eq!(
            source.outdated_files_at(&path),
            std::slice::from_ref(&path),
            "{field}"
        );
    }
    std::fs::write(
        &path,
        r#"{"hooks":{"UserEvent":[{"hooks":[{"command":"echo user"}]}]}}"#,
    )
    .unwrap();
    assert!(source.outdated_files_at(&path).is_empty());
    std::fs::write(&path, "not json").unwrap();
    assert!(source.outdated_files_at(&path).is_empty());
}

/// Check context attachment and return the native replies for adapter goldens.
pub(crate) fn deadline_context_replies(
    kind: &str,
    post_event: &str,
) -> (Option<Value>, Option<Value>) {
    let adapter = crate::agents::definition_by_kind(kind).unwrap();
    let samples = adapter.conformance().classification;
    let post = samples
        .iter()
        .find(|sample| sample.event_name == post_event)
        .unwrap();
    let mut decoded = adapter
        .decode_hook(post.event_name, &post.payload, &EMPTY_ENV)
        .unwrap();
    assert!(adapter.attach_hook_context(&mut decoded, "deadline context"));
    let post_reply = decoded.json_reply().cloned();
    let other = samples
        .iter()
        .find(|sample| sample.event_name != post_event)
        .unwrap();
    let mut decoded = adapter
        .decode_hook(other.event_name, &other.payload, &EMPTY_ENV)
        .unwrap();
    let before = decoded.reply().clone();
    assert!(!adapter.attach_hook_context(&mut decoded, "deadline context"));
    assert_eq!(decoded.reply(), &before);
    (post_reply, decoded.json_reply().cloned())
}

/// Attach prompt context to the adapter's prompt-submit sample and return the
/// exact line the hook writes to stdout.
pub(crate) fn prompt_context_stdout(kind: &str, prompt_event: &str) -> String {
    let adapter = crate::agents::definition_by_kind(kind).unwrap();
    let samples = adapter.conformance().classification;
    let prompt = samples
        .iter()
        .find(|sample| sample.event_name == prompt_event)
        .unwrap();
    let mut decoded = adapter
        .decode_hook(prompt.event_name, &prompt.payload, &EMPTY_ENV)
        .unwrap();
    assert!(adapter.attach_prompt_context(&mut decoded, "prompt context"));
    decoded.json_reply().unwrap().to_string()
}

/// Decode one native hook payload with an empty login environment, asserting the adapter
/// accepted it. Adapter reads keyed on a provider home resolve nothing here; tests exercising
/// them call [`HookCapability::decode_hook`] with an env naming the tempdir home.
pub(crate) fn hook_output(
    adapter: &impl HookCapability,
    event: &str,
    payload: &Value,
) -> HookOutput {
    let kind = adapter.spec().kind;
    adapter
        .decode_hook(event, payload, &EMPTY_ENV)
        .unwrap_or_else(|err| panic!("{kind} decodes {event}: {err}"))
}

/// Assert the `PostToolUse` payload `rimz hooks feed` queues for `payload`
/// reads, after a serialize and parse round trip, as `payload` reads under every
/// adapter call the apply path makes with it, and queues again unchanged. A
/// background shell's start and a context reading's time are the decode's
/// clock, so they are set aside.
pub(crate) fn assert_queued_post_tool_use_reads_alike(
    adapter: &impl HookCapability,
    payload: &Value,
) {
    let event = "PostToolUse";
    let queued = adapter.queued_hook_payload(event, payload).map_or_else(
        || payload.clone(),
        |queued| serde_json::from_str(&serde_json::to_string(&queued).unwrap()).unwrap(),
    );
    assert_eq!(
        adapter.queued_hook_payload(event, &queued),
        None,
        "requeued: {queued}"
    );
    let decoded = |payload: &Value| {
        let mut output = hook_output(adapter, event, payload);
        if let Some(mut observation) = output.take_lifecycle() {
            if let Some(BackgroundShellReport::Started { shell }) =
                &mut observation.background_shells
            {
                shell.started_at = jiff::Timestamp::UNIX_EPOCH;
            }
            if let Some(BackgroundScriptReport::Started { script }) =
                &mut observation.background_scripts
            {
                script.started_at = jiff::Timestamp::UNIX_EPOCH;
            }
            output.attach_lifecycle(observation);
        }
        if let Some(mut observed) = output.take_observed_context() {
            observed.context.observed_at = jiff::Timestamp::UNIX_EPOCH;
            observed
                .context
                .set_reading_observed_at(jiff::Timestamp::UNIX_EPOCH);
            output.set_observed_context(Some(observed));
        }
        output
    };
    assert_eq!(decoded(payload), decoded(&queued), "{payload}");
    let spec = adapter.spec();
    assert_eq!(spec.tool_signature(payload), spec.tool_signature(&queued));
    assert_eq!(spec.tool_effect(payload), spec.tool_effect(&queued));
    let empty_env = std::collections::BTreeMap::new();
    assert_eq!(
        adapter.tool_call_resolved(payload, "call", &empty_env),
        adapter.tool_call_resolved(&queued, "call", &empty_env)
    );
    assert_eq!(
        adapter.recognizes_hook_payload(payload),
        adapter.recognizes_hook_payload(&queued)
    );
    assert_eq!(
        adapter.sampled_hook_class(event, payload),
        adapter.sampled_hook_class(event, &queued)
    );
    assert_eq!(
        crate::agents::payload::is_task_notification_turn(payload),
        crate::agents::payload::is_task_notification_turn(&queued)
    );
}

/// The lifecycle observation a native hook payload produces, if any.
pub(crate) fn hook_observation(
    adapter: &impl HookCapability,
    event: &str,
    payload: &Value,
) -> Option<AgentLifecycleObservation> {
    hook_output(adapter, event, payload).lifecycle().cloned()
}

/// The lifecycle observation a native hook payload must produce.
pub(crate) fn hook_lifecycle(
    adapter: &impl HookCapability,
    event: &str,
    payload: &Value,
) -> AgentLifecycleObservation {
    let kind = adapter.spec().kind;
    hook_observation(adapter, event, payload)
        .unwrap_or_else(|| panic!("{kind} {event} observes lifecycle"))
}

/// The lifecycle signal a native hook payload must produce.
pub(crate) fn hook_signal(
    adapter: &impl HookCapability,
    event: &str,
    payload: &Value,
) -> LifecycleSignal {
    hook_lifecycle(adapter, event, payload).signal
}

/// Map a captured native Antigravity hook event and payload onto the catalog
/// event name the installed RimZ hook command passes to `--event`.
pub(crate) fn antigravity_catalog_event(native_event: &str, payload: &Value) -> &'static str {
    super::adapters::antigravity::catalog_event_for_capture(native_event, payload)
}

/// Every [`LifecycleSignal`] value, with each payload-carrying variant swept
/// over its full flag space — the enumeration the state machine's totality
/// tests fold through `step`.
pub(crate) fn all_signals() -> Vec<LifecycleSignal> {
    let mut signals = vec![
        LifecycleSignal::Registered,
        LifecycleSignal::TurnStarted { turn_id: None },
        LifecycleSignal::TurnInterrupted {
            turn_id: Some("turn-1".to_owned()),
        },
        LifecycleSignal::SubagentStarted,
        LifecycleSignal::Compacting,
        LifecycleSignal::Ended,
        LifecycleSignal::Lost,
        LifecycleSignal::AskResolved { native_key: None },
        LifecycleSignal::AskResolved {
            native_key: Some("ask-call".to_owned()),
        },
    ];
    for kind in [
        AskKind::Permission,
        AskKind::DiffReview,
        AskKind::PlanApproval,
        AskKind::Question,
    ] {
        signals.push(LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        });
    }
    for auto in [None, Some(false), Some(true)] {
        for failed in [false, true] {
            for echo in [false, true] {
                signals.push(LifecycleSignal::CompactionEnded { auto, failed, echo });
            }
        }
    }
    for errored in [false, true] {
        signals.push(LifecycleSignal::SubagentStopped { errored });
    }
    for errored in [false, true] {
        for parked_on_background in [false, true] {
            signals.push(LifecycleSignal::TurnEnded {
                errored,
                parked_on_background,
                turn_id: None,
            });
        }
    }
    for effect in [
        ToolEffect::Observed,
        ToolEffect::Mutating,
        ToolEffect::Editing,
    ] {
        signals.push(LifecycleSignal::ToolUsed {
            effect,
            name: None,
            native_key: None,
            turn_id: Some("turn-1".to_owned()),
        });
    }
    signals
}
