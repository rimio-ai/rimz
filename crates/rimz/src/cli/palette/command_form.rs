use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use clap::error::{ContextKind, ContextValue, ErrorKind};
use rimz::store::snapshot::SidebarWorktreeKind;
use rimz::workspace::ResolvedWorkspace;
use rimz::worktree::{LandedVerdict, ProtectionSet, WorktreeStateWord};
use rimz::{RuntimePaths, StatePaths};

use super::commands::{
    command_args_with_session, effective_run_for_args, first_pinned_room_flag,
    strip_room_flags_for_entry,
};
use super::model::{Candidate, FooterCommand, InputMode, RoomGroup, RowStatusHead, command_line};
use super::new_draft::{FormSegment, FormTone};
use super::score::{FieldKind, match_field};
use crate::cli::agents_cmd::draft::{lex_spanned, quote_word};
use crate::cli::catalog::{
    ArgSpec, CatalogEntry, Domain, RunKind, TerminalAfter, catalog, raw_cli_command,
};
use crate::cli::complete::{self, Candidate as CompleteCandidate, CompleterId, CompletionCtx};

pub(super) const COMPLETER_SLOW_THRESHOLD: Duration = Duration::from_millis(150);

pub(super) fn is_session_name_arg(arg: &ArgSpec) -> bool {
    arg.id == "session_name" || arg.long.as_deref() == Some("session-name")
}

pub(super) fn is_negated_half(arg: &ArgSpec) -> bool {
    arg.domain == Domain::NegatableFlag
        && arg
            .long
            .as_deref()
            .is_some_and(|long| long.starts_with("no-"))
}

fn failed_completer_type_hint(entry: &CatalogEntry, arg_id: &str) -> String {
    let field_label = entry
        .args
        .iter()
        .find(|arg| arg.id == arg_id)
        .map_or_else(|| arg_id.replace('_', "-"), arg_field_label);
    let article = if matches!(
        field_label.chars().next(),
        Some('a' | 'e' | 'i' | 'o' | 'u' | 'A' | 'E' | 'I' | 'O' | 'U')
    ) {
        "an"
    } else {
        "a"
    };
    format!("type {article} {field_label}")
}

pub(super) fn arg_field_label(arg: &ArgSpec) -> String {
    if arg.domain == Domain::Passthrough {
        return "also".to_owned();
    }
    if let Some(long) = arg.long.as_deref() {
        return long.to_owned();
    }
    if let Some(value_name) = arg.value_name.as_deref() {
        return value_name.to_ascii_lowercase();
    }
    arg.id.replace('_', "-")
}

pub(super) fn arg_flag_text(arg: &ArgSpec) -> String {
    if let Some(long) = arg.long.as_deref() {
        return format!("--{long}");
    }
    if let Some(short) = arg.short {
        return format!("-{short}");
    }
    arg_field_label(arg)
}

pub(super) fn arg_placeholder(arg: &ArgSpec) -> String {
    let raw = arg
        .value_name
        .as_deref()
        .unwrap_or(arg.id.as_str())
        .to_ascii_uppercase();
    format!("‹{raw}›")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CommandParseStatus {
    Ready,
    Pending {
        hint: String,
    },
    MissingRequired {
        arg_id: String,
        field_label: String,
    },
    Error {
        message: String,
        tip: Option<String>,
    },
}

impl CommandParseStatus {
    pub(super) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub(super) fn error_notice(&self) -> Option<String> {
        match self {
            Self::Error { message, tip } => match tip {
                Some(tip) => Some(format!("{message} · tip: {tip}")),
                None => Some(message.clone()),
            },
            _ => None,
        }
    }

    pub(super) fn missing_required(&self) -> Option<(&str, &str)> {
        match self {
            Self::MissingRequired {
                arg_id,
                field_label,
            } => Some((arg_id.as_str(), field_label.as_str())),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedCommandLine {
    pub(super) entry: &'static CatalogEntry,
    pub(super) canonical_args: Vec<String>,
    pub(super) display_args: Vec<String>,
    pub(super) effective_run: RunKind,
    pub(super) status: CommandParseStatus,
}

impl ParsedCommandLine {
    pub(super) fn runnable_args(&self) -> Option<Vec<String>> {
        self.status.is_ready().then(|| self.canonical_args.clone())
    }

    pub(super) fn missing_required_label(&self) -> Option<String> {
        self.status
            .missing_required()
            .map(|(_, label)| label.to_owned())
    }

    pub(super) fn footer_command(&self) -> FooterCommand {
        let enabled = self.status.is_ready();
        let text = match self.effective_run {
            RunKind::OpenNew => "opens New with this launch".to_owned(),
            RunKind::OpenKeys => "opens the Keys tab".to_owned(),
            _ => format!("$ {}", command_line(&self.canonical_args)),
        };
        FooterCommand {
            text,
            prompt: None,
            muted_suffix: None,
            enabled: enabled && !matches!(self.effective_run, RunKind::OpenNew | RunKind::OpenKeys),
        }
    }
}

pub(super) fn parse_command_line(
    raw_after_prefix: &str,
    session: &str,
) -> Option<ParsedCommandLine> {
    let trimmed_start = raw_after_prefix.trim_start();
    if trimmed_start.is_empty() {
        return None;
    }
    let lexed = lex_spanned(trimmed_start);
    if lexed.words.is_empty() {
        return None;
    }

    let words: Vec<&str> = lexed.words.iter().map(|w| w.word.as_str()).collect();
    let cat = catalog();
    let mut matched: Option<(&'static CatalogEntry, usize)> = None;
    for len in (1..=words.len().min(4)).rev() {
        let prefix = &words[..len];
        if let Some(entry) = cat.lookup(prefix) {
            matched = Some((entry, len));
            break;
        }
        if let Some(entry) = cat.entries().iter().find(|entry| {
            entry
                .aliases
                .iter()
                .any(|alias| alias.len() == len && alias.iter().zip(prefix).all(|(a, w)| a == w))
        }) {
            matched = Some((entry, len));
            break;
        }
    }
    let (entry, prefix_len) = matched?;

    let has_tail = words.len() > prefix_len;
    let ends_with_space = raw_after_prefix
        .chars()
        .last()
        .is_some_and(char::is_whitespace);
    if !has_tail && !ends_with_space {
        return None;
    }

    let mut user_args = entry.path.clone();
    user_args.extend(lexed.words[prefix_len..].iter().map(|w| w.word.clone()));
    Some(parse_command_argv(
        entry,
        &user_args,
        session,
        true,
        lexed.error.is_some(),
    ))
}

pub(super) fn parse_command_argv(
    entry: &'static CatalogEntry,
    user_args: &[String],
    session: &str,
    include_session: bool,
    has_unterminated_quote: bool,
) -> ParsedCommandLine {
    let mut normalized = entry.path.clone();
    if user_args.len() > entry.path.len() && user_args.starts_with(&entry.path) {
        normalized.extend(user_args[entry.path.len()..].iter().cloned());
    } else if !user_args.is_empty() && !user_args.starts_with(&entry.path) {
        normalized.extend(user_args.iter().cloned());
    }

    let pinned_flag = first_pinned_room_flag(Some(entry), &normalized);
    let display_args = strip_room_flags_for_entry(Some(entry), &normalized);
    let canonical_args = if include_session {
        command_args_with_session(Some(entry), &display_args, session)
    } else {
        display_args.clone()
    };
    let effective_run = effective_run_for_args(entry, &display_args);

    if let Some(flag) = pinned_flag {
        return ParsedCommandLine {
            entry,
            canonical_args,
            display_args,
            effective_run,
            status: CommandParseStatus::Error {
                message: format!("{flag} is pinned by the palette"),
                tip: Some("remove the flag".to_owned()),
            },
        };
    }

    if has_unterminated_quote {
        return ParsedCommandLine {
            entry,
            canonical_args,
            display_args,
            effective_run,
            status: CommandParseStatus::Pending {
                hint: "finish the quote".to_owned(),
            },
        };
    }

    let parse_result = try_parse_leaf_or_root(entry, &canonical_args);
    match parse_result {
        Ok(()) => ParsedCommandLine {
            entry,
            canonical_args,
            display_args,
            effective_run,
            status: CommandParseStatus::Ready,
        },
        Err(err) => {
            if err.kind() == ErrorKind::MissingRequiredArgument {
                if effective_run == RunKind::OpenNew {
                    return ParsedCommandLine {
                        entry,
                        canonical_args,
                        display_args,
                        effective_run,
                        status: CommandParseStatus::Ready,
                    };
                }
                let (arg_id, field_label) = first_missing_required_arg(entry, &display_args)
                    .or_else(|| clap_missing_required(entry, &err))
                    .unwrap_or_else(|| ("argument".to_owned(), "argument".to_owned()));
                return ParsedCommandLine {
                    entry,
                    canonical_args,
                    display_args,
                    effective_run,
                    status: CommandParseStatus::MissingRequired {
                        arg_id,
                        field_label,
                    },
                };
            }
            if err.kind() == ErrorKind::InvalidValue
                && let Some(flag) = dangling_value_flag(entry, &display_args)
            {
                return ParsedCommandLine {
                    entry,
                    canonical_args,
                    display_args,
                    effective_run,
                    status: CommandParseStatus::Pending {
                        hint: format!("finish {flag}"),
                    },
                };
            }
            if matches!(
                err.kind(),
                ErrorKind::InvalidValue | ErrorKind::UnknownArgument
            ) && let Some(flag) = pending_flag_prefix(entry, &display_args)
            {
                return ParsedCommandLine {
                    entry,
                    canonical_args,
                    display_args,
                    effective_run,
                    status: CommandParseStatus::Pending {
                        hint: format!("finish {flag}"),
                    },
                };
            }
            if err.kind() == ErrorKind::InvalidValue
                && let Some(label) = pending_possible_value_prefix(entry, &display_args, &err)
            {
                return ParsedCommandLine {
                    entry,
                    canonical_args,
                    display_args,
                    effective_run,
                    status: CommandParseStatus::Pending {
                        hint: format!("finish {label}"),
                    },
                };
            }
            let (message, tip) = parse_clap_error(&err);
            ParsedCommandLine {
                entry,
                canonical_args,
                display_args,
                effective_run,
                status: CommandParseStatus::Error { message, tip },
            }
        }
    }
}

fn leaf_clap_command(path: &[String]) -> Option<&'static clap::Command> {
    let mut cmd = raw_cli_command();
    for segment in path {
        cmd = cmd.find_subcommand(segment)?;
    }
    Some(cmd)
}

fn try_parse_leaf_or_root(
    entry: &'static CatalogEntry,
    canonical_args: &[String],
) -> Result<(), clap::Error> {
    if let Some(leaf) = leaf_clap_command(&entry.path) {
        let tail = &canonical_args[entry.path.len().min(canonical_args.len())..];
        let mut cmd = leaf.clone().no_binary_name(true);
        cmd.try_get_matches_from_mut(tail).map(|_| ())
    } else {
        let mut clap_argv = Vec::with_capacity(canonical_args.len() + 1);
        clap_argv.push("rimz".to_owned());
        clap_argv.extend(canonical_args.iter().cloned());
        let mut cmd = raw_cli_command().clone();
        cmd.try_get_matches_from_mut(&clap_argv).map(|_| ())
    }
}

pub(super) fn missing_required_via_clap(
    entry: &'static CatalogEntry,
    args: &[String],
) -> Option<(String, String)> {
    if entry.args.iter().all(is_session_name_arg) {
        return None;
    }
    if let Some(found) = first_missing_required_arg(entry, args) {
        return Some(found);
    }
    match try_parse_leaf_or_root(entry, args) {
        Ok(()) => None,
        Err(err) if err.kind() == ErrorKind::MissingRequiredArgument => {
            clap_missing_required(entry, &err)
                .or_else(|| Some(("argument".to_owned(), "argument".to_owned())))
        }
        Err(_) => None,
    }
}

fn clap_missing_required(entry: &CatalogEntry, err: &clap::Error) -> Option<(String, String)> {
    let ContextValue::Strings(items) = err.get(ContextKind::InvalidArg)? else {
        return None;
    };
    for raw in items {
        for part in raw.split('|') {
            let trimmed = part.trim();
            if let Some(long_part) = trimmed.strip_prefix("--") {
                let name = long_part
                    .split(|ch: char| ch.is_whitespace() || ch == '=' || ch == '<')
                    .next()
                    .unwrap_or("");
                if let Some(arg) = entry
                    .args
                    .iter()
                    .find(|a| !is_session_name_arg(a) && a.long.as_deref() == Some(name))
                {
                    return Some((arg.id.clone(), arg_field_label(arg)));
                }
            }
            let cleaned = trimmed
                .trim_matches(|ch| matches!(ch, '<' | '>' | '[' | ']' | '.'))
                .to_ascii_lowercase();
            if cleaned.is_empty() {
                continue;
            }
            if let Some(arg) = entry.args.iter().find(|a| {
                !is_session_name_arg(a)
                    && (a
                        .value_name
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase() == cleaned)
                        || a.id.replace('_', "-") == cleaned
                        || arg_field_label(a).to_ascii_lowercase() == cleaned)
            }) {
                return Some((arg.id.clone(), arg_field_label(arg)));
            }
        }
    }
    None
}

fn arg_requires_value(entry: &CatalogEntry, arg: &ArgSpec) -> bool {
    if !arg.takes_value {
        return false;
    }
    let Some(leaf) = leaf_clap_command(&entry.path) else {
        return true;
    };
    leaf.get_arguments()
        .find(|clap_arg| {
            clap_arg.get_id().as_str() == arg.id
                || (arg.long.is_some() && clap_arg.get_long() == arg.long.as_deref())
                || (arg.short.is_some() && clap_arg.get_short() == arg.short)
        })
        .and_then(|clap_arg| clap_arg.get_num_args())
        .is_none_or(|range| range.min_values() > 0)
}

fn dangling_value_flag(entry: &CatalogEntry, args: &[String]) -> Option<String> {
    let tail = &args[entry.path.len().min(args.len())..];
    let last = tail.last()?.as_str();
    if tail.iter().any(|tok| tok == "--") {
        return None;
    }
    if let Some(long_name) = last.strip_prefix("--")
        && !long_name.contains('=')
        && entry
            .args
            .iter()
            .any(|arg| arg.long.as_deref() == Some(long_name) && arg_requires_value(entry, arg))
    {
        return Some(last.to_owned());
    }
    if last.starts_with('-') && last.len() == 2 {
        let ch = last.chars().nth(1);
        if entry
            .args
            .iter()
            .any(|arg| arg.short == ch && arg_requires_value(entry, arg))
        {
            return Some(last.to_owned());
        }
    }
    None
}

fn pending_flag_prefix(entry: &CatalogEntry, args: &[String]) -> Option<String> {
    let tail = &args[entry.path.len().min(args.len())..];
    let last = tail.last()?.as_str();
    if tail.iter().any(|tok| tok == "--") {
        return None;
    }
    if let Some(long_part) = last.strip_prefix("--")
        && !long_part.is_empty()
        && !long_part.contains('=')
        && entry.args.iter().any(|arg| {
            arg.long
                .as_deref()
                .is_some_and(|name| name.starts_with(long_part) && name != long_part)
        })
    {
        return Some(last.to_owned());
    }
    None
}

fn pending_possible_value_prefix(
    entry: &CatalogEntry,
    args: &[String],
    err: &clap::Error,
) -> Option<String> {
    let tail = &args[entry.path.len().min(args.len())..];
    let last = tail.last()?.as_str();
    if tail.iter().any(|tok| tok == "--") || last.starts_with('-') {
        return None;
    }
    let Some(ContextValue::String(invalid_val)) = err.get(ContextKind::InvalidValue) else {
        return None;
    };
    if invalid_val.is_empty() || invalid_val.as_str() != last {
        return None;
    }
    let Some(ContextValue::Strings(valid_values)) = err.get(ContextKind::ValidValue) else {
        return None;
    };
    let lower = invalid_val.to_ascii_lowercase();
    if !valid_values
        .iter()
        .any(|val| val.to_ascii_lowercase().starts_with(&lower) && val.len() > invalid_val.len())
    {
        return None;
    }
    let Some(ContextValue::String(invalid_arg)) = err.get(ContextKind::InvalidArg) else {
        return None;
    };
    if invalid_arg.starts_with('-') {
        return None;
    }
    let cleaned = invalid_arg
        .trim_matches(|ch| matches!(ch, '<' | '>' | '[' | ']' | '.'))
        .to_ascii_lowercase();
    if let Some(arg) = entry.args.iter().find(|a| {
        a.positional_index.is_some()
            && !a.possible_values.is_empty()
            && (a
                .value_name
                .as_deref()
                .is_some_and(|v| v.to_ascii_lowercase() == cleaned)
                || a.id.replace('_', "-") == cleaned
                || arg_field_label(a).to_ascii_lowercase() == cleaned)
    }) {
        return Some(arg_field_label(arg));
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

fn first_missing_required_arg(entry: &CatalogEntry, args: &[String]) -> Option<(String, String)> {
    let extracted = extract_arg_values(entry, args);
    for arg in &entry.args {
        if !arg.required || is_session_name_arg(arg) {
            continue;
        }
        let present = extracted
            .values
            .get(&arg.id)
            .is_some_and(|vals| !vals.is_empty())
            || extracted.flags.contains(&arg.id);
        if !present {
            return Some((arg.id.clone(), arg_field_label(arg)));
        }
    }
    None
}

fn parse_clap_error(err: &clap::Error) -> (String, Option<String>) {
    let rendered = err.render().to_string();
    let mut message = String::new();
    let mut tip: Option<String> = None;

    for raw_line in rendered.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if message.is_empty() {
            let cleaned = line.strip_prefix("error: ").unwrap_or(line);
            let cleaned = cleaned.strip_suffix(" found").unwrap_or(cleaned);
            message = cleaned.to_owned();
            continue;
        }
        if tip.is_none() {
            if let Some(rest) = line.strip_prefix("tip: ") {
                if let Some(after) = rest.strip_prefix("a similar argument exists: ") {
                    tip = Some(after.trim_matches('\'').to_owned());
                } else if let Some(after) = rest.strip_prefix("a similar value exists: ") {
                    tip = Some(after.trim_matches('\'').to_owned());
                } else if let Some(after) = rest.strip_prefix("a similar subcommand exists: ") {
                    tip = Some(after.trim_matches('\'').to_owned());
                } else {
                    tip = Some(rest.to_owned());
                }
            } else if line.starts_with("[possible values:") && line.ends_with(']') {
                let inner = line
                    .trim_start_matches("[possible values:")
                    .trim_end_matches(']')
                    .trim();
                if !inner.is_empty() {
                    tip = Some(inner.to_owned());
                }
            }
        }
    }

    if message.is_empty() {
        message = "invalid arguments".to_owned();
    }
    (message, tip)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NegatableState {
    Default,
    On,
    Off,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ExtractedArgValues {
    pub(super) values: HashMap<String, Vec<String>>,
    pub(super) flags: HashSet<String>,
    pub(super) negatables: HashMap<String, NegatableState>,
    pub(super) passthrough: Vec<String>,
}

#[derive(Clone, Debug)]
enum RawItem {
    Positional {
        arg_id: Option<String>,
        token: String,
    },
    Option {
        arg_id: Option<String>,
        tokens: Vec<String>,
    },
    Passthrough {
        tokens: Vec<String>,
    },
}

fn ordered_positionals(entry: &CatalogEntry) -> Vec<&ArgSpec> {
    let mut positionals: Vec<&ArgSpec> = entry
        .args
        .iter()
        .filter(|arg| arg.positional_index.is_some() && arg.domain != Domain::Passthrough)
        .collect();
    positionals.sort_by_key(|arg| arg.positional_index.unwrap_or(usize::MAX));
    positionals
}

fn scan_raw_items(entry: &CatalogEntry, args: &[String]) -> Vec<RawItem> {
    let tail = if args.starts_with(&entry.path) {
        &args[entry.path.len()..]
    } else {
        args
    };
    let has_passthrough = entry.args.iter().any(|a| a.domain == Domain::Passthrough);
    let positionals = ordered_positionals(entry);

    let mut items = Vec::new();
    let mut pos_cursor = 0usize;
    let mut idx = 0usize;
    let mut after_double_dash = false;

    while idx < tail.len() {
        let tok = &tail[idx];
        if !after_double_dash && tok == "--" {
            if has_passthrough {
                items.push(RawItem::Passthrough {
                    tokens: tail[idx + 1..].to_vec(),
                });
                break;
            }
            after_double_dash = true;
            idx += 1;
            continue;
        }
        if !after_double_dash
            && let Some(long_part) = tok.strip_prefix("--")
            && !long_part.is_empty()
        {
            let (name, has_eq) = match long_part.split_once('=') {
                Some((n, _)) => (n, true),
                None => (long_part, false),
            };
            if let Some(arg) = entry.args.iter().find(|a| a.long.as_deref() == Some(name)) {
                if arg.takes_value && !has_eq && idx + 1 < tail.len() {
                    items.push(RawItem::Option {
                        arg_id: Some(arg.id.clone()),
                        tokens: vec![tok.clone(), tail[idx + 1].clone()],
                    });
                    idx += 2;
                    continue;
                }
                items.push(RawItem::Option {
                    arg_id: Some(arg.id.clone()),
                    tokens: vec![tok.clone()],
                });
                idx += 1;
                continue;
            }
            items.push(RawItem::Option {
                arg_id: None,
                tokens: vec![tok.clone()],
            });
            idx += 1;
            continue;
        }
        if !after_double_dash && tok.starts_with('-') && tok.len() >= 2 && tok != "-" {
            let mut chars = tok.chars().skip(1);
            if let Some(first_ch) = chars.next()
                && let Some(arg) = entry.args.iter().find(|a| a.short == Some(first_ch))
            {
                let rest = &tok[1 + first_ch.len_utf8()..];
                if arg.takes_value {
                    if rest.is_empty() && idx + 1 < tail.len() {
                        items.push(RawItem::Option {
                            arg_id: Some(arg.id.clone()),
                            tokens: vec![tok.clone(), tail[idx + 1].clone()],
                        });
                        idx += 2;
                        continue;
                    }
                    items.push(RawItem::Option {
                        arg_id: Some(arg.id.clone()),
                        tokens: vec![tok.clone()],
                    });
                    idx += 1;
                    continue;
                }
                if rest.is_empty() {
                    items.push(RawItem::Option {
                        arg_id: Some(arg.id.clone()),
                        tokens: vec![tok.clone()],
                    });
                    idx += 1;
                    continue;
                }
                let mut cluster_all_bool = true;
                let mut cluster_args: Vec<&ArgSpec> = vec![arg];
                for ch in rest.chars() {
                    if let Some(next_arg) = entry
                        .args
                        .iter()
                        .find(|a| a.short == Some(ch) && !a.takes_value)
                    {
                        cluster_args.push(next_arg);
                    } else {
                        cluster_all_bool = false;
                        break;
                    }
                }
                if cluster_all_bool {
                    for flag_arg in cluster_args {
                        items.push(RawItem::Option {
                            arg_id: Some(flag_arg.id.clone()),
                            tokens: vec![arg_flag_text(flag_arg)],
                        });
                    }
                    idx += 1;
                    continue;
                }
            }
            items.push(RawItem::Option {
                arg_id: None,
                tokens: vec![tok.clone()],
            });
            idx += 1;
            continue;
        }

        let matched_pos = positionals
            .get(pos_cursor)
            .copied()
            .or_else(|| positionals.last().copied().filter(|last| last.multiple));
        if matched_pos.is_some_and(|spec| !spec.multiple) {
            pos_cursor += 1;
        }
        items.push(RawItem::Positional {
            arg_id: matched_pos.map(|spec| spec.id.clone()),
            token: tok.clone(),
        });
        idx += 1;
    }

    items
}

pub(super) fn extract_arg_values(entry: &CatalogEntry, args: &[String]) -> ExtractedArgValues {
    let items = scan_raw_items(entry, args);
    let mut out = ExtractedArgValues::default();

    for item in items {
        match item {
            RawItem::Positional {
                arg_id: Some(id),
                token,
            } => {
                out.values.entry(id).or_default().push(token);
            }
            RawItem::Positional { arg_id: None, .. } => {}
            RawItem::Option {
                arg_id: Some(id),
                tokens,
            } => {
                let Some(spec) = entry.args.iter().find(|a| a.id == id) else {
                    continue;
                };
                if !spec.takes_value {
                    if spec.domain == Domain::NegatableFlag {
                        if is_negated_half(spec) {
                            if let Some(pos_id) = spec.negation_pair.as_ref() {
                                out.negatables.insert(pos_id.clone(), NegatableState::Off);
                            }
                        } else {
                            out.negatables.insert(spec.id.clone(), NegatableState::On);
                        }
                    } else {
                        out.flags.insert(spec.id.clone());
                    }
                    continue;
                }
                if let Some(val) = extract_option_value(&tokens) {
                    out.values.entry(spec.id.clone()).or_default().push(val);
                }
            }
            RawItem::Option { arg_id: None, .. } => {}
            RawItem::Passthrough { tokens } => {
                out.passthrough = tokens;
            }
        }
    }

    out
}

fn extract_option_value(tokens: &[String]) -> Option<String> {
    if tokens.len() >= 2 {
        return Some(tokens[1].clone());
    }
    let first = tokens.first()?;
    if let Some((_, val)) = first.split_once('=') {
        return Some(val.to_owned());
    }
    if first.starts_with('-') && !first.starts_with("--") && first.len() > 2 {
        let mut chars = first.chars();
        let _ = chars.next();
        let _ = chars.next();
        return Some(chars.as_str().to_owned());
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum CommandFormFieldId {
    Arg(String),
    Flags,
    MoreOptions,
}

impl CommandFormFieldId {
    pub(super) fn breadcrumb_label(&self, entry: &CatalogEntry) -> String {
        match self {
            Self::Arg(id) => entry
                .args
                .iter()
                .find(|a| a.id == *id)
                .map(arg_field_label)
                .unwrap_or_else(|| id.replace('_', "-")),
            Self::Flags => "flags".to_owned(),
            Self::MoreOptions => "option".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandFormRow {
    pub(super) id: CommandFormFieldId,
    pub(super) label: String,
    pub(super) segments: Vec<FormSegment>,
    pub(super) mark: Option<String>,
    pub(super) mark_faint: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CommandFormView {
    pub(super) rows: Vec<CommandFormRow>,
    pub(super) hidden_options: Vec<String>,
    pub(super) strip_summary: Option<String>,
}

impl CommandFormView {
    pub(super) fn field_ids(&self) -> Vec<CommandFormFieldId> {
        self.rows.iter().map(|row| row.id.clone()).collect()
    }
}

pub(super) fn build_command_form(
    entry: &'static CatalogEntry,
    base_args: &[String],
    active_field: Option<&CommandFormFieldId>,
    max_unset: usize,
) -> CommandFormView {
    let extracted = extract_arg_values(entry, base_args);
    let missing_required_id = missing_required_via_clap(entry, base_args).map(|(id, _)| id);
    let missing_ref = missing_required_id.as_deref();
    let mut rows = Vec::new();
    let mut seen_ids: HashSet<&str> = HashSet::new();

    for arg in entry
        .args
        .iter()
        .filter(|a| a.positional_index.is_some() && a.domain != Domain::Passthrough)
    {
        seen_ids.insert(arg.id.as_str());
        rows.push(build_arg_form_row(arg, &extracted, missing_ref));
    }

    for arg in entry.args.iter().filter(|a| {
        (a.required || missing_ref == Some(a.id.as_str()))
            && a.positional_index.is_none()
            && !is_session_name_arg(a)
            && !is_negated_half(a)
            && a.domain != Domain::Flag
            && a.domain != Domain::Passthrough
    }) {
        if seen_ids.insert(arg.id.as_str()) {
            rows.push(build_arg_form_row(arg, &extracted, missing_ref));
        }
    }

    let mut unset_options: Vec<&ArgSpec> = Vec::new();
    for arg in entry.args.iter().filter(|a| {
        a.positional_index.is_none()
            && !is_session_name_arg(a)
            && !is_negated_half(a)
            && a.domain != Domain::Flag
            && a.domain != Domain::Passthrough
    }) {
        if seen_ids.contains(arg.id.as_str()) {
            continue;
        }
        if arg_is_set(arg, &extracted) {
            seen_ids.insert(arg.id.as_str());
            rows.push(build_arg_form_row(arg, &extracted, missing_ref));
        } else {
            unset_options.push(arg);
        }
    }

    let mut hidden_options = Vec::new();
    for (idx, arg) in unset_options.into_iter().enumerate() {
        let is_active = active_field == Some(&CommandFormFieldId::Arg(arg.id.clone()));
        if idx < max_unset || is_active {
            seen_ids.insert(arg.id.as_str());
            rows.push(build_arg_form_row(arg, &extracted, missing_ref));
        } else {
            hidden_options.push(arg.id.clone());
        }
    }

    for arg in entry
        .args
        .iter()
        .filter(|a| a.domain == Domain::Passthrough)
    {
        if seen_ids.insert(arg.id.as_str()) {
            rows.push(build_arg_form_row(arg, &extracted, missing_ref));
        }
    }

    let bool_flags: Vec<&ArgSpec> = entry
        .args
        .iter()
        .filter(|a| a.domain == Domain::Flag && !is_session_name_arg(a))
        .collect();
    if !bool_flags.is_empty() {
        let total = bool_flags.len();
        let set_flags: Vec<String> = bool_flags
            .iter()
            .filter(|a| extracted.flags.contains(&a.id))
            .map(|a| arg_flag_text(a))
            .collect();
        let segments = if set_flags.is_empty() {
            vec![FormSegment {
                text: format!("none of {total} set"),
                tone: FormTone::Muted,
            }]
        } else {
            vec![
                FormSegment {
                    text: set_flags.join(" "),
                    tone: FormTone::Body,
                },
                FormSegment {
                    text: format!(" ({} of {total})", set_flags.len()),
                    tone: FormTone::Muted,
                },
            ]
        };
        rows.push(CommandFormRow {
            id: CommandFormFieldId::Flags,
            label: "flags".to_owned(),
            segments,
            mark: None,
            mark_faint: true,
        });
    }

    if !hidden_options.is_empty() {
        rows.push(CommandFormRow {
            id: CommandFormFieldId::MoreOptions,
            label: "+ option".to_owned(),
            segments: vec![FormSegment {
                text: String::new(),
                tone: FormTone::Muted,
            }],
            mark: Some(format!("{} more", hidden_options.len())),
            mark_faint: true,
        });
    }

    let strip_summary = build_strip_summary(entry, &extracted, active_field);

    CommandFormView {
        rows,
        hidden_options,
        strip_summary,
    }
}

fn arg_is_set(arg: &ArgSpec, extracted: &ExtractedArgValues) -> bool {
    if arg.domain == Domain::NegatableFlag {
        return extracted
            .negatables
            .get(&arg.id)
            .is_some_and(|state| *state != NegatableState::Default);
    }
    if arg.domain == Domain::Passthrough {
        return !extracted.passthrough.is_empty();
    }
    extracted
        .values
        .get(&arg.id)
        .is_some_and(|vals| !vals.is_empty())
}

fn build_arg_form_row(
    arg: &ArgSpec,
    extracted: &ExtractedArgValues,
    missing_required_id: Option<&str>,
) -> CommandFormRow {
    let label = arg_field_label(arg);
    if arg.domain == Domain::NegatableFlag {
        let state = extracted
            .negatables
            .get(&arg.id)
            .copied()
            .unwrap_or(NegatableState::Default);
        let (text, tone, mark) = match state {
            NegatableState::Default => ("default".to_owned(), FormTone::Muted, None),
            NegatableState::On => (
                "on".to_owned(),
                FormTone::Body,
                Some("← default".to_owned()),
            ),
            NegatableState::Off => (
                "off".to_owned(),
                FormTone::Body,
                Some("← default".to_owned()),
            ),
        };
        return CommandFormRow {
            id: CommandFormFieldId::Arg(arg.id.clone()),
            label,
            segments: vec![FormSegment { text, tone }],
            mark,
            mark_faint: true,
        };
    }

    if arg.domain == Domain::Passthrough {
        let (text, tone) = if extracted.passthrough.is_empty() {
            ("none".to_owned(), FormTone::Muted)
        } else {
            (extracted.passthrough.join(" "), FormTone::Body)
        };
        return CommandFormRow {
            id: CommandFormFieldId::Arg(arg.id.clone()),
            label,
            segments: vec![FormSegment { text, tone }],
            mark: None,
            mark_faint: true,
        };
    }

    if let Some(vals) = extracted.values.get(&arg.id)
        && !vals.is_empty()
    {
        let joined = vals.join(" ");
        let mark = arg
            .default
            .as_deref()
            .filter(|def| *def != joined)
            .map(|def| format!("← {def}"));
        return CommandFormRow {
            id: CommandFormFieldId::Arg(arg.id.clone()),
            label,
            segments: vec![FormSegment {
                text: joined,
                tone: FormTone::Body,
            }],
            mark,
            mark_faint: true,
        };
    }

    if arg.required || missing_required_id == Some(arg.id.as_str()) {
        let text = arg.required_unless.map_or_else(
            || "required".to_owned(),
            |flag| format!("required, or {flag}"),
        );
        return CommandFormRow {
            id: CommandFormFieldId::Arg(arg.id.clone()),
            label,
            segments: vec![FormSegment {
                text,
                tone: FormTone::Warn,
            }],
            mark: None,
            mark_faint: true,
        };
    }

    let default_text = arg.default.as_deref().unwrap_or("default").to_owned();
    CommandFormRow {
        id: CommandFormFieldId::Arg(arg.id.clone()),
        label,
        segments: vec![FormSegment {
            text: default_text,
            tone: FormTone::Muted,
        }],
        mark: None,
        mark_faint: true,
    }
}

fn build_strip_summary(
    entry: &CatalogEntry,
    extracted: &ExtractedArgValues,
    active_field: Option<&CommandFormFieldId>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let has_any_set = !extracted.values.is_empty()
        || !extracted.flags.is_empty()
        || !extracted.negatables.is_empty()
        || !extracted.passthrough.is_empty();
    if !has_any_set && active_field.is_none() {
        return None;
    }

    for arg in &entry.args {
        if is_session_name_arg(arg) || is_negated_half(arg) || arg.domain == Domain::Flag {
            continue;
        }
        let is_active = active_field == Some(&CommandFormFieldId::Arg(arg.id.clone()));
        if arg.domain == Domain::NegatableFlag {
            let state = extracted
                .negatables
                .get(&arg.id)
                .copied()
                .unwrap_or(NegatableState::Default);
            let piece = match state {
                NegatableState::Default if is_active => Some(arg_flag_text(arg)),
                NegatableState::Default => None,
                NegatableState::On => Some(arg_flag_text(arg)),
                NegatableState::Off => Some(
                    arg.negation_pair
                        .as_deref()
                        .and_then(|nid| entry.args.iter().find(|a| a.id == nid))
                        .map_or_else(|| format!("--no-{}", arg_field_label(arg)), arg_flag_text),
                ),
            };
            if let Some(piece) = piece {
                parts.push(if is_active {
                    format!("[{piece}]")
                } else {
                    piece
                });
            }
            continue;
        }
        if arg.domain == Domain::Passthrough {
            if !extracted.passthrough.is_empty() || is_active {
                let piece = if extracted.passthrough.is_empty() {
                    "also".to_owned()
                } else {
                    format!("-- {}", extracted.passthrough.join(" "))
                };
                parts.push(if is_active {
                    format!("[{piece}]")
                } else {
                    piece
                });
            }
            continue;
        }
        if let Some(vals) = extracted.values.get(&arg.id)
            && !vals.is_empty()
        {
            let joined = vals.join(" ");
            let piece = if arg.positional_index.is_some() {
                joined
            } else {
                format!("{} {joined}", arg_flag_text(arg))
            };
            parts.push(if is_active {
                format!("[{piece}]")
            } else {
                piece
            });
        } else if is_active {
            let piece = if arg.positional_index.is_some() {
                arg_field_label(arg)
            } else {
                arg_flag_text(arg)
            };
            parts.push(format!("[{piece}]"));
        }
    }

    let bool_flags: Vec<String> = entry
        .args
        .iter()
        .filter(|a| a.domain == Domain::Flag && extracted.flags.contains(&a.id))
        .map(arg_flag_text)
        .collect();
    if !bool_flags.is_empty() {
        let joined = bool_flags.join(" ");
        if active_field == Some(&CommandFormFieldId::Flags) {
            parts.push(format!("[{joined}]"));
        } else {
            parts.push(joined);
        }
    } else if active_field == Some(&CommandFormFieldId::Flags) {
        parts.push("[flags]".to_owned());
    }

    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CommandArgEdit {
    SetValue {
        arg_id: String,
        value: Option<String>,
    },
    SetMultiple {
        arg_id: String,
        values: Vec<String>,
    },
    ToggleFlag {
        arg_id: String,
    },
    SetNegatable {
        positive_id: String,
        state: NegatableState,
    },
    SetPassthrough {
        words: Vec<String>,
    },
}

pub(super) fn rewrite_command_argv(
    entry: &CatalogEntry,
    base_args: &[String],
    edit: &CommandArgEdit,
) -> Vec<String> {
    let mut items = scan_raw_items(entry, base_args);
    let positionals = ordered_positionals(entry);

    match edit {
        CommandArgEdit::SetValue { arg_id, value } => {
            if let Some(spec) = entry.args.iter().find(|a| a.id == *arg_id) {
                if spec.positional_index.is_some() {
                    if let Some(slot_idx) = positionals.iter().position(|a| a.id == *arg_id) {
                        if let Some(val) = value.as_ref().filter(|v| !v.is_empty()) {
                            let earlier_present = positionals[..slot_idx].iter().all(|earlier| {
                                items.iter().any(|item| {
                                    matches!(
                                        item,
                                        RawItem::Positional {
                                            arg_id: Some(id),
                                            ..
                                        } if id == &earlier.id
                                    )
                                })
                            });
                            if earlier_present {
                                if let Some(idx) = items.iter().position(|item| {
                                    matches!(
                                        item,
                                        RawItem::Positional {
                                            arg_id: Some(id),
                                            ..
                                        } if id == arg_id
                                    )
                                }) {
                                    items[idx] = RawItem::Positional {
                                        arg_id: Some(arg_id.clone()),
                                        token: val.clone(),
                                    };
                                } else {
                                    let insert_at = items
                                        .iter()
                                        .position(|item| {
                                            matches!(item, RawItem::Passthrough { .. })
                                                || matches!(
                                                    item,
                                                    RawItem::Positional {
                                                        arg_id: Some(id),
                                                        ..
                                                    } if positionals[slot_idx + 1..]
                                                        .iter()
                                                        .any(|later| &later.id == id)
                                                )
                                        })
                                        .unwrap_or(items.len());
                                    items.insert(
                                        insert_at,
                                        RawItem::Positional {
                                            arg_id: Some(arg_id.clone()),
                                            token: val.clone(),
                                        },
                                    );
                                }
                            }
                        } else {
                            let drop_ids: HashSet<&str> = positionals[slot_idx..]
                                .iter()
                                .map(|a| a.id.as_str())
                                .collect();
                            items.retain(|item| match item {
                                RawItem::Positional {
                                    arg_id: Some(id), ..
                                } => !drop_ids.contains(id.as_str()),
                                _ => true,
                            });
                        }
                    }
                } else {
                    items.retain(|item| {
                        !matches!(item, RawItem::Option { arg_id: Some(id), .. } if id == arg_id)
                    });
                    if let Some(val) = value.as_ref().filter(|v| !v.is_empty()) {
                        let flag = arg_flag_text(spec);
                        let tokens = if val.starts_with('-') {
                            vec![format!("{flag}={val}")]
                        } else {
                            vec![flag, val.clone()]
                        };
                        let insert_at = items
                            .iter()
                            .position(|item| matches!(item, RawItem::Passthrough { .. }))
                            .unwrap_or(items.len());
                        items.insert(
                            insert_at,
                            RawItem::Option {
                                arg_id: Some(arg_id.clone()),
                                tokens,
                            },
                        );
                    }
                }
            }
        }
        CommandArgEdit::SetMultiple { arg_id, values } => {
            if let Some(spec) = entry.args.iter().find(|a| a.id == *arg_id) {
                if spec.positional_index.is_some() {
                    if let Some(slot_idx) = positionals.iter().position(|a| a.id == *arg_id) {
                        if values.is_empty() {
                            let drop_ids: HashSet<&str> = positionals[slot_idx..]
                                .iter()
                                .map(|a| a.id.as_str())
                                .collect();
                            items.retain(|item| match item {
                                RawItem::Positional {
                                    arg_id: Some(id), ..
                                } => !drop_ids.contains(id.as_str()),
                                _ => true,
                            });
                        } else {
                            let earlier_present = positionals[..slot_idx].iter().all(|earlier| {
                                items.iter().any(|item| {
                                    matches!(
                                        item,
                                        RawItem::Positional {
                                            arg_id: Some(id),
                                            ..
                                        } if id == &earlier.id
                                    )
                                })
                            });
                            if earlier_present {
                                items.retain(|item| {
                                    !matches!(
                                        item,
                                        RawItem::Positional {
                                            arg_id: Some(id),
                                            ..
                                        } if id == arg_id
                                    )
                                });
                                let insert_at = items
                                    .iter()
                                    .position(|item| {
                                        matches!(item, RawItem::Passthrough { .. })
                                            || matches!(
                                                item,
                                                RawItem::Positional {
                                                    arg_id: Some(id),
                                                    ..
                                                } if positionals[slot_idx + 1..]
                                                    .iter()
                                                    .any(|later| &later.id == id)
                                            )
                                    })
                                    .unwrap_or(items.len());
                                items.splice(
                                    insert_at..insert_at,
                                    values.iter().map(|val| RawItem::Positional {
                                        arg_id: Some(arg_id.clone()),
                                        token: val.clone(),
                                    }),
                                );
                            }
                        }
                    }
                } else {
                    items.retain(|item| {
                        !matches!(item, RawItem::Option { arg_id: Some(id), .. } if id == arg_id)
                    });
                    let flag = arg_flag_text(spec);
                    let insert_at = items
                        .iter()
                        .position(|item| matches!(item, RawItem::Passthrough { .. }))
                        .unwrap_or(items.len());
                    items.splice(
                        insert_at..insert_at,
                        values.iter().map(|val| {
                            let tokens = if val.starts_with('-') {
                                vec![format!("{flag}={val}")]
                            } else {
                                vec![flag.clone(), val.clone()]
                            };
                            RawItem::Option {
                                arg_id: Some(arg_id.clone()),
                                tokens,
                            }
                        }),
                    );
                }
            }
        }
        CommandArgEdit::ToggleFlag { arg_id } => {
            let was_set = items.iter().any(
                |item| matches!(item, RawItem::Option { arg_id: Some(id), .. } if id == arg_id),
            );
            if was_set {
                items.retain(|item| {
                    !matches!(item, RawItem::Option { arg_id: Some(id), .. } if id == arg_id)
                });
            } else if let Some(spec) = entry.args.iter().find(|a| a.id == *arg_id) {
                let insert_at = items
                    .iter()
                    .position(|item| matches!(item, RawItem::Passthrough { .. }))
                    .unwrap_or(items.len());
                items.insert(
                    insert_at,
                    RawItem::Option {
                        arg_id: Some(arg_id.clone()),
                        tokens: vec![arg_flag_text(spec)],
                    },
                );
            }
        }
        CommandArgEdit::SetNegatable { positive_id, state } => {
            let neg_id = entry
                .args
                .iter()
                .find(|a| a.id == *positive_id)
                .and_then(|a| a.negation_pair.clone());
            items.retain(|item| match item {
                RawItem::Option {
                    arg_id: Some(id), ..
                } => id != positive_id && neg_id.as_deref() != Some(id.as_str()),
                _ => true,
            });
            let insert_at = items
                .iter()
                .position(|item| matches!(item, RawItem::Passthrough { .. }))
                .unwrap_or(items.len());
            match state {
                NegatableState::Default => {}
                NegatableState::On => {
                    if let Some(spec) = entry.args.iter().find(|a| a.id == *positive_id) {
                        items.insert(
                            insert_at,
                            RawItem::Option {
                                arg_id: Some(spec.id.clone()),
                                tokens: vec![arg_flag_text(spec)],
                            },
                        );
                    }
                }
                NegatableState::Off => {
                    if let Some(neg) = neg_id
                        .as_deref()
                        .and_then(|nid| entry.args.iter().find(|a| a.id == nid))
                    {
                        items.insert(
                            insert_at,
                            RawItem::Option {
                                arg_id: Some(neg.id.clone()),
                                tokens: vec![arg_flag_text(neg)],
                            },
                        );
                    }
                }
            }
        }
        CommandArgEdit::SetPassthrough { words } => {
            items.retain(|item| !matches!(item, RawItem::Passthrough { .. }));
            if !words.is_empty() {
                items.push(RawItem::Passthrough {
                    tokens: words.clone(),
                });
            }
        }
    }

    let has_passthrough = entry.args.iter().any(|a| a.domain == Domain::Passthrough);
    let needs_dash_sep = !has_passthrough
        && items.iter().any(|item| {
            matches!(
                item,
                RawItem::Positional { token, .. } if token.starts_with('-') && token != "-"
            )
        });

    let mut out = entry.path.clone();
    if needs_dash_sep {
        let mut pos_tokens = Vec::new();
        for item in items {
            match item {
                RawItem::Option { tokens, .. } => out.extend(tokens),
                RawItem::Positional { token, .. } => pos_tokens.push(token),
                RawItem::Passthrough { tokens } => {
                    pos_tokens.extend(tokens);
                }
            }
        }
        out.push("--".to_owned());
        out.extend(pos_tokens);
    } else {
        for item in items {
            match item {
                RawItem::Positional { token, .. } => out.push(token),
                RawItem::Option { tokens, .. } => out.extend(tokens),
                RawItem::Passthrough { tokens } => {
                    out.push("--".to_owned());
                    out.extend(tokens);
                }
            }
        }
    }
    out
}

pub(super) fn format_command_query(entry: &CatalogEntry, args: &[String]) -> String {
    let joined = args
        .iter()
        .map(|arg| quote_word(arg))
        .collect::<Vec<_>>()
        .join(" ");
    if args == entry.path.as_slice() {
        format!(">{joined} ")
    } else {
        format!(">{joined}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CommandPickerKind {
    PossibleValues {
        arg_id: String,
    },
    Flags,
    Negatable {
        positive_id: String,
    },
    AgentRef {
        arg_id: String,
    },
    Worktree {
        arg_id: String,
        allow_new: bool,
    },
    Completer {
        arg_id: String,
        completer: CompleterId,
    },
    Text {
        arg_id: String,
        placeholder: String,
        multiple: bool,
        is_passthrough: bool,
    },
    MoreOptions,
}

impl CommandPickerKind {
    pub(super) fn is_text(&self) -> bool {
        matches!(self, Self::Text { .. })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum CompleterLoadState {
    #[default]
    Idle,
    Loading {
        started: Instant,
        slow: bool,
    },
    Ready(Vec<CompleteCandidate>),
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum WorktreeVerdictState {
    #[default]
    Loading,
    Ready(BTreeMap<String, WorktreeStateWord>),
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandPickerOptionId {
    pub(super) value: String,
    pub(super) is_new_worktree: bool,
}

#[derive(Clone, Debug)]
pub(super) struct CommandFieldState {
    pub(super) entry: &'static CatalogEntry,
    pub(super) field_id: CommandFormFieldId,
    pub(super) kind: CommandPickerKind,
    pub(super) text: String,
    pub(super) selected: Option<CommandPickerOptionId>,
    pub(super) scroll: usize,
    pub(super) return_input_mode: InputMode,
    pub(super) base_args: Vec<String>,
    pub(super) original_query: String,
    pub(super) completer_state: CompleterLoadState,
    pub(super) worktree_verdicts: WorktreeVerdictState,
    pub(super) editing_new_worktree: bool,
    pub(super) force_text_fallback: bool,
    pub(super) request_id: u64,
    pub(super) touched: bool,
}

impl CommandFieldState {
    pub(super) fn open(
        entry: &'static CatalogEntry,
        field_id: CommandFormFieldId,
        base_args: Vec<String>,
        original_query: String,
        return_input_mode: InputMode,
    ) -> Self {
        let extracted = extract_arg_values(entry, &base_args);
        let (kind, initial_text) = match &field_id {
            CommandFormFieldId::Flags => (CommandPickerKind::Flags, String::new()),
            CommandFormFieldId::MoreOptions => (CommandPickerKind::MoreOptions, String::new()),
            CommandFormFieldId::Arg(arg_id) => {
                if let Some(spec) = entry.args.iter().find(|a| a.id == *arg_id) {
                    picker_kind_for_arg(entry, spec, &extracted)
                } else {
                    (
                        CommandPickerKind::Text {
                            arg_id: arg_id.clone(),
                            placeholder: "‹VALUE›".to_owned(),
                            multiple: false,
                            is_passthrough: false,
                        },
                        String::new(),
                    )
                }
            }
        };
        Self {
            entry,
            field_id,
            kind,
            text: initial_text,
            selected: None,
            scroll: 0,
            return_input_mode,
            base_args,
            original_query,
            completer_state: CompleterLoadState::Idle,
            worktree_verdicts: WorktreeVerdictState::Loading,
            editing_new_worktree: false,
            force_text_fallback: false,
            request_id: 0,
            touched: false,
        }
    }

    pub(super) fn is_text_editor(&self) -> bool {
        self.kind.is_text() || self.editing_new_worktree || self.force_text_fallback
    }

    pub(super) fn completer_id(&self) -> Option<CompleterId> {
        match &self.kind {
            CommandPickerKind::Completer { completer, .. } => Some(*completer),
            CommandPickerKind::Worktree { .. } => Some(CompleterId::Worktrees),
            _ => None,
        }
    }

    pub(super) fn tick_slow(&mut self, now: Instant) -> bool {
        if let CompleterLoadState::Loading { started, slow } = &mut self.completer_state
            && !*slow
            && now.saturating_duration_since(*started) >= COMPLETER_SLOW_THRESHOLD
        {
            *slow = true;
            return true;
        }
        false
    }
}

fn picker_kind_for_arg(
    entry: &CatalogEntry,
    spec: &ArgSpec,
    extracted: &ExtractedArgValues,
) -> (CommandPickerKind, String) {
    let current_text = if spec.domain == Domain::Passthrough {
        extracted
            .passthrough
            .iter()
            .map(|word| quote_word(word))
            .collect::<Vec<_>>()
            .join(" ")
    } else if spec.multiple {
        extracted
            .values
            .get(&spec.id)
            .map(|vals| {
                vals.iter()
                    .map(|word| quote_word(word))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    } else {
        extracted
            .values
            .get(&spec.id)
            .map(|vals| vals.join(" "))
            .unwrap_or_default()
    };

    if spec.domain == Domain::Passthrough {
        return (
            CommandPickerKind::Text {
                arg_id: spec.id.clone(),
                placeholder: arg_placeholder(spec),
                multiple: true,
                is_passthrough: true,
            },
            current_text,
        );
    }

    if spec.domain == Domain::NegatableFlag {
        return (
            CommandPickerKind::Negatable {
                positive_id: spec.id.clone(),
            },
            String::new(),
        );
    }

    if spec.multiple && spec.domain != Domain::PossibleValues {
        return (
            CommandPickerKind::Text {
                arg_id: spec.id.clone(),
                placeholder: arg_placeholder(spec),
                multiple: true,
                is_passthrough: false,
            },
            current_text,
        );
    }

    match spec.domain {
        Domain::PossibleValues => (
            CommandPickerKind::PossibleValues {
                arg_id: spec.id.clone(),
            },
            String::new(),
        ),
        Domain::AgentRef => (
            CommandPickerKind::AgentRef {
                arg_id: spec.id.clone(),
            },
            String::new(),
        ),
        Domain::Worktree => {
            let allow_new = entry.path == ["worktree", "new"] && spec.id == "name";
            (
                CommandPickerKind::Worktree {
                    arg_id: spec.id.clone(),
                    allow_new,
                },
                String::new(),
            )
        }
        Domain::AgentSpec | Domain::Completer => {
            if let Some(completer) = spec.completer {
                (
                    CommandPickerKind::Completer {
                        arg_id: spec.id.clone(),
                        completer,
                    },
                    String::new(),
                )
            } else {
                (
                    CommandPickerKind::Text {
                        arg_id: spec.id.clone(),
                        placeholder: arg_placeholder(spec),
                        multiple: spec.multiple,
                        is_passthrough: false,
                    },
                    current_text,
                )
            }
        }
        Domain::Flag
        | Domain::NegatableFlag
        | Domain::Number
        | Domain::Duration
        | Domain::Path
        | Domain::Text
        | Domain::Passthrough => (
            CommandPickerKind::Text {
                arg_id: spec.id.clone(),
                placeholder: arg_placeholder(spec),
                multiple: spec.multiple,
                is_passthrough: false,
            },
            current_text,
        ),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandPickerOption {
    pub(super) value: String,
    pub(super) label: String,
    pub(super) right: String,
    pub(super) right_faint: bool,
    pub(super) state_slot: Option<String>,
    pub(super) checked: bool,
    pub(super) agent_status: Option<(RowStatusHead, String)>,
    pub(super) is_new_worktree: bool,
}

impl CommandPickerOption {
    pub(super) fn id(&self) -> CommandPickerOptionId {
        CommandPickerOptionId {
            value: self.value.clone(),
            is_new_worktree: self.is_new_worktree,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HeadingNote {
    Faint(String),
    Muted(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CommandPickerView {
    pub(super) heading: String,
    pub(super) heading_right: Option<HeadingNote>,
    pub(super) count: usize,
    pub(super) rows: Vec<CommandPickerOption>,
    pub(super) selected: usize,
    pub(super) empty_message: Option<(String, bool)>,
    pub(super) text_prompt: Option<(String, String)>,
}

impl CommandPickerView {
    pub(super) fn selected_row(&self) -> Option<&CommandPickerOption> {
        self.rows.get(self.selected)
    }
}

pub(super) fn build_command_picker_view(
    field: &CommandFieldState,
    cards: &[Candidate],
    groups: &[RoomGroup],
    target_id: Option<&str>,
    hidden_options: &[String],
) -> CommandPickerView {
    let mut view = build_command_picker_view_inner(field, cards, groups, target_id, hidden_options);
    view.selected = if view.rows.is_empty() {
        0
    } else {
        field
            .selected
            .as_ref()
            .and_then(|target| view.rows.iter().position(|row| row.id() == *target))
            .unwrap_or(0)
    };
    view
}

fn build_command_picker_view_inner(
    field: &CommandFieldState,
    cards: &[Candidate],
    groups: &[RoomGroup],
    target_id: Option<&str>,
    hidden_options: &[String],
) -> CommandPickerView {
    let cmd_name = field.entry.path.join(" ");
    let label_upper = field
        .field_id
        .breadcrumb_label(field.entry)
        .to_ascii_uppercase();
    let heading = format!("{label_upper} for {cmd_name}");
    let extracted = extract_arg_values(field.entry, &field.base_args);
    let filter = field.text.trim();

    if field.editing_new_worktree {
        return CommandPickerView {
            heading,
            heading_right: None,
            count: 0,
            rows: Vec::new(),
            selected: 0,
            empty_message: None,
            text_prompt: Some((
                "‹NAME›".to_owned(),
                "type a new worktree name and press ⏎".to_owned(),
            )),
        };
    }

    match &field.kind {
        CommandPickerKind::Text {
            arg_id,
            placeholder,
            ..
        } => {
            let help = field
                .entry
                .args
                .iter()
                .find(|a| a.id == *arg_id)
                .and_then(|a| a.help.clone())
                .unwrap_or_default();
            CommandPickerView {
                heading,
                heading_right: None,
                count: 0,
                rows: Vec::new(),
                selected: 0,
                empty_message: None,
                text_prompt: Some((placeholder.clone(), help)),
            }
        }
        CommandPickerKind::PossibleValues { arg_id } => {
            let spec = field.entry.args.iter().find(|a| a.id == *arg_id);
            let current = extracted
                .values
                .get(arg_id)
                .and_then(|v| v.last())
                .map(String::as_str);
            let default = spec.and_then(|s| s.default.as_deref());
            let mut rows = Vec::new();
            if let Some(spec) = spec {
                for value in &spec.possible_values {
                    if !filter.is_empty()
                        && match_field(filter, value, FieldKind::Identity).is_none()
                    {
                        continue;
                    }
                    let is_default = default == Some(value.as_str());
                    let checked = match current {
                        Some(cur) => cur == value,
                        None => is_default,
                    };
                    rows.push(CommandPickerOption {
                        value: value.clone(),
                        label: value.clone(),
                        right: if is_default {
                            "default".to_owned()
                        } else {
                            String::new()
                        },
                        right_faint: true,
                        state_slot: None,
                        checked,
                        agent_status: None,
                        is_new_worktree: false,
                    });
                }
            }
            let count = rows.len();
            let empty_message = rows
                .is_empty()
                .then(|| ("no matching value".to_owned(), false));
            CommandPickerView {
                heading,
                heading_right: None,
                count,
                rows,
                selected: 0,
                empty_message,
                text_prompt: None,
            }
        }
        CommandPickerKind::Flags => {
            let mut rows = Vec::new();
            for spec in field
                .entry
                .args
                .iter()
                .filter(|a| a.domain == Domain::Flag && !is_session_name_arg(a))
            {
                let flag = arg_flag_text(spec);
                let help = flag_override_help(field.entry, spec)
                    .unwrap_or_else(|| spec.help.clone().unwrap_or_default());
                if !filter.is_empty()
                    && match_field(filter, &flag, FieldKind::Identity).is_none()
                    && match_field(filter, &help, FieldKind::Prose).is_none()
                {
                    continue;
                }
                rows.push(CommandPickerOption {
                    value: spec.id.clone(),
                    label: flag,
                    right: help,
                    right_faint: false,
                    state_slot: None,
                    checked: extracted.flags.contains(&spec.id),
                    agent_status: None,
                    is_new_worktree: false,
                });
            }
            let count = rows.len();
            let empty_message = rows
                .is_empty()
                .then(|| ("no matching flag".to_owned(), false));
            CommandPickerView {
                heading,
                heading_right: Some(HeadingNote::Faint("space toggles".to_owned())),
                count,
                rows,
                selected: 0,
                empty_message,
                text_prompt: None,
            }
        }
        CommandPickerKind::Negatable { positive_id } => {
            let state = extracted
                .negatables
                .get(positive_id)
                .copied()
                .unwrap_or(NegatableState::Default);
            let spec = field.entry.args.iter().find(|a| a.id == *positive_id);
            let flag_name = spec.map(arg_flag_text).unwrap_or_default();
            let neg_name = spec
                .and_then(|s| s.long.as_deref())
                .map(|l| format!("--no-{l}"))
                .unwrap_or_default();
            let options = [
                (
                    "default",
                    "default",
                    "leave unset",
                    state == NegatableState::Default,
                ),
                ("on", "on", flag_name.as_str(), state == NegatableState::On),
                (
                    "off",
                    "off",
                    neg_name.as_str(),
                    state == NegatableState::Off,
                ),
            ];
            let mut rows = Vec::new();
            for (val, label, right, checked) in options {
                if !filter.is_empty() && match_field(filter, label, FieldKind::Identity).is_none() {
                    continue;
                }
                rows.push(CommandPickerOption {
                    value: val.to_owned(),
                    label: label.to_owned(),
                    right: right.to_owned(),
                    right_faint: true,
                    state_slot: None,
                    checked,
                    agent_status: None,
                    is_new_worktree: false,
                });
            }
            let count = rows.len();
            CommandPickerView {
                heading,
                heading_right: None,
                count,
                rows,
                selected: 0,
                empty_message: None,
                text_prompt: None,
            }
        }
        CommandPickerKind::AgentRef { arg_id } => {
            let current = extracted
                .values
                .get(arg_id)
                .and_then(|v| v.last())
                .map(String::as_str);
            let mut ordered: Vec<&Candidate> = cards.iter().collect();
            if let Some(tid) = target_id {
                ordered.sort_by_key(|card| usize::from(card.id != tid));
            }
            let mut rows = Vec::new();
            for card in ordered {
                if !filter.is_empty()
                    && match_field(filter, &card.label, FieldKind::Identity).is_none()
                    && match_field(filter, &card.target, FieldKind::Identity).is_none()
                    && match_field(filter, &card.kind, FieldKind::Identity).is_none()
                    && match_field(filter, &card.worktree, FieldKind::Identity).is_none()
                {
                    continue;
                }
                let right = if card.worktree.is_empty() {
                    card.description.clone()
                } else {
                    card.worktree.clone()
                };
                rows.push(CommandPickerOption {
                    value: card.target.clone(),
                    label: card.label.clone(),
                    right,
                    right_faint: false,
                    state_slot: None,
                    checked: current == Some(card.target.as_str()),
                    agent_status: Some((card.status_head, card.kind.clone())),
                    is_new_worktree: false,
                });
            }
            let count = rows.len();
            let empty_message = rows.is_empty().then(|| {
                let msg = if cards.is_empty() {
                    "no live agents".to_owned()
                } else {
                    "no matching agent".to_owned()
                };
                (msg, false)
            });
            CommandPickerView {
                heading,
                heading_right: None,
                count,
                rows,
                selected: 0,
                empty_message,
                text_prompt: None,
            }
        }
        CommandPickerKind::Worktree { arg_id, allow_new } => {
            let current = extracted
                .values
                .get(arg_id)
                .and_then(|v| v.last())
                .map(String::as_str);
            let push_new_worktree = |rows: &mut Vec<CommandPickerOption>| {
                if *allow_new {
                    let new_label = "+ new name…";
                    if filter.is_empty()
                        || match_field(filter, new_label, FieldKind::Identity).is_some()
                    {
                        rows.push(CommandPickerOption {
                            value: String::new(),
                            label: new_label.to_owned(),
                            right: "type a new worktree name".to_owned(),
                            right_faint: true,
                            state_slot: None,
                            checked: false,
                            agent_status: None,
                            is_new_worktree: true,
                        });
                    }
                }
            };
            match &field.completer_state {
                CompleterLoadState::Idle => {
                    let mut rows = Vec::new();
                    push_new_worktree(&mut rows);
                    let count = rows.len();
                    CommandPickerView {
                        heading,
                        heading_right: None,
                        count,
                        rows,
                        selected: 0,
                        empty_message: None,
                        text_prompt: None,
                    }
                }
                CompleterLoadState::Loading { slow, .. } => {
                    let mut rows = Vec::new();
                    push_new_worktree(&mut rows);
                    let count = rows.len();
                    let (heading_right, empty_message) = if rows.is_empty() {
                        (None, slow.then(|| ("reading worktrees…".to_owned(), false)))
                    } else {
                        (
                            slow.then(|| HeadingNote::Faint("reading worktrees…".to_owned())),
                            None,
                        )
                    };
                    CommandPickerView {
                        heading,
                        heading_right,
                        count,
                        rows,
                        selected: 0,
                        empty_message,
                        text_prompt: None,
                    }
                }
                CompleterLoadState::Failed(err) => {
                    let hint = failed_completer_type_hint(field.entry, arg_id);
                    CommandPickerView {
                        heading,
                        heading_right: None,
                        count: 0,
                        rows: Vec::new(),
                        selected: 0,
                        empty_message: Some((format!("✗ worktrees: {err} · {hint}"), true)),
                        text_prompt: None,
                    }
                }
                CompleterLoadState::Ready(candidates) => {
                    let mut rows = Vec::new();
                    let visible_candidates: Vec<&CompleteCandidate> =
                        candidates.iter().filter(|c| !c.hidden).collect();
                    for item in &visible_candidates {
                        let unknown_verdict = WorktreeStateWord {
                            landed: LandedVerdict::Unknown,
                            dirty: false,
                            external: false,
                        };
                        let state = match &field.worktree_verdicts {
                            WorktreeVerdictState::Loading => String::new(),
                            WorktreeVerdictState::Ready(map) => map
                                .get(&item.value)
                                .copied()
                                .unwrap_or(unknown_verdict)
                                .to_string(),
                            WorktreeVerdictState::Failed => unknown_verdict.to_string(),
                        };
                        let holders = worktree_holders(&item.value, cards, groups);
                        let meta = [state.as_str(), holders.as_str()]
                            .into_iter()
                            .filter(|part| !part.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · ");
                        if !filter.is_empty()
                            && match_field(filter, &item.value, FieldKind::Identity).is_none()
                            && match_field(filter, &meta, FieldKind::Prose).is_none()
                            && item
                                .help
                                .as_deref()
                                .is_none_or(|h| match_field(filter, h, FieldKind::Prose).is_none())
                        {
                            continue;
                        }
                        rows.push(CommandPickerOption {
                            value: item.value.clone(),
                            label: item.value.clone(),
                            right: holders,
                            right_faint: false,
                            state_slot: Some(state),
                            checked: current == Some(item.value.as_str()),
                            agent_status: None,
                            is_new_worktree: false,
                        });
                    }
                    push_new_worktree(&mut rows);
                    let count = rows.len();
                    let (heading_right, empty_message) = if rows.is_empty() {
                        let msg = if filter.is_empty() || visible_candidates.is_empty() {
                            "no worktrees".to_owned()
                        } else {
                            "no matching worktree".to_owned()
                        };
                        (None, Some((msg, false)))
                    } else if visible_candidates.is_empty() {
                        (Some(HeadingNote::Faint("no worktrees".to_owned())), None)
                    } else if field.worktree_verdicts == WorktreeVerdictState::Loading {
                        (Some(HeadingNote::Muted("reading state…".to_owned())), None)
                    } else {
                        (None, None)
                    };
                    CommandPickerView {
                        heading,
                        heading_right,
                        count,
                        rows,
                        selected: 0,
                        empty_message,
                        text_prompt: None,
                    }
                }
            }
        }
        CommandPickerKind::Completer { arg_id, completer } => {
            let label = completer.label();
            let current = extracted
                .values
                .get(arg_id)
                .and_then(|v| v.last())
                .map(String::as_str);
            match &field.completer_state {
                CompleterLoadState::Idle => CommandPickerView {
                    heading,
                    heading_right: None,
                    count: 0,
                    rows: Vec::new(),
                    selected: 0,
                    empty_message: None,
                    text_prompt: None,
                },
                CompleterLoadState::Loading { slow, .. } => CommandPickerView {
                    heading,
                    heading_right: None,
                    count: 0,
                    rows: Vec::new(),
                    selected: 0,
                    empty_message: slow.then(|| (format!("reading {label}…"), false)),
                    text_prompt: None,
                },
                CompleterLoadState::Failed(err) => {
                    let hint = failed_completer_type_hint(field.entry, arg_id);
                    CommandPickerView {
                        heading,
                        heading_right: None,
                        count: 0,
                        rows: Vec::new(),
                        selected: 0,
                        empty_message: Some((format!("✗ {label}: {err} · {hint}"), true)),
                        text_prompt: None,
                    }
                }
                CompleterLoadState::Ready(candidates) => {
                    let mut rows = Vec::new();
                    for item in candidates.iter().filter(|c| !c.hidden) {
                        if !filter.is_empty()
                            && match_field(filter, &item.value, FieldKind::Identity).is_none()
                            && item
                                .help
                                .as_deref()
                                .is_none_or(|h| match_field(filter, h, FieldKind::Prose).is_none())
                        {
                            continue;
                        }
                        rows.push(CommandPickerOption {
                            value: item.value.clone(),
                            label: item.value.clone(),
                            right: item.help.clone().unwrap_or_default(),
                            right_faint: false,
                            state_slot: None,
                            checked: current == Some(item.value.as_str()),
                            agent_status: None,
                            is_new_worktree: false,
                        });
                    }
                    let count = rows.len();
                    let empty_message = if rows.is_empty() {
                        if candidates.is_empty() {
                            Some((format!("no {label}"), false))
                        } else {
                            Some((format!("no matching {label}"), false))
                        }
                    } else {
                        None
                    };
                    CommandPickerView {
                        heading,
                        heading_right: None,
                        count,
                        rows,
                        selected: 0,
                        empty_message,
                        text_prompt: None,
                    }
                }
            }
        }
        CommandPickerKind::MoreOptions => {
            let mut rows = Vec::new();
            for arg_id in hidden_options {
                let Some(spec) = field.entry.args.iter().find(|a| a.id == *arg_id) else {
                    continue;
                };
                let label = arg_flag_text(spec);
                let help = spec.help.clone().unwrap_or_default();
                if !filter.is_empty()
                    && match_field(filter, &label, FieldKind::Identity).is_none()
                    && match_field(filter, &help, FieldKind::Prose).is_none()
                {
                    continue;
                }
                rows.push(CommandPickerOption {
                    value: spec.id.clone(),
                    label,
                    right: help,
                    right_faint: false,
                    state_slot: None,
                    checked: false,
                    agent_status: None,
                    is_new_worktree: false,
                });
            }
            let count = rows.len();
            let empty_message = rows
                .is_empty()
                .then(|| ("no matching option".to_owned(), false));
            CommandPickerView {
                heading,
                heading_right: None,
                count,
                rows,
                selected: 0,
                empty_message,
                text_prompt: None,
            }
        }
    }
}

fn flag_override_help(entry: &CatalogEntry, spec: &ArgSpec) -> Option<String> {
    let rule = entry
        .flag_overrides
        .iter()
        .find(|rule| rule.arg_id == spec.id)?;
    let desc = match rule.run {
        RunKind::Terminal {
            after: TerminalAfter::Return,
        }
        | RunKind::Terminal {
            after: TerminalAfter::CloseOnSuccess,
        } => "runs in this terminal",
        RunKind::Output => "shows output here",
        RunKind::Stream => "streams output here",
        RunKind::Act => "runs as an act",
        RunKind::OpenNew => "opens New",
        RunKind::OpenKeys => "opens Keys",
    };
    Some(desc.to_owned())
}

fn worktree_holders(name: &str, cards: &[Candidate], groups: &[RoomGroup]) -> String {
    let group = groups
        .iter()
        .find(|g| !g.root_lane && g.kind == SidebarWorktreeKind::Worktree && g.label == name)
        .or_else(|| {
            groups.iter().find(|g| {
                !g.root_lane
                    && g.kind == SidebarWorktreeKind::Channel
                    && g.worktree_backed
                    && g.label == name
            })
        });
    let holders: Vec<&Candidate> = cards.iter().filter(|c| c.worktree == name).collect();
    let team = group.and_then(|g| g.team.as_deref());
    if let Some(team) = team
        && holders.iter().all(|c| c.team.as_deref() == Some(team))
    {
        return format!("team {team}");
    }
    match holders.as_slice() {
        [] => String::new(),
        [only] => only.label.clone(),
        [first, rest @ ..] => format!("{} +{}", first.label, rest.len()),
    }
}

pub(super) fn preview_args_for_field(
    field: &CommandFieldState,
    view: &CommandPickerView,
) -> Vec<String> {
    if field.is_text_editor() {
        if !field.touched {
            return field.base_args.clone();
        }
        let edit = text_edit_for_field(field);
        return match edit {
            Some(edit) => rewrite_command_argv(field.entry, &field.base_args, &edit),
            None => field.base_args.clone(),
        };
    }

    match &field.kind {
        CommandPickerKind::Flags | CommandPickerKind::MoreOptions => field.base_args.clone(),
        CommandPickerKind::PossibleValues { arg_id }
        | CommandPickerKind::AgentRef { arg_id }
        | CommandPickerKind::Worktree { arg_id, .. }
        | CommandPickerKind::Completer { arg_id, .. } => {
            let Some(opt) = view.selected_row() else {
                return field.base_args.clone();
            };
            if opt.is_new_worktree {
                return field.base_args.clone();
            }
            let is_default = matches!(field.kind, CommandPickerKind::PossibleValues { .. })
                && field
                    .entry
                    .args
                    .iter()
                    .find(|a| a.id == *arg_id)
                    .and_then(|a| a.default.as_deref())
                    == Some(opt.value.as_str());
            rewrite_command_argv(
                field.entry,
                &field.base_args,
                &CommandArgEdit::SetValue {
                    arg_id: arg_id.clone(),
                    value: (!is_default).then(|| opt.value.clone()),
                },
            )
        }
        CommandPickerKind::Negatable { positive_id } => {
            let Some(opt) = view.selected_row() else {
                return field.base_args.clone();
            };
            let state = match opt.value.as_str() {
                "on" => NegatableState::On,
                "off" => NegatableState::Off,
                _ => NegatableState::Default,
            };
            rewrite_command_argv(
                field.entry,
                &field.base_args,
                &CommandArgEdit::SetNegatable {
                    positive_id: positive_id.clone(),
                    state,
                },
            )
        }
        CommandPickerKind::Text { .. } => field.base_args.clone(),
    }
}

pub(super) fn text_edit_for_field(field: &CommandFieldState) -> Option<CommandArgEdit> {
    let trimmed = field.text.trim();
    match &field.kind {
        CommandPickerKind::Text {
            arg_id,
            multiple,
            is_passthrough,
            ..
        } => {
            if *is_passthrough {
                let words = lex_spanned(trimmed)
                    .words
                    .into_iter()
                    .map(|w| w.word)
                    .collect();
                Some(CommandArgEdit::SetPassthrough { words })
            } else if *multiple {
                let words = lex_spanned(trimmed)
                    .words
                    .into_iter()
                    .map(|w| w.word)
                    .collect();
                Some(CommandArgEdit::SetMultiple {
                    arg_id: arg_id.clone(),
                    values: words,
                })
            } else {
                Some(CommandArgEdit::SetValue {
                    arg_id: arg_id.clone(),
                    value: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                })
            }
        }
        CommandPickerKind::Worktree { arg_id, .. }
        | CommandPickerKind::Completer { arg_id, .. } => Some(CommandArgEdit::SetValue {
            arg_id: arg_id.clone(),
            value: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
        }),
        _ => None,
    }
}

pub(super) struct CommandCompleterResult {
    pub(super) request_id: u64,
    pub(super) outcome: Result<Vec<CompleteCandidate>, String>,
}

struct CompleterWorkerRequest {
    request_id: u64,
    completer: CompleterId,
}

struct CompleterWorker {
    req_tx: mpsc::Sender<CompleterWorkerRequest>,
    res_rx: mpsc::Receiver<CommandCompleterResult>,
}

pub(super) struct CommandCompleterLoader {
    workspace: Option<ResolvedWorkspace>,
    paths: Option<StatePaths>,
    runtime: Option<RuntimePaths>,
    project_root: Option<PathBuf>,
    worker: Option<CompleterWorker>,
    in_flight_request_id: Option<u64>,
    immediate_result: Option<CommandCompleterResult>,
}

impl CommandCompleterLoader {
    pub(super) fn new(
        workspace: Option<ResolvedWorkspace>,
        paths: Option<StatePaths>,
        runtime: Option<RuntimePaths>,
        project_root: Option<PathBuf>,
    ) -> Self {
        Self {
            workspace,
            paths,
            runtime,
            project_root,
            worker: None,
            in_flight_request_id: None,
            immediate_result: None,
        }
    }

    fn ensure_worker(&mut self) -> Result<&CompleterWorker, String> {
        if self.worker.is_none() {
            let workspace = self.workspace.clone();
            let paths = self.paths.clone();
            let runtime = self.runtime.clone();
            let project_root = self.project_root.clone();
            let (req_tx, req_rx) = mpsc::channel::<CompleterWorkerRequest>();
            let (res_tx, res_rx) = mpsc::channel::<CommandCompleterResult>();
            std::thread::Builder::new()
                .name("rimz-palette-completer".to_owned())
                .spawn(move || {
                    while let Ok(mut req) = req_rx.recv() {
                        while let Ok(newer) = req_rx.try_recv() {
                            req = newer;
                        }
                        let ctx = match (&workspace, &paths, &runtime) {
                            (Some(ws), Some(p), Some(rt)) => {
                                match CompletionCtx::for_room(ws.clone(), p.clone(), rt.clone()) {
                                    Ok(ctx) => ctx,
                                    Err(err) => {
                                        if res_tx
                                            .send(CommandCompleterResult {
                                                request_id: req.request_id,
                                                outcome: Err(err.to_string()),
                                            })
                                            .is_err()
                                        {
                                            break;
                                        }
                                        continue;
                                    }
                                }
                            }
                            _ => {
                                let mut ctx = CompletionCtx::default();
                                if let Some(root) = project_root.as_ref() {
                                    ctx = ctx.with_project_root(root.clone());
                                }
                                ctx
                            }
                        };
                        let outcome = complete::candidates(req.completer, &ctx)
                            .map_err(|err| err.to_string());
                        if res_tx
                            .send(CommandCompleterResult {
                                request_id: req.request_id,
                                outcome,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .map_err(|err| err.to_string())?;
            self.worker = Some(CompleterWorker { req_tx, res_rx });
        }
        self.worker
            .as_ref()
            .ok_or_else(|| "completer worker unavailable".to_owned())
    }

    pub(super) fn request(&mut self, request_id: u64, completer: CompleterId) {
        self.immediate_result = None;
        let send_once = |loader: &mut Self| -> Result<(), String> {
            let worker = loader.ensure_worker()?;
            worker
                .req_tx
                .send(CompleterWorkerRequest {
                    request_id,
                    completer,
                })
                .map_err(|err| err.to_string())
        };
        if send_once(self).is_err() {
            self.worker = None;
            if let Err(err) = send_once(self) {
                self.in_flight_request_id = None;
                self.immediate_result = Some(CommandCompleterResult {
                    request_id,
                    outcome: Err(err),
                });
                return;
            }
        }
        self.in_flight_request_id = Some(request_id);
    }

    pub(super) fn is_busy(&self) -> bool {
        self.in_flight_request_id.is_some() || self.immediate_result.is_some()
    }

    pub(super) fn cancel(&mut self) {
        self.in_flight_request_id = None;
        self.immediate_result = None;
    }

    pub(super) fn poll(&mut self) -> Option<CommandCompleterResult> {
        if let Some(result) = self.immediate_result.take() {
            return Some(result);
        }
        let worker = self.worker.as_ref()?;
        loop {
            match worker.res_rx.try_recv() {
                Ok(result) => {
                    if self.in_flight_request_id == Some(result.request_id) {
                        self.in_flight_request_id = None;
                        return Some(result);
                    }
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.in_flight_request_id = None;
                    return None;
                }
            }
        }
    }
}

pub(super) struct WorktreeVerdictResult {
    pub(super) request_id: u64,
    pub(super) outcome: Result<BTreeMap<String, WorktreeStateWord>, String>,
}

struct WorktreeVerdictWorker {
    req_tx: mpsc::Sender<u64>,
    res_rx: mpsc::Receiver<WorktreeVerdictResult>,
}

pub(super) struct WorktreeVerdictLoader {
    project_root: PathBuf,
    worker: Option<WorktreeVerdictWorker>,
    in_flight_request_id: Option<u64>,
    immediate_result: Option<WorktreeVerdictResult>,
}

impl WorktreeVerdictLoader {
    pub(super) fn new(project_root: PathBuf) -> Self {
        Self {
            project_root,
            worker: None,
            in_flight_request_id: None,
            immediate_result: None,
        }
    }

    fn ensure_worker(&mut self) -> Result<&WorktreeVerdictWorker, String> {
        if self.worker.is_none() {
            let project_root = self.project_root.clone();
            let (req_tx, req_rx) = mpsc::channel::<u64>();
            let (res_tx, res_rx) = mpsc::channel::<WorktreeVerdictResult>();
            std::thread::Builder::new()
                .name("rimz-palette-wt-verdicts".to_owned())
                .spawn(move || {
                    while let Ok(mut request_id) = req_rx.recv() {
                        while let Ok(newer) = req_rx.try_recv() {
                            request_id = newer;
                        }
                        let outcome =
                            rimz::worktree::inspect_owned(&project_root, &ProtectionSet::default())
                                .map(|entries| {
                                    entries
                                        .iter()
                                        .map(|entry| {
                                            (
                                                entry.managed.marker.name.clone(),
                                                WorktreeStateWord::from_inspected(entry),
                                            )
                                        })
                                        .collect()
                                })
                                .map_err(|err| err.to_string());
                        if res_tx
                            .send(WorktreeVerdictResult {
                                request_id,
                                outcome,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .map_err(|err| err.to_string())?;
            self.worker = Some(WorktreeVerdictWorker { req_tx, res_rx });
        }
        self.worker
            .as_ref()
            .ok_or_else(|| "worktree verdict worker unavailable".to_owned())
    }

    pub(super) fn request(&mut self, request_id: u64) {
        self.immediate_result = None;
        let send_once = |loader: &mut Self| -> Result<(), String> {
            let worker = loader.ensure_worker()?;
            worker
                .req_tx
                .send(request_id)
                .map_err(|err| err.to_string())
        };
        if send_once(self).is_err() {
            self.worker = None;
            if let Err(err) = send_once(self) {
                self.in_flight_request_id = None;
                self.immediate_result = Some(WorktreeVerdictResult {
                    request_id,
                    outcome: Err(err),
                });
                return;
            }
        }
        self.in_flight_request_id = Some(request_id);
    }

    pub(super) fn is_busy(&self) -> bool {
        self.in_flight_request_id.is_some() || self.immediate_result.is_some()
    }

    pub(super) fn cancel(&mut self) {
        self.in_flight_request_id = None;
        self.immediate_result = None;
    }

    pub(super) fn poll(&mut self) -> Option<WorktreeVerdictResult> {
        if let Some(result) = self.immediate_result.take() {
            return Some(result);
        }
        let worker = self.worker.as_ref()?;
        loop {
            match worker.res_rx.try_recv() {
                Ok(result) => {
                    if self.in_flight_request_id == Some(result.request_id) {
                        self.in_flight_request_id = None;
                        return Some(result);
                    }
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    if let Some(request_id) = self.in_flight_request_id.take() {
                        return Some(WorktreeVerdictResult {
                            request_id,
                            outcome: Err("worktree verdict worker disconnected".to_owned()),
                        });
                    }
                    return None;
                }
            }
        }
    }
}
