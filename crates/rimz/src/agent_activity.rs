use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::disk::atomic;
use crate::disk::parse_cache::FileStamp;
use crate::disk::paths::RuntimePaths;
use crate::ids::{AgentKind, AgentSessionId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolUse {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolActivityChange<'a> {
    Keep,
    Start(&'a ToolUse),
    Clear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HookActivityOutcome {
    pub(crate) repeat_count: u32,
    pub(crate) running_tool_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivity {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<ToolRepeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_tool: Option<ToolUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_tool_at: Option<Timestamp>,
}

impl AgentActivity {
    pub fn current_tool(&self) -> Option<ToolUse> {
        self.running_tool.clone()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRepeat {
    pub digest: String,
    pub tool: String,
    pub count: u32,
    pub since: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolRun<'a> {
    Call { tool: &'a str, digest: &'a str },
    Reset,
}

fn activity_path(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update([0u8]);
    hasher.update(agent_id.as_bytes());
    let digest = hasher.finalize();
    let name: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    runtime.agent_activity_dir.join(format!("{name}.json"))
}

pub fn touch(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    run: ToolRun<'_>,
    tool_used: bool,
    observed_at: Timestamp,
) -> Result<u32, atomic::AtomicErr> {
    record_activity(
        runtime,
        kind,
        agent_id,
        Some(run),
        tool_used,
        ToolActivityChange::Keep,
        observed_at,
    )
    .map(|outcome| outcome.repeat_count)
}

fn apply_tool_change(running_tool: &mut Option<ToolUse>, change: ToolActivityChange<'_>) -> bool {
    match change {
        ToolActivityChange::Keep => false,
        ToolActivityChange::Start(tool) => {
            running_tool.replace(tool.clone()).as_ref() != Some(tool)
        }
        ToolActivityChange::Clear => running_tool.take().is_some(),
    }
}

pub(crate) fn record_activity(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    heartbeat: Option<ToolRun<'_>>,
    tool_used: bool,
    tool_change: ToolActivityChange<'_>,
    observed_at: Timestamp,
) -> Result<HookActivityOutcome, atomic::AtomicErr> {
    let path = activity_path(runtime, kind, agent_id);
    let prior = read_one(path.clone());
    let mut running_tool = prior
        .as_ref()
        .and_then(|record| record.running_tool.clone());
    let prior_running_tool_at = prior.as_ref().and_then(|record| record.running_tool_at);
    let slot_changed = apply_tool_change(&mut running_tool, tool_change);
    let running_tool_at = match tool_change {
        ToolActivityChange::Start(_) => {
            Some(prior_running_tool_at.map_or(observed_at, |at| at.max(observed_at)))
        }
        _ if running_tool.is_none() => None,
        _ => prior_running_tool_at,
    };
    let running_tool_changed = slot_changed || running_tool_at != prior_running_tool_at;

    if let Some(run) = heartbeat {
        let at = prior
            .as_ref()
            .map_or(observed_at, |record| record.at.max(observed_at));
        let tool_at = prior
            .as_ref()
            .and_then(|record| record.tool_at)
            .max(tool_used.then_some(observed_at));
        let repeat = match run {
            ToolRun::Call { tool, digest } => match prior.and_then(|record| record.repeat) {
                Some(mut repeat) if repeat.digest == digest => {
                    repeat.count = repeat.count.saturating_add(1);
                    repeat.tool = tool.to_owned();
                    Some(repeat)
                }
                prior_repeat => Some(ToolRepeat {
                    digest: digest.to_owned(),
                    tool: tool.to_owned(),
                    count: 1,
                    since: prior_repeat.map_or(at, |repeat| at.max(repeat.since)),
                }),
            },
            ToolRun::Reset => None,
        };
        let count = repeat.as_ref().map_or(0, |repeat| repeat.count);
        let record = AgentActivity {
            kind: AgentKind::new_unchecked(kind),
            agent_id: agent_id.into(),
            at,
            tool_at,
            repeat,
            running_tool,
            running_tool_at,
        };
        atomic::write_temp_then_rename_cache(&path, &record)?;
        return Ok(HookActivityOutcome {
            repeat_count: count,
            running_tool_changed,
        });
    }

    let Some(mut record) = prior else {
        if !running_tool_changed {
            return Ok(HookActivityOutcome::default());
        }
        let record = AgentActivity {
            kind: AgentKind::new_unchecked(kind),
            agent_id: agent_id.into(),
            at: Timestamp::UNIX_EPOCH,
            tool_at: tool_used.then_some(observed_at),
            repeat: None,
            running_tool,
            running_tool_at,
        };
        atomic::write_temp_then_rename_cache(&path, &record)?;
        return Ok(HookActivityOutcome {
            repeat_count: 0,
            running_tool_changed: true,
        });
    };

    let next_tool_at = if tool_used {
        record.tool_at.max(Some(observed_at))
    } else {
        record.tool_at
    };
    if next_tool_at == record.tool_at && !running_tool_changed {
        return Ok(HookActivityOutcome::default());
    }
    record.tool_at = next_tool_at;
    record.running_tool = running_tool;
    record.running_tool_at = running_tool_at;
    atomic::write_temp_then_rename_cache(&path, &record)?;
    Ok(HookActivityOutcome {
        repeat_count: 0,
        running_tool_changed,
    })
}

fn read_one(path: PathBuf) -> Option<AgentActivity> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<AgentActivity>(&bytes).ok()
}

pub fn read_direct(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> Option<AgentActivity> {
    read_one(activity_path(runtime, kind, agent_id))
        .filter(|record| record.kind == kind && record.agent_id == agent_id)
}

struct ParsedTouch {
    stamp: FileStamp,
    record: Option<AgentActivity>,
}

thread_local! {
    static TOUCH_PARSE_CACHE: RefCell<HashMap<PathBuf, ParsedTouch>> =
        RefCell::new(HashMap::new());
}

pub fn read_for_keys<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<AgentActivity> {
    read_for_keys_with_holds(
        runtime,
        keys.into_iter().map(|(kind, id)| (kind, id, false)),
    )
}

pub(crate) fn read_for_keys_with_holds<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
) -> Vec<AgentActivity> {
    let mut seen_keys = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    TOUCH_PARSE_CACHE.with_borrow_mut(|cache| {
        let touches: Vec<AgentActivity> = keys
            .into_iter()
            .filter_map(|(kind, agent_id, deferred)| {
                if !seen_keys.insert((kind, agent_id)) {
                    return None;
                }
                let path = activity_path(runtime, kind, agent_id);
                seen_paths.insert(path.clone());
                let record = if deferred {
                    cache.get(&path).and_then(|parsed| parsed.record.clone())
                } else {
                    let Ok(meta) = fs::metadata(&path) else {
                        cache.remove(&path);
                        return None;
                    };
                    let stamp = FileStamp::from_metadata(&meta);
                    match cache.get(&path) {
                        Some(parsed) if parsed.stamp == stamp => parsed.record.clone(),
                        _ => {
                            let Ok(bytes) = fs::read(&path) else {
                                cache.remove(&path);
                                return None;
                            };
                            let record = serde_json::from_slice::<AgentActivity>(&bytes).ok();
                            cache.insert(
                                path,
                                ParsedTouch {
                                    stamp,
                                    record: record.clone(),
                                },
                            );
                            record
                        }
                    }
                };
                record.filter(|record| record.kind == kind && record.agent_id == agent_id)
            })
            .collect();
        cache.retain(|path, _| seen_paths.contains(path));
        touches
    })
}

#[cfg(test)]
mod tests;
