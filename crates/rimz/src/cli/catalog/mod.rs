pub(crate) mod classify;
#[cfg(test)]
mod tests;

use std::any::TypeId;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use clap::{Arg, ArgAction, Command, CommandFactory as _};

use crate::cli::Cli;
use crate::cli::complete::{self, CompleterId};
use crate::cli::help::{self, Heading};

pub(crate) use classify::{
    ExcludedCommand, ExclusionClass, FlagOverride, LeafClass, RunKind, TerminalAfter,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Domain {
    Flag,
    NegatableFlag,
    PossibleValues,
    AgentRef,
    AgentSpec,
    Worktree,
    Completer,
    Number,
    Duration,
    Path,
    Text,
    Passthrough,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArgSpec {
    pub(crate) id: String,
    pub(crate) long: Option<String>,
    pub(crate) short: Option<char>,
    pub(crate) help: Option<String>,
    pub(crate) value_name: Option<String>,
    pub(crate) positional_index: Option<usize>,
    pub(crate) required: bool,
    pub(crate) required_unless: Option<&'static str>,
    pub(crate) multiple: bool,
    pub(crate) takes_value: bool,
    pub(crate) default: Option<String>,
    pub(crate) possible_values: Vec<String>,
    pub(crate) negation_pair: Option<String>,
    pub(crate) domain: Domain,
    pub(crate) completer: Option<CompleterId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Variant {
    Fixed {
        args: Vec<String>,
        about: Option<String>,
    },
    Numbered {
        placeholder: String,
        range: RangeInclusive<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CatalogEntry {
    pub(crate) path: Vec<String>,
    pub(crate) aliases: Vec<Vec<String>>,
    pub(crate) about: String,
    pub(crate) heading: Heading,
    pub(crate) args: Vec<ArgSpec>,
    pub(crate) run: RunKind,
    pub(crate) flag_overrides: Vec<FlagOverride>,
    pub(crate) danger: bool,
    pub(crate) variants: Vec<Variant>,
    pub(crate) omit_bare: bool,
}

impl CatalogEntry {
    pub(crate) fn effective_run(&self, set_arg_ids: &[&str]) -> RunKind {
        classify::effective_run_for_ids(self.run, &self.flag_overrides, set_arg_ids)
    }
}

#[derive(Debug)]
pub(crate) struct Catalog {
    entries: Vec<CatalogEntry>,
    by_path: BTreeMap<Vec<String>, usize>,
}

impl Catalog {
    pub(crate) fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "palette-commands consumes this")
    )]
    pub(crate) fn excluded(&self) -> &'static [ExcludedCommand] {
        classify::excluded()
    }

    pub(crate) fn lookup<S: AsRef<str>>(&self, path: &[S]) -> Option<&CatalogEntry> {
        let key: Vec<String> = path.iter().map(|part| part.as_ref().to_owned()).collect();
        self.by_path.get(&key).map(|&index| &self.entries[index])
    }
}

pub(crate) struct RootGlobalFlag {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) flag: String,
    pub(crate) eq_prefix: String,
    pub(crate) takes_value: bool,
}

impl RootGlobalFlag {
    pub(crate) fn matches_arg(&self, arg: &str) -> bool {
        arg == self.flag || (self.takes_value && arg.starts_with(&self.eq_prefix))
    }

    pub(crate) fn token_step(&self, arg: &str) -> Option<usize> {
        if arg == self.flag {
            Some(if self.takes_value { 2 } else { 1 })
        } else if self.takes_value && arg.starts_with(&self.eq_prefix) {
            Some(1)
        } else {
            None
        }
    }
}

pub(crate) fn root_global_flags() -> &'static [RootGlobalFlag] {
    static FLAGS: OnceLock<Vec<RootGlobalFlag>> = OnceLock::new();
    FLAGS.get_or_init(|| {
        <crate::cli::GlobalFlags as clap::Args>::augment_args(Command::new("rimz"))
            .get_arguments()
            .filter(|arg| arg.is_global_set())
            .filter_map(|arg| {
                let name = arg.get_long()?;
                Some(RootGlobalFlag {
                    id: arg.get_id().to_string(),
                    name: name.to_owned(),
                    flag: format!("--{name}"),
                    eq_prefix: format!("--{name}="),
                    takes_value: arg.get_action().takes_values(),
                })
            })
            .collect()
    })
}

pub(crate) fn leading_root_flags_len(args: &[String]) -> usize {
    if !args.first().is_some_and(|arg| arg.starts_with('-')) {
        return 0;
    }
    let globals = root_global_flags();
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        if let Some(step) = globals.iter().find_map(|global| global.token_step(arg)) {
            index += step;
            continue;
        }
        break;
    }
    index.min(args.len())
}

static RAW_CLI: OnceLock<Command> = OnceLock::new();
static CATALOG: OnceLock<Catalog> = OnceLock::new();

pub(crate) fn raw_cli_command() -> &'static Command {
    RAW_CLI.get_or_init(|| {
        let mut cmd = Cli::command();
        cmd.build();
        cmd
    })
}

pub(crate) fn catalog() -> &'static Catalog {
    CATALOG.get_or_init(|| build_catalog(raw_cli_command()))
}

pub(crate) fn try_catalog() -> Option<&'static Catalog> {
    CATALOG.get()
}

#[cfg(test)]
pub(crate) fn catalog_is_initialized() -> bool {
    RAW_CLI.get().is_some() || CATALOG.get().is_some()
}

fn build_catalog(root: &Command) -> Catalog {
    let mut top_level: Vec<&Command> = root
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help" && !sub.is_hide_set())
        .collect();
    top_level.sort_by_key(|sub| {
        help::top_level_order(sub.get_name()).unwrap_or((Heading::ConfigureAndMaintain, usize::MAX))
    });

    let mut entries = Vec::new();
    for sub in top_level {
        let heading = help::heading_of(sub.get_name()).unwrap_or(Heading::ConfigureAndMaintain);
        let segment = segment_names(sub);
        walk_command(
            sub,
            heading,
            &[sub.get_name().to_owned()],
            &[segment],
            &mut entries,
        );
    }

    let mut by_path = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        by_path.insert(entry.path.clone(), index);
        for alias in &entry.aliases {
            by_path.insert(alias.clone(), index);
        }
    }

    Catalog { entries, by_path }
}

fn walk_command(
    cmd: &Command,
    heading: Heading,
    path: &[String],
    segments: &[Vec<String>],
    entries: &mut Vec<CatalogEntry>,
) {
    let real_children: Vec<&Command> = cmd
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .collect();
    if real_children.is_empty() {
        let path_refs: Vec<&str> = path.iter().map(String::as_str).collect();
        if let Some(LeafClass::Admitted {
            run,
            flag_overrides,
            danger,
        }) = classify::classify(&path_refs)
        {
            let (variants, omit_bare) = classify::variants_for(&path_refs);
            let aliases = alias_paths(segments, path);
            let about = cmd
                .get_about()
                .map(|text| normalize_prose(&text.to_string()))
                .unwrap_or_default();
            let args = extract_args(cmd, &path_refs);
            entries.push(CatalogEntry {
                path: path.to_vec(),
                aliases,
                about,
                heading,
                args,
                run,
                flag_overrides: flag_overrides.to_vec(),
                danger,
                variants,
                omit_bare,
            });
        }
        return;
    }

    for sub in real_children {
        if sub.is_hide_set() {
            continue;
        }
        let mut next_path = path.to_vec();
        next_path.push(sub.get_name().to_owned());
        let mut next_segments = segments.to_vec();
        next_segments.push(segment_names(sub));
        walk_command(sub, heading, &next_path, &next_segments, entries);
    }
}

fn segment_names(cmd: &Command) -> Vec<String> {
    let mut names = vec![cmd.get_name().to_owned()];
    for alias in cmd.get_visible_aliases() {
        if !names.iter().any(|existing| existing == alias) {
            names.push(alias.to_owned());
        }
    }
    names
}

fn alias_paths(segments: &[Vec<String>], canonical: &[String]) -> Vec<Vec<String>> {
    let mut acc: Vec<Vec<String>> = vec![Vec::with_capacity(segments.len())];
    for choices in segments {
        let mut next = Vec::with_capacity(acc.len() * choices.len());
        for prefix in &acc {
            for choice in choices {
                let mut row = prefix.clone();
                row.push(choice.clone());
                next.push(row);
            }
        }
        acc = next;
    }
    acc.into_iter()
        .filter(|candidate| candidate.as_slice() != canonical)
        .collect()
}

fn is_root_global(arg: &Arg) -> bool {
    arg.is_global_set()
        && root_global_flags()
            .iter()
            .any(|global| global.id == arg.get_id().as_str())
}

fn is_synthetic_arg(arg: &Arg) -> bool {
    matches!(
        arg.get_action(),
        ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version
    )
}

fn takes_value(arg: &Arg) -> bool {
    arg.get_num_args()
        .unwrap_or_else(|| (0..=0).into())
        .max_values()
        > 0
}

fn extract_args(cmd: &Command, path: &[&str]) -> Vec<ArgSpec> {
    let visible: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|arg| !arg.is_hide_set() && !is_synthetic_arg(arg) && !is_root_global(arg))
        .collect();
    let visible_ids: HashSet<&str> = visible.iter().map(|arg| arg.get_id().as_str()).collect();
    let single_member_required: HashSet<&str> = cmd
        .get_groups()
        .filter(|group| group.is_required_set())
        .filter_map(|group| {
            let mut members = group
                .get_args()
                .map(|id| id.as_str())
                .filter(|id| visible_ids.contains(id));
            let only = members.next()?;
            members.next().is_none().then_some(only)
        })
        .collect();

    let mut bool_by_long: HashMap<&str, String> = HashMap::new();
    for arg in &visible {
        if !takes_value(arg)
            && let Some(long) = arg.get_long()
        {
            bool_by_long.insert(long, arg.get_id().to_string());
        }
    }

    let mut positionals: Vec<ArgSpec> = Vec::new();
    let mut options: Vec<ArgSpec> = Vec::new();

    for arg in visible {
        let id = arg.get_id().to_string();
        let arg_takes_value = takes_value(arg);
        let num_args = arg.get_num_args().unwrap_or_else(|| (0..=0).into());
        let multiple = matches!(arg.get_action(), ArgAction::Append | ArgAction::Count)
            || num_args.max_values() > 1;
        let long = arg.get_long().map(str::to_owned);
        let short = arg.get_short();
        let help = arg
            .get_help()
            .map(|text| normalize_prose(&text.to_string()));
        let positional_index = arg.get_index().map(|index| index.saturating_sub(1));
        let value_name = if arg_takes_value || positional_index.is_some() {
            arg.get_value_names()
                .and_then(|names| names.first())
                .map(ToString::to_string)
        } else {
            None
        };
        let default = if arg_takes_value {
            let values: Vec<String> = arg
                .get_default_values()
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect();
            (!values.is_empty()).then(|| values.join(","))
        } else {
            None
        };
        let possible_values = if arg_takes_value
            && !matches!(arg.get_action(), ArgAction::SetTrue | ArgAction::SetFalse)
        {
            arg.get_possible_values()
                .into_iter()
                .filter(|value| !value.is_hide_set())
                .map(|value| value.get_name().to_owned())
                .collect()
        } else {
            Vec::new()
        };
        let negation_pair = if !arg_takes_value {
            long.as_deref().and_then(|long_name| {
                if let Some(positive) = long_name.strip_prefix("no-") {
                    bool_by_long.get(positive).cloned()
                } else {
                    let negated = format!("no-{long_name}");
                    bool_by_long.get(negated.as_str()).cloned()
                }
            })
        } else {
            None
        };
        let completer = complete::completer_for_arg(path, &id);
        let domain = infer_domain(
            path,
            &id,
            arg,
            arg_takes_value,
            &possible_values,
            negation_pair.is_some(),
            completer,
            value_name.as_deref(),
        );

        let spec = ArgSpec {
            id,
            long,
            short,
            help,
            value_name,
            positional_index,
            required: arg.is_required_set()
                || single_member_required.contains(arg.get_id().as_str()),
            required_unless: required_unless_flag(path, arg.get_id().as_str()),
            multiple,
            takes_value: arg_takes_value,
            default,
            possible_values,
            negation_pair,
            domain,
            completer,
        };
        if positional_index.is_some() {
            positionals.push(spec);
        } else {
            options.push(spec);
        }
    }

    positionals.sort_by_key(|spec| spec.positional_index.unwrap_or(usize::MAX));
    positionals.extend(options);
    positionals
}

const REQUIRED_UNLESS_FLAGS: &[(&[&str], &str, &str)] = &[
    (&["accounts", "use"], "kind", "--reset"),
    (&["accounts", "use"], "name", "--reset"),
    (&["agents", "register"], "kind", "--check"),
    (&["agents", "wait"], "references", "--filter"),
    (&["loop", "disable"], "names", "--all"),
    (&["loop", "enable"], "names", "--all"),
];

fn required_unless_flag(path: &[&str], arg_id: &str) -> Option<&'static str> {
    REQUIRED_UNLESS_FLAGS
        .iter()
        .find(|&&(leaf, id, _)| leaf == path && id == arg_id)
        .map(|&(_, _, flag)| flag)
}

#[allow(clippy::too_many_arguments)]
fn infer_domain(
    path: &[&str],
    arg_id: &str,
    arg: &Arg,
    arg_takes_value: bool,
    possible_values: &[String],
    has_negation_pair: bool,
    completer: Option<CompleterId>,
    value_name: Option<&str>,
) -> Domain {
    if arg.is_last_set() {
        return Domain::Passthrough;
    }
    if !arg_takes_value {
        return if has_negation_pair {
            Domain::NegatableFlag
        } else {
            Domain::Flag
        };
    }
    if !possible_values.is_empty() {
        return Domain::PossibleValues;
    }
    if let Some(id) = completer {
        return match id {
            CompleterId::AgentRefs | CompleterId::Handles | CompleterId::MessageTargets => {
                Domain::AgentRef
            }
            CompleterId::AgentSpecs | CompleterId::SubagentProfiles => Domain::AgentSpec,
            CompleterId::Worktrees => Domain::Worktree,
            _ => Domain::Completer,
        };
    }
    if path == ["worktree", "new"] && arg_id == "name" {
        return Domain::Worktree;
    }

    let type_id = arg.get_value_parser().type_id();
    if type_id == TypeId::of::<Duration>() {
        return Domain::Duration;
    }
    if type_id == TypeId::of::<PathBuf>() {
        return Domain::Path;
    }
    if is_number_type(type_id) {
        return Domain::Number;
    }

    if let Some(name) = value_name {
        match name.to_ascii_uppercase().as_str() {
            "DUR" | "DURATION" | "DUR|TS" => return Domain::Duration,
            "PATH" | "FILE" | "DIR" => return Domain::Path,
            "N" | "LIMIT" | "LINES" | "BYTES" | "COUNT" | "PORT" | "SECONDS" | "MS" => {
                return Domain::Number;
            }
            "WORKTREE" => return Domain::Worktree,
            _ => {}
        }
    }

    Domain::Text
}

fn is_number_type(type_id: impl PartialEq<TypeId>) -> bool {
    type_id == TypeId::of::<u8>()
        || type_id == TypeId::of::<u16>()
        || type_id == TypeId::of::<u32>()
        || type_id == TypeId::of::<u64>()
        || type_id == TypeId::of::<u128>()
        || type_id == TypeId::of::<usize>()
        || type_id == TypeId::of::<i8>()
        || type_id == TypeId::of::<i16>()
        || type_id == TypeId::of::<i32>()
        || type_id == TypeId::of::<i64>()
        || type_id == TypeId::of::<i128>()
        || type_id == TypeId::of::<isize>()
        || type_id == TypeId::of::<f32>()
        || type_id == TypeId::of::<f64>()
}

fn normalize_prose(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
