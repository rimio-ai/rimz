use std::collections::{BTreeMap, BTreeSet};

use clap::Command;

use super::classify::{
    ExclusionClass, LeafClass, RunKind, TerminalAfter, admitted_paths, classify, excluded,
    exclusion_for_argv, exclusion_for_argv_via_clap, forwards_room_mux,
};
use super::{CatalogEntry, Domain, Variant, catalog, raw_cli_command};
use crate::cli::complete::CompleterId;
use crate::cli::help;

fn collect_visible_leaves(cmd: &Command, prefix: &[String], out: &mut BTreeSet<Vec<String>>) {
    let real_children: Vec<&Command> = cmd
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .collect();
    if real_children.is_empty() {
        if !prefix.is_empty() {
            out.insert(prefix.to_vec());
        }
        return;
    }
    for sub in real_children {
        if sub.is_hide_set() {
            continue;
        }
        let mut next = prefix.to_vec();
        next.push(sub.get_name().to_owned());
        collect_visible_leaves(sub, &next, out);
    }
}

fn visible_leaves() -> BTreeSet<Vec<String>> {
    let mut leaves = BTreeSet::new();
    collect_visible_leaves(raw_cli_command(), &[], &mut leaves);
    leaves
}

fn path_refs(path: &[String]) -> Vec<&str> {
    path.iter().map(String::as_str).collect()
}

fn entry<'a>(path: &[&str]) -> &'a CatalogEntry {
    catalog()
        .lookup(path)
        .unwrap_or_else(|| panic!("missing catalog entry for `{}`", path.join(" ")))
}

#[test]
fn every_visible_leaf_is_classified_or_excluded_with_no_stale_or_duplicate_entries() {
    let leaves = visible_leaves();
    assert_eq!(leaves.len(), 209, "unexpected visible leaf count");

    let mut admitted_set = BTreeSet::new();
    for path in admitted_paths() {
        let owned: Vec<String> = path.iter().map(|s| (*s).to_owned()).collect();
        assert!(
            admitted_set.insert(owned.clone()),
            "duplicate admitted path: {}",
            owned.join(" ")
        );
    }

    let mut excluded_set = BTreeSet::new();
    for item in excluded() {
        let reason = item.class.reason();
        assert!(
            !reason.trim().is_empty(),
            "empty exclusion reason for {}",
            item.path.join(" ")
        );
        let owned: Vec<String> = item.path.iter().map(|s| (*s).to_owned()).collect();
        assert!(
            excluded_set.insert(owned.clone()),
            "duplicate excluded path: {}",
            owned.join(" ")
        );
        assert_eq!(
            classify(item.path),
            Some(LeafClass::NotHere(reason)),
            "classify mismatch for excluded {}",
            owned.join(" ")
        );
    }

    let overlap: Vec<String> = admitted_set
        .intersection(&excluded_set)
        .map(|path| path.join(" "))
        .collect();
    assert!(
        overlap.is_empty(),
        "paths in both admitted and excluded: {overlap:#?}"
    );

    let missing: Vec<String> = leaves
        .iter()
        .filter(|path| !admitted_set.contains(*path) && !excluded_set.contains(*path))
        .map(|path| path.join(" "))
        .collect();
    let stale_admitted: Vec<String> = admitted_set
        .difference(&leaves)
        .map(|path| path.join(" "))
        .collect();
    let stale_excluded: Vec<String> = excluded_set
        .difference(&leaves)
        .map(|path| path.join(" "))
        .collect();

    assert!(
        missing.is_empty() && stale_admitted.is_empty() && stale_excluded.is_empty(),
        "classification drift:\nmissing: {missing:#?}\nstale admitted: {stale_admitted:#?}\nstale excluded: {stale_excluded:#?}"
    );

    let cat = catalog();
    assert_eq!(cat.entries().len(), admitted_set.len());
    assert_eq!(cat.entries().len(), 185);
    assert_eq!(cat.excluded().len(), 24);
    for verb in ["steer", "edit", "interrupt", "requeue"] {
        assert!(
            cat.lookup(&["message", verb]).is_none(),
            "message {verb} must be excluded from the palette catalog"
        );
        assert!(
            cat.lookup(&["msg", verb]).is_none(),
            "msg {verb} alias must be excluded from the palette catalog"
        );
        let item = cat
            .excluded()
            .iter()
            .find(|item| item.path == ["message", verb])
            .unwrap_or_else(|| panic!("message {verb} must appear in excluded list"));
        assert_eq!(item.class, ExclusionClass::TypesIntoAgent);
        assert!(
            item.class.reason().contains("types into an agent"),
            "message {verb} exclusion reason must name the effect: {}",
            item.class.reason()
        );
    }
    for verb in ["list", "show", "cancel", "clear"] {
        assert!(
            cat.lookup(&["message", verb]).is_some(),
            "message {verb} must stay admitted in the palette catalog"
        );
    }

    for path in &leaves {
        let refs = path_refs(path);
        match classify(&refs) {
            Some(LeafClass::Admitted { .. }) => {
                assert!(
                    cat.lookup(&refs).is_some(),
                    "admitted leaf missing from catalog: {}",
                    path.join(" ")
                );
            }
            Some(LeafClass::NotHere(_)) => {
                assert!(
                    cat.lookup(&refs).is_none(),
                    "excluded leaf leaked into catalog: {}",
                    path.join(" ")
                );
            }
            None => panic!("unclassified visible leaf: {}", path.join(" ")),
        }
    }
}

#[test]
fn hidden_leaves_hidden_ancestors_help_subtrees_hidden_args_and_root_globals_are_excluded() {
    let cat = catalog();

    for hidden_path in [
        &["agents", "exec"][..],
        &["sidebar", "focus"][..],
        &["codex", "app-server", "serve"][..],
        &["remote", "link-stats", "ingest"][..],
        &["hooks", "apply"][..],
        &["help"][..],
        &["agents", "help"][..],
        &["agents", "help", "list"][..],
    ] {
        assert!(
            cat.lookup(hidden_path).is_none(),
            "hidden or help path leaked into catalog: {}",
            hidden_path.join(" ")
        );
    }

    for entry in cat.entries() {
        assert!(
            !entry.path.iter().any(|segment| segment == "help"),
            "help subtree leaked into catalog: {}",
            entry.path.join(" ")
        );
        for arg in &entry.args {
            assert_ne!(arg.id, "help");
            if arg.id == "version" {
                assert_eq!(
                    entry.path,
                    ["update"],
                    "synthetic version arg leaked on `{}`",
                    entry.path.join(" ")
                );
            }
            assert!(
                !matches!(arg.id.as_str(), "zellij" | "tmux" | "color"),
                "root global `{}` leaked on `{}`",
                arg.id,
                entry.path.join(" ")
            );
            if arg.id == "root" {
                assert!(
                    matches!(
                        entry
                            .path
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .as_slice(),
                        ["loop", "add"] | ["loop", "explain"]
                    ),
                    "root global leaked on `{}`",
                    entry.path.join(" ")
                );
            }
            if arg.id == "mux" {
                assert!(
                    matches!(
                        entry
                            .path
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .as_slice(),
                        ["sidebar", "frame"]
                            | ["sidebar", "snapshot"]
                            | ["remote", "add"]
                            | ["remote", "update"]
                    ),
                    "mux global leaked on `{}`",
                    entry.path.join(" ")
                );
            }
        }
    }

    assert!(
        entry(&["trust", "status"])
            .args
            .iter()
            .any(|arg| arg.id == "json"),
        "subcommand-global --json must be kept on trust status"
    );
    assert!(
        entry(&["trust", "grant"])
            .args
            .iter()
            .any(|arg| arg.id == "json"),
        "subcommand-global --json must be kept on trust grant"
    );
    assert!(
        entry(&["trust", "revoke"])
            .args
            .iter()
            .any(|arg| arg.id == "json"),
        "subcommand-global --json must be kept on trust revoke"
    );
    assert!(
        entry(&["loop", "explain"])
            .args
            .iter()
            .any(|arg| arg.id == "root"),
        "local --root must be kept on loop explain"
    );
    assert!(
        entry(&["sidebar", "frame"])
            .args
            .iter()
            .any(|arg| arg.id == "mux"),
        "local --mux must be kept on sidebar frame"
    );
    assert!(
        !entry(&["trust", "grant"])
            .args
            .iter()
            .any(|arg| arg.id == "agents"),
        "hidden --agents arg leaked on trust grant"
    );
    assert!(
        !entry(&["agents", "mark"])
            .args
            .iter()
            .any(|arg| arg.id == "pane_process_start"),
        "hidden --pane-process-start leaked"
    );
}

#[test]
fn visible_aliases_resolve_and_hidden_aliases_do_not() {
    let cat = catalog();

    for (alias, canonical) in [
        (&["ls"][..], &["list"][..]),
        (&["msg", "list"][..], &["message", "list"][..]),
        (&["msg", "cancel"][..], &["message", "cancel"][..]),
        (&["remote", "ls"][..], &["remote", "list"][..]),
        (&["worktree", "ls"][..], &["worktree", "list"][..]),
        (&["worktree", "rm"][..], &["worktree", "remove"][..]),
    ] {
        let resolved = cat
            .lookup(alias)
            .unwrap_or_else(|| panic!("visible alias `{}` failed to resolve", alias.join(" ")));
        let canonical_vec: Vec<String> = canonical.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(resolved.path, canonical_vec);
        let alias_vec: Vec<String> = alias.iter().map(|s| (*s).to_owned()).collect();
        assert!(
            resolved.aliases.contains(&alias_vec),
            "entry `{}` missing visible alias `{}`",
            canonical.join(" "),
            alias.join(" ")
        );
    }

    for hidden_alias in [
        &["agents", "ls"][..],
        &["subagents", "ls"][..],
        &["teams", "ls"][..],
        &["shell", "ls"][..],
        &["watch", "ls"][..],
    ] {
        assert!(
            cat.lookup(hidden_alias).is_none(),
            "hidden alias `{}` leaked into catalog lookup",
            hidden_alias.join(" ")
        );
    }

    let mut seen_paths: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for entry in cat.entries() {
        assert!(
            seen_paths
                .insert(entry.path.clone(), entry.path.clone())
                .is_none(),
            "duplicate canonical path {}",
            entry.path.join(" ")
        );
        for alias in &entry.aliases {
            assert!(
                seen_paths
                    .insert(alias.clone(), entry.path.clone())
                    .is_none(),
                "alias collision on {}",
                alias.join(" ")
            );
        }
    }
}

#[test]
fn catalog_headings_and_order_match_help_groups() {
    let cat = catalog();
    let mut prev_order: Option<(help::Heading, usize)> = None;
    for entry in cat.entries() {
        let top = entry.path[0].as_str();
        let expected_heading = help::heading_of(top)
            .unwrap_or_else(|| panic!("top-level `{top}` missing from help headings"));
        assert_eq!(entry.heading, expected_heading, "{}", entry.path.join(" "));
        let order = help::top_level_order(top).expect("top-level command is grouped");
        if let Some(prev) = prev_order {
            assert!(
                order >= prev,
                "catalog order regressed at `{}`: {:?} < {:?}",
                entry.path.join(" "),
                order,
                prev
            );
        }
        prev_order = Some(order);
    }
}

#[test]
fn flag_overrides_reference_real_visible_args_and_change_effective_run() {
    for entry in catalog().entries() {
        for rule in &entry.flag_overrides {
            let arg = entry
                .args
                .iter()
                .find(|arg| arg.id == rule.arg_id)
                .unwrap_or_else(|| {
                    panic!(
                        "flag override `{}` missing on `{}`",
                        rule.arg_id,
                        entry.path.join(" ")
                    )
                });
            assert_eq!(
                arg.long.as_deref(),
                Some(rule.long),
                "flag override long mismatch for `{}` on `{}`",
                rule.arg_id,
                entry.path.join(" ")
            );
        }
    }

    assert_eq!(entry(&["stats"]).effective_run(&[]), RunKind::Output);
    assert_eq!(
        entry(&["stats"]).effective_run(&["refresh"]),
        RunKind::Terminal {
            after: TerminalAfter::Return
        }
    );
    assert_eq!(
        entry(&["agents", "logs"]).effective_run(&["follow"]),
        RunKind::Stream
    );
    assert_eq!(
        entry(&["transcript"]).effective_run(&["follow"]),
        RunKind::Stream
    );
    assert_eq!(
        entry(&["worktree", "new"]).effective_run(&["from_pr"]),
        RunKind::Terminal {
            after: TerminalAfter::Return
        }
    );
    assert_eq!(
        entry(&["worktree", "new"]).effective_run(&["from_pr", "allow_external"]),
        RunKind::Output
    );
    assert_eq!(
        entry(&["trust", "grant"]).effective_run(&[]),
        RunKind::Terminal {
            after: TerminalAfter::Return
        }
    );
    assert_eq!(
        entry(&["trust", "grant"]).effective_run(&["harness"]),
        RunKind::Output
    );
    assert_eq!(
        entry(&["trust", "grant"]).effective_run(&["empty_dir"]),
        RunKind::Output
    );
    assert_eq!(
        entry(&["sessions"]).run,
        RunKind::Terminal {
            after: TerminalAfter::CloseOnSuccess
        }
    );
    assert_eq!(entry(&["agents", "launch"]).run, RunKind::OpenNew);
    assert_eq!(entry(&["teams", "launch"]).run, RunKind::OpenNew);
    assert_eq!(entry(&["keys"]).run, RunKind::OpenKeys);
    assert_eq!(
        entry(&["events", "emit"]).effective_run(&[]),
        RunKind::Output
    );
    assert_eq!(
        entry(&["teams", "flip"]).effective_run(&[]),
        RunKind::Output
    );
    assert_eq!(
        entry(&["teams", "record"]).effective_run(&[]),
        RunKind::Output
    );
    assert_eq!(
        entry(&["teams", "record"]).effective_run(&["stdin"]),
        RunKind::Terminal {
            after: TerminalAfter::Return
        }
    );
}

fn has_hidden_subcommand_prefix(cmd: &Command, argv: &[&str]) -> bool {
    let mut current = cmd;
    for token in argv {
        let Some(sub) = current
            .get_subcommands()
            .find(|sub| sub.get_name() == *token)
        else {
            break;
        };
        if sub.is_hide_set() {
            return true;
        }
        current = sub;
    }
    false
}

fn catalog_entry_covers_rest(entry: &CatalogEntry, rest: &[&str]) -> bool {
    if rest.is_empty() {
        return !entry.omit_bare;
    }
    entry.variants.iter().any(|variant| match variant {
        Variant::Fixed { args, .. } => args.iter().map(String::as_str).eq(rest.iter().copied()),
        Variant::Numbered { range, .. } => {
            rest.len() == 1
                && rest[0]
                    .parse::<u8>()
                    .ok()
                    .is_some_and(|n| range.contains(&n))
        }
    })
}

#[test]
fn variants_cover_key_bound_command_families() {
    use rimz::config::keys::KeyPaletteMode;
    use rimz::config::keys::registry::{ActionRuns, actions};

    const HIDDEN_KEYBIND_EXCLUSIONS: &[&[&str]] = &[
        &["sidebar", "focus", "--toggle"],
        &["sidebar", "split", "down"],
        &["sidebar", "split", "right"],
    ];

    let cat = catalog();
    let raw = raw_cli_command();
    let mut seen_hidden: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut checked_argvs = 0usize;

    let mut verify_argv = |action_id: &str, argv: &[&str]| {
        checked_argvs += 1;
        let owned: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        if HIDDEN_KEYBIND_EXCLUSIONS.contains(&argv) {
            assert!(
                has_hidden_subcommand_prefix(raw, argv),
                "named hidden keybind exclusion `{}` ({action_id}) is not hidden in clap",
                argv.join(" ")
            );
            let matched = (1..=argv.len())
                .rev()
                .find_map(|len| cat.lookup(&argv[..len]));
            assert!(
                matched.is_none(),
                "named hidden keybind exclusion `{}` ({action_id}) appeared in catalog",
                argv.join(" ")
            );
            seen_hidden.insert(owned);
            return;
        }
        if exclusion_for_argv(&owned).is_some() {
            return;
        }
        let Some((entry, rest)) = (1..=argv.len())
            .rev()
            .find_map(|len| cat.lookup(&argv[..len]).map(|entry| (entry, &argv[len..])))
        else {
            panic!(
                "key-bound action `{action_id}` runs `{}` with no catalog entry or named exclusion",
                argv.join(" ")
            );
        };
        assert!(
            catalog_entry_covers_rest(entry, rest),
            "key-bound action `{action_id}` runs `{}` which is not covered by catalog entry `{}` (omit_bare={}, variants={:?})",
            argv.join(" "),
            entry.path.join(" "),
            entry.omit_bare,
            entry.variants
        );
    };

    for action in actions() {
        match &action.runs {
            ActionRuns::Rimz(argv) => verify_argv(action.id, argv),
            ActionRuns::Mux {
                on_sidebar: Some(argv),
            } => verify_argv(action.id, argv),
            ActionRuns::KeysHelp => {
                assert_eq!(entry(&["keys"]).run, RunKind::OpenKeys);
                let cmd = KeyPaletteMode::Keys.command();
                assert_eq!(
                    exclusion_for_argv(&cmd.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()),
                    Some(ExclusionClass::ThisPalette)
                );
            }
            ActionRuns::PaletteTab(mode) => {
                let cmd = mode.command();
                assert_eq!(
                    exclusion_for_argv(&cmd.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()),
                    Some(ExclusionClass::ThisPalette)
                );
            }
            ActionRuns::Custom(argv) => {
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                verify_argv(action.id, &refs);
            }
            ActionRuns::Mode(_) | ActionRuns::Mux { on_sidebar: None } => {}
        }
    }

    assert!(checked_argvs > 0, "expected key-bound rimz actions");
    assert_eq!(
        seen_hidden.len(),
        HIDDEN_KEYBIND_EXCLUSIONS.len(),
        "stale hidden keybind exclusions: expected {HIDDEN_KEYBIND_EXCLUSIONS:?}, saw {seen_hidden:?}"
    );

    assert!(entry(&["sidebar", "walk"]).omit_bare);
    assert!(entry(&["sidebar", "slot"]).omit_bare);
    assert!(entry(&["tab", "terminal"]).omit_bare);
    assert!(!entry(&["sidebar", "filter"]).omit_bare);
    let close = entry(&["sidebar", "close"]);
    assert!(!close.omit_bare);
    assert_eq!(
        close.variants,
        vec![Variant::Fixed {
            args: vec!["--tab".to_owned()],
            about: Some("Close tab".to_owned()),
        }]
    );
}

#[test]
fn required_args_cover_single_member_groups_and_hidden_alternatives() {
    let launch_spec = entry(&["agents", "launch"])
        .args
        .iter()
        .find(|arg| arg.id == "spec")
        .expect("agents launch spec");
    assert!(launch_spec.required, "agents launch spec must be required");
    let launch_model = entry(&["agents", "launch"])
        .args
        .iter()
        .find(|arg| arg.id == "model")
        .expect("agents launch --model");
    assert!(!launch_model.required);

    let hibernate_ref = entry(&["agents", "hibernate"])
        .args
        .iter()
        .find(|arg| arg.id == "reference")
        .expect("agents hibernate reference");
    assert!(
        hibernate_ref.required,
        "agents hibernate reference must be required"
    );
    let hibernate_unload = entry(&["agents", "hibernate"])
        .args
        .iter()
        .find(|arg| arg.id == "unload")
        .expect("agents hibernate --unload");
    assert!(!hibernate_unload.required);

    let accounts_use = entry(&["accounts", "use"]);
    for optional_id in ["kind", "name", "reset"] {
        let arg = accounts_use
            .args
            .iter()
            .find(|arg| arg.id == optional_id)
            .expect(optional_id);
        assert!(
            !arg.required,
            "accounts use `{optional_id}` has visible alternative --reset"
        );
    }

    let root = raw_cli_command();
    let mut multi_member_groups: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut conditional_only: Vec<String> = Vec::new();
    let mut alternatives: Vec<(String, String, &str, bool)> = Vec::new();
    for item in catalog().entries() {
        let mut cmd = root;
        for segment in &item.path {
            cmd = cmd
                .get_subcommands()
                .find(|sub| sub.get_name() == segment)
                .expect("catalog leaf exists");
        }
        let visible_ids: std::collections::HashSet<&str> =
            item.args.iter().map(|arg| arg.id.as_str()).collect();
        for group in cmd.get_groups().filter(|group| group.is_required_set()) {
            let members: Vec<String> = group
                .get_args()
                .map(|id| id.as_str())
                .filter(|id| visible_ids.contains(id))
                .map(str::to_owned)
                .collect();
            if members.len() > 1 {
                multi_member_groups.push((
                    item.path.join(" "),
                    group.get_id().to_string(),
                    members,
                ));
            }
        }
        for arg in &item.args {
            let Some(flag) = arg.required_unless else {
                continue;
            };
            let mut argv = vec![cmd.get_name().to_owned(), flag.to_owned()];
            if item
                .args
                .iter()
                .any(|alt| alt.long.as_deref() == flag.strip_prefix("--") && alt.takes_value)
            {
                argv.push("x".to_owned());
            }
            alternatives.push((
                item.path.join(" "),
                arg.id.clone(),
                flag,
                cmd.clone().try_get_matches_from(&argv).is_ok(),
            ));
        }
        if !item.args.iter().any(|arg| arg.required)
            && matches!(
                cmd.clone().try_get_matches_from([cmd.get_name()]),
                Err(err) if err.kind() == clap::error::ErrorKind::MissingRequiredArgument
            )
        {
            conditional_only.push(item.path.join(" "));
        }
    }
    conditional_only.sort();
    assert!(
        multi_member_groups.is_empty(),
        "unexpected multi-member required ArgGroups on admitted leaves: {multi_member_groups:?}"
    );
    assert_eq!(
        conditional_only,
        [
            "accounts use",
            "agents register",
            "agents wait",
            "loop disable",
            "loop enable",
        ],
        "admitted leaf rejects bare invocation without any single required arg; check hidden alternatives or update PR-C conditional list"
    );
    alternatives.sort();
    let mut alternative_leaves: Vec<String> =
        alternatives.iter().map(|(path, ..)| path.clone()).collect();
    alternative_leaves.dedup();
    assert_eq!(
        (alternative_leaves, alternatives),
        (
            conditional_only,
            vec![
                (
                    "accounts use".to_owned(),
                    "kind".to_owned(),
                    "--reset",
                    true
                ),
                (
                    "accounts use".to_owned(),
                    "name".to_owned(),
                    "--reset",
                    true
                ),
                (
                    "agents register".to_owned(),
                    "kind".to_owned(),
                    "--check",
                    true
                ),
                (
                    "agents wait".to_owned(),
                    "references".to_owned(),
                    "--filter",
                    true
                ),
                ("loop disable".to_owned(), "names".to_owned(), "--all", true),
                ("loop enable".to_owned(), "names".to_owned(), "--all", true),
            ]
        ),
        "every conditionally required arg names the flag that lifts it, and clap accepts the leaf with that flag alone"
    );
}

#[test]
fn arg_domains_completers_negation_pairs_and_ordering() {
    let stats_window = entry(&["stats"])
        .args
        .iter()
        .find(|arg| arg.id == "window")
        .expect("stats --window");
    assert_eq!(stats_window.domain, Domain::PossibleValues);
    assert_eq!(stats_window.default.as_deref(), Some("today"));
    assert_eq!(
        stats_window.possible_values,
        vec!["today", "week", "month", "year"]
    );

    let logs_ref = entry(&["agents", "logs"])
        .args
        .iter()
        .find(|arg| arg.id == "reference")
        .expect("agents logs reference");
    assert_eq!(logs_ref.positional_index, Some(0));
    assert_eq!(logs_ref.domain, Domain::AgentRef);
    assert_eq!(logs_ref.completer, Some(CompleterId::AgentRefs));

    let wt_remove = entry(&["worktree", "remove"]);
    let wt_name = wt_remove
        .args
        .iter()
        .find(|arg| arg.id == "name")
        .expect("worktree remove name");
    assert_eq!(wt_name.domain, Domain::Worktree);
    assert_eq!(wt_name.completer, Some(CompleterId::Worktrees));

    let launch = entry(&["agents", "launch"]);
    let fast = launch
        .args
        .iter()
        .find(|arg| arg.id == "fast")
        .expect("agents launch --fast");
    let no_fast = launch
        .args
        .iter()
        .find(|arg| arg.id == "no_fast")
        .expect("agents launch --no-fast");
    assert_eq!(fast.domain, Domain::NegatableFlag);
    assert_eq!(fast.negation_pair.as_deref(), Some("no_fast"));
    assert_eq!(no_fast.domain, Domain::NegatableFlag);
    assert_eq!(no_fast.negation_pair.as_deref(), Some("fast"));

    let passthrough = launch
        .args
        .iter()
        .find(|arg| arg.id == "passthrough")
        .expect("agents launch trailing passthrough");
    assert_eq!(passthrough.domain, Domain::Passthrough);

    for entry in catalog().entries() {
        let mut saw_option = false;
        let mut last_pos = None;
        for arg in &entry.args {
            if let Some(pos) = arg.positional_index {
                assert!(
                    !saw_option,
                    "positional `{}` follows option on `{}`",
                    arg.id,
                    entry.path.join(" ")
                );
                if let Some(prev) = last_pos {
                    assert!(
                        pos > prev,
                        "positionals out of order on `{}`",
                        entry.path.join(" ")
                    );
                }
                last_pos = Some(pos);
            } else {
                saw_option = true;
            }
        }
    }
}

#[test]
fn forward_mux_excludes_only_saved_pin_and_setup_commands() {
    let cat = catalog();
    let opted_out: Vec<&'static [&'static str]> = admitted_paths()
        .filter(|path| {
            let owned: Vec<String> = path.iter().map(|segment| (*segment).to_owned()).collect();
            !forwards_room_mux(&owned)
        })
        .inspect(|path| {
            let entry = cat.lookup(path).unwrap_or_else(|| {
                panic!("admitted command `{}` missing from catalog", path.join(" "))
            });
            assert!(
                entry.aliases.is_empty(),
                "non-forwarding command `{}` gained aliases that forwards_room_mux must match",
                path.join(" ")
            );
        })
        .collect();
    assert_eq!(
        opted_out,
        vec![
            &["remote", "add"][..],
            &["remote", "update"][..],
            &["setup"][..],
        ]
    );

    assert!(!forwards_room_mux(&[
        "remote".to_owned(),
        "add".to_owned(),
        "box1".to_owned(),
        "me@host:sess".to_owned(),
    ]));
    assert!(!forwards_room_mux(&[
        "remote".to_owned(),
        "update".to_owned(),
        "box1".to_owned(),
        "me@host:other".to_owned(),
    ]));
    assert!(!forwards_room_mux(&[
        "setup".to_owned(),
        "--config-only".to_owned(),
    ]));
    assert!(forwards_room_mux(&["pane".to_owned(), "focus".to_owned()]));
    assert!(forwards_room_mux(&[
        "sidebar".to_owned(),
        "snapshot".to_owned(),
    ]));
}

#[test]
fn exclusion_for_argv_resolves_aliases_root_flags_parent_send_and_misses() {
    let owned = |parts: &[&str]| -> Vec<String> { parts.iter().map(|s| (*s).to_owned()).collect() };

    for argv in [
        &["pane", "send", "@alpha", "hi"][..],
        &["pane", "send"][..],
        &["pane", "send", "--mux"][..],
        &["--no-resume", "pane", "send", "@a", "hi"][..],
        &["answer", "@alpha", "yes"][..],
        &["message", "steer", "msg_1"][..],
        &["message", "edit", "msg_1", "--text", "hi"][..],
        &["message", "interrupt", "msg_1"][..],
        &["message", "requeue", "msg_1"][..],
        &["msg", "steer", "msg_1"][..],
        &["msg", "edit", "msg_1", "--text", "hi"][..],
        &["msg", "interrupt", "msg_1"][..],
        &["msg", "requeue", "msg_1"][..],
        &["--color", "never", "pane", "send", "@alpha", "hi"][..],
        &["pane", "--color", "never", "send", "@alpha", "hi"][..],
        &["--color=always", "--tmux", "msg", "interrupt", "msg_1"][..],
        &[
            "--mux",
            "zellij",
            "--root",
            "/tmp",
            "message",
            "@coder",
            "ready for review",
        ][..],
        &["message", "@coder", "ready for review"][..],
        &["msg", "@coder", "hi"][..],
        &["message", "--steer", "@coder", "hi"][..],
        &["message", "--interrupt", "@coder", "stop"][..],
        &["message", "--filter", "role=coder", "hi"][..],
        &["message", "--filter", "role=coder", "--", "list"][..],
        &["message", "--stdin", "@coder"][..],
        &["message", "--file", "note.md", "@coder"][..],
        &["message", "-", "hi"][..],
        &["message", "--", "@coder", "hi"][..],
        &["message", "bogus"][..],
    ] {
        let args = owned(argv);
        assert_eq!(
            exclusion_for_argv(&args),
            Some(ExclusionClass::TypesIntoAgent),
            "expected TypesIntoAgent exclusion for {argv:?}"
        );
        assert_eq!(
            exclusion_for_argv_via_clap(&args),
            Some(ExclusionClass::TypesIntoAgent),
            "expected clap TypesIntoAgent exclusion for {argv:?}"
        );
    }

    assert_eq!(
        exclusion_for_argv(&owned(&["start"])),
        Some(ExclusionClass::EntersRoom)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["--tmux", "attach"])),
        Some(ExclusionClass::EntersRoom)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["remote", "connect", "box1"])),
        Some(ExclusionClass::EntersRoom)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["worktree", "cd", "feat"])),
        Some(ExclusionClass::OpensShell)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["mcp", "serve"])),
        Some(ExclusionClass::StdioProtocol)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["lsp", "attach"])),
        Some(ExclusionClass::StdioProtocol)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["agents", "molt", "@a"])),
        Some(ExclusionClass::AgentOnly)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["subagents", "launch", "scout"])),
        Some(ExclusionClass::AgentOnly)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["subagents", "launch", "scout", "--prompt", "-h"])),
        Some(ExclusionClass::AgentOnly)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["asks", "raise", "q"])),
        Some(ExclusionClass::OnlyAgentsAsk)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["palette", "--mode", "keys"])),
        Some(ExclusionClass::ThisPalette)
    );
    assert_eq!(
        exclusion_for_argv(&owned(&["sidebar", "serve"])),
        Some(ExclusionClass::SidebarPane)
    );

    for admitted_or_miss in [
        &[][..],
        &["worktree", "list"][..],
        &["stats", "--color"][..],
        &["--color", "never", "worktree", "ls"][..],
        &["message", "list"][..],
        &["msg", "list"][..],
        &["msg", "status", "msg_1"][..],
        &["msg", "remove", "msg_1"][..],
        &["message", "clear"][..],
        &["message"][..],
        &["message", "--root"][..],
        &["--color", "never", "message"][..],
        &["message", "--color", "never"][..],
        &["sidebar", "focus", "--toggle"][..],
        &["not-a-command", "arg"][..],
        &["bogus", "pane", "send"][..],
        &["pane", "send", "--help"][..],
    ] {
        let args = owned(admitted_or_miss);
        assert_eq!(
            exclusion_for_argv(&args),
            None,
            "expected no exclusion for {admitted_or_miss:?}"
        );
        assert_eq!(
            exclusion_for_argv_via_clap(&args),
            None,
            "expected no clap exclusion for {admitted_or_miss:?}"
        );
    }

    for path in admitted_paths() {
        let args = owned(path);
        assert_eq!(
            exclusion_for_argv(&args),
            exclusion_for_argv_via_clap(&args),
            "fast path and clap path must agree for admitted {path:?}"
        );
    }
    for item in excluded() {
        let args = owned(item.path);
        assert_eq!(
            exclusion_for_argv(&args),
            exclusion_for_argv_via_clap(&args),
            "fast path and clap path must agree for excluded {:?}",
            item.path
        );
    }
}
