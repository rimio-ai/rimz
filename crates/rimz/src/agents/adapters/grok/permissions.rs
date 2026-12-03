//! Grok Build 2.0.7 `--tools` allowlist rendering and `--allow` permission rules.

use crate::agents::{ToolNotice, ToolSet};
use crate::config::ToolRule;

/// Tool names verified accepted by Grok 2.0.7 `--tools <CSV>` without triggering its unknown-name
/// fallback (one unknown name makes Grok warn and drop the whole allowlist).
const ACCEPTED_TOOLS: &[&str] = &[
    // RimZ / Claude vocabulary accepted by Grok 2.0.7 `--tools`.
    "Bash",
    "Read",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Write",
    "Grep",
    "Glob",
    "LS",
    "Task",
    "Agent",
    "AskUserQuestion",
    "TodoWrite",
    "Skill",
    "WebFetch",
    "WebSearch",
    // Grok 2.0.7 native tool names accepted by `--tools`.
    "Shell",
    "Await",
    "StrReplace",
    "EditNotebook",
    "Delete",
    "AskQuestion",
    "Execute",
    "SwitchMode",
    "CreateGoal",
];

/// Tool names on which Grok 2.0.7 accepts a `Tool(specifier)` `--allow` rule without aborting.
const SPECIFIER_TOOLS: &[&str] = &[
    "Bash",
    "Shell",
    "Read",
    "Edit",
    "Write",
    "Grep",
    "Glob",
    "WebFetch",
    "WebSearch",
    "MCPTool",
];

/// Render a definition's `tools:` list as `--tools <CSV>`, dropping unverified names so Grok never
/// widens the allowlist on an unknown entry. Emits no `--tools` when nothing remains.
pub(super) fn render_definition_tools(
    tools: &ToolSet,
    extra: &[&str],
) -> (Vec<String>, Vec<ToolNotice>) {
    let mut accepted = Vec::new();
    let mut dropped = Vec::new();
    let mut restrictions = tools.restrictions().to_vec();
    for name in tools.bases() {
        if extra.contains(&name.as_str()) {
            continue;
        }
        if ACCEPTED_TOOLS.contains(&name.as_str()) {
            if !accepted.contains(&name.as_str()) {
                accepted.push(name.as_str());
            }
        } else {
            dropped.push(name.clone());
            restrictions.retain(|base| base != name);
        }
    }
    for &tool in extra {
        if ACCEPTED_TOOLS.contains(&tool) && !accepted.contains(&tool) {
            accepted.push(tool);
        }
    }
    let mut notices = Vec::new();
    if !dropped.is_empty() {
        notices.push(ToolNotice::Dropped(dropped));
    }
    if !restrictions.is_empty() {
        notices.push(ToolNotice::Restrictions(restrictions));
    }
    if accepted.is_empty() {
        notices.push(ToolNotice::NotApplied);
        return (Vec::new(), notices);
    }
    (vec!["--tools".to_owned(), accepted.join(",")], notices)
}

/// Translate one definition `allowed-tools` rule for Grok 2.0.7 `--allow`, or `None` where Grok
/// would reject the rule and abort launch (lowercase tool names other than `mcp__*`, or specifiers
/// on tools Grok does not accept a specifier on).
pub(super) fn translate(rule: &ToolRule) -> Option<String> {
    let raw = rule.to_string();
    let (name, has_specifier) = match raw.split_once('(') {
        Some((name, _)) => (name, true),
        None => (raw.as_str(), false),
    };
    if name.starts_with("mcp__") {
        return (!has_specifier && is_valid_mcp_rule(name)).then_some(raw);
    }
    if !name.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
        return None;
    }
    if has_specifier && !SPECIFIER_TOOLS.contains(&name) {
        return None;
    }
    Some(raw)
}

fn is_valid_mcp_rule(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("mcp__") else {
        return false;
    };
    match rest.split_once("__") {
        Some((server, tool)) => !server.is_empty() && !tool.is_empty(),
        None => !rest.is_empty(),
    }
}

pub(super) fn apply_tool_rules(extra_args: &mut Vec<String>, rules: &[ToolRule]) {
    for rule in rules.iter().filter_map(translate) {
        push_allow_rule(extra_args, rule);
    }
}

/// Append one `--allow Bash(<prefix>:*)` per shared routine RimZ prefix. On Grok 2.0.7, `:*` is
/// word-bounded and matches both the bare verb and arguments; `Skill(...)` rules are omitted
/// because Grok rejects specifiers on `Skill`.
pub(super) fn apply_routine_rimz(extra_args: &mut Vec<String>) {
    for prefix in crate::agents::ROUTINE_RIMZ_PREFIXES {
        push_allow_rule(extra_args, format!("Bash({prefix}:*)"));
    }
}

pub(super) fn push_allow_rule(extra_args: &mut Vec<String>, rule: String) {
    let already_present = extra_args
        .windows(2)
        .any(|pair| pair[0] == "--allow" && pair[1] == rule)
        || extra_args
            .iter()
            .any(|arg| arg.strip_prefix("--allow=") == Some(rule.as_str()));
    if !already_present {
        extra_args.extend(["--allow".to_owned(), rule]);
    }
}

/// Merge `denied_tool` into one `--disallowed-tools <CSV>` flag, folding any
/// existing split or `=` occurrences before `--` without duplicating entries.
pub(super) fn disallow_native_tool(extra_args: &mut Vec<String>, denied_tool: &str) {
    const FLAG: &str = "--disallowed-tools";

    let mut denied = Vec::new();
    let mut retained = Vec::with_capacity(extra_args.len() + 2);
    let mut push_csv = |raw: &str| {
        for item in raw
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            if !denied.iter().any(|existing| existing == item) {
                denied.push(item.to_owned());
            }
        }
    };

    let mut index = 0;
    while index < extra_args.len() {
        let arg = &extra_args[index];
        if arg == "--" {
            retained.extend(extra_args[index..].iter().cloned());
            break;
        }
        if arg == FLAG && index + 1 < extra_args.len() {
            push_csv(&extra_args[index + 1]);
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--disallowed-tools=") {
            push_csv(value);
            index += 1;
            continue;
        }
        retained.push(arg.clone());
        index += 1;
    }

    push_csv(denied_tool);
    let insert_at = retained
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(retained.len());
    retained.splice(insert_at..insert_at, [FLAG.to_owned(), denied.join(",")]);
    *extra_args = retained;
}
