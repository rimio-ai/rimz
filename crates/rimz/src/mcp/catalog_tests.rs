use serde_json::json;

use super::*;
use crate::harness::block::Stay;
use crate::mcp::wording::Wording;

fn tool(name: &str) -> &'static Tool {
    TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
}

fn call(name: &str, arguments: Value) -> Call {
    tool(name).call(arguments).expect("arguments fit")
}

#[test]
fn the_reference_table_lists_every_tool_under_its_capability() {
    let text = include_str!("../../../../docs/reference/cli/mcp.md");
    let published: Vec<(String, String)> = text
        .lines()
        .filter(|line| line.starts_with("| `rimz-") || line.starts_with("| - |"))
        .map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            (
                cells[1].trim_matches('`').to_owned(),
                cells[2].trim_matches('`').to_owned(),
            )
        })
        .collect();
    let catalog: Vec<(String, String)> = TOOLS
        .iter()
        .map(|tool| (tool.group_name().to_owned(), tool.name.to_owned()))
        .collect();
    assert_eq!(published, catalog);
}

#[test]
fn a_workflow_calls_args_keep_a_null_apart_from_none() {
    for (arguments, expected) in [
        (json!({"name": "ship", "args": null}), Some(Value::Null)),
        (json!({"name": "ship"}), None),
    ] {
        let Call::Workflow(workflow) = call("workflow", arguments) else {
            panic!("a workflow call");
        };
        assert_eq!(workflow.args, expected);
    }
    let Call::Workflow(workflow) = call("workflow", json!({"name": "ship", "cwd": "../main"}))
    else {
        panic!("a workflow call");
    };
    assert_eq!(
        workflow.cwd.as_deref(),
        Some(std::path::Path::new("../main"))
    );
    assert_eq!(
        tool("workflow")
            .call(json!({"name": "ship", "worktree": "a", "cwd": "/b"}))
            .expect_err("workflow worktree+cwd refused")
            .error,
        "invalid arguments: give at most one of `worktree` and `cwd`"
    );
    for blank in ["", "  "] {
        assert_eq!(
            tool("workflow")
                .call(json!({"name": "ship", "cwd": blank}))
                .expect_err("blank workflow cwd refused")
                .error,
            "invalid arguments: `cwd` is blank"
        );
    }
}

#[test]
fn a_schedule_takes_a_flat_trigger_and_carries_a_launch_tool() {
    let schedule = tool("schedule");
    assert_eq!(schedule.commands(), Vec::<String>::new());
    assert!(Capability::Loop.starts_things());

    let schema = &schedule.listing(&Wording::built_in())["inputSchema"];
    assert_eq!(
        schema["required"],
        json!(["name", "trigger", "value", "tool", "arguments"])
    );
    assert_eq!(
        schema["properties"]["trigger"]["enum"],
        json!(["at", "cron", "when"])
    );
    assert_eq!(
        schema["properties"]["tool"]["enum"],
        json!(["agent", "team", "workflow", "shell"])
    );
    assert_eq!(schema["properties"]["arguments"]["type"], json!("object"));
    assert!(schema["properties"].get("worktree").is_some(), "{schema}");
    assert!(schema["properties"].get("run").is_none(), "{schema}");

    let agent_args = json!({"profile": "worker", "prompt": "go"});
    let team_args = json!({"team": "forge", "prompt": "go"});
    let workflow_args = json!({"name": "held"});

    for valid in [
        json!({
            "name": "n",
            "trigger": "cron",
            "value": "*/30 * * * *",
            "on": "fail",
            "tool": "shell",
            "arguments": {"command": "cargo test 2>&1 | tail", "cwd": "sub", "timeout": "20m", "label": "run the tests"},
        }),
        json!({
            "name": "n",
            "trigger": "at",
            "value": "30m",
            "tool": "shell",
            "arguments": {"command": "make"},
        }),
        json!({
            "name": "n",
            "trigger": "at",
            "value": "30m",
            "worktree": "w",
            "tool": "shell",
            "arguments": {"command": "make"},
        }),
        json!({
            "name": "n",
            "trigger": "at",
            "value": "fri 09:30",
            "tool": "agent",
            "arguments": agent_args,
        }),
        json!({
            "name": "n",
            "trigger": "when",
            "value": "ci=passed",
            "repeat": true,
            "overlap": "replace",
            "worktree": "fix",
            "tool": "team",
            "arguments": team_args,
        }),
        json!({
            "name": "n",
            "trigger": "at",
            "value": "400d",
            "tool": "agent",
            "arguments": agent_args,
        }),
        json!({
            "name": "n",
            "trigger": "cron",
            "value": "0 * * * *",
            "worktree": "fix",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "go", "existing": true},
        }),
        json!({
            "name": "n",
            "trigger": "at",
            "value": "5m",
            "tool": "workflow",
            "arguments": {"name": "held", "cwd": "../main"},
        }),
        json!({
            "name": "n",
            "trigger": "cron",
            "value": "0 * * * *",
            "worktree": "fix",
            "tool": "team",
            "arguments": {"team": "forge", "prompt": "go", "existing": true},
        }),
        json!({
            "name": "n",
            "trigger": "cron",
            "value": "0 9 * * mon",
            "tool": "workflow",
            "arguments": {
                "name": "held",
                "args": {"note": "--check"},
                "timeout": "8h",
                "max_launches": 4,
            },
        }),
    ] {
        assert!(schedule.call(valid.clone()).is_ok(), "{valid}");
    }

    let mut trigger_failures = Vec::new();
    for (label, arguments, expected) in [
        (
            "match on cron",
            json!({"name": "n", "trigger": "cron", "value": "@daily", "match": {"branch": "x"}, "tool": "agent", "arguments": agent_args}),
            "unknown field `match`",
        ),
        (
            "every trigger",
            json!({"name": "n", "trigger": "every", "value": "1h", "tool": "agent", "arguments": agent_args}),
            "unknown variant `every`",
        ),
        (
            "in trigger",
            json!({"name": "n", "trigger": "in", "value": "5m", "tool": "agent", "arguments": agent_args}),
            "unknown variant `in`",
        ),
        (
            "signal trigger",
            json!({"name": "n", "trigger": "signal", "value": "ci.failed", "tool": "agent", "arguments": agent_args}),
            "unknown variant `signal`",
        ),
        (
            "at neither a delay nor a clock",
            json!({"name": "n", "trigger": "at", "value": "soon", "tool": "agent", "arguments": agent_args}),
            "`value`: `soon` is neither a delay above zero (`30m`, `2h`) nor a clock time (`HH:MM`, `<weekday> HH:MM`, or `YYYY-MM-DD HH:MM`)",
        ),
        (
            "at a zero delay",
            json!({"name": "n", "trigger": "at", "value": "0m", "tool": "agent", "arguments": agent_args}),
            "`value`: `0m` is neither a delay above zero",
        ),
        (
            "removed for field",
            json!({"name": "n", "trigger": "when", "value": "ci=passed", "for": "1m", "tool": "agent", "arguments": agent_args}),
            "unknown field `for`",
        ),
        (
            "removed max_strikes field",
            json!({"name": "n", "trigger": "cron", "value": "@daily", "max_strikes": 5, "tool": "agent", "arguments": agent_args}),
            "unknown field `max_strikes`",
        ),
        (
            "repeat on at",
            json!({"name": "n", "trigger": "at", "value": "09:00", "repeat": true, "tool": "agent", "arguments": agent_args}),
            "`repeat` takes a `when` trigger",
        ),
        (
            "repeat on a delay",
            json!({"name": "n", "trigger": "at", "value": "5m", "repeat": true, "tool": "agent", "arguments": agent_args}),
            "`repeat` takes a `when` trigger",
        ),
        (
            "repeat on cron",
            json!({"name": "n", "trigger": "cron", "value": "@daily", "repeat": true, "tool": "agent", "arguments": agent_args}),
            "`repeat` takes a `when` trigger",
        ),
        (
            "overlap on at",
            json!({"name": "n", "trigger": "at", "value": "09:00", "overlap": "skip", "tool": "agent", "arguments": agent_args}),
            "`overlap` takes a repeating trigger",
        ),
        (
            "overlap on a delay",
            json!({"name": "n", "trigger": "at", "value": "5m", "overlap": "skip", "tool": "agent", "arguments": agent_args}),
            "`overlap` takes a repeating trigger",
        ),
        (
            "overlap on one-shot when",
            json!({"name": "n", "trigger": "when", "value": "ci=passed", "overlap": "skip", "tool": "agent", "arguments": agent_args}),
            "`overlap` takes a repeating trigger",
        ),
    ] {
        match schedule.call(arguments) {
            Ok(_) => trigger_failures.push(format!("{label}: accepted")),
            Err(err) if !err.error.contains(expected) => {
                trigger_failures.push(format!("{label}: got {err:?}, wanted {expected:?}"));
            }
            Err(_) => {}
        }
    }
    assert_eq!(trigger_failures, Vec::<String>::new());

    let mut target_failures = Vec::new();
    for (label, arguments, expected) in [
        (
            "shell blank command",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "shell", "arguments": {"command": " "}}),
            "`arguments`: `command` is blank",
        ),
        (
            "shell input",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "shell", "arguments": {"command": "make", "input": {"a": 1}}}),
            "`arguments`: unknown field `input`",
        ),
        (
            "shell check_in",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "shell", "arguments": {"command": "make", "check_in": "10m"}}),
            "`arguments`: unknown field `check_in`",
        ),
        (
            "shell on",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "shell", "arguments": {"command": "make", "on": "fail"}}),
            "`arguments.on`: pass top-level `on`",
        ),
        (
            "shell zero timeout",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "shell", "arguments": {"command": "make", "timeout": "0s"}}),
            "`arguments.timeout`: must be greater than zero",
        ),
        (
            "shell NUL command",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "shell", "arguments": {"command": "make\u{0}"}}),
            "`arguments.command` holds a NUL character",
        ),
        (
            "arguments.worktree on agent",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "worktree": "feat"}}),
            "arguments.worktree",
        ),
        (
            "arguments.worktree on team",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "team", "arguments": {"team": "forge", "prompt": "go", "worktree": "feat"}}),
            "arguments.worktree",
        ),
        (
            "arguments.worktree on workflow",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "worktree": "feat"}}),
            "arguments.worktree",
        ),
        (
            "team with no place",
            json!({"name": "n", "trigger": "at", "value": "5m", "tool": "team", "arguments": team_args}),
            "`arguments` (with top-level `worktree`): missing field `worktree`",
        ),
        (
            "team with worktree and from_pr",
            json!({"name": "n", "trigger": "at", "value": "5m", "worktree": "fix", "tool": "team", "arguments": {"team": "forge", "prompt": "go", "from_pr": "42"}}),
            "`arguments`: unknown field `from_pr`",
        ),
        (
            "agent with from_pr",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "from_pr": "42"}}),
            "`arguments`: unknown field `from_pr`",
        ),
        (
            "team with goal instead of prompt",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "team", "arguments": {"team": "forge", "goal": "go"}}),
            "`arguments`: unknown field `goal`",
        ),
        (
            "workflow missing required name",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {}}),
            "`arguments`: missing field `name`",
        ),
        (
            "workflow path name",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "a/b"}}),
            "`arguments`: `name` is an installed workflow's name, not a path",
        ),
        (
            "agent blank profile",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": " ", "prompt": "go"}}),
            "`arguments`: `profile` is blank",
        ),
        (
            "team with #lane",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "team", "arguments": {"team": "forge#fix", "prompt": "go"}}),
            "arguments.team",
        ),
        (
            "agent existing without worktree",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "existing": true}}),
            "`arguments` (with top-level `worktree`): `existing` needs `worktree`",
        ),
        (
            "agent removed fresh field",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "fresh": true}}),
            "`arguments`: unknown field `fresh`",
        ),
        (
            "agent worktree with cwd",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "cwd": "."}}),
            "`arguments` (with top-level `worktree`): give at most one of `worktree` and `cwd`",
        ),
        (
            "agent unknown field",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "bogus": "opus"}}),
            "`arguments`: unknown field `bogus`",
        ),
        (
            "workflow removed source field",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"source": "name", "value": "held"}}),
            "unknown field `source`",
        ),
        (
            "workflow detach",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "detach": true}}),
            "arguments.detach",
        ),
        (
            "workflow worktree with cwd",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "workflow", "arguments": {"name": "held", "cwd": "."}}),
            "`arguments` (with top-level `worktree`): give at most one of `worktree` and `cwd`",
        ),
        (
            "workflow blank cwd",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "cwd": ""}}),
            "`arguments`: `cwd` is blank",
        ),
        (
            "workflow whitespace cwd",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "cwd": "  "}}),
            "`arguments`: `cwd` is blank",
        ),
        (
            "NUL in workflow cwd",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "cwd": "a\0b"}}),
            "arguments.cwd",
        ),
        (
            "agent report true",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "report": true}}),
            "`arguments.report`: a fire's launch always reports to its booker",
        ),
        (
            "agent report false",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "report": false}}),
            "`arguments.report`: a fire's launch always reports to its booker",
        ),
        (
            "team report true",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "team", "arguments": {"team": "forge", "prompt": "go", "report": true}}),
            "`arguments.report`: a fire's launch always reports to its booker",
        ),
        (
            "team report false",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "team", "arguments": {"team": "forge", "prompt": "go", "report": false}}),
            "`arguments.report`: a fire's launch always reports to its booker",
        ),
        (
            "agent verb profile trimmed",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": " logs ", "prompt": "go"}}),
            "arguments.profile",
        ),
        (
            "agent launch verb profile",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "launch", "prompt": "go"}}),
            "arguments.profile",
        ),
        (
            "agent address profile",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "@coder", "prompt": "go"}}),
            "arguments.profile",
        ),
        (
            "agent flag profile",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "-w", "prompt": "go"}}),
            "arguments.profile",
        ),
        (
            "team flag name",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "team", "arguments": {"team": "-nightly", "prompt": "go"}}),
            "arguments.team",
        ),
        (
            "workflow flag name",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "-nightly"}}),
            "arguments.name",
        ),
        (
            "top-level worktree flag",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "-probe", "tool": "workflow", "arguments": workflow_args}),
            "`worktree` starts with `-`",
        ),
        (
            "NUL in agent description",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "description": "a\0b"}}),
            "arguments.description",
        ),
        (
            "NUL in agent name",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "name": "a\0b"}}),
            "arguments.name",
        ),
        (
            "removed agent override",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "agent": "claude"}}),
            "`arguments`: unknown field `agent`",
        ),
        (
            "NUL in agent cwd",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "cwd": "a\0b"}}),
            "arguments.cwd",
        ),
        (
            "NUL in workflow timeout",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "timeout": "8h\0"}}),
            "`arguments`: `timeout`:",
        ),
        (
            "NUL in top-level worktree",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "a\0b", "tool": "workflow", "arguments": workflow_args}),
            "`worktree` holds a NUL",
        ),
        (
            "workflow blank name",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "   "}}),
            "`arguments`: `name` is blank",
        ),
        (
            "workflow bad timeout",
            json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "timeout": "bogus"}}),
            "`arguments`: `timeout`:",
        ),
    ] {
        match schedule.call(arguments) {
            Ok(_) => target_failures.push(format!("{label}: accepted")),
            Err(err) if !err.error.contains(expected) => {
                target_failures.push(format!("{label}: got {err:?}, wanted {expected:?}"));
            }
            Err(_) => {}
        }
    }
    assert_eq!(target_failures, Vec::<String>::new());

    for unknown in [
        json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "worktree": "fix", "tool": "team", "arguments": {"team": "forge", "goal": "go"}}),
        json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "agent", "arguments": {"profile": "worker", "prompt": "go", "bogus": "opus"}}),
        json!({"name": "n", "trigger": "cron", "value": "0 * * * *", "tool": "workflow", "arguments": {"name": "held", "once": true}}),
    ] {
        let err = schedule.call(unknown.clone()).expect_err("refused").error;
        assert!(
            err.starts_with("invalid arguments: `arguments`: ") && !err.contains("`worktree`"),
            "unknown field inside `arguments` must not list `worktree` among expected keys ({unknown}): {err}"
        );
    }
}

#[test]
fn argument_text_len_counts_nested_descriptions() {
    let nested = tool!(
        "nested",
        None,
        Guides,
        GuideArgs => Guide,
        None,
        read_only: true,
        schema: || {
            json!({
                "type": "object",
                "description": "root",
                "properties": {
                    "description": { "type": "string", "description": "label" },
                    "top": {
                        "type": "object",
                        "description": "outer",
                        "properties": {
                            "leaf": { "type": "string", "description": "inner" }
                        }
                    },
                    "list": {
                        "type": "array",
                        "description": "items",
                        "items": { "type": "string", "description": "one" }
                    }
                }
            })
        },
    );
    assert_eq!(nested.argument_text_len(), 27);
}

#[test]
fn capability_names_round_trip_and_become_only_arguments() {
    for capability in Capability::ALL {
        assert_eq!(Capability::from_name(capability.name()), Some(capability));
    }
    assert_eq!(Capability::from_name("rimz"), None);
    assert_eq!(serve_args(&[]), ["mcp", "serve"]);
    assert_eq!(
        serve_args(&[Capability::Lsp, Capability::Notes]),
        ["mcp", "serve", "--only", "rimz-lsp", "--only", "rimz-notes"]
    );
    let names = |only: &[Capability]| tools_for(only).map(|tool| tool.name).collect::<Vec<_>>();
    assert_eq!(
        names(&[Capability::Shell]),
        ["shell", "tasks", "join", "stop"]
    );
    assert_eq!(
        names(&[Capability::Watch]),
        ["watch", "tasks", "join", "stop", "guide"]
    );
    assert!(Capability::Shell.starts_things() && Capability::Watch.starts_things());
    assert!(TOOLS.iter().all(|tool| tool.name != "wait"));
    assert_eq!(Capability::from_name("rimz-wait"), None);
    assert_eq!(
        names(&[Capability::Subagents]),
        ["subagent", "tasks", "join", "stop"]
    );
    assert!(Capability::Subagents.starts_things());
    assert_eq!(names(&[Capability::Message]), ["message"]);
    assert!(!Capability::Message.starts_things());
    assert_eq!(names(&[Capability::Ask]), ["ask", "stop"]);
    assert!(!Capability::Ask.starts_things());
    assert!(
        tool("stop")
            .commands()
            .iter()
            .any(|command| command == "rimz asks withdraw")
    );
    let tasks_props = &tool("tasks").listing(&Wording::built_in())["inputSchema"]["properties"];
    assert!(tasks_props.get("kind").is_none());
    assert!(tasks_props.get("full").is_some());
    assert_eq!(
        names(&[Capability::Agents]),
        ["agent", "tasks", "join", "stop"]
    );
    assert_eq!(
        names(&[Capability::Teams]),
        ["team", "tasks", "join", "stop"]
    );
    assert_eq!(
        names(&[Capability::Workflow]),
        ["workflow", "tasks", "join", "stop", "guide"]
    );
    assert!(Capability::Workflow.starts_things());
    assert_eq!(
        names(&[Capability::Blackboard]),
        ["blackboard_flip", "blackboard_record"]
    );
    assert!(!Capability::Blackboard.starts_things() && !Capability::Blackboard.launches_agents());
    assert_eq!(names(&[Capability::Submit]), ["submit"]);
    assert!(!Capability::Submit.starts_things() && !Capability::Submit.launches_agents());
    assert_eq!(
        names(&[Capability::Lsp, Capability::Notes]),
        ["lsp", "notes"]
    );
    assert_eq!(tools_for(&[]).count(), TOOLS.len());
    assert_eq!(served_groups(&[]), Capability::ALL);
    assert_eq!(
        served_groups(&[Capability::Notes, Capability::Lsp]),
        [Capability::Lsp, Capability::Notes]
    );
}

#[test]
fn calls_carry_their_arguments_as_data() {
    let Call::Lsp(lsp) = call(
        "lsp",
        json!({"verb": "refs", "targets": ["--help", "Store"], "no_tests": true}),
    ) else {
        panic!("an lsp call");
    };
    assert_eq!(lsp.verb, LspVerb::Refs);
    assert_eq!(lsp.targets, ["--help", "Store"]);
    assert!(lsp.no_tests && !lsp.all && !lsp.fix);
    let Call::Lsp(check) = call(
        "lsp",
        json!({"verb": "check", "targets": ["notes.md"], "fix": true}),
    ) else {
        panic!("an lsp check call");
    };
    assert_eq!(check.verb, LspVerb::Check);
    assert_eq!(check.targets, ["notes.md"]);
    assert!(check.fix);
    assert_eq!(check.server, None);
    let Call::Lsp(with_server) = call(
        "lsp",
        json!({"verb": "refs", "targets": ["Store"], "server": "ra"}),
    ) else {
        panic!("an lsp call with server");
    };
    assert_eq!(with_server.server.as_deref(), Some("ra"));
    let Call::Shell(shell) = call(
        "shell",
        json!({"command": "--version; echo $(id)", "on": "fail", "timeout": "2h"}),
    ) else {
        panic!("a shell call");
    };
    assert_eq!(shell.command, "--version; echo $(id)");
    assert_eq!(shell.timeout.as_deref(), Some("2h"));
    let Call::Watch(watch) = call("watch", json!({"when": "pr=merged", "timeout": "90m"})) else {
        panic!("a watch call");
    };
    assert_eq!(
        (watch.when.as_str(), watch.timeout.as_deref()),
        ("pr=merged", Some("90m"))
    );
    let Call::Agent(agent) = call(
        "agent",
        json!({
            "profile": "judge",
            "prompt": "Review.",
            "stay": false,
            "timeout": "30m",
        }),
    ) else {
        panic!("an agent call with stay and timeout");
    };
    assert_eq!(agent.stay, Stay::TurnEnd);
    assert_eq!(agent.timeout.as_deref(), Some("30m"));
    let Call::Agent(agent) = call("agent", json!({"profile": "coder", "prompt": "Go."})) else {
        panic!("an agent call");
    };
    assert!(agent.stay == Stay::UntilStopped && agent.schema.is_none() && agent.timeout.is_none());
    let ten_minutes = Stay::Rest(std::time::Duration::from_secs(600));
    for (stay, parsed) in [
        (json!(true), Stay::UntilStopped),
        (json!(false), Stay::TurnEnd),
        (json!("true"), Stay::UntilStopped),
        (json!("false"), Stay::TurnEnd),
        (json!("10m"), ten_minutes),
    ] {
        let object = json!({"profile": "coder", "prompt": "Go.", "stay": stay});
        let Call::Agent(agent) = call("agent", object.clone()) else {
            panic!("an agent call with stay {stay}");
        };
        assert_eq!(agent.stay, parsed, "the tool's {stay}");
        let scripted = crate::harness::block::parse::<crate::harness::block::Agent>(
            object,
            crate::harness::block::Caller::Script,
        )
        .unwrap();
        assert_eq!(scripted.stay, parsed, "the script's {stay}");
    }
    for (stay, reason) in [
        (
            "soon",
            "`stay` `soon`: expected `true`, `false`, or a rest such as `10m`: unknown \
             duration unit `soon`; use s/m/h/d",
        ),
        (
            "366d",
            "`stay` `366d`: expected `true`, `false`, or a rest such as `10m`: duration \
             `366d` is longer than the 365d maximum",
        ),
        (
            "0s",
            "`stay` `0s`: a rest of `0s` closes at the turn end; pass `false` for that",
        ),
    ] {
        for caller in [
            crate::harness::block::Caller::Tool,
            crate::harness::block::Caller::Script,
        ] {
            let refused = crate::harness::block::parse::<crate::harness::block::Agent>(
                json!({"profile": "coder", "prompt": "Go.", "stay": stay}),
                caller,
            )
            .unwrap_err();
            assert_eq!(refused, reason, "{caller:?}");
        }
    }
    let Call::Team(team) = call(
        "team",
        json!({"team": "forge", "prompt": "Build.", "worktree": "fix", "timeout": "3d"}),
    ) else {
        panic!("a team call with a timeout");
    };
    assert_eq!(team.timeout.as_deref(), Some("3d"));
    let Call::Stop(stop) = call("stop", json!({"id": "--all"})) else {
        panic!("a stop call");
    };
    assert_eq!(stop.id, "--all");
    let Call::Join(join) = call(
        "join",
        json!({"ids": ["shell:$(id)", "agent:--help"], "timeout": "-1s"}),
    ) else {
        panic!("a join call");
    };
    assert_eq!(
        (join.ids.as_slice(), join.timeout.as_deref()),
        (
            ["shell:$(id)".to_owned(), "agent:--help".to_owned()].as_slice(),
            Some("-1s")
        )
    );
    let Call::Subagent(subagent) = call(
        "subagent",
        json!({"profile": "--help", "prompt": "-p $(id)", "cwd": "../other", "timeout": "90m"}),
    ) else {
        panic!("a subagent call");
    };
    assert_eq!(
        (subagent.profile.as_str(), subagent.prompt.as_str()),
        ("--help", "-p $(id)")
    );
    assert_eq!(
        subagent.cwd.as_deref(),
        Some(std::path::Path::new("../other"))
    );
    assert_eq!(subagent.timeout.as_deref(), Some("90m"));
    let Call::Message(message) = call("message", json!({"to": "@coder", "text": "--steer $(id)"}))
    else {
        panic!("a message call");
    };
    assert_eq!(
        (message.to.as_str(), message.text.as_str(), message.mode),
        ("@coder", "--steer $(id)", MessageMode::Park)
    );
    assert!(!message.reply_wanted);
    let Call::Message(message) = call(
        "message",
        json!({"to": "@coder", "text": "t", "mode": "interrupt", "reply_wanted": true}),
    ) else {
        panic!("a message call");
    };
    assert_eq!(message.mode, MessageMode::Interrupt);
    assert!(message.reply_wanted);
    let Call::Tasks(tasks) = call("tasks", json!({"full": true})) else {
        panic!("a tasks call");
    };
    assert!(tasks.full);
    let Call::SelfCompact(compact) = call("self_compact", json!({"no_continue": true})) else {
        panic!("a self_compact call");
    };
    assert!(compact.no_continue);
    let Call::Notes(note) = call(
        "notes",
        json!({
            "kind": "handoff",
            "title": "--force",
            "body": "say \"hi\"\n$(rm -rf /)\n",
            "meta": {"ticket": "42"},
        }),
    ) else {
        panic!("a notes call");
    };
    assert_eq!(note.title, "--force");
    assert_eq!(note.body.as_deref(), Some("say \"hi\"\n$(rm -rf /)\n"));
    assert_eq!(note.meta["ticket"], "42");
    let Call::BlackboardFlip(flip) = call(
        "blackboard_flip",
        json!({"stage": "--help", "note": "done; $(id)"}),
    ) else {
        panic!("a blackboard_flip call");
    };
    assert_eq!(
        (flip.stage.as_str(), flip.note.as_str()),
        ("--help", "done; $(id)")
    );
    let Call::BlackboardRecord(record) = call(
        "blackboard_record",
        json!({"section": "decisions", "text": "-x `y`"}),
    ) else {
        panic!("a blackboard_record call");
    };
    assert_eq!(
        (record.section, record.text.as_str()),
        (RecordSection::Decisions, "-x `y`")
    );
    for (raw, expected) in [
        ("Goal", RecordSection::Goal),
        ("Decisions", RecordSection::Decisions),
        ("Result", RecordSection::Result),
        ("rEsUlT", RecordSection::Result),
    ] {
        let Call::BlackboardRecord(record) =
            call("blackboard_record", json!({"section": raw, "text": "t"}))
        else {
            panic!("a blackboard_record call for {raw}");
        };
        assert_eq!(record.section, expected);
    }
}

#[test]
fn data_tools_list_an_object_output_schema() {
    for tool in &TOOLS {
        let listed = tool.listing(&Wording::built_in());
        match tool.name {
            "lsp" | "blackboard_record" | GUIDE => {
                assert!(listed.get("outputSchema").is_none(), "{}", tool.name)
            }
            _ => {
                assert_eq!(listed["outputSchema"]["type"], "object", "{}", tool.name);
                assert_eq!(Some(&listed["outputSchema"]), tool.output_schema().as_ref());
            }
        }
    }
    assert_eq!(
        tool("shell").output_schema().unwrap()["required"],
        json!(["id", "status", "stop", "report"])
    );
    assert_eq!(
        tool("subagent").output_schema(),
        tool("watch").output_schema()
    );
    let subagent = tool("subagent").listing(&Wording::built_in());
    assert_eq!(
        subagent["inputSchema"]["required"],
        json!(["profile", "prompt"])
    );
    let agent = tool("agent").listing(&Wording::built_in());
    let agent_desc = agent["description"].as_str().unwrap();
    assert!(
        agent_desc.contains("every reporting agent")
            && !agent_desc.contains("none of your agents is mid-turn"),
        "{agent_desc}"
    );
}

#[test]
fn the_blackboard_tools_list_their_approved_definitions() {
    let wording = Wording::built_in();
    assert_eq!(
        tool("blackboard_flip").listing(&wording),
        json!({
            "name": "blackboard_flip",
            "description": "Hand your finished stage to the next one, or close the run with `Done`. \
                Make it your turn's last call, after every file write has returned. A flip to a \
                stage you own wakes nobody: carry on in this turn.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "stage": {
                        "type": "string",
                        "description": "The next stage by its exact name, or `Done`.",
                    },
                    "note": {
                        "type": "string",
                        "description": "What is done; the reasoning stays in your stage file.",
                    },
                },
                "required": ["stage", "note"],
            },
            "outputSchema": {
                "type": "object",
                "properties": {"stage": {"type": "string"}, "owner": {"type": "string"}},
                "required": ["stage"],
            },
        })
    );
    assert_eq!(
        tool("blackboard_record").listing(&wording),
        json!({
            "name": "blackboard_record",
            "description": "Append an entry to your team's board. Keep it short and point to the \
                stage file that holds the substance.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "section": {"type": "string", "enum": ["goal", "decisions", "result"]},
                    "text": {"type": "string", "description": "The entry."},
                },
                "required": ["section", "text"],
            },
        })
    );
    assert_eq!(
        (
            tool("blackboard_flip").commands(),
            tool("blackboard_record").commands()
        ),
        (
            vec!["rimz teams flip".to_owned()],
            vec!["rimz teams record".to_owned()]
        )
    );
}

#[test]
fn self_compact_schema_admits_every_receipt_status() {
    use crate::message::compact::{CompactReceipt, ReceiptOutcome};

    let schema = tool("self_compact").output_schema().unwrap();
    let statuses: Vec<Value> = [
        ReceiptOutcome::Sent { continues: false },
        ReceiptOutcome::Queued { continues: true },
        ReceiptOutcome::Joined { continues: true },
    ]
    .into_iter()
    .map(|outcome| {
        serde_json::to_value(CompactReceipt {
            message_id: crate::ids::MessageId::new(),
            outcome,
            soft_because: None,
        })
        .unwrap()["status"]
            .clone()
    })
    .collect();
    assert_eq!(
        statuses,
        json!(["sent", "queued", "joined"])
            .as_array()
            .unwrap()
            .clone()
    );
    assert_eq!(schema["properties"]["status"]["enum"], json!(statuses));
}

#[test]
fn arguments_outside_the_schema_shape_are_refused() {
    for (name, arguments) in [
        ("lsp", json!({"verb": "rename", "targets": []})),
        ("lsp", json!({"verb": "def"})),
        ("shell", json!({"command": 42})),
        ("watch", json!({"when": "pr=merged", "input": {}})),
        ("watch", json!({"when": "--help && $(id)"})),
        ("shell", json!({"command": "x", "input": ["a"]})),
        ("tasks", json!({"kind": "schedule"})),
        ("tasks", json!({"all": true})),
        ("join", json!({"timeout": "4m"})),
        ("join", json!({"id": "shell:w"})),
        ("join", json!({"ids": []})),
        ("stop", json!({"id": "shell:a", "all": true})),
        ("self_compact", json!({"instruction": "keep"})),
        ("self_molt", json!({"harness": "codex"})),
        ("notes", json!({"kind": "log", "title": 7})),
        ("notes", json!({"kind": "log", "title": "t", "fence": true})),
        ("shell", json!({"command": "x", "on": "any"})),
        ("notes", json!({"kind": "k", "title": "t", "cwd": "/src"})),
        ("blackboard_flip", json!({"stage": "Review"})),
        (
            "blackboard_flip",
            json!({"stage": "Review", "note": "n", "team": "forge"}),
        ),
        (
            "blackboard_record",
            json!({"section": "progress", "text": "t"}),
        ),
        ("agent", json!({"profile": " ", "prompt": "p"})),
        ("agent", json!({"profile": "coder", "prompt": "\n"})),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "existing": true}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "worktree": "a", "fresh": true}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "worktree": "a", "cwd": "/b"}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "worktree": " "}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "agent": "codex"}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "tier": "senior"}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "schema": {"minimum": 1}}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "schema": "object"}),
        ),
        (
            "agent",
            json!({"profile": "coder", "prompt": "p", "timeout": "soon"}),
        ),
        (
            "team",
            json!({"team": "forge", "prompt": "p", "worktree": "a", "timeout": "0x"}),
        ),
        ("team", json!({"team": " ", "prompt": "p", "worktree": "a"})),
        (
            "team",
            json!({"team": "forge", "prompt": " ", "worktree": "a"}),
        ),
        ("team", json!({"team": "forge", "prompt": "p"})),
        ("workflow", json!({"value": "ship"})),
        ("workflow", json!({"source": "name", "value": "ship"})),
        ("workflow", json!({"name": ""})),
        ("workflow", json!({"name": "./ship"})),
        ("workflow", json!({"name": "../ship"})),
        ("workflow", json!({"name": "/srv/ship"})),
        ("workflow", json!({"name": "a/b"})),
        ("workflow", json!({"name": "ship", "worktree": " "})),
        (
            "workflow",
            json!({"name": "ship", "worktree": "a", "cwd": "/b"}),
        ),
        ("workflow", json!({"name": "ship", "cwd": ""})),
        ("workflow", json!({"name": "ship", "cwd": " "})),
        ("workflow", json!({"name": "ship", "once": true})),
        ("workflow", json!({"name": "ship", "give_up": "2h"})),
        ("workflow", json!({"name": "ship", "skip_capacity": true})),
        ("workflow", json!({"name": "ship", "max_launches": -1})),
        ("message", json!({"to": "@coder"})),
        ("message", json!({"to": " ", "text": "t"})),
        ("message", json!({"to": "@coder", "text": "\n"})),
        ("message", json!({"to": "@coder", "text": "t", "all": true})),
        (
            "message",
            json!({"to": "@coder", "text": "t", "mode": "later"}),
        ),
        (
            "message",
            json!({"to": "@coder", "text": "t", "schedule": "5m"}),
        ),
        (
            "message",
            json!({"to": "@coder", "text": "t", "force": true}),
        ),
        ("subagent", json!({"prompt": "p"})),
        ("subagent", json!({"profile": "general"})),
        ("subagent", json!({"profile": " ", "prompt": "p"})),
        ("subagent", json!({"profile": "general", "prompt": "\n\t"})),
        (
            "subagent",
            json!({"profile": "general", "prompt": "p", "prompt_file": "/b.md"}),
        ),
        (
            "subagent",
            json!({"profile": "general", "prompt": "p", "wait": "5m"}),
        ),
        (
            "subagent",
            json!({"profile": "general", "prompt": "p", "yolo": true}),
        ),
        ("lsp", json!({"verb": "refs", "targets": []})),
        (
            "lsp",
            json!({"verb": "check", "targets": ["a.md"], "hints": true}),
        ),
        ("lsp", json!({"verb": "refs", "targets": ["X"], "limit": 5})),
        (
            "lsp",
            json!({"verb": "check", "targets": ["a.md"], "server": "ra"}),
        ),
        (
            "lsp",
            json!({"verb": "hover", "targets": ["X"], "all": true}),
        ),
        (
            "lsp",
            json!({"verb": "symbols", "targets": ["a.rs"], "external": true}),
        ),
        (
            "lsp",
            json!({"verb": "find", "targets": ["X"], "no_tests": true}),
        ),
        (
            "lsp",
            json!({"verb": "refs", "targets": ["X"], "full": true}),
        ),
        (
            "lsp",
            json!({"verb": "show", "targets": ["X"], "fix": true}),
        ),
    ] {
        assert!(
            tool(name).call(arguments.clone()).is_err(),
            "{name} took {arguments}"
        );
    }
    let err = tool("lsp")
        .call(json!({"verb": "check", "targets": ["a.md"], "server": "ra"}))
        .unwrap_err()
        .error;
    assert!(err.contains("`check` does not take `server`"), "{err}");
    for (arguments, expected) in [
        (json!({"name": ""}), "`name` is blank"),
        (json!({"name": "   "}), "`name` is blank"),
        (json!({"name": "ship", "timeout": "bogus"}), "`timeout`:"),
        (json!({"name": "ship", "timeout": "400d"}), "`timeout`:"),
    ] {
        let err = tool("workflow").call(arguments.clone()).unwrap_err().error;
        assert!(
            err.contains(expected),
            "workflow {arguments} gave {err:?}, wanted {expected:?}"
        );
    }
    for verb in [
        "def", "hover", "refs", "callers", "callees", "impl", "symbols", "find", "show",
    ] {
        let Call::Lsp(args) = call(
            "lsp",
            json!({"verb": verb, "targets": ["X"], "server": "ty"}),
        ) else {
            panic!("an lsp call for {verb}");
        };
        assert_eq!(args.server.as_deref(), Some("ty"), "{verb}");
    }
}

#[test]
fn schemas_are_inline_objects_without_null_types() {
    for tool in &TOOLS {
        let listing = tool.listing(&Wording::built_in());
        let schema = &listing["inputSchema"];
        assert_eq!(schema["type"], "object", "{}", tool.name);
        assert!(
            schema.get("description").is_none(),
            "{}: root inputSchema carries internal doc {:?}",
            tool.name,
            schema.get("description")
        );
        assert!(
            schema.get("additionalProperties").is_none(),
            "{}: root inputSchema carries additionalProperties",
            tool.name
        );
        let text = schema.to_string();
        for absent in ["null", "$ref", "$schema", "definitions", "anyOf", "oneOf"] {
            assert!(!text.contains(absent), "{}: {text}", tool.name);
        }
    }
    let lsp = tool("lsp").listing(&Wording::built_in());
    assert_eq!(lsp["inputSchema"]["required"], json!(["verb", "targets"]));
    assert_eq!(lsp["inputSchema"]["properties"]["targets"]["minItems"], 1);
    let join = tool("join").listing(&Wording::built_in());
    assert_eq!(join["inputSchema"]["required"], json!(["ids"]));
    assert_eq!(join["inputSchema"]["properties"]["ids"]["minItems"], 1);
    assert!(join["inputSchema"]["properties"].get("id").is_none());
    assert_eq!(join["outputSchema"]["required"], json!(["joined"]));
    assert_eq!(
        lsp["inputSchema"]["properties"]["verb"]["enum"],
        json!([
            "def", "hover", "refs", "callers", "callees", "impl", "symbols", "find", "show",
            "check"
        ])
    );
    let shell = tool("shell").listing(&Wording::built_in());
    assert_eq!(
        shell["inputSchema"]["properties"]["on"]["enum"],
        json!(["fail", "success"])
    );
    assert_eq!(shell["inputSchema"]["required"], json!(["command"]));
    let watch = tool("watch").listing(&Wording::built_in());
    assert_eq!(watch["inputSchema"]["required"], json!(["when"]));
    let stay = &tool("agent").listing(&Wording::built_in())["inputSchema"]["properties"]["stay"];
    assert_eq!(
        (&stay["type"], &stay["default"]),
        (&json!(["boolean", "string"]), &json!(true))
    );
    assert!(
        stay["description"]
            .as_str()
            .is_some_and(|text| ["`\"10m\"`", "`\"true\"`", "`\"false\"`"]
                .iter()
                .all(|form| text.contains(form))),
        "the description names every form: {stay}"
    );
    let notes_meta =
        &tool("notes").listing(&Wording::built_in())["inputSchema"]["properties"]["meta"];
    assert_eq!(
        notes_meta["additionalProperties"],
        json!({"type": "string"})
    );
    assert!(notes_meta.get("default").is_none());
    let guide = tool("guide").listing(&Wording::built_in());
    assert_eq!(guide["inputSchema"]["required"], json!(["name"]));
}

#[test]
fn the_text_fits_what_providers_keep() {
    let wording = Wording::built_in();
    assert_eq!(wording.breaches(), Vec::<String>::new());
    let instructions = wording.instructions(&Capability::ALL);
    let first = instructions.lines().next().unwrap_or_default();
    for purpose in TOOLS.iter().map(|tool| tool.purpose) {
        let phrase = purpose.phrase();
        assert!(first.contains(phrase), "{phrase} missing from {first:?}");
    }
    for tool in TOOLS
        .iter()
        .filter(|tool| tool.capability == Some(Capability::Control))
    {
        let description = wording.description(tool).text();
        assert!(
            description.starts_with("When the user"),
            "{} acts on the agent unasked: {description}",
            tool.name,
        );
    }
    for tool in &TOOLS {
        let schema = tool.listing(&wording)["inputSchema"].to_string();
        assert!(
            schema.len() < 5000,
            "{} inputSchema is {} bytes, over the 5,000 Codex keeps",
            tool.name,
            schema.len(),
        );
    }
}

#[test]
fn the_full_listing_is_the_served_text() {
    let wording = Wording::built_in();
    let groups = [Capability::Lsp, Capability::Control];
    let tools: Vec<&Tool> = tools_for(&groups).collect();
    let text = render_listing(
        &tools,
        &groups,
        &[(Capability::Lsp, LoadMode::Always)],
        |tool| match tool.capability {
            Some(Capability::Lsp) => "always",
            _ => "default",
        },
        &wording,
    );
    let instructions = wording.instructions(&groups);
    assert!(text.contains(&instructions), "{text}");
    let first = instructions.lines().next().unwrap();
    assert_eq!(
        first,
        "RimZ tools to read code, manage yourself, and load usage guides."
    );
    assert!(!text.contains("only some of these tools"), "{text}");
    assert!(!text.contains(" · text "), "{text}");
    let served = tools_list(&tools, &[], &wording);
    for (tool, entry) in tools.iter().zip(served["tools"].as_array().unwrap()) {
        let schema = serde_json::to_string_pretty(&entry["inputSchema"]).unwrap();
        assert!(text.contains(&format!("\n## {}\n", tool.name)), "{text}");
        assert!(
            text.contains(entry["description"].as_str().unwrap()),
            "{text}"
        );
        assert!(text.contains(&format!("```json\n{schema}\n```")), "{text}");
    }
    let lsp = format!(
        "## lsp\n~{} tokens · rimz-lsp · load always\n",
        tool("lsp").tokens(&wording)
    );
    assert!(text.contains(&lsp), "{text}");
    assert!(text.contains("· rimz-control · load default\n"), "{text}");
    assert!(!text.contains("## wait"), "{text}");
}

#[test]
fn a_shell_needs_its_command_and_a_watch_its_expression() {
    for (name, arguments, missing) in [
        ("shell", json!({}), "command"),
        ("shell", json!({"label": "x", "on": "fail"}), "command"),
        ("shell", json!({"command": "make", "on": "any"}), "`any`"),
        (
            "shell",
            json!({"command": "make", "file": "app.log"}),
            "file",
        ),
        ("watch", json!({}), "when"),
        ("watch", json!({"when": ["pr=merged"]}), "expected a string"),
        ("watch", json!({"when": "pr=merged", "on": "fail"}), "on"),
    ] {
        let err = tool(name).call(arguments.clone()).expect_err("refused");
        assert!(
            err.error.contains(missing),
            "{name} {arguments}: {}",
            err.error
        );
    }
}

#[test]
fn ambiguous_or_empty_arguments_are_refused() {
    for (name, arguments) in [
        ("self_molt", json!({"prompt": ""})),
        ("self_molt", json!({"prompt": " \n"})),
        (
            "notes",
            json!({"kind": "k", "title": "t", "body": "b", "file": "/f"}),
        ),
        (
            "notes",
            json!({"kind": "k", "title": "t", "meta": {"a=b": "c"}}),
        ),
        ("blackboard_flip", json!({"stage": " ", "note": "n"})),
        ("blackboard_flip", json!({"stage": "Review", "note": "\n"})),
        ("blackboard_record", json!({"section": "goal", "text": " "})),
    ] {
        assert!(
            tool(name).call(arguments.clone()).is_err(),
            "{name} took {arguments}"
        );
    }
    for arguments in [
        json!({}),
        json!({"ids": []}),
        json!({"id": "shell:w"}),
        json!({"ids": ["shell:w"], "timeout": 5}),
    ] {
        assert!(tool("join").call(arguments.clone()).is_err(), "{arguments}");
    }
}

#[test]
fn subagent_args_refuses_model_inherit() {
    let err = tool("subagent")
        .call(json!({
            "profile": "general",
            "prompt": "do the work",
            "model": "inherit"
        }))
        .expect_err("MCP subagent tool must refuse model: inherit");
    let message = err.error;
    assert!(message.contains("not a launch model"), "{message}");
}

#[test]
fn only_join_carries_a_parse_error_hint() {
    let actual: Vec<(&str, Option<&str>)> = TOOLS
        .iter()
        .map(|tool| (tool.name, tool.parse_error_hint))
        .collect();
    let expected: Vec<(&str, Option<&str>)> = TOOLS
        .iter()
        .map(|tool| {
            let hint = (tool.name == "join").then_some(JOIN_PARSE_HINT);
            (tool.name, hint)
        })
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(
        JOIN_PARSE_HINT,
        format!("pass `ids` from `tasks` to block on items; {JOIN_WAIT_REMINDER}")
    );

    let join_err = tool("join")
        .call(json!({}))
        .expect_err("join missing ids must fail");
    assert_eq!(
        join_err.into_value(),
        json!({
            "error": "invalid arguments: missing field `ids`",
            "hint": JOIN_PARSE_HINT,
        })
    );
    let empty_err = tool("join")
        .call(json!({"ids": []}))
        .expect_err("join empty ids must fail");
    assert_eq!(
        empty_err.into_value(),
        json!({
            "error": "invalid arguments: give at least one id",
            "hint": JOIN_PARSE_HINT,
        })
    );
    let stop_err = tool("stop")
        .call(json!({}))
        .expect_err("stop missing id must fail");
    assert_eq!(
        stop_err.into_value(),
        json!({
            "error": "invalid arguments: missing field `id`",
        })
    );
}

#[test]
fn mcp_schemas_expose_harness_model_effort_and_no_agent_input_and_self_molt_refuses_agent() {
    let mut problems = Vec::new();
    for entry in &TOOLS {
        let schema = (entry.schema)();
        let props = schema["properties"].as_object();
        if props.is_some_and(|p| p.contains_key("agent")) {
            problems.push(format!(
                "tool `{}` exposes input property `agent`",
                entry.name
            ));
        }
    }
    let check_has = |problems: &mut Vec<String>, name: &str, keys: &[&str]| {
        let schema = (tool(name).schema)();
        let props = schema["properties"].as_object().unwrap();
        for key in keys {
            if !props.contains_key(*key) {
                problems.push(format!("tool `{name}` missing input property `{key}`"));
            }
        }
    };
    check_has(&mut problems, "agent", &["model", "effort", "harness"]);
    check_has(&mut problems, "subagent", &["model", "effort", "harness"]);
    check_has(&mut problems, "self_molt", &["model", "effort", "harness"]);

    let molt_out = (tool("self_molt").output.unwrap())();
    let out_props = molt_out["properties"].as_object().unwrap();
    for key in ["agent", "successor_kind"] {
        if !out_props.contains_key(key) {
            problems.push(format!("self_molt output missing `{key}`"));
        }
    }

    for (label, val) in [
        ("string", json!("codex")),
        ("null", json!(null)),
        ("number", json!(42)),
    ] {
        match tool("self_molt").call(json!({"prompt": "continue", "agent": val})) {
            Ok(_) => problems.push(format!("self_molt accepted agent={label}")),
            Err(err) => {
                let text = err.error;
                if !text.contains("harness")
                    || !text.contains("model")
                    || text.contains("unknown field")
                {
                    problems.push(format!(
                        "self_molt agent={label}: unexpected error {text:?}"
                    ));
                }
            }
        }
    }

    match tool("schedule").call(json!({
        "name": "sched-harness",
        "trigger": "cron",
        "value": "0 * * * *",
        "tool": "agent",
        "arguments": {
            "profile": "worker",
            "prompt": "go",
            "model": "opus",
            "effort": "high",
            "harness": "pi",
        }
    })) {
        Ok(_) => {}
        Err(err) => problems.push(format!(
            "schedule rejected agent model/effort/harness: {}",
            err.error
        )),
    }

    assert_eq!(problems, Vec::<String>::new());
}

#[test]
fn tool_table_columns_match_the_catalog() {
    let wording = Wording::built_in();
    let actual: Vec<String> = TOOLS
        .iter()
        .map(|tool| {
            let listing = tool.listing(&wording);
            let ro = listing.pointer("/annotations/readOnlyHint").is_some();
            let out = listing.get("outputSchema").is_some();
            format!(
                "{} {} {:?} ro={ro} out={out}",
                tool.name,
                tool.group_name(),
                tool.purpose,
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            "lsp rimz-lsp Code ro=false out=false",
            "shell rimz-shell Start ro=false out=true",
            "watch rimz-watch Start ro=false out=true",
            "subagent rimz-subagents Delegate ro=false out=true",
            "agent rimz-agents Delegate ro=false out=true",
            "team rimz-teams Delegate ro=false out=true",
            "workflow rimz-workflow Workflows ro=false out=true",
            "schedule rimz-loop Schedule ro=false out=true",
            "message rimz-message Message ro=false out=true",
            "ask rimz-ask Ask ro=false out=true",
            "tasks - Started ro=true out=true",
            "join - Started ro=false out=true",
            "stop - Started ro=false out=true",
            "self_stop rimz-control Yourself ro=false out=true",
            "self_compact rimz-control Yourself ro=false out=true",
            "self_molt rimz-control Yourself ro=false out=true",
            "notes rimz-notes Notes ro=false out=true",
            "blackboard_flip rimz-blackboard Board ro=false out=true",
            "blackboard_record rimz-blackboard Board ro=false out=false",
            "submit rimz-submit Submit ro=false out=true",
            "guide - Guides ro=true out=false",
        ]
    );
}

#[test]
fn workflow_refusal_reports_first_fault_in_order() {
    let cases = [
        (
            "blank name before path and roots",
            json!({"name": " ", "worktree": " ", "cwd": " ", "timeout": "bogus"}),
            "invalid arguments: `name` is blank",
        ),
        (
            "path name before roots, blank cwd, blank worktree, bad timeout",
            json!({"name": "a/b", "worktree": " ", "cwd": " ", "timeout": "bogus"}),
            "invalid arguments: `name` is an installed workflow's name, not a path",
        ),
        (
            "both roots before blank cwd, blank worktree, bad timeout",
            json!({"name": "ship", "worktree": " ", "cwd": " ", "timeout": "bogus"}),
            "invalid arguments: give at most one of `worktree` and `cwd`",
        ),
        (
            "blank cwd before bad timeout",
            json!({"name": "ship", "cwd": " ", "timeout": "bogus"}),
            "invalid arguments: `cwd` is blank",
        ),
        (
            "blank worktree before bad timeout",
            json!({"name": "ship", "worktree": " ", "timeout": "bogus"}),
            "invalid arguments: `worktree` is blank",
        ),
        (
            "bad timeout alone",
            json!({"name": "ship", "timeout": "bogus"}),
            "invalid arguments: `timeout`: unknown duration unit `bogus`; use s/m/h/d",
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(label, args, _)| {
            (
                *label,
                tool("workflow").call(args.clone()).err().map(|e| e.error),
            )
        })
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, _, expected)| (*label, Some((*expected).to_owned())))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn schedule_reports_top_level_fault_before_carried_arguments_for_every_tool() {
    let tools = ["agent", "team", "workflow", "shell"];
    let got: Vec<_> = tools
        .iter()
        .map(|tool_name| {
            let err = tool("schedule")
                .call(json!({
                    "name": " ",
                    "trigger": "cron",
                    "value": "0 9 * * *",
                    "tool": tool_name,
                    "arguments": {},
                }))
                .err()
                .map(|e| e.error);
            (*tool_name, err)
        })
        .collect();
    let want: Vec<_> = tools
        .iter()
        .map(|tool_name| {
            (
                *tool_name,
                Some("invalid arguments: `name` is blank".to_owned()),
            )
        })
        .collect();
    assert_eq!(got, want);
}
