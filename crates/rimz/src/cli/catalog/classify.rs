use super::Variant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TerminalAfter {
    Return,
    CloseOnSuccess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RunKind {
    Act,
    Output,
    Stream,
    Terminal { after: TerminalAfter },
    OpenNew,
    OpenKeys,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FlagOverride {
    pub(crate) arg_id: &'static str,
    pub(crate) long: &'static str,
    pub(crate) run: RunKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ExcludedCommand {
    pub(crate) path: &'static [&'static str],
    pub(crate) reason: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LeafClass {
    Admitted {
        run: RunKind,
        flag_overrides: &'static [FlagOverride],
        danger: bool,
    },
    NotHere(&'static str),
}

struct AdmittedEntry {
    path: &'static [&'static str],
    run: RunKind,
    flag_overrides: &'static [FlagOverride],
    danger: bool,
    forward_mux: bool,
}

const fn admitted(
    path: &'static [&'static str],
    run: RunKind,
    flag_overrides: &'static [FlagOverride],
    danger: bool,
) -> AdmittedEntry {
    AdmittedEntry {
        path,
        run,
        flag_overrides,
        danger,
        forward_mux: true,
    }
}

impl AdmittedEntry {
    const fn without_mux(mut self) -> Self {
        self.forward_mux = false;
        self
    }
}

const TERM_RETURN: RunKind = RunKind::Terminal {
    after: TerminalAfter::Return,
};
const TERM_CLOSE_ON_SUCCESS: RunKind = RunKind::Terminal {
    after: TerminalAfter::CloseOnSuccess,
};

const OVERRIDE_ACCOUNTS_REDEEM: &[FlagOverride] = &[
    FlagOverride {
        arg_id: "yes",
        long: "yes",
        run: RunKind::Output,
    },
    FlagOverride {
        arg_id: "dry_run",
        long: "dry-run",
        run: RunKind::Output,
    },
];

const OVERRIDE_FOLLOW_STREAM: &[FlagOverride] = &[FlagOverride {
    arg_id: "follow",
    long: "follow",
    run: RunKind::Stream,
}];

const OVERRIDE_AGENTS_TOP: &[FlagOverride] = &[FlagOverride {
    arg_id: "once",
    long: "once",
    run: RunKind::Output,
}];

const OVERRIDE_NOTES_ADD: &[FlagOverride] = &[FlagOverride {
    arg_id: "file",
    long: "file",
    run: RunKind::Output,
}];

const OVERRIDE_PACKS_CUSTOMIZE: &[FlagOverride] = &[FlagOverride {
    arg_id: "set",
    long: "set",
    run: RunKind::Output,
}];

const OVERRIDE_YES_OUTPUT: &[FlagOverride] = &[FlagOverride {
    arg_id: "yes",
    long: "yes",
    run: RunKind::Output,
}];

const OVERRIDE_SETUP: &[FlagOverride] = &[FlagOverride {
    arg_id: "config_only",
    long: "config-only",
    run: RunKind::Output,
}];

const OVERRIDE_STATS: &[FlagOverride] = &[FlagOverride {
    arg_id: "refresh",
    long: "refresh",
    run: TERM_RETURN,
}];

const OVERRIDE_TEAMS_RECORD: &[FlagOverride] = &[FlagOverride {
    arg_id: "stdin",
    long: "stdin",
    run: TERM_RETURN,
}];

const OVERRIDE_TRUST_GRANT: &[FlagOverride] = &[
    FlagOverride {
        arg_id: "harness",
        long: "harness",
        run: RunKind::Output,
    },
    FlagOverride {
        arg_id: "empty_dir",
        long: "empty-dir",
        run: RunKind::Output,
    },
];

const OVERRIDE_WORKTREE_NEW: &[FlagOverride] = &[
    FlagOverride {
        arg_id: "from_pr",
        long: "from-pr",
        run: TERM_RETURN,
    },
    FlagOverride {
        arg_id: "allow_external",
        long: "allow-external",
        run: RunKind::Output,
    },
];

const ADMITTED: &[AdmittedEntry] = &[
    admitted(&["accounts", "add"], RunKind::Act, &[], false),
    admitted(&["accounts", "history"], RunKind::Output, &[], false),
    admitted(&["accounts", "list"], RunKind::Output, &[], false),
    admitted(
        &["accounts", "redeem"],
        TERM_RETURN,
        OVERRIDE_ACCOUNTS_REDEEM,
        true,
    ),
    admitted(&["accounts", "remove"], RunKind::Act, &[], true),
    admitted(&["accounts", "show"], RunKind::Output, &[], false),
    admitted(&["accounts", "use"], RunKind::Act, &[], false),
    admitted(&["agents", "attribution"], RunKind::Output, &[], false),
    admitted(&["agents", "check"], RunKind::Output, &[], false),
    admitted(&["agents", "compact"], RunKind::Act, &[], true),
    admitted(&["agents", "explain"], RunKind::Output, &[], false),
    admitted(&["agents", "focus"], RunKind::Act, &[], false),
    admitted(&["agents", "fork"], RunKind::Act, &[], false),
    admitted(&["agents", "hibernate"], RunKind::Act, &[], false),
    admitted(&["agents", "history"], RunKind::Output, &[], false),
    admitted(&["agents", "launch"], RunKind::OpenNew, &[], false),
    admitted(&["agents", "list"], RunKind::Output, &[], false),
    admitted(
        &["agents", "logs"],
        RunKind::Output,
        OVERRIDE_FOLLOW_STREAM,
        false,
    ),
    admitted(&["agents", "mark"], RunKind::Act, &[], false),
    admitted(&["agents", "profiles"], RunKind::Output, &[], false),
    admitted(&["agents", "refresh"], RunKind::Output, &[], false),
    admitted(&["agents", "register"], RunKind::Output, &[], false),
    admitted(&["agents", "restart"], RunKind::Act, &[], true),
    admitted(&["agents", "resume"], RunKind::Act, &[], false),
    admitted(&["agents", "show"], RunKind::Output, &[], false),
    admitted(&["agents", "stop"], RunKind::Act, &[], true),
    admitted(&["agents", "top"], TERM_RETURN, OVERRIDE_AGENTS_TOP, false),
    admitted(&["agents", "tune"], RunKind::Output, &[], false),
    admitted(&["agents", "validate"], RunKind::Output, &[], false),
    admitted(&["agents", "wait"], RunKind::Stream, &[], false),
    admitted(&["asks", "list"], RunKind::Output, &[], false),
    admitted(&["asks", "show"], RunKind::Output, &[], false),
    admitted(&["budget"], RunKind::Output, &[], false),
    admitted(&["config", "get"], RunKind::Output, &[], false),
    admitted(&["config", "init"], RunKind::Act, &[], false),
    admitted(&["config", "path"], RunKind::Output, &[], false),
    admitted(&["config", "set"], RunKind::Act, &[], false),
    admitted(&["config", "unset"], RunKind::Act, &[], false),
    admitted(&["coverage"], RunKind::Output, &[], false),
    admitted(&["doctor"], RunKind::Output, &[], false),
    admitted(&["events", "emit"], RunKind::Output, &[], false),
    admitted(&["events", "follow"], RunKind::Stream, &[], false),
    admitted(&["events", "list"], RunKind::Output, &[], false),
    admitted(&["gc"], RunKind::Output, &[], true),
    admitted(&["hooks", "install"], RunKind::Output, &[], false),
    admitted(&["hooks", "uninstall"], RunKind::Act, &[], true),
    admitted(&["keys"], RunKind::OpenKeys, &[], false),
    admitted(&["list"], RunKind::Output, &[], false),
    admitted(&["list-pets"], RunKind::Output, &[], false),
    admitted(&["list-themes"], RunKind::Output, &[], false),
    admitted(&["loop", "add"], RunKind::Act, &[], false),
    admitted(&["loop", "disable"], RunKind::Act, &[], false),
    admitted(&["loop", "enable"], RunKind::Act, &[], false),
    admitted(&["loop", "explain"], RunKind::Output, &[], false),
    admitted(&["loop", "fire"], RunKind::Output, &[], false),
    admitted(&["loop", "list"], RunKind::Output, &[], false),
    admitted(&["loop", "logs"], RunKind::Output, &[], false),
    admitted(&["loop", "pause"], RunKind::Act, &[], false),
    admitted(&["loop", "remove"], RunKind::Act, &[], true),
    admitted(&["loop", "rename"], RunKind::Act, &[], false),
    admitted(&["loop", "show"], RunKind::Output, &[], false),
    admitted(&["loop", "stop"], RunKind::Act, &[], true),
    admitted(&["loop", "timer", "install"], RunKind::Act, &[], false),
    admitted(&["loop", "timer", "remove"], RunKind::Act, &[], true),
    admitted(&["loop", "timer", "status"], RunKind::Output, &[], false),
    admitted(&["loop", "watch"], TERM_RETURN, &[], false),
    admitted(&["lsp", "callees"], RunKind::Output, &[], false),
    admitted(&["lsp", "callers"], RunKind::Output, &[], false),
    admitted(&["lsp", "check"], RunKind::Output, &[], false),
    admitted(&["lsp", "def"], RunKind::Output, &[], false),
    admitted(&["lsp", "find"], RunKind::Output, &[], false),
    admitted(&["lsp", "hover"], RunKind::Output, &[], false),
    admitted(&["lsp", "impl"], RunKind::Output, &[], false),
    admitted(&["lsp", "list"], RunKind::Output, &[], false),
    admitted(&["lsp", "refs"], RunKind::Output, &[], false),
    admitted(&["lsp", "shim"], RunKind::Act, &[], false),
    admitted(&["lsp", "show"], RunKind::Output, &[], false),
    admitted(&["lsp", "status"], RunKind::Output, &[], false),
    admitted(&["lsp", "stop"], RunKind::Act, &[], true),
    admitted(&["lsp", "symbols"], RunKind::Output, &[], false),
    admitted(&["mcp", "tools"], RunKind::Output, &[], false),
    admitted(&["message", "cancel"], RunKind::Act, &[], true),
    admitted(&["message", "clear"], RunKind::Act, &[], true),
    admitted(&["message", "edit"], RunKind::Act, &[], false),
    admitted(&["message", "interrupt"], RunKind::Act, &[], true),
    admitted(&["message", "list"], RunKind::Output, &[], false),
    admitted(&["message", "requeue"], RunKind::Act, &[], false),
    admitted(&["message", "show"], RunKind::Output, &[], false),
    admitted(&["notes", "add"], TERM_RETURN, OVERRIDE_NOTES_ADD, false),
    admitted(&["notes", "list"], RunKind::Output, &[], false),
    admitted(
        &["packs", "customize"],
        TERM_RETURN,
        OVERRIDE_PACKS_CUSTOMIZE,
        false,
    ),
    admitted(&["packs", "diff"], RunKind::Output, &[], false),
    admitted(&["packs", "exclude"], RunKind::Act, &[], false),
    admitted(&["packs", "include"], RunKind::Act, &[], false),
    admitted(
        &["packs", "install"],
        TERM_RETURN,
        OVERRIDE_YES_OUTPUT,
        false,
    ),
    admitted(&["packs", "list"], RunKind::Output, &[], false),
    admitted(&["packs", "remove"], RunKind::Act, &[], true),
    admitted(&["packs", "reset"], RunKind::Act, &[], true),
    admitted(&["packs", "show"], RunKind::Output, &[], false),
    admitted(
        &["packs", "update"],
        TERM_RETURN,
        OVERRIDE_YES_OUTPUT,
        false,
    ),
    admitted(&["pane", "bandwidth"], RunKind::Output, &[], false),
    admitted(&["pane", "capture"], RunKind::Output, &[], false),
    admitted(&["pane", "detach"], RunKind::Act, &[], false),
    admitted(&["pane", "focus"], RunKind::Act, &[], false),
    admitted(&["pane", "list"], RunKind::Output, &[], false),
    admitted(&["pane", "split"], RunKind::Act, &[], false),
    admitted(&["pane", "zoom"], RunKind::Act, &[], false),
    admitted(&["paths"], RunKind::Output, &[], false),
    admitted(&["ping"], RunKind::Output, &[], false),
    admitted(&["reload"], RunKind::Output, &[], false),
    admitted(&["remote", "add"], TERM_RETURN, &[], false).without_mux(),
    admitted(&["remote", "list"], RunKind::Output, &[], false),
    admitted(&["remote", "ports"], RunKind::Output, &[], false),
    admitted(&["remote", "rename"], RunKind::Act, &[], false),
    admitted(&["remote", "rm"], RunKind::Act, &[], true),
    admitted(&["remote", "setup"], TERM_RETURN, &[], false),
    admitted(&["remote", "update"], RunKind::Act, &[], false).without_mux(),
    admitted(&["reset"], TERM_RETURN, &[], true),
    admitted(&["sessions"], TERM_CLOSE_ON_SUCCESS, &[], false),
    admitted(&["setup"], TERM_RETURN, OVERRIDE_SETUP, true).without_mux(),
    admitted(&["shell", "list"], RunKind::Output, &[], false),
    admitted(&["sidebar", "close"], RunKind::Act, &[], true),
    admitted(&["sidebar", "filter"], RunKind::Act, &[], false),
    admitted(&["sidebar", "frame"], RunKind::Output, &[], false),
    admitted(&["sidebar", "last"], RunKind::Act, &[], false),
    admitted(&["sidebar", "reopen"], RunKind::Act, &[], false),
    admitted(&["sidebar", "repair"], RunKind::Output, &[], false),
    admitted(&["sidebar", "slot"], RunKind::Act, &[], false),
    admitted(&["sidebar", "snapshot"], RunKind::Output, &[], false),
    admitted(&["sidebar", "walk"], RunKind::Act, &[], false),
    admitted(&["stats"], RunKind::Output, OVERRIDE_STATS, false),
    admitted(&["subagents", "list"], RunKind::Output, &[], false),
    admitted(&["subagents", "profiles"], RunKind::Output, &[], false),
    admitted(&["tab", "daemons"], RunKind::Act, &[], false),
    admitted(&["tab", "dashboard"], RunKind::Act, &[], false),
    admitted(&["tab", "terminal"], RunKind::Act, &[], false),
    admitted(&["teams", "flip"], RunKind::Output, &[], false),
    admitted(&["teams", "focus"], RunKind::Act, &[], false),
    admitted(&["teams", "launch"], RunKind::OpenNew, &[], false),
    admitted(&["teams", "list"], RunKind::Output, &[], false),
    admitted(&["teams", "profiles"], RunKind::Output, &[], false),
    admitted(
        &["teams", "record"],
        RunKind::Output,
        OVERRIDE_TEAMS_RECORD,
        false,
    ),
    admitted(&["teams", "restart"], RunKind::Act, &[], true),
    admitted(&["teams", "resume"], RunKind::Act, &[], false),
    admitted(&["teams", "show"], RunKind::Output, &[], false),
    admitted(&["teams", "stop"], RunKind::Act, &[], true),
    admitted(&["teams", "wait"], RunKind::Stream, &[], false),
    admitted(
        &["transcript"],
        RunKind::Output,
        OVERRIDE_FOLLOW_STREAM,
        false,
    ),
    admitted(
        &["trust", "grant"],
        TERM_RETURN,
        OVERRIDE_TRUST_GRANT,
        false,
    ),
    admitted(&["trust", "revoke"], RunKind::Act, &[], true),
    admitted(&["trust", "status"], RunKind::Output, &[], false),
    admitted(&["uninstall"], TERM_RETURN, &[], true),
    admitted(&["update"], RunKind::Output, &[], true),
    admitted(&["watch", "list"], RunKind::Output, &[], false),
    admitted(&["web", "open"], RunKind::Output, &[], false),
    admitted(&["web", "restart"], RunKind::Act, &[], false),
    admitted(&["web", "share"], RunKind::Output, &[], false),
    admitted(&["web", "start"], RunKind::Act, &[], false),
    admitted(&["web", "status"], RunKind::Output, &[], false),
    admitted(&["web", "stop"], RunKind::Act, &[], true),
    admitted(&["web", "token", "create"], RunKind::Output, &[], false),
    admitted(&["web", "token", "list"], RunKind::Output, &[], false),
    admitted(&["web", "token", "revoke"], RunKind::Act, &[], true),
    admitted(&["web", "token", "revoke-all"], RunKind::Act, &[], true),
    admitted(&["web", "token", "show"], RunKind::Output, &[], false),
    admitted(&["web", "unshare"], RunKind::Act, &[], true),
    admitted(&["web", "url"], RunKind::Output, &[], false),
    admitted(&["workflow", "cancel"], RunKind::Act, &[], true),
    admitted(&["workflow", "catalog"], RunKind::Output, &[], false),
    admitted(&["workflow", "list"], RunKind::Output, &[], false),
    admitted(&["workflow", "resume"], RunKind::Act, &[], false),
    admitted(&["workflow", "run"], RunKind::Act, &[], false),
    admitted(&["workflow", "show"], RunKind::Output, &[], false),
    admitted(&["workflow", "try"], RunKind::Output, &[], false),
    admitted(&["workflow", "types"], RunKind::Output, &[], false),
    admitted(&["workflow", "validate"], RunKind::Output, &[], false),
    admitted(&["workflow", "wait"], RunKind::Stream, &[], false),
    admitted(&["workspace", "migrate"], RunKind::Act, &[], true),
    admitted(&["workspace", "resolve"], RunKind::Output, &[], false),
    admitted(&["workspace", "rotate-events"], RunKind::Act, &[], true),
    admitted(&["worktree", "list"], RunKind::Output, &[], false),
    admitted(
        &["worktree", "merge"],
        TERM_RETURN,
        OVERRIDE_YES_OUTPUT,
        true,
    ),
    admitted(
        &["worktree", "new"],
        RunKind::Output,
        OVERRIDE_WORKTREE_NEW,
        false,
    ),
    admitted(&["worktree", "path"], RunKind::Output, &[], false),
    admitted(&["worktree", "remove"], RunKind::Output, &[], true),
    admitted(&["worktree", "status"], RunKind::Output, &[], false),
    admitted(&["worktree", "sweep"], RunKind::Output, &[], true),
];

const EXCLUDED: &[ExcludedCommand] = &[
    ExcludedCommand {
        path: &["palette"],
        reason: "this is the palette",
    },
    ExcludedCommand {
        path: &["sidebar", "serve"],
        reason: "runs inside its own sidebar pane",
    },
    ExcludedCommand {
        path: &["mcp", "serve"],
        reason: "speaks a protocol on stdio to another program",
    },
    ExcludedCommand {
        path: &["lsp", "attach"],
        reason: "speaks a protocol on stdio to another program",
    },
    ExcludedCommand {
        path: &["start"],
        reason: "enters a room; closing the popup would take the session with it",
    },
    ExcludedCommand {
        path: &["attach"],
        reason: "enters a room; closing the popup would take the session with it",
    },
    ExcludedCommand {
        path: &["remote", "connect"],
        reason: "enters a room; closing the popup would take the session with it",
    },
    ExcludedCommand {
        path: &["worktree", "cd"],
        reason: "opens a shell that would die with the popup",
    },
    ExcludedCommand {
        path: &["agents", "molt"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["submit"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["subagents", "launch"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["subagents", "fanout"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["subagents", "wait"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["subagents", "stop"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["shell", "cancel"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["watch", "cancel"],
        reason: "agent-only: needs an agent caller",
    },
    ExcludedCommand {
        path: &["asks", "raise"],
        reason: "an agent's own ask; only agents ask",
    },
    ExcludedCommand {
        path: &["asks", "withdraw"],
        reason: "an agent's own ask; only agents ask",
    },
    ExcludedCommand {
        path: &["answer"],
        reason: "sends text into an agent; answer in the agent's own pane",
    },
    ExcludedCommand {
        path: &["pane", "send"],
        reason: "sends text into an agent; answer in the agent's own pane",
    },
    ExcludedCommand {
        path: &["message", "steer"],
        reason: "--force can paste a queued message into an agent prompt waiting for input, which is typing into an agent",
    },
];

pub(crate) fn classify(path: &[&str]) -> Option<LeafClass> {
    if let Some(entry) = ADMITTED.iter().find(|entry| entry.path == path) {
        return Some(LeafClass::Admitted {
            run: entry.run,
            flag_overrides: entry.flag_overrides,
            danger: entry.danger,
        });
    }
    EXCLUDED
        .iter()
        .find(|entry| entry.path == path)
        .map(|entry| LeafClass::NotHere(entry.reason))
}

pub(crate) fn forwards_room_mux(args: &[String]) -> bool {
    let mut best: Option<&AdmittedEntry> = None;
    for entry in ADMITTED {
        if args.len() >= entry.path.len()
            && entry
                .path
                .iter()
                .zip(args.iter())
                .all(|(segment, arg)| *segment == arg.as_str())
            && best.is_none_or(|prev| entry.path.len() > prev.path.len())
        {
            best = Some(entry);
        }
    }
    best.is_none_or(|entry| entry.forward_mux)
}

pub(crate) fn excluded() -> &'static [ExcludedCommand] {
    EXCLUDED
}

pub(crate) fn match_known_path(args: &[String]) -> Option<&'static [&'static str]> {
    let mut best: Option<&'static [&'static str]> = None;
    for path in ADMITTED
        .iter()
        .map(|entry| entry.path)
        .chain(EXCLUDED.iter().map(|entry| entry.path))
    {
        if args.len() >= path.len()
            && path
                .iter()
                .zip(args.iter())
                .all(|(segment, arg)| *segment == arg.as_str())
            && best.is_none_or(|prev| path.len() > prev.len())
        {
            best = Some(path);
        }
    }
    best
}

pub(super) fn variants_for(path: &[&str]) -> (Vec<Variant>, bool) {
    match path {
        ["sidebar", "walk"] => (
            vec![
                Variant::Fixed {
                    args: vec!["next".to_owned()],
                    about: Some("Next card".to_owned()),
                },
                Variant::Fixed {
                    args: vec!["prev".to_owned()],
                    about: Some("Previous card".to_owned()),
                },
                Variant::Fixed {
                    args: vec!["next".to_owned(), "--worktree".to_owned()],
                    about: Some("Next worktree".to_owned()),
                },
                Variant::Fixed {
                    args: vec!["prev".to_owned(), "--worktree".to_owned()],
                    about: Some("Previous worktree".to_owned()),
                },
            ],
            true,
        ),
        ["sidebar", "slot"] | ["tab", "terminal"] => (
            vec![Variant::Numbered {
                placeholder: "N".to_owned(),
                range: 1..=9,
            }],
            true,
        ),
        ["sidebar", "filter"] => (
            vec![Variant::Fixed {
                args: vec!["needs-you".to_owned(), "--toggle".to_owned()],
                about: Some("Toggle needs-you filter".to_owned()),
            }],
            false,
        ),
        ["sidebar", "close"] => (
            vec![Variant::Fixed {
                args: vec!["--tab".to_owned()],
                about: Some("Close tab".to_owned()),
            }],
            false,
        ),
        _ => (Vec::new(), false),
    }
}

#[cfg(test)]
pub(super) fn admitted_paths() -> impl Iterator<Item = &'static [&'static str]> {
    ADMITTED.iter().map(|entry| entry.path)
}
