//! `rimz agents attribution` audit collection and presentation.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::Write;
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::cli::render;
use rimz::agents::attribution::{
    Attribution, AttributionGroup, AttributionMember, AttributionRequest, AttributionScope,
    EffortTotals, LaneLifetimes, MessageCounts, ModelStat, SubagentStat,
};
use rimz::agents::spending::EffortTokens;

const REPO_URL: &str = "https://github.com/rimio-ai/rimz";
const MARKDOWN_MAX_KINDS: usize = 5;

pub(super) fn attribution(
    scope: Option<String>,
    branch: Option<String>,
    all: bool,
    json: bool,
    md: bool,
    globals: &GlobalFlags,
) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let projection = ctx
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .context("reading audit agent rollup")?;
    let snapshot =
        ctx.fold_agent_context(rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            ctx.workspace.workspace_id.clone(),
            projection.agents,
            jiff::Timestamp::now(),
        ));
    let peers = rimz::address::addressable_agents(&snapshot);
    let channel = super::list::list_channel_filter(all, scope.as_deref(), &ctx.workspace);
    let default_worktree =
        (!all && channel.is_none()).then_some(ctx.workspace.worktree_root.as_path());
    let mut roots = Vec::new();
    let mut children = Vec::new();
    let mut subagents = Vec::new();
    for agent in snapshot.agents.iter() {
        if agent.is_provider_subagent() {
            subagents.push(agent);
        } else if agent.is_launched_child() {
            children.push(agent);
        } else {
            roots.push(agent);
        }
    }
    let lane = channel
        .as_deref()
        .map(|filter| rimz::address::LaneSelector::parse(Some(filter)));
    let roots = roots
        .into_iter()
        .filter(|agent| {
            if let Some(lane) = &lane {
                rimz::address::agent_in_lane(agent, lane)
            } else if let Some(worktree) = default_worktree {
                agent
                    .lane_path()
                    .is_some_and(|path| std::path::Path::new(path) == worktree)
            } else {
                true
            }
        })
        .collect::<Vec<_>>();
    // Eligible children follow their durable parent link across lane selection.
    let agents = roots.iter().copied().chain(children).collect::<Vec<_>>();
    let lifetimes = rimz::worktree::lane_lifetimes(agents.iter().copied());
    render::warn_unreadable_lanes(&lifetimes);
    let branch = branch.or_else(|| {
        if all {
            return None;
        }
        if default_worktree.is_some() {
            return ctx.workspace.worktree_branch.clone();
        }
        let path = common_optional(
            roots
                .iter()
                .map(|agent| agent.lane_path().map(str::to_owned)),
        )?;
        let path = std::path::Path::new(&path);
        if path == ctx.workspace.worktree_root {
            ctx.workspace.worktree_branch.clone()
        } else {
            rimz::worktree::current_branch(path)
        }
    });
    let report_scope = report_scope(scope, channel, branch, default_worktree, &roots, &lifetimes);
    let transcript =
        rimz::transcript::read_all(ctx.store.paths()).context("reading conversation transcript")?;
    let me = super::report::SelfIdentity::from_env().resolve(&snapshot);
    let active_grace_secs = crate::cli::machine_config()
        .agents
        .attention
        .active_grace_secs
        .get();
    let now = jiff::Timestamp::now();
    let active_secs = rimz::store::active_time::display_secs_for_keys(
        ctx.runtime(),
        agents
            .iter()
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str())),
        now,
        active_grace_secs,
    );
    let mut report = rimz::agents::attribution::build(AttributionRequest {
        agents: &agents,
        lifetimes: &lifetimes,
        peers: &peers,
        subagents: &subagents,
        transcript: &transcript,
        me: me.as_ref(),
        active_secs: &active_secs,
        pricing_cache_path: &ctx.runtime().shared_pricing_table_path(),
        require_contribution: md,
        scope: report_scope,
        now,
    });

    if json {
        return render::json_pretty(&report);
    }
    report.scope.channel =
        common_optional(roots.iter().map(|agent| rimz::address::lane_label(agent))).or_else(|| {
            report.scope.channel.as_deref().map(|channel| {
                rimz::address::LaneSelector::parse(Some(channel))
                    .label()
                    .to_owned()
            })
        });
    let mut out = render::out();
    if md {
        return render::finish(render_markdown(&mut out, &report));
    }
    render::finish(render_panel(&mut out, &report))
}

fn report_scope(
    selector: Option<String>,
    filter: Option<String>,
    branch: Option<String>,
    default_worktree: Option<&std::path::Path>,
    agents: &[&AgentState],
    lifetimes: &LaneLifetimes,
) -> AttributionScope {
    let channel = common_optional(agents.iter().map(|agent| agent.lane_name()))
        .map(String::from)
        .or(filter);
    AttributionScope {
        selector,
        channel,
        branch,
        worktree: default_worktree
            .map(|path| path.display().to_string())
            .or_else(|| {
                common_optional(
                    agents
                        .iter()
                        .map(|agent| agent.lane_path().map(str::to_owned)),
                )
            }),
        since: lifetimes.common_since(agents),
    }
}

fn common_optional<T: PartialEq>(values: impl IntoIterator<Item = Option<T>>) -> Option<T> {
    let mut values = values.into_iter();
    let first = values.next()??;
    values
        .all(|value| value.as_ref() == Some(&first))
        .then_some(first)
}

pub(super) fn render_panel(w: &mut impl Write, report: &Attribution) -> std::io::Result<()> {
    let scope = match (report.scope.branch.as_deref(), report.scope.since) {
        (Some(branch), Some(since)) => Some(format!("branch {branch} · {}", since_label(since))),
        (Some(branch), None) => Some(format!("branch {branch}")),
        (None, Some(since)) => Some(since_label(since)),
        (None, None) => None,
    };
    if let Some(scope) = scope {
        writeln!(w, "{}", render::paint(render::palette::muted(), &scope))?;
    }
    if report.groups.is_empty() {
        return writeln!(
            w,
            "{}",
            render::paint(
                render::palette::muted(),
                "No agent attribution records in this scope."
            )
        );
    }

    let config = crate::cli::machine_config();
    let glyph = rimz::theme::theme_glyphs(&config.theme);
    let show_captions = report.groups.len() > 1 || report.groups[0].team.as_ref().is_some();
    for (group_index, group) in report.groups.iter().enumerate() {
        if group_index > 0 {
            writeln!(w)?;
        }
        if show_captions {
            writeln!(
                w,
                "{}",
                render::paint(
                    render::palette::header(),
                    &format!("{} · {}", group_name(group), totals_label(&group.totals))
                )
            )?;
            writeln!(w)?;
        }
        for (member_index, member) in group.members.iter().enumerate() {
            if member_index > 0 {
                writeln!(w)?;
            }
            writeln!(
                w,
                "  {} · {} · {}{}",
                render::paint(
                    render::palette::identity(member.kind.as_str()),
                    &identity_label(member)
                ),
                member.provider,
                render::paint(render::palette::muted(), &model_label(member)),
                if member.fast {
                    format!(
                        " {}",
                        render::paint(
                            render::palette::fast_mode(),
                            &format!("{} fast", glyph(rimz::config::GlyphRole::CardFast))
                        )
                    )
                } else {
                    String::new()
                }
            )?;
            let mut details = render::KeyVals::new().indent(6);
            if let Some(effort) = effort_label(member.active_secs, member.cost_usd) {
                details.push("effort", render::cell(effort));
            }
            if let Some(header) = subagents_header(&member.subagents) {
                let width = member
                    .subagents
                    .iter()
                    .map(|stat| subagent_name(stat).width())
                    .max()
                    .unwrap_or(0);
                let mut lines = vec![vec![render::cell(header)]];
                for stat in &member.subagents {
                    let name = subagent_name(stat);
                    let mut row = render::cell(format!(
                        "{name}{}{}",
                        " ".repeat(width - name.width() + 2),
                        subagent_row_label(stat)
                    ));
                    if stat.fast {
                        row = row.suffix(
                            format!("{} fast", glyph(rimz::config::GlyphRole::CardFast)),
                            render::palette::fast_mode(),
                        );
                    }
                    lines.push(vec![row]);
                }
                details.push_lines("subagents", lines);
            }
            if let Some(activity) = activity_label(member) {
                details.push("activity", render::cell(activity));
            }
            if let Some(messages) = messages_label(&member.messages) {
                details.push("messages", render::cell(messages));
            }
            if let Some(tokens) = token_split_label(&member.tokens) {
                details.push("tokens", render::cell(tokens));
            }
            details.render(w)?;
        }
    }
    if !report.models.is_empty() {
        writeln!(w)?;
        writeln!(w, "{}", render::paint(render::palette::header(), "Models"))?;
        let mut models = render::KeyVals::new().indent(2);
        for stat in &report.models {
            models.push(model_name(stat), render::cell(model_row_label(stat)));
        }
        models.render(w)?;
    }
    if show_captions && report.groups.len() == 1 {
        return Ok(());
    }
    writeln!(w, "\nTotal · {}", totals_label(&report.totals))
}

pub(super) fn render_markdown(w: &mut impl Write, report: &Attribution) -> std::io::Result<()> {
    if report.groups.is_empty() {
        return Ok(());
    }
    writeln!(w, "<details>")?;
    writeln!(
        w,
        "<summary>{} · {}</summary>",
        markdown_summary_subject(report),
        totals_label(&report.totals)
    )?;
    writeln!(w, "\n<br/>\n\n**Agents**\n")?;
    let show_captions = report.groups.len() > 1;
    let selection = markdown_kinds(report);
    let mut rendered_groups = 0usize;
    for (group, kinds) in report.groups.iter().zip(&selection.by_group) {
        if kinds.is_empty() {
            continue;
        }
        if rendered_groups > 0 {
            writeln!(w)?;
        }
        if show_captions {
            if let Some(team) = &group.team {
                writeln!(w, "**{} team**", markdown_code(&team.name))?;
            } else {
                writeln!(w, "**Other agents**")?;
            }
            writeln!(w)?;
        }
        for kind in kinds {
            render_markdown_kind(w, kind)?;
        }
        rendered_groups += 1;
    }
    if let Some(remainder) = remainder_label(selection.omitted_kinds, selection.omitted_cost) {
        if show_captions {
            if rendered_groups > 0 {
                writeln!(w)?;
            }
            writeln!(w, "{remainder}")?;
        } else {
            writeln!(w, "- {remainder}")?;
        }
    }
    if !report.models.is_empty() {
        writeln!(w, "\n**Models**\n")?;
        for stat in &report.models {
            writeln!(
                w,
                "- {} — {}",
                markdown_code(model_name(stat)),
                markdown_escape(&model_row_label(stat))
            )?;
        }
    }
    writeln!(w)?;
    writeln!(w, "</details>")
}

fn markdown_summary_subject(report: &Attribution) -> String {
    let rimz = format!(r#"<a href="{REPO_URL}">RimZ</a>"#);
    match report.groups.as_slice() {
        [
            AttributionGroup {
                team: Some(team), ..
            },
        ] => {
            format!(
                "Implemented by the {rimz} <code>{}</code> team",
                html_escape(&team.name),
            )
        }
        [group] if group.members.len() == 1 => {
            let member = &group.members[0];
            format!(
                "Implemented with {rimz} by {}",
                html_escape(&member.provider)
            )
        }
        _ => format!("Implemented by {rimz} agents"),
    }
}

fn group_name(group: &AttributionGroup) -> String {
    group.team.as_ref().map_or_else(
        || "Other agents".to_owned(),
        |team| format!("{} team", team.name),
    )
}

fn since_label(since: jiff::Timestamp) -> String {
    format!(
        "since {}",
        since
            .to_zoned_datetime(crate::cli::machine_config().time_zone())
            .strftime("%Y-%m-%d %H:%M")
    )
}

/// The member's model (joined context first, else the durable record), verbatim,
/// joined to its effort.
fn model_label(member: &AttributionMember) -> String {
    known_model_label(member).unwrap_or_else(|| "-".to_owned())
}

fn known_model_label(member: &AttributionMember) -> Option<String> {
    match (member.model.as_deref(), member.effort.as_deref()) {
        (Some(model), Some(effort)) => Some(format!("{model}@{effort}")),
        (Some(model), None) => Some(model.to_owned()),
        (None, Some(effort)) => Some(format!("@{effort}")),
        (None, None) => None,
    }
}

struct MarkdownKind {
    group_index: usize,
    label: String,
    count: u32,
    models: Vec<String>,
    fast: bool,
    active_secs: Option<u64>,
    cost_usd: Option<f64>,
    asks: u64,
    tool_calls: u64,
    compactions: u32,
    messages: MessageCounts,
    tokens: EffortTokens,
    subagents: Vec<SubagentStat>,
}

struct MarkdownSelection {
    by_group: Vec<Vec<MarkdownKind>>,
    omitted_kinds: usize,
    omitted_cost: Option<f64>,
}

fn markdown_kinds(report: &Attribution) -> MarkdownSelection {
    let mut kinds = Vec::new();
    for (group_index, group) in report.groups.iter().enumerate() {
        let mut grouped = BTreeMap::<&str, Vec<&AttributionMember>>::new();
        for member in &group.members {
            grouped
                .entry(member_kind_label(member))
                .or_default()
                .push(member);
        }
        for (label, members) in grouped {
            kinds.push(fold_markdown_kind(group_index, label, &members));
        }
    }
    kinds.sort_by(markdown_kind_order);
    let mut omitted_kinds = 0usize;
    let mut omitted_cost = None;
    if kinds.len() > MARKDOWN_MAX_KINDS {
        for kind in kinds.drain(MARKDOWN_MAX_KINDS..) {
            omitted_kinds += 1;
            omitted_cost = rimz::agents::spending::sum_optional_cost(omitted_cost, kind.cost_usd);
        }
    }
    let mut by_group: Vec<Vec<MarkdownKind>> =
        (0..report.groups.len()).map(|_| Vec::new()).collect();
    for kind in kinds {
        by_group[kind.group_index].push(kind);
    }
    MarkdownSelection {
        by_group,
        omitted_kinds,
        omitted_cost,
    }
}

fn fold_markdown_kind(
    group_index: usize,
    label: &str,
    members: &[&AttributionMember],
) -> MarkdownKind {
    let mut active_secs = None;
    let mut cost_usd = None;
    let mut asks = 0u64;
    let mut tool_calls = 0u64;
    let mut compactions = 0u32;
    let mut messages = MessageCounts::default();
    let mut tokens = EffortTokens::default();
    let mut fast = false;
    for member in members {
        active_secs = sum_optional_u64(active_secs, member.active_secs);
        cost_usd = rimz::agents::spending::sum_optional_cost(cost_usd, member.cost_usd);
        asks = asks.saturating_add(member.asks);
        tool_calls = tool_calls.saturating_add(member.tool_calls);
        compactions = compactions.saturating_add(member.compactions);
        messages.from_user = messages.from_user.saturating_add(member.messages.from_user);
        messages.from_teammates = messages
            .from_teammates
            .saturating_add(member.messages.from_teammates);
        messages.to_teammates = messages
            .to_teammates
            .saturating_add(member.messages.to_teammates);
        tokens.add_assign(member.tokens);
        fast |= member.fast;
    }
    MarkdownKind {
        group_index,
        label: label.to_owned(),
        count: u32::try_from(members.len()).unwrap_or(u32::MAX),
        models: kind_model_labels(members),
        fast,
        active_secs,
        cost_usd,
        asks,
        tool_calls,
        compactions,
        messages,
        tokens,
        subagents: merge_subagents(members),
    }
}

fn clean_label(value: Option<&str>) -> Option<&str> {
    let trimmed = value?.trim();
    (!trimmed.is_empty()
        && !trimmed
            .chars()
            .all(|character| character.is_whitespace() || character.is_control()))
    .then_some(trimmed)
}

fn member_kind_label(member: &AttributionMember) -> &str {
    clean_label(member.role.as_deref())
        .or_else(|| clean_label(member.profile.as_deref()).map(rimz::config::display_profile_name))
        .unwrap_or(member.provider.as_str())
}

fn kind_model_labels(members: &[&AttributionMember]) -> Vec<String> {
    let mut grouped = BTreeMap::<String, (Option<f64>, u32)>::new();
    for member in members {
        let Some(label) = known_model_label(member) else {
            continue;
        };
        let entry = grouped.entry(label).or_insert((None, 0));
        entry.0 = rimz::agents::spending::sum_optional_cost(entry.0, member.cost_usd);
        entry.1 = entry.1.saturating_add(1);
    }
    let mut labels = grouped.into_iter().collect::<Vec<_>>();
    labels.sort_by(
        |(left_label, (left_cost, left_count)), (right_label, (right_cost, right_count))| {
            right_cost
                .unwrap_or(-1.0)
                .total_cmp(&left_cost.unwrap_or(-1.0))
                .then_with(|| right_count.cmp(left_count))
                .then_with(|| left_label.cmp(right_label))
        },
    );
    labels.into_iter().map(|(label, _)| label).collect()
}

fn merge_subagents(members: &[&AttributionMember]) -> Vec<SubagentStat> {
    let mut grouped = BTreeMap::<Option<String>, SubagentStat>::new();
    for stat in members.iter().flat_map(|member| &member.subagents) {
        let entry = grouped
            .entry(stat.task.clone())
            .or_insert_with(|| SubagentStat {
                task: stat.task.clone(),
                count: 0,
                fast: false,
                cost_usd: None,
                active_secs: None,
            });
        entry.count = entry.count.saturating_add(stat.count);
        entry.fast |= stat.fast;
        entry.cost_usd = rimz::agents::spending::sum_optional_cost(entry.cost_usd, stat.cost_usd);
        entry.active_secs = sum_optional_u64(entry.active_secs, stat.active_secs);
    }
    let mut stats = grouped.into_values().collect::<Vec<_>>();
    stats.sort_by(|left, right| {
        right
            .cost_usd
            .unwrap_or(-1.0)
            .total_cmp(&left.cost_usd.unwrap_or(-1.0))
            .then_with(|| right.count.cmp(&left.count))
            .then_with(|| match (&left.task, &right.task) {
                (Some(left), Some(right)) => left.cmp(right),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            })
    });
    stats
}

fn markdown_kind_order(left: &MarkdownKind, right: &MarkdownKind) -> Ordering {
    right
        .cost_usd
        .unwrap_or(-1.0)
        .total_cmp(&left.cost_usd.unwrap_or(-1.0))
        .then_with(|| right.count.cmp(&left.count))
        .then_with(|| left.label.cmp(&right.label))
        .then_with(|| left.group_index.cmp(&right.group_index))
}

fn render_markdown_kind(w: &mut impl Write, kind: &MarkdownKind) -> std::io::Result<()> {
    let models = if kind.models.is_empty() {
        markdown_code("-")
    } else {
        kind.models
            .iter()
            .map(|label| markdown_code(label))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let count_suffix = if kind.count > 1 {
        format!(" × {}", kind.count)
    } else {
        String::new()
    };
    writeln!(
        w,
        "- **{}**{count_suffix} — {models}{}",
        markdown_code(&kind.label),
        if kind.fast { " ⚡ fast" } else { "" },
    )?;
    if let Some(effort) = effort_label(kind.active_secs, kind.cost_usd) {
        writeln!(w, "  - effort: {}", markdown_escape(&effort))?;
    }
    if let Some(header) = subagents_header(&kind.subagents) {
        writeln!(w, "  - subagents: {}", markdown_escape(&header))?;
        for stat in &kind.subagents {
            writeln!(
                w,
                "    - {}: {}{}",
                markdown_escape(subagent_name(stat)),
                markdown_escape(&subagent_row_label(stat)),
                if stat.fast { " ⚡ fast" } else { "" },
            )?;
        }
    }
    if let Some(activity) = activity_counts_label(kind.asks, kind.tool_calls, kind.compactions) {
        writeln!(w, "  - activity: {}", markdown_escape(&activity))?;
    }
    if let Some(messages) = messages_label(&kind.messages) {
        writeln!(w, "  - messages: {}", markdown_escape(&messages))?;
    }
    if let Some(tokens) = token_split_label(&kind.tokens) {
        writeln!(w, "  - tokens: {}", markdown_escape(&tokens))?;
    }
    Ok(())
}

fn remainder_label(omitted_kinds: usize, omitted_cost: Option<f64>) -> Option<String> {
    if omitted_kinds == 0 {
        return None;
    }
    let noun = if omitted_kinds == 1 { "kind" } else { "kinds" };
    Some(match omitted_cost {
        Some(cost) => format!(
            "and {omitted_kinds} more {noun} — {}",
            rimz::theme::fmt::dollars2(cost)
        ),
        None => format!("and {omitted_kinds} more {noun}"),
    })
}

fn sum_optional_u64(total: Option<u64>, value: Option<u64>) -> Option<u64> {
    match (total, value) {
        (Some(total), Some(value)) => Some(total.saturating_add(value)),
        (Some(total), None) => Some(total),
        (None, value) => value,
    }
}

fn identity_label(member: &AttributionMember) -> String {
    let handle_role = member
        .handle
        .trim_start_matches('@')
        .split_once('#')
        .map_or(member.handle.trim_start_matches('@'), |(handle, _)| handle);
    match member.role.as_deref() {
        Some(role) if role != handle_role => format!("{} ({role})", member.handle),
        _ => member.handle.clone(),
    }
}

/// Keep labels literal inside code spans, including embedded backticks and boundary spaces.
fn markdown_code(label: &str) -> String {
    let label = label.replace(['\r', '\n'], " ");
    let longest_run = label.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest_run + 1);
    let needs_padding = label.starts_with('`')
        || label.ends_with('`')
        || (label.starts_with(' ') && label.ends_with(' ') && !label.chars().all(|ch| ch == ' '));
    if needs_padding {
        format!("{fence} {label} {fence}")
    } else {
        format!("{fence}{label}{fence}")
    }
}

fn effort_label(active_secs: Option<u64>, cost_usd: Option<f64>) -> Option<String> {
    let mut parts = Vec::with_capacity(2);
    if let Some(active) =
        active_secs.map(|seconds| format!("{} active", rimz::theme::fmt::active_duration(seconds)))
    {
        parts.push(active);
    }
    if let Some(cost) = cost_usd.map(rimz::theme::fmt::dollars2) {
        parts.push(cost);
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn activity_label(member: &AttributionMember) -> Option<String> {
    activity_counts_label(member.asks, member.tool_calls, member.compactions)
}

fn activity_counts_label(asks: u64, tool_calls: u64, compactions: u32) -> Option<String> {
    let mut parts = Vec::with_capacity(3);
    match asks {
        0 => {}
        1 => parts.push("1 ask".to_owned()),
        count => parts.push(format!("{count} asks")),
    }
    match tool_calls {
        0 => {}
        1 => parts.push("1 tool call".to_owned()),
        count => parts.push(format!("{count} tool calls")),
    }
    match compactions {
        0 => {}
        1 => parts.push("1 compaction".to_owned()),
        count => parts.push(format!("{count} compactions")),
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn messages_label(messages: &MessageCounts) -> Option<String> {
    [
        (messages.from_user, "from you"),
        (messages.from_teammates, "from teammates"),
        (messages.to_teammates, "to teammates"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, name)| format!("{count} {name}"))
    .reduce(|mut label, component| {
        label.push_str(" · ");
        label.push_str(&component);
        label
    })
}

/// A Models row's recorded model id, verbatim.
fn model_name(stat: &ModelStat) -> &str {
    stat.model.as_deref().unwrap_or("unknown")
}

fn model_row_label(stat: &ModelStat) -> String {
    [
        stat.cost_usd.map(rimz::theme::fmt::dollars2),
        token_split_label(&stat.tokens),
        stat.tokens_per_sec.map(|rate| format!("{rate} tok/s")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

fn token_split_label(tokens: &EffortTokens) -> Option<String> {
    [
        (tokens.input, "input"),
        (tokens.output, "output"),
        (tokens.cache_write, "cache write"),
        (tokens.cache_read, "cache read"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, name)| format!("{} {name}", token_count(count)))
    .reduce(|mut label, component| {
        label.push_str(", ");
        label.push_str(&component);
        label
    })
}

fn subagents_header(subagents: &[SubagentStat]) -> Option<String> {
    if subagents.is_empty() {
        return None;
    }
    let mut cost_usd = None;
    let mut count = 0u64;
    for stat in subagents {
        count = count.saturating_add(u64::from(stat.count));
        cost_usd = rimz::agents::spending::sum_optional_cost(cost_usd, stat.cost_usd);
    }
    let mut label = format!("{count} {}", if count == 1 { "run" } else { "runs" });
    if let Some(cost) = cost_usd {
        label.push_str(" · ");
        label.push_str(&rimz::theme::fmt::dollars2(cost));
    }
    Some(label)
}

fn subagent_name(stat: &SubagentStat) -> &str {
    stat.task.as_deref().unwrap_or("other")
}

fn subagent_row_label(stat: &SubagentStat) -> String {
    [
        Some(format!("{} ×", stat.count)),
        stat.active_secs
            .map(|seconds| format!("{} active", rimz::theme::fmt::active_duration(seconds))),
        stat.cost_usd.map(rimz::theme::fmt::dollars2),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

fn token_count(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }
    let units = [
        (1_000_u64, "k"),
        (1_000_000, "m"),
        (1_000_000_000, "b"),
        (1_000_000_000_000, "t"),
        (1_000_000_000_000_000, "q"),
        (1_000_000_000_000_000_000, "e"),
    ];
    let mut unit = 0;
    while unit + 1 < units.len() && rounded_tenths(value, units[unit].0) >= 10_000 {
        unit += 1;
    }
    let tenths = rounded_tenths(value, units[unit].0);
    if tenths.is_multiple_of(10) {
        format!("{}{}", tenths / 10, units[unit].1)
    } else {
        format!("{}.{}{}", tenths / 10, tenths % 10, units[unit].1)
    }
}

fn rounded_tenths(value: u64, divisor: u64) -> u64 {
    u64::try_from((u128::from(value) * 10 + u128::from(divisor / 2)) / u128::from(divisor))
        .unwrap_or(u64::MAX)
}

fn totals_label(totals: &EffortTotals) -> String {
    let mut parts = vec![format!(
        "{} {}",
        totals.agents,
        if totals.agents == 1 {
            "agent"
        } else {
            "agents"
        }
    )];
    if let Some(active) = totals
        .active_secs
        .map(|seconds| format!("{} active", rimz::theme::fmt::active_duration(seconds)))
    {
        parts.push(active);
    }
    if let Some(cost) = totals.cost_usd.map(rimz::theme::fmt::dollars2) {
        parts.push(cost);
    }
    let messages = totals
        .messages
        .from_user
        .saturating_add(totals.messages.from_teammates);
    if messages > 0 {
        let from_you = if totals.messages.from_user > 0 {
            format!(" ({} from you)", totals.messages.from_user)
        } else {
            String::new()
        };
        parts.push(format!(
            "{messages} {}{from_you}",
            if messages == 1 { "message" } else { "messages" }
        ));
    }
    parts.join(" · ")
}

fn markdown_escape(value: &str) -> String {
    html_escape(value)
        .replace('\\', "\\\\")
        .replace('*', "\\*")
        .replace('_', "\\_")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('`', "&#96;")
        .replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests;
