//! `rimz transcript` — inspect agent and channel conversations from local logs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;

use anyhow::{Context, Result, bail};
use clap::Args;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::Serialize;

use super::{GlobalFlags, current_channel};
use crate::cli::render;
use crate::cli::render::prose::Prose;
use rimz::address::LaneSelector;
use rimz::ids::{AgentKind, AgentSessionId, AskId, LaneName};
use rimz::transcript::{AskOption, AskQuestion, EntryOrigin, TranscriptEntry, TranscriptKind};
use rimz::workspace::WorkspaceResolver;

const DEFAULT_TAIL_ENTRIES: usize = 20;

#[derive(Debug, Args)]
pub struct TranscriptArgs {
    /// What to read: '#channel', @handle[#channel], @all, a session id, or run_<id>. Omitted: your
    /// current channel. Quote a leading #.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::transcript_targets
    ))]
    target: Option<String>,
    /// Channel for a target that names none.
    #[arg(
        short = 'w',
        long,
        add = clap_complete::ArgValueCandidates::new(crate::cli::complete::worktrees)
    )]
    worktree: Option<String>,
    /// Keep the last N entries (a thread keeps its opening message).
    #[arg(short = 'n', long, visible_alias = "tail", value_name = "N")]
    last: Option<usize>,
    /// Print new entries as they land.
    #[arg(short = 'f', long, conflicts_with = "all")]
    follow: bool,
    /// Include all retained history, including prior sessions.
    #[arg(long)]
    all: bool,
    /// Emit JSON.
    #[arg(long)]
    json: bool,
    /// Render pure arrival order instead of grouping replies into threads.
    #[arg(long)]
    flat: bool,
}

#[derive(Serialize)]
pub(crate) struct AskView {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub options: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct ChatView {
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    focus: Option<String>,
    pub entries: Vec<ChatLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived_count: Option<usize>,
    #[serde(skip_serializing_if = "is_false")]
    older_omitted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ChatLine {
    pub from: String,
    pub origin: EntryOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<jiff::Timestamp>,
    /// When the line reached the agent, for a line stamped with its creation time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<jiff::Timestamp>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reply_to: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<rimz::transcript::AskQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<rimz::transcript::AskAnswer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<StageLine>,
}

impl ChatLine {
    /// When RimZ learned of this line: delivery for a message that waited, else its own time.
    fn arrived_at(&self) -> Option<jiff::Timestamp> {
        self.delivered_at.or(self.at)
    }
}

/// A `rimz teams flip`, carried as a conversation line whose `text` is the note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct StageLine {
    team: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    by: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

type AgentKey = (AgentKind, AgentSessionId);

#[derive(Clone, Debug)]
pub(crate) struct RenderEntry {
    source: LineSource,
    pub(crate) chat: ChatLine,
}

#[derive(Clone, Debug)]
struct SenderIdentity {
    kind: AgentKind,
    base_handle: String,
}

#[derive(Clone, Debug)]
enum LineSource {
    Log {
        kind: TranscriptKind,
        agent: AgentKey,
        sender: Option<SenderIdentity>,
        id: Option<AskId>,
        /// The turn's latest-opener fallback pointed at a hidden harness
        /// opener, so no older visible opener may stand in for it.
        opener_hidden: bool,
    },
    Stage,
}

impl RenderEntry {
    fn kind(&self) -> Option<TranscriptKind> {
        match &self.source {
            LineSource::Log { kind, .. } => Some(*kind),
            LineSource::Stage => None,
        }
    }

    fn agent(&self) -> Option<&AgentKey> {
        match &self.source {
            LineSource::Log { agent, .. } => Some(agent),
            LineSource::Stage => None,
        }
    }

    fn sender(&self) -> Option<&SenderIdentity> {
        match &self.source {
            LineSource::Log { sender, .. } => sender.as_ref(),
            LineSource::Stage => None,
        }
    }

    fn sender_base_handle(&self) -> &str {
        self.sender().map_or_else(
            || chat::base_handle(&self.chat.from),
            |sender| sender.base_handle.as_str(),
        )
    }

    fn is_harness(&self) -> bool {
        matches!(self.chat.origin, EntryOrigin::Harness)
    }

    fn is_stage(&self) -> bool {
        matches!(self.source, LineSource::Stage)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hidden {
    Show,
    Skip,
}

impl Hidden {
    pub(crate) fn for_json(json: bool) -> Self {
        if json { Self::Show } else { Self::Skip }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewMode {
    hidden: Hidden,
    flat: bool,
    since: jiff::Timestamp,
}

#[derive(Clone, Debug)]
struct Identity {
    base_handle: String,
    channel: Option<LaneName>,
    name: Option<String>,
    profile: Option<String>,
    role: Option<String>,
    last_at: jiff::Timestamp,
    rich: bool,
    child: bool,
}

impl Identity {
    fn lane_label(&self) -> Option<&str> {
        self.channel.as_ref().map(LaneName::as_str)
    }
}

#[derive(Clone, Debug)]
struct FocusTiming {
    registered_at: Option<jiff::Timestamp>,
    turn_started_at: Option<jiff::Timestamp>,
}

#[derive(Clone, Debug)]
struct Scope {
    channel: Option<String>,
    focus: Option<String>,
    focus_keys: Option<BTreeSet<AgentKey>>,
    live_focus: Option<FocusTiming>,
    include_channel: bool,
}

impl Scope {
    fn for_channel(channel: Option<String>) -> Self {
        Self {
            include_channel: channel.is_none(),
            channel,
            focus: None,
            focus_keys: None,
            live_focus: None,
        }
    }

    fn lane_label(&self) -> Option<&str> {
        self.channel.as_deref()
    }
}

mod ask_card;
mod chat;
mod follow;
mod layout;
mod scope;
mod thread;

use chat::{format_marker_when, render_entry_for_flip, render_entry_for_log_entry};
pub(crate) use follow::{finish_render, follow};
use scope::{
    PinnedAgent, build_identities, channel_matches, compare_optional_timestamps, dedup_asks,
    entry_in_scope, entry_matches_focus, live_agents, live_agents_in, live_boundary, resolve_scope,
    sender_matches_focus,
};
use thread::entries_for_view;
#[cfg(test)]
use {chat::*, follow::*, scope::*, thread::*};
pub fn run(args: TranscriptArgs, globals: &GlobalFlags) -> Result<()> {
    let workspace =
        resolve_view_workspace(args.target.as_deref(), args.worktree.as_deref(), globals)?;
    super::require_existing_store(&workspace)?;
    if args.follow {
        return follow(
            &workspace,
            args.target.as_deref(),
            args.worktree.as_deref(),
            transcript_tail(args.last, args.json),
            args.all,
            args.json,
            args.flat,
            args.last.is_none() && !args.json,
        );
    }
    let paths = rimz::StatePaths::for_project_root(&workspace.project_root)
        .context("preparing state paths")?;
    let mut view = chat_view_with_mode(
        &workspace,
        &paths,
        args.target.as_deref(),
        args.worktree.as_deref(),
        transcript_tail(args.last, args.json),
        args.all,
        ViewMode {
            hidden: Hidden::for_json(args.json),
            flat: args.flat,
            since: rimz::transcript::recent_floor(),
        },
    )?;
    let selected = selected_lines(&view);
    if selected.is_empty() {
        write_empty_chat(
            args.json,
            view.empty_message
                .as_deref()
                .unwrap_or("No conversation recorded yet."),
            view.older_omitted,
        )?;
    } else if args.json {
        render::json_pretty(&ChatView {
            channel: view.channel.clone(),
            focus: view.focus.clone(),
            entries: selected,
            archived_count: (view.archived_hidden > 0).then_some(view.archived_hidden),
            older_omitted: view.older_omitted,
        })?;
    } else {
        let tz = super::machine_config().time_zone();
        let prose = Prose::for_stdout();
        let mut out = render::out();
        render_lines_to(&mut out, &view, &tz, prose)?;
        write_default_bound_hint(&view, args.last)?;
        if view.archived_hidden > 0 && selected.len() == view.entries.len() {
            // The archive hint already names the `--all` command, so it covers older history too.
            view.older_omitted = false;
            write_archive_hint(
                view.archived_hidden,
                view.newest_archived_at,
                &tz,
                &args,
                globals,
            )?;
        }
    }
    if !args.json {
        write_older_history_hint(
            &view,
            &transcript_command(args.target.as_deref(), args.worktree.as_deref()),
            globals.root.as_deref(),
        )?;
    }
    Ok(())
}

fn transcript_tail(last: Option<usize>, json: bool) -> Option<usize> {
    match last {
        Some(0) => None,
        Some(n) => Some(n),
        None if json => None,
        None => Some(DEFAULT_TAIL_ENTRIES),
    }
}

fn default_bound_hint(view: &RenderedChat, last: Option<usize>) -> Option<String> {
    if last.is_some() {
        return None;
    }
    let total = display_count(&thread::assemble_threads(
        &view.entries,
        view.archive_prefix,
        view.flat,
    ));
    let shown = display_count(&entries_for_view(view));
    (shown < total).then(|| format!("⋯ last {shown} of {total} entries · -n 0 for all"))
}

fn write_default_bound_hint(view: &RenderedChat, last: Option<usize>) -> Result<()> {
    if let Some(hint) = default_bound_hint(view, last) {
        writeln!(
            render::err(),
            "{}",
            render::paint(render::palette::faint(), &hint)
        )?;
    }
    Ok(())
}

/// The workspace a view reads: the participant's own, unless the view names a
/// channel that workspace has neither a conversation nor a live agent for and
/// exactly one other known workspace does. `--root` pins the participant's
/// workspace.
pub(crate) fn resolve_view_workspace(
    target: Option<&str>,
    worktree: Option<&str>,
    globals: &GlobalFlags,
) -> Result<rimz::ResolvedWorkspace> {
    let current = WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
    if globals.root.is_some() {
        return Ok(current);
    }
    let Some(channel) = requested_channel(target, worktree) else {
        return Ok(current);
    };
    let selector = LaneSelector::parse(Some(&channel));
    let Some(lane) = selector.name().filter(|_| !selector.is_trunk()).cloned() else {
        return Ok(current);
    };
    let paths = rimz::StatePaths::for_project_root(&current.project_root)
        .context("preparing state paths")?;
    let current_has = live_agents(
        crate::cli::open_existing_store(&current)
            .ok()
            .flatten()
            .as_ref(),
    )
    .iter()
    .any(|agent| agent.channel.as_ref() == Some(&lane))
        || rimz::transcript::channels(&paths).is_ok_and(|channels| channels.contains(&lane));
    let candidates = if current_has {
        Vec::new()
    } else {
        rimz::transcript::workspaces_with_channel(&lane)
    };
    match channel_home(&channel, current_has, candidates)? {
        ChannelHome::Current => Ok(current),
        ChannelHome::Elsewhere(known) => Ok(WorkspaceResolver::resolve(&known.project_root, None)?),
    }
}

fn requested_channel(target: Option<&str>, worktree: Option<&str>) -> Option<String> {
    let inline = match target {
        Some(raw) if raw.starts_with('#') => Some(raw.trim_start_matches('#').to_owned()),
        Some(raw) => scope::parse_transcript_target(raw)
            .ok()
            .and_then(|(_, inline)| inline),
        None => None,
    };
    inline
        .or_else(|| worktree.map(ToOwned::to_owned))
        .filter(|channel| !channel.is_empty())
}

#[derive(Debug)]
enum ChannelHome {
    Current,
    Elsewhere(rimz::workspace::KnownWorkspace),
}

fn channel_home(
    channel: &str,
    current_has: bool,
    mut candidates: Vec<rimz::workspace::KnownWorkspace>,
) -> Result<ChannelHome> {
    if current_has {
        return Ok(ChannelHome::Current);
    }
    match candidates.len() {
        0 => Ok(ChannelHome::Current),
        1 => Ok(ChannelHome::Elsewhere(candidates.remove(0))),
        _ => {
            let roots = candidates
                .iter()
                .map(|known| known.project_root.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "#{channel} has conversations in several workspaces: {roots}; run from one of them or pass --root <path>"
            )
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RenderedChat {
    pub(crate) lane_label: Option<String>,
    pub(crate) channel: Option<String>,
    pub(crate) focus: Option<String>,
    pub(crate) entries: Vec<RenderEntry>,
    pub(crate) archive_prefix: usize,
    pub(crate) archived_hidden: usize,
    pub(crate) newest_archived_at: Option<jiff::Timestamp>,
    pub(crate) empty_message: Option<String>,
    pub(crate) last: Option<usize>,
    pub(crate) flat: bool,
    pub(crate) older_omitted: bool,
}

pub(crate) fn chat_view(
    workspace: &rimz::ResolvedWorkspace,
    target: Option<&str>,
    worktree: Option<&str>,
    last: Option<usize>,
    all: bool,
) -> Result<RenderedChat> {
    chat_view_with_hidden(workspace, target, worktree, last, all, Hidden::Skip)
}

pub(crate) fn chat_view_with_hidden(
    workspace: &rimz::ResolvedWorkspace,
    target: Option<&str>,
    worktree: Option<&str>,
    last: Option<usize>,
    all: bool,
    hidden: Hidden,
) -> Result<RenderedChat> {
    let paths = rimz::StatePaths::for_project_root(&workspace.project_root)
        .context("preparing state paths")?;
    chat_view_with_mode(
        workspace,
        &paths,
        target,
        worktree,
        last,
        all,
        ViewMode {
            hidden,
            flat: false,
            since: rimz::transcript::recent_floor(),
        },
    )
}

#[cfg(test)]
pub(crate) fn render_text_view_in_paths(
    workspace: &rimz::ResolvedWorkspace,
    paths: &rimz::StatePaths,
    target: Option<&str>,
    last: Option<usize>,
    flat: bool,
    hidden: Hidden,
) -> Result<String> {
    let view = chat_view_with_mode(
        workspace,
        paths,
        target,
        None,
        last,
        false,
        ViewMode {
            hidden,
            flat,
            since: jiff::Timestamp::UNIX_EPOCH,
        },
    )?;
    let mut out = Vec::new();
    render_lines_to(
        &mut out,
        &view,
        &jiff::tz::TimeZone::UTC,
        crate::cli::render::prose::Prose::Raw,
    )?;
    Ok(String::from_utf8(out).expect("rendered transcript is UTF-8"))
}

fn chat_view_with_mode(
    workspace: &rimz::ResolvedWorkspace,
    paths: &rimz::StatePaths,
    target: Option<&str>,
    worktree: Option<&str>,
    last: Option<usize>,
    all: bool,
    mode: ViewMode,
) -> Result<RenderedChat> {
    chat_view_for_scope(workspace, paths, target, worktree, last, all, mode, None)
}

#[expect(
    clippy::too_many_arguments,
    reason = "The follow state rides alongside the existing chat-view parameters"
)]
fn chat_view_for_scope(
    workspace: &rimz::ResolvedWorkspace,
    paths: &rimz::StatePaths,
    target: Option<&str>,
    worktree: Option<&str>,
    last: Option<usize>,
    all: bool,
    mode: ViewMode,
    pinned: Option<&mut Option<PinnedAgent>>,
) -> Result<RenderedChat> {
    let store = crate::cli::open_existing_store_at(paths.clone())?;
    let (log, older_omitted) = if all {
        (rimz::transcript::read_all(paths)?, false)
    } else {
        let read = rimz::transcript::read_since(paths, mode.since)?;
        (read.entries, read.older_omitted)
    };
    let asked_ids = log
        .iter()
        .filter(|entry| entry.entry == TranscriptKind::Ask)
        .flat_map(|entry| entry.reply_to.iter().map(ToString::to_string))
        .collect::<HashSet<_>>();
    let entries = dedup_asks(log);
    let identities = build_identities(&entries);
    let snapshot = store
        .as_ref()
        .map(rimz::Store::snapshot_cached)
        .transpose()?
        .unwrap_or_else(|| {
            rimz::store::snapshot::SidebarSnapshot::build_with_agents(
                workspace.workspace_id.clone(),
                Vec::new(),
                jiff::Timestamp::now(),
            )
        })
        .with_project_root(Some(workspace.project_root.clone()));
    let (scope, target) = match pinned {
        Some(Some(pin)) => {
            pin.expand(&snapshot);
            (pin.scope(), None)
        }
        pinned => {
            let current = current_channel(workspace, store.as_ref());
            let target = resolve_run_target(paths, target)?;
            let mut resolved = resolve_scope(
                target.as_deref(),
                worktree,
                &current.address_context(),
                &identities,
                store.as_ref(),
                &snapshot,
            )?;
            let scope = if let Some(slot) = pinned
                && let Some(focus_keys) = resolved.focus_keys.take()
            {
                let pin =
                    PinnedAgent::from_resolved(resolved, focus_keys, store.as_ref(), &snapshot)?;
                let scope = pin.scope();
                *slot = Some(pin);
                scope
            } else {
                resolved
            };
            (scope, target)
        }
    };
    if entries.is_empty() && scope.focus_keys.is_none() {
        return Ok(RenderedChat {
            lane_label: None,
            channel: None,
            focus: None,
            entries: Vec::new(),
            archive_prefix: 0,
            archived_hidden: 0,
            newest_archived_at: None,
            empty_message: Some("No conversation recorded yet.".to_owned()),
            last,
            flat: mode.flat,
            older_omitted,
        });
    }
    let live_agents = live_agents_in(&snapshot);
    let mut entries: Vec<_> = entries
        .iter()
        .filter(|entry| entry_in_scope(entry, &scope, &identities))
        .filter_map(|entry| {
            let render = render_entry_for_log_entry(entry, &identities, scope.include_channel);
            entry_matches_focus(entry, &render.chat, &scope, &identities).then_some(render)
        })
        .collect();
    let flips = store
        .as_ref()
        .and_then(|store| rimz::harness::team_stage::stage_flips(store).ok())
        .unwrap_or_default();
    entries.extend(
        flips
            .iter()
            .filter(|flip| {
                let filter = scope.channel.as_deref();
                filter.is_none()
                    || flip
                        .instance
                        .lane()
                        .is_some_and(|lane| channel_matches(Some(lane), filter))
            })
            .map(|flip| render_entry_for_flip(flip, scope.include_channel))
            .filter(|render| {
                scope.focus_keys.as_ref().is_none_or(|focus| {
                    sender_matches_focus(
                        &render.chat.from,
                        focus,
                        &identities,
                        scope.channel.as_deref(),
                    )
                })
            }),
    );
    entries.sort_by(|left, right| {
        compare_optional_timestamps(left.chat.arrived_at(), right.chat.arrived_at())
    });
    let recorded = entries.len();
    if mode.hidden == Hidden::Skip && scope.focus_keys.is_none() {
        entries = thread::hide_harness_turns(entries, &asked_ids);
    }

    if entries.is_empty() {
        let empty_message =
            empty_scope_message(&scope, target.as_deref(), recorded, jiff::Timestamp::now());
        return Ok(RenderedChat {
            lane_label: scope.lane_label().map(str::to_owned),
            channel: scope.channel,
            focus: scope.focus,
            entries: Vec::new(),
            archive_prefix: 0,
            archived_hidden: 0,
            newest_archived_at: None,
            empty_message: Some(empty_message),
            last,
            flat: mode.flat,
            older_omitted,
        });
    }

    let boundary = live_boundary(&scope, &live_agents);
    let split = archive_prefix(&entries, boundary);
    let show_archive = all || split == entries.len();
    let mut archived_hidden = 0;
    let mut newest_archived_at = None;
    let (shown, archive_prefix) = if show_archive {
        (entries, split)
    } else {
        let answers = answer_asks(entries.iter().enumerate());
        let mut current = Vec::new();
        for (index, entry) in entries.into_iter().enumerate() {
            if answers.get(&index).copied().unwrap_or(index) < split {
                archived_hidden += 1;
                if index < split {
                    newest_archived_at = newest_archived_at.max(entry.chat.arrived_at());
                }
            } else {
                current.push(entry);
            }
        }
        (current, 0)
    };

    Ok(RenderedChat {
        lane_label: scope.lane_label().map(str::to_owned),
        channel: scope.channel,
        focus: scope.focus,
        entries: shown,
        archive_prefix,
        archived_hidden,
        newest_archived_at,
        empty_message: None,
        last,
        flat: mode.flat,
        older_omitted,
    })
}

pub(crate) fn render_lines_to(
    out: &mut impl Write,
    view: &RenderedChat,
    tz: &TimeZone,
    prose: Prose,
) -> Result<()> {
    chat::render_display_chat_to(
        out,
        view.lane_label.as_deref(),
        &entries_for_view(view),
        tz,
        jiff::Timestamp::now().to_zoned_datetime(tz.clone()).date(),
        prose,
    )
}

pub(crate) fn selected_lines(view: &RenderedChat) -> Vec<ChatLine> {
    thread::selected_chat_lines(view)
}

fn render_selected_lines_to(
    out: &mut impl Write,
    view: &RenderedChat,
    source_indexes: &[usize],
    tz: &TimeZone,
    prose: Prose,
) -> Result<()> {
    let mut source_indexes: HashSet<_> = source_indexes.iter().copied().collect();
    for (answer, ask) in answer_asks(view.entries.iter().enumerate()) {
        if source_indexes.contains(&answer) {
            source_indexes.insert(ask);
        }
    }
    let entries = entries_for_view(view)
        .into_iter()
        .filter(|entry| source_indexes.contains(&entry.source_index))
        .collect::<Vec<_>>();
    chat::render_display_chat_to(
        out,
        view.lane_label.as_deref(),
        &entries,
        tz,
        jiff::Timestamp::now().to_zoned_datetime(tz.clone()).date(),
        prose,
    )
}

/// How many leading entries belong to earlier sessions: those that arrived
/// before the live boundary. A message created before the boundary and
/// delivered after it arrived in this session, so it stays in the live view.
fn archive_prefix(entries: &[RenderEntry], boundary: Option<jiff::Timestamp>) -> usize {
    match boundary {
        Some(boundary) => entries
            .iter()
            .take_while(|entry| entry.chat.arrived_at().is_some_and(|at| at < boundary))
            .count(),
        None => entries.len(),
    }
}

fn answer_asks<'a>(
    entries: impl IntoIterator<Item = (usize, &'a RenderEntry)>,
) -> HashMap<usize, usize> {
    let mut by_id = HashMap::new();
    let mut open_by_agent = HashMap::<&AgentKey, Vec<usize>>::new();
    let mut answered = HashSet::new();
    let mut pairs = HashMap::new();
    for (index, entry) in entries {
        let LineSource::Log {
            kind, agent, id, ..
        } = &entry.source
        else {
            continue;
        };
        match kind {
            TranscriptKind::Ask => {
                open_by_agent.entry(agent).or_default().push(index);
                if let Some(id) = id {
                    by_id.insert(id, index);
                }
            }
            TranscriptKind::Answer => {
                let ask = if let Some(id) = id {
                    by_id.get(id).copied().filter(|ask| !answered.contains(ask))
                } else {
                    open_by_agent.get_mut(agent).and_then(|open| {
                        while let Some(ask) = open.pop() {
                            if !answered.contains(&ask) {
                                return Some(ask);
                            }
                        }
                        None
                    })
                };
                if let Some(ask) = ask {
                    answered.insert(ask);
                    pairs.insert(index, ask);
                }
            }
            _ => {}
        }
    }
    pairs
}

fn display_answer_asks(entries: &[thread::DisplayEntry]) -> HashMap<usize, usize> {
    // Thread placement may move asks past one another; resolve in source order.
    let mut ordered = entries.iter().enumerate().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, display)| display.source_index);
    answer_asks(
        ordered
            .into_iter()
            .map(|(index, display)| (index, &display.entry)),
    )
}

fn display_count(entries: &[thread::DisplayEntry]) -> usize {
    entries.len() - display_answer_asks(entries).len()
}

fn write_empty_chat(json: bool, message: &str, older_omitted: bool) -> Result<()> {
    if json {
        let mut value = serde_json::json!({ "entries": [] });
        if older_omitted {
            value["older_omitted"] = true.into();
        }
        render::json_pretty(&value)?;
    } else {
        let mut out = render::err();
        writeln!(out, "{}", render::paint(render::palette::faint(), message))?;
    }
    Ok(())
}

fn empty_scope_message(
    scope: &Scope,
    target: Option<&str>,
    hidden: usize,
    now: jiff::Timestamp,
) -> String {
    if hidden > 0 {
        let label = scope_label(scope, target);
        let noun = if hidden == 1 { "entry" } else { "entries" };
        return format!(
            "{label} shows only RimZ traffic: {hidden} {noun} hidden (--json shows them)"
        );
    }
    if let Some(focus) = &scope.focus {
        let label = chat::render_handle(focus, scope.lane_label(), true);
        if let Some(timing) = &scope.live_focus {
            let mut message = format!("{label} has no messages yet");
            if let Some(registered_at) = timing.registered_at {
                let age =
                    render::age_label(now.duration_since(registered_at).as_secs().max(0) as u64);
                let turn = if timing.turn_started_at.is_none() {
                    ", no turn opened"
                } else {
                    ""
                };
                message.push_str(&format!(" (launched {age} ago{turn})"));
            }
            return message;
        }
        return format!("No conversation for {label} yet.");
    }
    format!("No conversation for {} yet.", scope_label(scope, target))
}

fn scope_label(scope: &Scope, target: Option<&str>) -> String {
    scope
        .lane_label()
        .map(|channel| format!("#{channel}"))
        .or_else(|| target.map(ToOwned::to_owned))
        .unwrap_or_else(|| "this room".to_owned())
}

fn resolve_run_target(paths: &rimz::StatePaths, target: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = target else {
        return Ok(None);
    };
    let selector = raw.strip_prefix('@').unwrap_or(raw);
    if selector.contains('#') {
        return Ok(Some(raw.to_owned()));
    }
    let Ok(run_id) = rimz::RunId::parse(selector) else {
        return Ok(Some(raw.to_owned()));
    };
    let record = rimz::harness::run::load(paths, &run_id)?;
    let Some(agent_id) = record.agent_id else {
        bail!("run {run_id} has not bound an agent session yet");
    };
    Ok(Some(agent_id.to_string()))
}

fn transcript_command<'a>(target: Option<&'a str>, worktree: Option<&'a str>) -> Vec<&'a str> {
    let mut command = vec!["rimz", "transcript"];
    if let Some(target) = target {
        command.push(target);
    }
    if let Some(worktree) = worktree {
        command.extend(["-w", worktree]);
    }
    command
}

fn all_history_command(command: &[&str], root: Option<&std::path::Path>) -> String {
    let root = root.map(|root| root.to_string_lossy());
    let mut command = command.to_vec();
    if let Some(root) = &root {
        command.extend(["--root", root.as_ref()]);
    }
    command.push("--all");
    super::usage::shell_command(command)
}

pub(crate) fn write_older_history_hint(
    view: &RenderedChat,
    command: &[&str],
    root: Option<&std::path::Path>,
) -> Result<()> {
    if !view.older_omitted {
        return Ok(());
    }
    let command = all_history_command(command, root);
    writeln!(
        render::err(),
        "{}",
        render::paint(
            render::palette::faint(),
            &format!("⋯ older history exists — {command}")
        )
    )?;
    Ok(())
}

fn write_archive_hint(
    hidden: usize,
    newest_archived_at: Option<jiff::Timestamp>,
    tz: &TimeZone,
    args: &TranscriptArgs,
    globals: &GlobalFlags,
) -> Result<()> {
    let entry = if hidden == 1 { "entry" } else { "entries" };
    let command = all_history_command(
        &transcript_command(args.target.as_deref(), args.worktree.as_deref()),
        globals.root.as_deref(),
    );
    let when = newest_archived_at
        .map(|at| {
            let today = jiff::Timestamp::now().to_zoned_datetime(tz.clone()).date();
            format!(" ({})", format_marker_when(at, tz, today))
        })
        .unwrap_or_default();
    let mut out = render::err();
    writeln!(
        out,
        "{}",
        render::paint(
            render::palette::faint(),
            &format!("⋯ {hidden} earlier {entry} from a prior session{when} — {command}"),
        )
    )?;
    Ok(())
}

pub(crate) fn latest_ask_view(
    workspace: &rimz::ResolvedWorkspace,
    agent: &rimz::agents::AgentState,
) -> Result<Option<AskView>> {
    if !agent.holds_open_turn() || !agent.is_awaiting_input() {
        return Ok(None);
    }
    let paths = rimz::StatePaths::for_project_root(&workspace.project_root)
        .context("preparing state paths")?;
    latest_ask_view_from_paths(&paths, agent)
}

fn latest_ask_view_from_paths(
    paths: &rimz::StatePaths,
    agent: &rimz::agents::AgentState,
) -> Result<Option<AskView>> {
    if !agent.holds_open_turn() || !agent.is_awaiting_input() {
        return Ok(None);
    }
    rimz::transcript::latest_open_ask(paths, &agent.kind, &agent.agent_id)
        .map(|entry| entry.as_ref().map(ask_view_from_entry))
        .map_err(Into::into)
}

fn ask_view_from_entry(entry: &TranscriptEntry) -> AskView {
    let first_question = entry.questions.first();
    AskView {
        title: first_question
            .map(|question| question.question.clone())
            .or_else(|| (!entry.text.is_empty()).then(|| entry.text.clone()))
            .unwrap_or_else(|| "waiting for input".to_owned()),
        body: (!entry.text.is_empty())
            .then(|| entry.text.clone())
            .filter(|body| Some(body) != first_question.map(|question| &question.question)),
        options: first_question
            .map(|question| {
                question
                    .options
                    .iter()
                    .map(|option| option.label.clone())
                    .collect()
            })
            .unwrap_or_default(),
    }
}

pub(crate) fn ask_summary(ask: &AskView) -> String {
    ask_summary_parts(&ask.title, ask.body.as_deref(), &ask.options)
}

fn ask_summary_parts(title: &str, body: Option<&str>, options: &[String]) -> String {
    let mut text = title.to_owned();
    if let Some(body) = body.map(str::trim).filter(|body| !body.is_empty()) {
        text.push_str(": ");
        text.push_str(body);
    }
    if !options.is_empty() {
        text.push_str(" [");
        text.push_str(&options.join(", "));
        text.push(']');
    }
    text
}

#[cfg(test)]
mod scope_tests;

#[cfg(test)]
mod tests;
