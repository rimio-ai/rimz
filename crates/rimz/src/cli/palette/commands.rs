use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::OnceLock;

use jiff::Timestamp;
use rimz::command_history::{self, CommandHistoryErr, CommandUse};
use rimz::config::AnimationRole;
use rimz::config::keys::registry::{self, ActionRuns, KeyBinding};
use rimz::config::keys::{KeyChord, KeyMode, RoomKeymap};
use rimz::config::quick::QuickSetting;

use super::actions::{
    ActionTarget, CardActionInvoke, TargetAction, TargetActionKind, TeamSeatLoadState,
    target_actions,
};
use super::command_form::{is_session_name_arg, missing_required_via_clap, parse_command_line};
use super::launch::ContinuePlan;
use super::model::{
    Action, Effect, Entry, MatchField, MatchHighlight, RowStatusHead, command_line,
};
use super::score::{FieldKind, MatchClass, description_excerpt, match_field};
use crate::cli::catalog::{CatalogEntry, RunKind, TerminalAfter, Variant, catalog};
use crate::cli::help::Heading;

pub(super) const MAX_RECENT_COMMANDS: usize = 5;

struct RootGlobalFlag {
    name: String,
    flag: String,
    eq_prefix: String,
    takes_value: bool,
}

fn root_global_flags() -> &'static [RootGlobalFlag] {
    static FLAGS: OnceLock<Vec<RootGlobalFlag>> = OnceLock::new();
    FLAGS.get_or_init(|| {
        <crate::cli::GlobalFlags as clap::Args>::augment_args(clap::Command::new("rimz"))
            .get_arguments()
            .filter(|arg| arg.is_global_set())
            .filter_map(|arg| {
                let name = arg.get_long()?;
                Some(RootGlobalFlag {
                    name: name.to_owned(),
                    flag: format!("--{name}"),
                    eq_prefix: format!("--{name}="),
                    takes_value: arg.get_action().takes_values(),
                })
            })
            .collect()
    })
}

fn entry_declares_long_arg(entry: Option<&CatalogEntry>, name: &str) -> bool {
    entry.is_some_and(|e| e.args.iter().any(|arg| arg.long.as_deref() == Some(name)))
}

pub(super) fn subcmd_declares_local_arg(args: &[String], name: &str) -> bool {
    let mut cmd = crate::cli::catalog::raw_cli_command();
    let mut matched = false;
    for token in args {
        if token == "--" {
            break;
        }
        if token.starts_with('-') {
            continue;
        }
        let Some(sub) = cmd.get_subcommands().find(|sub| {
            sub.get_name() == token || sub.get_all_aliases().any(|alias| alias == token)
        }) else {
            break;
        };
        cmd = sub;
        matched = true;
    }
    matched
        && cmd
            .get_arguments()
            .any(|arg| !arg.is_global_set() && arg.get_long() == Some(name))
}

fn leading_subcmd_start(args: &[String], globals: &[RootGlobalFlag]) -> usize {
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        if arg == "--session-name" {
            index += 2;
            continue;
        }
        if arg.starts_with("--session-name=") {
            index += 1;
            continue;
        }
        if let Some(global) = globals
            .iter()
            .find(|g| arg == &g.flag || (g.takes_value && arg.starts_with(&g.eq_prefix)))
        {
            index += if global.takes_value && arg == &global.flag {
                2
            } else {
                1
            };
            continue;
        }
        break;
    }
    index.min(args.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CommandGroup {
    Target,
    Recent,
    Settings,
    Catalog(Heading),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CommandChord {
    pub(super) primary: Option<String>,
    pub(super) all: Vec<String>,
}

#[derive(Clone)]
struct KeymapIndex {
    by_argv: HashMap<Vec<String>, Vec<KeyBinding>>,
    keys_help: Vec<KeyBinding>,
}

impl KeymapIndex {
    fn build(keymap: &RoomKeymap) -> Self {
        let mut by_argv: HashMap<Vec<String>, Vec<KeyBinding>> = HashMap::new();
        let mut keys_help = Vec::new();
        for (action_id, bindings) in registry::bindings_by_action(keymap) {
            if action_id == "keys.help" {
                keys_help.extend(bindings.iter().cloned());
            }
            for binding in bindings {
                let target = match &binding.runs {
                    ActionRuns::Rimz(cmd) => {
                        let owned: Vec<String> = cmd.iter().map(|s| (*s).to_owned()).collect();
                        strip_room_flags_owned(&owned)
                    }
                    ActionRuns::Custom(args) => args.clone(),
                    _ => continue,
                };
                if !target.is_empty() {
                    by_argv.entry(target).or_default().push(binding);
                }
            }
        }
        Self { by_argv, keys_help }
    }
}

impl CommandChord {
    fn for_argv_indexed(index: &KeymapIndex, argv: &[String], run: RunKind) -> Self {
        let target = strip_room_flags_owned(argv);
        let mut bindings = index.by_argv.get(&target).cloned().unwrap_or_default();
        if run == RunKind::OpenKeys {
            for binding in &index.keys_help {
                let dup = bindings.iter().any(|existing| {
                    existing.mode == binding.mode
                        && existing.chord == binding.chord
                        && existing.chord_path == binding.chord_path
                });
                if !dup {
                    bindings.push(binding.clone());
                }
            }
        }
        Self::from_bindings(&bindings)
    }

    fn for_numbered_family_indexed(
        index: &KeymapIndex,
        path: &[String],
        range: RangeInclusive<u8>,
    ) -> Self {
        let mut by_mode: BTreeMap<KeyMode, Vec<Vec<KeyChord>>> = BTreeMap::new();
        let mut argv = path.to_vec();
        for n in range {
            argv.push(n.to_string());
            if let Some(bindings) = index.by_argv.get(&argv) {
                for binding in bindings {
                    let chord_path = if binding.mode == KeyMode::Normal {
                        vec![binding.chord]
                    } else if let Some(path) = &binding.chord_path {
                        path.clone()
                    } else {
                        continue;
                    };
                    let entry = by_mode.entry(binding.mode).or_default();
                    if !entry.contains(&chord_path) {
                        entry.push(chord_path);
                    }
                }
            }
            argv.pop();
        }

        let mut normal = Vec::new();
        let mut other = Vec::new();
        for mode in registry::MODE_ORDER {
            let Some(paths) = by_mode.get(&mode) else {
                continue;
            };
            let refs: Vec<&[KeyChord]> = paths.iter().map(Vec::as_slice).collect();
            let labels = if let Some(family) = registry::display_chord_family(&refs) {
                vec![family]
            } else {
                paths
                    .iter()
                    .map(|p| registry::display_chord_path(p))
                    .collect()
            };
            let bucket = if mode == KeyMode::Normal {
                &mut normal
            } else {
                &mut other
            };
            for label in labels {
                if !label.is_empty() && !bucket.contains(&label) {
                    bucket.push(label);
                }
            }
        }
        let mut all = normal;
        for label in other {
            if !all.contains(&label) {
                all.push(label);
            }
        }
        let primary = all.first().cloned();
        Self { primary, all }
    }

    fn from_bindings(bindings: &[KeyBinding]) -> Self {
        let mut normal = Vec::new();
        let mut other = Vec::new();
        for mode in registry::MODE_ORDER {
            for binding in bindings.iter().filter(|b| b.mode == mode) {
                let label = if binding.mode == KeyMode::Normal {
                    registry::display_chord_path(&[binding.chord])
                } else if let Some(path) = binding.chord_path.as_deref() {
                    registry::display_chord_path(path)
                } else {
                    continue;
                };
                if label.is_empty() {
                    continue;
                }
                let bucket = if binding.mode == KeyMode::Normal {
                    &mut normal
                } else {
                    &mut other
                };
                if !bucket.contains(&label) {
                    bucket.push(label);
                }
            }
        }
        let mut all = normal;
        for label in other {
            if !all.contains(&label) {
                all.push(label);
            }
        }
        let primary = all.first().cloned();
        Self { primary, all }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CommandRowKind {
    Target {
        action_kind: TargetActionKind,
        target_handle: String,
        details_body: String,
        details_warn: Option<&'static str>,
        resumable: bool,
    },
    Recent {
        history_argv: Vec<String>,
    },
    Setting(&'static QuickSetting),
    Reload,
    Catalog {
        numbered_placeholder: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CommandRowData {
    pub(super) group: CommandGroup,
    pub(super) kind: CommandRowKind,
    pub(super) entry: Option<&'static CatalogEntry>,
    pub(super) path_display: String,
    pub(super) about: String,
    pub(super) about_prefix: Option<String>,
    pub(super) base_args: Vec<String>,
    pub(super) missing_required: Option<String>,
    pub(super) chord: CommandChord,
    pub(super) run: RunKind,
    pub(super) danger: bool,
    pub(super) history_use: Option<CommandUse>,
    pub(super) catalog_order: usize,
    pub(super) help_match_indices: Vec<usize>,
    pub(super) command_line_mode: bool,
}

impl CommandRowData {
    pub(super) fn is_recent(&self) -> bool {
        matches!(self.kind, CommandRowKind::Recent { .. })
    }

    pub(super) fn recent_history_argv(&self) -> Option<&[String]> {
        match &self.kind {
            CommandRowKind::Recent { history_argv } => Some(history_argv.as_slice()),
            _ => None,
        }
    }

    pub(super) fn shows_ellipsis(&self) -> bool {
        self.missing_required.is_some()
            && !matches!(
                self.kind,
                CommandRowKind::Catalog {
                    numbered_placeholder: Some(_)
                }
            )
    }

    pub(super) fn has_visible_args(&self) -> bool {
        self.entry
            .is_some_and(|entry| entry.args.iter().any(|arg| !is_session_name_arg(arg)))
    }

    pub(super) fn framed_help(&self, max_w: usize) -> (String, Vec<usize>) {
        if self.help_match_indices.is_empty() {
            return (self.about.clone(), Vec::new());
        }
        description_excerpt(&self.about, &self.help_match_indices, max_w)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CommandExec {
    Act(Vec<String>),
    Output(Vec<String>),
    Stream(Vec<String>),
    Terminal {
        args: Vec<String>,
        after: TerminalAfter,
    },
    OpenNew {
        seed_query: String,
        prefer_team: bool,
    },
    OpenKeys {
        args: Vec<String>,
    },
}

impl CommandExec {
    pub(super) fn from_run_kind(run: RunKind, args: Vec<String>) -> Self {
        match run {
            RunKind::Act => Self::Act(args),
            RunKind::Output => Self::Output(args),
            RunKind::Stream => Self::Stream(args),
            RunKind::Terminal { after } => Self::Terminal { args, after },
            RunKind::OpenNew => Self::OpenNew {
                seed_query: seed_new_query_for_args(&args),
                prefer_team: is_teams_launch_args(&args),
            },
            RunKind::OpenKeys => Self::OpenKeys { args },
        }
    }

    pub(super) fn records_history(&self) -> bool {
        matches!(
            self,
            Self::Act(_) | Self::Output(_) | Self::Stream(_) | Self::Terminal { .. }
        )
    }

    pub(super) fn argv(&self) -> Option<&[String]> {
        match self {
            Self::Act(args)
            | Self::Output(args)
            | Self::Stream(args)
            | Self::Terminal { args, .. }
            | Self::OpenKeys { args } => Some(args.as_slice()),
            Self::OpenNew { .. } => None,
        }
    }

    pub(super) fn legacy_effect(&self) -> Option<Effect> {
        match self {
            Self::Act(_) => Some(Effect::Act),
            Self::Output(_) | Self::Stream(_) | Self::Terminal { .. } | Self::OpenKeys { .. } => {
                Some(Effect::Show)
            }
            Self::OpenNew { .. } => None,
        }
    }
}

pub(super) fn is_teams_launch_args(args: &[String]) -> bool {
    matches!(
        args,
        [first, second, ..] if first == "teams" && second == "launch"
    )
}

pub(super) fn seed_new_query_for_args(args: &[String]) -> String {
    let rest = match args {
        [first, second, tail @ ..]
            if (*first == "agents" || *first == "teams") && *second == "launch" =>
        {
            tail
        }
        other => other,
    };
    if rest.is_empty() {
        "+".to_owned()
    } else {
        let cmd = command_line(rest);
        let stripped = cmd.strip_prefix("rimz ").unwrap_or(&cmd);
        format!("+ {stripped}")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum CommandHistoryState {
    #[default]
    Unloaded,
    Loaded {
        uses: Vec<CommandUse>,
        in_memory_only: bool,
    },
    Unreadable {
        path: PathBuf,
        noticed: bool,
    },
}

impl CommandHistoryState {
    pub(super) fn load_from_disk(now: Timestamp) -> Self {
        match command_history::view(now) {
            Ok(uses) => Self::Loaded {
                uses,
                in_memory_only: false,
            },
            Err(err) => Self::Unreadable {
                path: err.path().to_path_buf(),
                noticed: false,
            },
        }
    }

    pub(super) fn uses(&self) -> &[CommandUse] {
        match self {
            Self::Loaded { uses, .. } => uses.as_slice(),
            Self::Unloaded | Self::Unreadable { .. } => &[],
        }
    }

    pub(super) fn unreadable_notice(&self) -> Option<String> {
        match self {
            Self::Unreadable {
                path,
                noticed: false,
            } => Some(format!("command history unreadable: {}", path.display())),
            _ => None,
        }
    }

    pub(super) fn mark_unreadable_noticed(&mut self) {
        if let Self::Unreadable { noticed, .. } = self {
            *noticed = true;
        }
    }

    pub(super) fn forget(&mut self, argv: &[String]) -> Result<bool, CommandHistoryErr> {
        match self {
            Self::Loaded {
                uses,
                in_memory_only,
            } => {
                let removed = if *in_memory_only {
                    let before = uses.len();
                    uses.retain(|item| item.argv != argv);
                    uses.len() != before
                } else {
                    let changed = command_history::forget(argv)?;
                    uses.retain(|item| item.argv != argv);
                    changed
                };
                Ok(removed)
            }
            Self::Unloaded | Self::Unreadable { .. } => Ok(false),
        }
    }
}

#[derive(Clone)]
pub(super) struct CatalogRowTemplate {
    pub(super) id: String,
    pub(super) group: CommandGroup,
    pub(super) entry: &'static CatalogEntry,
    pub(super) path_display: String,
    pub(super) about: String,
    pub(super) base_args: Vec<String>,
    pub(super) missing_required: Option<String>,
    pub(super) numbered_placeholder: Option<String>,
    pub(super) chord: CommandChord,
    pub(super) run: RunKind,
    pub(super) danger: bool,
    pub(super) catalog_order: usize,
}

struct CatalogRowBase {
    id: String,
    group: CommandGroup,
    entry: &'static CatalogEntry,
    path_display: String,
    about: String,
    base_args: Vec<String>,
    missing_required: Option<String>,
    numbered: Option<(String, RangeInclusive<u8>)>,
    run: RunKind,
    danger: bool,
    catalog_order: usize,
}

fn catalog_row_bases() -> &'static [CatalogRowBase] {
    static BASES: OnceLock<Vec<CatalogRowBase>> = OnceLock::new();
    BASES.get_or_init(|| {
        let mut rows = Vec::new();
        let mut order = 0usize;
        for entry in catalog().entries() {
            if !entry.omit_bare {
                let path_display = entry.path.join(" ");
                let base_args = entry.path.clone();
                let missing_required = first_missing_required_bare(entry);
                rows.push(CatalogRowBase {
                    id: format!("cat:{path_display}"),
                    group: CommandGroup::Catalog(entry.heading),
                    entry,
                    path_display,
                    about: entry.about.clone(),
                    base_args,
                    missing_required,
                    numbered: None,
                    run: entry.run,
                    danger: entry.danger,
                    catalog_order: order,
                });
                order += 1;
            }
            for variant in &entry.variants {
                match variant {
                    Variant::Fixed { args, about } => {
                        let mut base_args = entry.path.clone();
                        base_args.extend(args.iter().cloned());
                        let path_display = base_args.join(" ");
                        let run = effective_run_for_args(entry, &base_args);
                        let missing_required = first_missing_required_for_args(entry, &base_args);
                        rows.push(CatalogRowBase {
                            id: format!("cat:{path_display}"),
                            group: CommandGroup::Catalog(entry.heading),
                            entry,
                            path_display,
                            about: about.clone().unwrap_or_else(|| entry.about.clone()),
                            base_args,
                            missing_required,
                            numbered: None,
                            run,
                            danger: entry.danger,
                            catalog_order: order,
                        });
                        order += 1;
                    }
                    Variant::Numbered { placeholder, range } => {
                        let path_display = format!("{} {placeholder}", entry.path.join(" "));
                        let missing_required = first_missing_required_bare(entry);
                        rows.push(CatalogRowBase {
                            id: format!("cat:{path_display}"),
                            group: CommandGroup::Catalog(entry.heading),
                            entry,
                            path_display,
                            about: entry.about.clone(),
                            base_args: entry.path.clone(),
                            missing_required,
                            numbered: Some((placeholder.clone(), range.clone())),
                            run: entry.run,
                            danger: entry.danger,
                            catalog_order: order,
                        });
                        order += 1;
                    }
                }
            }
        }
        rows
    })
}

#[derive(Clone)]
pub(super) struct CommandCatalogCache {
    index: KeymapIndex,
    pub(super) rows: Vec<CatalogRowTemplate>,
}

impl CommandCatalogCache {
    pub(super) fn build(keymap: RoomKeymap) -> Self {
        let index = KeymapIndex::build(&keymap);
        let bases = catalog_row_bases();
        let mut rows = Vec::with_capacity(bases.len());
        for base in bases {
            let (numbered_placeholder, chord) = match &base.numbered {
                Some((placeholder, range)) => (
                    Some(placeholder.clone()),
                    CommandChord::for_numbered_family_indexed(
                        &index,
                        &base.entry.path,
                        range.clone(),
                    ),
                ),
                None => (
                    None,
                    CommandChord::for_argv_indexed(&index, &base.base_args, base.run),
                ),
            };
            rows.push(CatalogRowTemplate {
                id: base.id.clone(),
                group: base.group,
                entry: base.entry,
                path_display: base.path_display.clone(),
                about: base.about.clone(),
                base_args: base.base_args.clone(),
                missing_required: base.missing_required.clone(),
                numbered_placeholder,
                chord,
                run: base.run,
                danger: base.danger,
                catalog_order: base.catalog_order,
            });
        }
        Self { index, rows }
    }
}

pub(super) fn entry_declares_session_name(entry: &CatalogEntry) -> bool {
    entry.args.iter().any(is_session_name_arg)
}

pub(super) fn strip_session_name_owned(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut iter = args.iter();
    let mut after_dd = false;
    while let Some(arg) = iter.next() {
        if after_dd {
            out.push(arg.clone());
            continue;
        }
        if arg == "--" {
            after_dd = true;
            out.push(arg.clone());
            continue;
        }
        if arg == "--session-name" {
            let _ = iter.next();
            continue;
        }
        if arg.starts_with("--session-name=") {
            continue;
        }
        out.push(arg.clone());
    }
    out
}

pub(super) fn command_args_with_session(
    entry: Option<&CatalogEntry>,
    base_args: &[String],
    session: &str,
) -> Vec<String> {
    if let Some(entry) = entry
        && entry_declares_session_name(entry)
        && !session.is_empty()
    {
        let mut args = strip_session_name_owned(base_args);
        if let Some(dd_pos) = args.iter().position(|arg| arg == "--") {
            args.insert(dd_pos, session.to_owned());
            args.insert(dd_pos, "--session-name".to_owned());
        } else {
            args.push("--session-name".to_owned());
            args.push(session.to_owned());
        }
        args
    } else {
        base_args.to_vec()
    }
}

pub(super) fn first_pinned_room_flag(
    entry: Option<&CatalogEntry>,
    args: &[String],
) -> Option<String> {
    let globals = root_global_flags();
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "--session-name" || arg.starts_with("--session-name=") {
            return Some("--session-name".to_owned());
        }
        if let Some(global) = globals.iter().find(|g| {
            !entry_declares_long_arg(entry, &g.name)
                && (arg == &g.flag || (g.takes_value && arg.starts_with(&g.eq_prefix)))
        }) {
            return Some(global.flag.clone());
        }
    }
    None
}

fn has_non_session_flag_before_dd(args: &[String]) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == "--session-name" {
            let _ = iter.next();
            continue;
        }
        if arg.starts_with("--session-name=") {
            continue;
        }
        if arg.starts_with('-') {
            return true;
        }
    }
    false
}

pub(super) fn strip_room_flags_for_entry(
    entry: Option<&CatalogEntry>,
    args: &[String],
) -> Vec<String> {
    if !has_non_session_flag_before_dd(args) {
        return strip_session_name_owned(args);
    }
    let globals = root_global_flags();
    let subcmd_start = leading_subcmd_start(args, globals);
    let mut out = Vec::with_capacity(args.len());
    let mut index = 0;
    let mut after_dd = false;
    while let Some(arg) = args.get(index) {
        if after_dd {
            out.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            after_dd = true;
            out.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--session-name" {
            index += 2;
            continue;
        }
        if arg.starts_with("--session-name=") {
            index += 1;
            continue;
        }
        if let Some(global) = globals
            .iter()
            .find(|g| arg == &g.flag || (g.takes_value && arg.starts_with(&g.eq_prefix)))
        {
            let is_local = index >= subcmd_start
                && if entry.is_some() {
                    entry_declares_long_arg(entry, &global.name)
                } else {
                    subcmd_declares_local_arg(&args[subcmd_start..], &global.name)
                };
            if !is_local {
                index += if global.takes_value && arg == &global.flag {
                    2
                } else {
                    1
                };
                continue;
            }
        }
        out.push(arg.clone());
        index += 1;
    }
    out
}

pub(super) fn strip_room_flags_owned(args: &[String]) -> Vec<String> {
    strip_room_flags_for_entry(None, args)
}

pub(super) fn record_palette_command(
    args: &[String],
    target: Option<&str>,
    now: Timestamp,
) -> Result<(), CommandHistoryErr> {
    let stripped = strip_room_flags_owned(args);
    if stripped.is_empty() {
        return Ok(());
    }
    command_history::record(&stripped, target, now)
}

pub(super) fn first_missing_required_bare(entry: &'static CatalogEntry) -> Option<String> {
    if entry.run == RunKind::OpenNew {
        return None;
    }
    missing_required_via_clap(entry, &entry.path).map(|(_, label)| label)
}

fn first_missing_required_for_args(
    entry: &'static CatalogEntry,
    args: &[String],
) -> Option<String> {
    if effective_run_for_args(entry, args) == RunKind::OpenNew {
        return None;
    }
    missing_required_via_clap(entry, args).map(|(_, label)| label)
}

pub(super) fn effective_run_for_args(entry: &CatalogEntry, args: &[String]) -> RunKind {
    if entry.flag_overrides.is_empty() {
        return entry.run;
    }
    let tail = &args[entry.path.len().min(args.len())..];
    let mut set_ids: Vec<&str> = Vec::new();
    let mut idx = 0usize;
    while idx < tail.len() {
        let tok = tail[idx].as_str();
        if tok == "--" {
            break;
        }
        if let Some(long_part) = tok.strip_prefix("--") {
            let (name, has_eq) = match long_part.split_once('=') {
                Some((n, _)) => (n, true),
                None => (long_part, false),
            };
            if let Some(arg) = entry.args.iter().find(|a| a.long.as_deref() == Some(name)) {
                set_ids.push(arg.id.as_str());
                if arg.takes_value && !has_eq {
                    idx += 2;
                    continue;
                }
            }
        } else if tok.starts_with('-') && tok.len() > 1 {
            let mut chars = tok[1..].chars();
            while let Some(ch) = chars.next() {
                if let Some(arg) = entry.args.iter().find(|a| a.short == Some(ch)) {
                    set_ids.push(arg.id.as_str());
                    if arg.takes_value {
                        if chars.as_str().is_empty() {
                            idx += 1;
                        }
                        break;
                    }
                }
            }
        }
        idx += 1;
    }
    entry.effective_run(&set_ids)
}

pub(super) fn destructive_verb(entry: Option<&CatalogEntry>, label: &str) -> String {
    if let Some(entry) = entry
        && let Some(last) = entry.path.last()
    {
        return match last.as_str() {
            "rm" => "remove".to_owned(),
            "revoke-all" => "revoke".to_owned(),
            other => other.to_owned(),
        };
    }
    label.split_whitespace().last().unwrap_or("run").to_owned()
}

pub(super) fn run_kind_details_then(run: RunKind) -> &'static str {
    match run {
        RunKind::Act => "closes the palette when it succeeds; a failure stays open and shows why",
        RunKind::Output => "shows its output here; esc returns to this list",
        RunKind::Stream => "streams its output here until it ends or you press esc",
        RunKind::Terminal {
            after: TerminalAfter::CloseOnSuccess,
        } => "runs in this terminal; closes the palette when you pick a room",
        RunKind::Terminal {
            after: TerminalAfter::Return,
        } => "runs in this terminal; a key brings you back",
        RunKind::OpenNew => "opens New with this launch",
        RunKind::OpenKeys => "opens the Keys tab; rimz keys prints the same list in a terminal",
    }
}

pub(super) fn run_kind_strip_then(run: RunKind) -> &'static str {
    match run {
        RunKind::Act => "closes the palette when it succeeds",
        RunKind::Output => "shows its output here",
        RunKind::Stream => "streams its output here",
        RunKind::Terminal {
            after: TerminalAfter::CloseOnSuccess,
        } => "runs in this terminal; closes when you pick a room",
        RunKind::Terminal {
            after: TerminalAfter::Return,
        } => "runs in this terminal; a key brings you back",
        RunKind::OpenNew => "opens New with this launch",
        RunKind::OpenKeys => "opens the Keys tab",
    }
}

pub(super) fn for_fit_order(
    target: &ActionTarget,
    actions: Vec<TargetAction>,
) -> Vec<TargetAction> {
    let mut filtered: Vec<TargetAction> = actions
        .into_iter()
        .filter(|item| {
            item.kind != TargetActionKind::NewAgentHere
                && item.for_label.is_some()
                && !matches!(
                    item.invoke,
                    CardActionInvoke::SeedNew(_) | CardActionInvoke::Muted(_)
                )
        })
        .collect();

    let has_reopen = filtered
        .iter()
        .any(|item| item.kind == TargetActionKind::Reopen);

    let priority = |kind: TargetActionKind| -> usize {
        match target {
            ActionTarget::Closed { .. } => {
                let order: &[TargetActionKind] = if has_reopen {
                    &[
                        TargetActionKind::Reopen,
                        TargetActionKind::Continue,
                        TargetActionKind::Show,
                        TargetActionKind::Logs,
                    ]
                } else {
                    &[
                        TargetActionKind::Show,
                        TargetActionKind::Continue,
                        TargetActionKind::Logs,
                    ]
                };
                order.iter().position(|&k| k == kind).unwrap_or(order.len())
            }
            ActionTarget::RowlessGroup(_) => {
                if kind == TargetActionKind::Continue {
                    0
                } else {
                    1
                }
            }
            ActionTarget::LiveCard(card) if !card.agent => match kind {
                TargetActionKind::GoToPane => 0,
                TargetActionKind::PaneCapture => 1,
                _ => 2,
            },
            ActionTarget::LiveCard(card) => {
                let role = match card.status_head {
                    RowStatusHead::Agent(role) => role,
                    RowStatusHead::Process { role, .. } => role,
                };
                let high_context = card.context_percent.is_some_and(|pct| pct >= 60);
                let order: &[TargetActionKind] = match role {
                    AnimationRole::Waiting => &[
                        TargetActionKind::GoToPane,
                        TargetActionKind::Continue,
                        TargetActionKind::Show,
                        TargetActionKind::Logs,
                        TargetActionKind::PaneCapture,
                        TargetActionKind::Compact,
                        TargetActionKind::Restart,
                        TargetActionKind::Stop,
                    ],
                    AnimationRole::Failed => &[
                        TargetActionKind::Logs,
                        TargetActionKind::Show,
                        TargetActionKind::Restart,
                        TargetActionKind::Continue,
                        TargetActionKind::GoToPane,
                        TargetActionKind::PaneCapture,
                        TargetActionKind::Compact,
                        TargetActionKind::Stop,
                    ],
                    AnimationRole::Thinking
                    | AnimationRole::Working
                    | AnimationRole::Compacting
                    | AnimationRole::Delegating => &[
                        TargetActionKind::GoToPane,
                        TargetActionKind::Continue,
                        TargetActionKind::Logs,
                        TargetActionKind::Show,
                        TargetActionKind::PaneCapture,
                        TargetActionKind::Compact,
                        TargetActionKind::Restart,
                        TargetActionKind::Stop,
                    ],
                    AnimationRole::Success | AnimationRole::Idle | AnimationRole::Sleeping => {
                        if high_context {
                            &[
                                TargetActionKind::GoToPane,
                                TargetActionKind::Continue,
                                TargetActionKind::Compact,
                                TargetActionKind::Show,
                                TargetActionKind::Logs,
                                TargetActionKind::PaneCapture,
                                TargetActionKind::Restart,
                                TargetActionKind::Stop,
                            ]
                        } else {
                            &[
                                TargetActionKind::GoToPane,
                                TargetActionKind::Continue,
                                TargetActionKind::Show,
                                TargetActionKind::Logs,
                                TargetActionKind::Compact,
                                TargetActionKind::PaneCapture,
                                TargetActionKind::Restart,
                                TargetActionKind::Stop,
                            ]
                        }
                    }
                    AnimationRole::Paused => &[
                        TargetActionKind::GoToPane,
                        TargetActionKind::Continue,
                        TargetActionKind::Show,
                        TargetActionKind::Logs,
                        TargetActionKind::Restart,
                        TargetActionKind::PaneCapture,
                        TargetActionKind::Compact,
                        TargetActionKind::Stop,
                    ],
                };
                order.iter().position(|&k| k == kind).unwrap_or(order.len())
            }
        }
    };

    filtered.sort_by_key(|item| priority(item.kind));

    if filtered.len() > 1
        && is_target_action_destructive(filtered[0].kind)
        && let Some(safe_idx) = filtered
            .iter()
            .position(|item| !is_target_action_destructive(item.kind))
    {
        let safe = filtered.remove(safe_idx);
        filtered.insert(0, safe);
    }

    filtered
}

fn is_target_action_destructive(kind: TargetActionKind) -> bool {
    matches!(
        kind,
        TargetActionKind::Compact | TargetActionKind::Restart | TargetActionKind::Stop
    )
}

fn target_action_catalog_path(kind: TargetActionKind) -> Option<&'static [&'static str]> {
    match kind {
        TargetActionKind::GoToPane => Some(&["pane", "focus"]),
        TargetActionKind::Show => Some(&["agents", "show"]),
        TargetActionKind::Logs => Some(&["agents", "logs"]),
        TargetActionKind::Compact => Some(&["agents", "compact"]),
        TargetActionKind::Restart => Some(&["agents", "restart"]),
        TargetActionKind::Stop => Some(&["agents", "stop"]),
        TargetActionKind::PaneCapture => Some(&["pane", "capture"]),
        TargetActionKind::Reopen => Some(&["agents", "resume"]),
        TargetActionKind::Continue | TargetActionKind::NewAgentHere => None,
    }
}

fn catalog_entry_for_argv(argv: &[String]) -> Option<&'static CatalogEntry> {
    let cat = catalog();
    for len in (1..=argv.len().min(3)).rev() {
        if let Some(entry) = cat.lookup(&argv[..len]) {
            return Some(entry);
        }
    }
    None
}

struct HistoryScores<'a> {
    exact: HashMap<Vec<String>, &'a CommandUse>,
    target_verb_scores: HashMap<Vec<String>, f64>,
}

fn history_score_map(uses: &[CommandUse], with_catalog: bool) -> HistoryScores<'_> {
    let mut exact = HashMap::new();
    let mut target_verb_scores: HashMap<Vec<String>, f64> = HashMap::new();
    for item in uses {
        exact.entry(item.argv.clone()).or_insert(item);
        if with_catalog
            && item.has_target_slot()
            && let Some(entry) = catalog_entry_for_argv(&item.argv)
        {
            let best = target_verb_scores.entry(entry.path.clone()).or_insert(0.0);
            if item.current_score > *best {
                *best = item.current_score;
            }
        }
    }
    HistoryScores {
        exact,
        target_verb_scores,
    }
}

pub(super) struct CommandEntriesInput<'a> {
    pub(super) cache: Option<&'a CommandCatalogCache>,
    pub(super) target: Option<&'a ActionTarget>,
    pub(super) team_load: &'a TeamSeatLoadState,
    pub(super) history: &'a [CommandUse],
    pub(super) settings: &'a super::settings::SettingsState,
    pub(super) reload_after_setting: Option<&'static str>,
    pub(super) session: &'a str,
}

pub(super) fn build_command_entries(
    raw_query_after_prefix: &str,
    input: CommandEntriesInput<'_>,
) -> Vec<Entry> {
    let CommandEntriesInput {
        cache,
        target,
        team_load,
        history,
        settings,
        reload_after_setting,
        session,
    } = input;
    let HistoryScores {
        exact: exact_history,
        target_verb_scores,
    } = history_score_map(history, cache.is_some());

    if let Some(cache) = cache
        && let Some(parsed_line) = parse_command_line(raw_query_after_prefix, session)
    {
        let entry = parsed_line.entry;
        let display_args = strip_room_flags_for_entry(Some(entry), &parsed_line.canonical_args);
        let chord =
            CommandChord::for_argv_indexed(&cache.index, &display_args, parsed_line.effective_run);
        let hist = exact_history.get(&display_args).copied().cloned();
        let label = entry.path.join(" ");
        let action = parsed_line.runnable_args().map(|args| Action {
            args,
            effect: CommandExec::from_run_kind(parsed_line.effective_run, Vec::new())
                .legacy_effect()
                .unwrap_or(Effect::Show),
        });
        let row = CommandRowData {
            group: CommandGroup::Catalog(entry.heading),
            kind: CommandRowKind::Catalog {
                numbered_placeholder: None,
            },
            entry: Some(entry),
            path_display: label.clone(),
            about: entry.about.clone(),
            about_prefix: None,
            base_args: display_args,
            missing_required: parsed_line.missing_required_label(),
            chord,
            run: parsed_line.effective_run,
            danger: entry.danger,
            history_use: hist,
            catalog_order: 0,
            help_match_indices: Vec::new(),
            command_line_mode: true,
        };
        return vec![entry_from_command_row(
            format!("cmdline:{label}"),
            label,
            row,
            None,
            None,
            None,
            action,
        )];
    }

    let trimmed = raw_query_after_prefix.trim();
    let mut for_entries: Vec<(usize, Entry)> = Vec::new();
    let mut for_catalog_paths: HashSet<Vec<String>> = HashSet::new();

    if let Some(action_target) = target {
        let target_handle = action_target.input_label();
        let ordered = for_fit_order(action_target, target_actions(action_target, team_load));
        for (fit_idx, item) in ordered.into_iter().enumerate() {
            let Some(for_label) = item.for_label else {
                continue;
            };
            let cat_entry = cache.and_then(|_| {
                target_action_catalog_path(item.kind).and_then(|path| catalog().lookup(path))
            });
            let resumable = action_target.card().is_some_and(|card| card.resumable);
            let danger =
                cat_entry.is_some_and(|e| e.danger) || is_target_action_destructive(item.kind);
            match item.invoke {
                CardActionInvoke::RunAction(action) => {
                    let run = cat_entry
                        .map(|e| effective_run_for_args(e, &action.args))
                        .unwrap_or(match action.effect {
                            Effect::Act => RunKind::Act,
                            Effect::Show | Effect::Launch => RunKind::Output,
                        });
                    let base_args = strip_room_flags_for_entry(cat_entry, &action.args);
                    let chord = cache
                        .map(|c| CommandChord::for_argv_indexed(&c.index, &base_args, run))
                        .unwrap_or_default();
                    let target_addr = target_address_for_history(action_target);
                    let normalized =
                        command_history::normalize_argv(&base_args, target_addr.as_deref());
                    let hist = exact_history.get(&normalized).copied().cloned();
                    let about = cat_entry
                        .map(|e| e.about.clone())
                        .unwrap_or_else(|| item.details_body.clone());
                    let details_body = item
                        .details_body
                        .replace("esc returns to the actions.", "esc returns to this list.");
                    if let Some(e) = cat_entry {
                        for_catalog_paths.insert(e.path.clone());
                    }
                    let id = format!("for:{}", action.command_line());
                    let row = CommandRowData {
                        group: CommandGroup::Target,
                        kind: CommandRowKind::Target {
                            action_kind: item.kind,
                            target_handle: target_handle.clone(),
                            details_body,
                            details_warn: item.details_warn,
                            resumable,
                        },
                        entry: cat_entry,
                        path_display: for_label.clone(),
                        about,
                        about_prefix: (!trimmed.is_empty()).then(|| format!("{target_handle} · ")),
                        base_args,
                        missing_required: None,
                        chord,
                        run,
                        danger,
                        history_use: hist,
                        catalog_order: fit_idx,
                        help_match_indices: Vec::new(),
                        command_line_mode: false,
                    };
                    for_entries.push((
                        fit_idx,
                        entry_from_command_row(
                            id,
                            for_label,
                            row,
                            item.for_muted_suffix,
                            None,
                            None,
                            Some(action),
                        ),
                    ));
                }
                CardActionInvoke::ContinueTeam(pending) => {
                    let is_reopen = pending.continue_plan().is_some_and(ContinuePlan::is_reopen);
                    let prefix = if is_reopen { "reopen" } else { "continue" };
                    let about = cat_entry
                        .map(|e| e.about.clone())
                        .unwrap_or_else(|| item.details_body.clone());
                    if is_reopen && let Some(e) = cat_entry {
                        for_catalog_paths.insert(e.path.clone());
                    }
                    let row = CommandRowData {
                        group: CommandGroup::Target,
                        kind: CommandRowKind::Target {
                            action_kind: item.kind,
                            target_handle: target_handle.clone(),
                            details_body: item.details_body,
                            details_warn: item.details_warn,
                            resumable: true,
                        },
                        entry: cat_entry,
                        path_display: for_label.clone(),
                        about,
                        about_prefix: (!trimmed.is_empty()).then(|| format!("{target_handle} · ")),
                        base_args: Vec::new(),
                        missing_required: None,
                        chord: CommandChord::default(),
                        run: RunKind::Act,
                        danger: false,
                        history_use: None,
                        catalog_order: fit_idx,
                        help_match_indices: Vec::new(),
                        command_line_mode: false,
                    };
                    for_entries.push((
                        fit_idx,
                        entry_from_command_row(
                            format!("{prefix}:{for_label}"),
                            for_label,
                            row,
                            item.for_muted_suffix,
                            Some(Box::new(pending)),
                            None,
                            None,
                        ),
                    ));
                }
                CardActionInvoke::SeedNew(_) | CardActionInvoke::Muted(_) => {}
            }
        }
    }

    let mut recent_entries: Vec<(f64, Entry)> = Vec::new();
    let mut recent_exact_argvs: HashSet<Vec<String>> = HashSet::new();
    if let Some(cache) = cache {
        for (item, cat_entry) in history
            .iter()
            .filter(|use_row| !use_row.has_target_slot())
            .filter_map(|use_row| {
                catalog_entry_for_argv(&use_row.argv).map(|entry| (use_row, entry))
            })
            .take(MAX_RECENT_COMMANDS)
        {
            let cmd_str = command_line(&item.argv);
            let label = cmd_str.strip_prefix("rimz ").unwrap_or(&cmd_str).to_owned();
            let run = effective_run_for_args(cat_entry, &item.argv);
            let chord = CommandChord::for_argv_indexed(&cache.index, &item.argv, run);
            let full_args = command_args_with_session(Some(cat_entry), &item.argv, session);
            let missing_required = first_missing_required_for_args(cat_entry, &item.argv);
            let action = (missing_required.is_none() && run != RunKind::OpenNew).then(|| Action {
                args: full_args,
                effect: CommandExec::from_run_kind(run, Vec::new())
                    .legacy_effect()
                    .unwrap_or(Effect::Show),
            });
            recent_exact_argvs.insert(item.argv.clone());
            let row = CommandRowData {
                group: CommandGroup::Recent,
                kind: CommandRowKind::Recent {
                    history_argv: item.argv.clone(),
                },
                entry: Some(cat_entry),
                path_display: label.clone(),
                about: cat_entry.about.clone(),
                about_prefix: None,
                base_args: item.argv.clone(),
                missing_required,
                chord,
                run,
                danger: cat_entry.danger,
                history_use: Some(item.clone()),
                catalog_order: usize::MAX,
                help_match_indices: Vec::new(),
                command_line_mode: false,
            };
            recent_entries.push((
                item.current_score,
                entry_from_command_row(
                    format!("recent:{label}"),
                    label,
                    row,
                    None,
                    None,
                    None,
                    action,
                ),
            ));
        }
    }

    if trimmed.is_empty() {
        let settings_entries = super::settings::settings_slot_rows(settings, reload_after_setting);
        let catalog_len = cache.map_or(0, |c| c.rows.len());
        let mut out = Vec::with_capacity(
            for_entries.len() + recent_entries.len() + settings_entries.len() + catalog_len,
        );
        out.extend(for_entries.into_iter().map(|(_, entry)| entry));
        out.extend(recent_entries.into_iter().map(|(_, entry)| entry));
        out.extend(settings_entries);
        if let Some(cache) = cache {
            for tpl in &cache.rows {
                out.push(catalog_template_entry(
                    tpl,
                    exact_history.get(&tpl.base_args).copied().cloned(),
                    session,
                ));
            }
        }
        return out;
    }

    let settings_entries = super::settings::settings_slot_rows(settings, None);

    let short_query = trimmed.chars().count() < 3;
    let mut ranked: Vec<RankedCommand> = Vec::new();

    for (fit_idx, entry) in for_entries {
        let recency = entry
            .command_row
            .as_deref()
            .and_then(|row| row.entry)
            .and_then(|cat_entry| target_verb_scores.get(&cat_entry.path).copied())
            .unwrap_or(0.0);
        if let Some(scored) =
            score_command_entry(trimmed, entry, short_query, Some(fit_idx), recency)
        {
            ranked.push(scored);
        }
    }

    for (score, entry) in recent_entries {
        if let Some(scored) = score_command_entry(trimmed, entry, short_query, None, score) {
            ranked.push(scored);
        }
    }

    for entry in settings_entries {
        if let Some(scored) = score_command_entry(trimmed, entry, short_query, None, 0.0) {
            ranked.push(scored);
        }
    }

    if let Some(cache) = cache {
        for tpl in &cache.rows {
            if tpl.base_args == tpl.entry.path && for_catalog_paths.contains(&tpl.entry.path) {
                continue;
            }
            if recent_exact_argvs.contains(&tpl.base_args) {
                continue;
            }
            let hist = exact_history.get(&tpl.base_args).copied().cloned();
            let recency = hist.as_ref().map_or(0.0, |h| h.current_score);
            let entry = catalog_template_entry(tpl, hist, session);
            if let Some(scored) = score_command_entry(trimmed, entry, short_query, None, recency) {
                ranked.push(scored);
            }
        }
    }

    ranked.sort_by_key(RankedCommand::sort_key);
    let mut entries: Vec<Entry> = ranked.into_iter().map(|item| item.entry).collect();
    if let Some(reload_key) = reload_after_setting {
        let target_id = format!("setting:{reload_key}");
        if let Some(pos) = entries.iter().position(|entry| entry.id == target_id) {
            entries.insert(pos + 1, super::settings::reload_command_entry(0));
        }
    }
    entries
}

pub(super) fn initial_command_selection(entries: &[Entry]) -> usize {
    for group in [
        CommandGroup::Target,
        CommandGroup::Recent,
        CommandGroup::Settings,
    ] {
        if let Some(idx) = entries.iter().position(|entry| {
            entry.group == Some(group)
                && !entry.command_row.as_deref().is_some_and(|row| row.danger)
        }) {
            return idx;
        }
    }
    entries
        .iter()
        .position(|entry| !entry.command_row.as_deref().is_some_and(|row| row.danger))
        .unwrap_or(0)
}

fn catalog_template_entry(
    tpl: &CatalogRowTemplate,
    history_use: Option<CommandUse>,
    session: &str,
) -> Entry {
    let full_args = command_args_with_session(Some(tpl.entry), &tpl.base_args, session);
    let action = (tpl.missing_required.is_none() && tpl.run != RunKind::OpenNew).then(|| Action {
        args: full_args,
        effect: CommandExec::from_run_kind(tpl.run, Vec::new())
            .legacy_effect()
            .unwrap_or(Effect::Show),
    });
    let row = CommandRowData {
        group: tpl.group,
        kind: CommandRowKind::Catalog {
            numbered_placeholder: tpl.numbered_placeholder.clone(),
        },
        entry: Some(tpl.entry),
        path_display: tpl.path_display.clone(),
        about: tpl.about.clone(),
        about_prefix: None,
        base_args: tpl.base_args.clone(),
        missing_required: tpl.missing_required.clone(),
        chord: tpl.chord.clone(),
        run: tpl.run,
        danger: tpl.danger,
        history_use,
        catalog_order: tpl.catalog_order,
        help_match_indices: Vec::new(),
        command_line_mode: false,
    };
    entry_from_command_row(
        tpl.id.clone(),
        tpl.path_display.clone(),
        row,
        None,
        None,
        None,
        action,
    )
}

fn entry_from_command_row(
    id: String,
    label: String,
    row: CommandRowData,
    command_muted_suffix: Option<String>,
    continue_launch: Option<Box<super::launch::PendingLaunch>>,
    highlight: Option<MatchHighlight>,
    action: Option<Action>,
) -> Entry {
    Entry {
        id,
        label,
        #[cfg(test)]
        meta: String::new(),
        #[cfg(test)]
        detail: String::new(),
        group: Some(row.group),
        new_row: None,
        new_section: None,
        recent_display: None,
        rowless_group: None,
        closed_session: None,
        command_muted_suffix,
        continue_launch,
        highlight,
        action,
        command_row: Some(Box::new(row)),
        key_row: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CommandFieldPriority {
    Help = 0,
    Alias = 1,
    Path = 2,
}

struct RankedCommand {
    class: MatchClass,
    demoted_danger: bool,
    fit_group: bool,
    fit_rank: usize,
    recency_bits: u64,
    field_priority: CommandFieldPriority,
    fuzzy_score: i64,
    catalog_order: usize,
    entry: Entry,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RankedCommandKey {
    class: Reverse<MatchClass>,
    demoted_danger: bool,
    fit_group: Reverse<bool>,
    field_priority: Reverse<CommandFieldPriority>,
    fit_rank: usize,
    recency_bits: Reverse<u64>,
    fuzzy_score: Reverse<i64>,
    catalog_order: usize,
}

impl RankedCommand {
    fn sort_key(&self) -> RankedCommandKey {
        RankedCommandKey {
            class: Reverse(self.class),
            demoted_danger: self.demoted_danger,
            fit_group: Reverse(self.fit_group),
            field_priority: Reverse(self.field_priority),
            fit_rank: self.fit_rank,
            recency_bits: Reverse(self.recency_bits),
            fuzzy_score: Reverse(self.fuzzy_score),
            catalog_order: self.catalog_order,
        }
    }
}

fn score_command_entry(
    query: &str,
    mut entry: Entry,
    short_query: bool,
    for_fit_rank: Option<usize>,
    recency: f64,
) -> Option<RankedCommand> {
    let row = entry.command_row.as_deref()?;
    let mut best: Option<(MatchClass, CommandFieldPriority, i64, Vec<usize>, bool)> = None;
    let mut consider =
        |priority: CommandFieldPriority, kind: FieldKind, text: &str, highlight_help: bool| {
            if text.is_empty() {
                return;
            }
            let Some(matched) = match_field(query, text, kind) else {
                return;
            };
            let key = (matched.class, priority, matched.score);
            if best
                .as_ref()
                .is_none_or(|(bc, bp, bs, _, _)| key > (*bc, *bp, *bs))
            {
                best = Some((
                    matched.class,
                    priority,
                    matched.score,
                    matched.indices,
                    highlight_help,
                ));
            }
        };

    consider(
        CommandFieldPriority::Path,
        FieldKind::Identity,
        &row.path_display,
        false,
    );
    if let CommandRowKind::Setting(setting) = row.kind {
        consider(
            CommandFieldPriority::Alias,
            FieldKind::Identity,
            setting.key,
            false,
        );
        consider(
            CommandFieldPriority::Help,
            FieldKind::Prose,
            setting.summary,
            false,
        );
    }
    if let Some(cat_entry) = row.entry {
        for alias in &cat_entry.aliases {
            let alias_text = alias.join(" ");
            consider(
                CommandFieldPriority::Alias,
                FieldKind::Identity,
                &alias_text,
                false,
            );
        }
    }
    consider(
        CommandFieldPriority::Help,
        FieldKind::Prose,
        &row.about,
        true,
    );

    let (class, field_priority, fuzzy_score, indices, highlight_help) = best?;
    let demoted_danger = short_query && row.danger;
    let catalog_order = row.catalog_order;

    match field_priority {
        CommandFieldPriority::Path => {
            entry.highlight = MatchHighlight::from_indices(MatchField::Command, indices);
        }
        CommandFieldPriority::Help => {
            if highlight_help && let Some(row_mut) = entry.command_row.as_deref_mut() {
                row_mut.help_match_indices = indices;
            }
            entry.highlight = None;
        }
        CommandFieldPriority::Alias => {
            entry.highlight = None;
        }
    }

    let recency_bits = if recency.is_finite() && recency > 0.0 {
        recency.to_bits()
    } else {
        0
    };

    Some(RankedCommand {
        class,
        demoted_danger,
        fit_group: for_fit_rank.is_some(),
        fit_rank: for_fit_rank.unwrap_or(usize::MAX),
        recency_bits,
        field_priority,
        fuzzy_score,
        catalog_order,
        entry,
    })
}

pub(super) fn target_address_for_history(target: &ActionTarget) -> Option<Cow<'_, str>> {
    match target {
        ActionTarget::LiveCard(card) => Some(Cow::Borrowed(card.target.as_str())),
        ActionTarget::Closed { row, .. } => Some(Cow::Owned(format!("@{}", row.agent.session))),
        ActionTarget::RowlessGroup(_) => None,
    }
}
