use super::ask_card::write_ask_card;
use super::scope::entry_key;
use super::thread::DisplayEntry;
use super::*;
pub(super) use crate::cli::render::prose::paint_mentions_with;

pub(super) fn render_entry_for_log_entry(
    entry: &TranscriptEntry,
    identities: &HashMap<AgentKey, Identity>,
    include_channel: bool,
) -> RenderEntry {
    let chat = chat_entry_for_log_entry(entry, identities, include_channel);
    let sender = (chat.to.is_some() && chat.origin != EntryOrigin::Human)
        .then(|| super::scope::resolve_session_identity(&chat.from, identities))
        .flatten()
        .map(|(key, identity)| SenderIdentity {
            kind: key.0.clone(),
            base_handle: identity.base_handle.clone(),
        });
    RenderEntry {
        source: LineSource::Log {
            kind: entry.entry,
            agent: entry_key(entry),
            sender,
            id: entry.id.clone(),
            opener_hidden: false,
        },
        chat,
    }
}

pub(super) fn render_entry_for_flip(
    flip: &rimz::harness::team_stage::StageSignal,
    include_channel: bool,
) -> RenderEntry {
    let from = if flip.by == "user" {
        flip.by.clone()
    } else {
        render_handle(
            &format!("@{}", flip.by),
            Some(flip.channel()),
            include_channel,
        )
    };
    RenderEntry {
        source: LineSource::Stage,
        chat: ChatLine {
            from,
            origin: if flip.by == "user" {
                EntryOrigin::Human
            } else {
                EntryOrigin::Agent
            },
            to: None,
            at: Some(flip.at),
            delivered_at: None,
            text: flip.note.clone().unwrap_or_default(),
            message_id: None,
            reply_to: Vec::new(),
            error: false,
            questions: Vec::new(),
            answers: Vec::new(),
            stage: Some(StageLine {
                team: flip.team.clone(),
                from: flip.from.clone(),
                to: flip.to.clone(),
                owner: flip.owner.clone(),
                by: flip.by.clone(),
            }),
        },
    }
}

/// The stored author for a turn-opening `ChatLine` (carried in JSON and used
/// for focus matching). `"user"` is reserved for a human origin; human
/// rendering maps every `EntryOrigin::Harness` entry to the `rimz` chip via
/// [`human_sender`].
fn chat_from(entry: &TranscriptEntry) -> String {
    if entry.origin() == EntryOrigin::Human {
        return rimz::transcript::HUMAN_FROM.to_owned();
    }
    let Some(from) = entry.from.as_deref() else {
        return rimz::transcript::HARNESS_FROM.to_owned();
    };
    from.to_owned()
}

pub(super) fn chat_entry_for_log_entry(
    entry: &TranscriptEntry,
    identities: &HashMap<AgentKey, Identity>,
    include_channel: bool,
) -> ChatLine {
    let receiver = handle_for(entry, identities, include_channel);
    let message_id = entry.message_id.as_ref().map(ToString::to_string);
    let reply_to = entry.reply_to.iter().map(ToString::to_string).collect();
    let (from, to) = match entry.entry {
        TranscriptKind::Prompt
        | TranscriptKind::Message
        | TranscriptKind::SubagentReport
        | TranscriptKind::Wait
        | TranscriptKind::Answer => (chat_from(entry), Some(receiver)),
        TranscriptKind::Assistant | TranscriptKind::Ask | TranscriptKind::Error => (receiver, None),
    };
    let error = entry.entry == TranscriptKind::Error;
    ChatLine {
        from,
        origin: entry.origin(),
        to,
        at: Some(entry.enqueued_at.unwrap_or(entry.at)),
        delivered_at: entry.enqueued_at.map(|_| entry.at),
        text: entry.text.clone(),
        message_id,
        reply_to,
        error,
        questions: if error {
            Vec::new()
        } else {
            entry.questions.clone()
        },
        answers: if error {
            Vec::new()
        } else {
            entry.answers.clone()
        },
        stage: None,
    }
}

pub(super) fn handle_for(
    entry: &TranscriptEntry,
    identities: &HashMap<AgentKey, Identity>,
    include_channel: bool,
) -> String {
    let key = entry_key(entry);
    if let Some(identity) = identities.get(&key) {
        return render_handle(
            &identity.base_handle,
            entry
                .channel
                .as_ref()
                .or(identity.channel.as_ref())
                .map(LaneName::as_str),
            include_channel,
        );
    }
    let base = rimz::agents::petname::sender_handle(None, None, &entry.kind);
    render_handle(
        &base,
        entry.channel.as_ref().map(LaneName::as_str),
        include_channel,
    )
}

pub(super) fn render_handle(base: &str, channel: Option<&str>, include_channel: bool) -> String {
    if include_channel && let Some(channel) = channel.filter(|channel| !channel.is_empty()) {
        return format!("{base}#{channel}");
    }
    base.to_owned()
}

pub(super) const GROUP_WINDOW_SECS: i64 = 5 * 60;
const DELIVERY_STAMP_SECS: i64 = 60;
const TIME_FORMAT: &str = "%H:%M";
const DATED_TIME_FORMAT: &str = "%a, %b %-d %Y · %H:%M";

fn delivery_stamp(chat: &ChatLine) -> Option<jiff::Timestamp> {
    let at = chat.at?;
    chat.delivered_at
        .filter(|delivered| delivered.duration_since(at).as_secs() >= DELIVERY_STAMP_SECS)
}

#[derive(Default)]
pub(super) struct BrandColors {
    by_handle: HashMap<String, AgentKind>,
}

impl BrandColors {
    fn insert(&mut self, handle: &str, kind: AgentKind) {
        self.by_handle
            .entry(base_handle(handle).to_owned())
            .or_insert(kind);
    }

    fn style_for(&self, handle: &str) -> anstyle::Style {
        self.by_handle
            .get(base_handle(handle))
            .map(|kind| render::palette::identity(kind.as_str()).bold())
            .unwrap_or(render::palette::meta().bold())
    }
}

pub(super) fn base_handle(handle: &str) -> &str {
    // In rendered agent handles, `#` only separates the channel suffix.
    handle.split_once('#').map_or(handle, |(base, _)| base)
}

pub(super) fn write_header(out: &mut impl Write, channel: Option<&str>) -> Result<()> {
    if let Some(channel) = channel {
        writeln!(
            out,
            "{}",
            render::paint(render::palette::cool().bold(), &format!("#{channel}"))
        )?;
        writeln!(out)?;
    }
    Ok(())
}

pub(super) fn display_handle(handle: &str, grouped: bool) -> &str {
    if grouped { base_handle(handle) } else { handle }
}

#[cfg(test)]
pub(super) fn render_chat_to(
    out: &mut impl Write,
    channel: Option<&str>,
    entries: &[RenderEntry],
    archive_prefix: usize,
    tz: &TimeZone,
    today: Date,
) -> Result<()> {
    render_display_chat_to(
        out,
        channel,
        &super::thread::flat_entries(entries, archive_prefix),
        tz,
        today,
        Prose::Raw,
    )
}

pub(super) fn render_display_chat_to(
    out: &mut impl Write,
    channel: Option<&str>,
    entries: &[DisplayEntry],
    tz: &TimeZone,
    today: Date,
    prose: Prose,
) -> Result<()> {
    write_header(out, channel)?;
    let grouped = channel.is_some();
    let folded = pair_answers(entries);
    let mut brands = BrandColors::default();
    for display in entries {
        let entry = &display.entry;
        let Some(agent) = entry.agent() else {
            continue;
        };
        let handle = match entry.kind() {
            Some(TranscriptKind::Assistant | TranscriptKind::Ask | TranscriptKind::Error) => {
                entry.chat.from.as_str()
            }
            _ => entry.chat.to.as_deref().unwrap_or(entry.chat.from.as_str()),
        };
        brands.insert(handle, agent.0.clone());
        brands.insert(&format!("@{}", agent.1.as_str()), agent.0.clone());
        if let Some(sender) = entry.sender() {
            brands.insert(&entry.chat.from, sender.kind.clone());
        }
    }
    let mut last_date = Some(today);
    let mut first_entry = true;
    let mut follows_day_delimiter = false;
    let mut last_group: Option<GroupState> = None;
    let mut previous_entry: Option<&RenderEntry> = None;
    let mut previous_block = None;
    let newest_archived_at = entries
        .iter()
        .filter(|entry| entry.archived)
        .filter_map(|entry| entry.entry.chat.at)
        .max();
    let mut wrote_live_divider = newest_archived_at.is_none();
    for (index, display) in entries.iter().enumerate() {
        if folded.suppressed_answers.contains(&index) {
            continue;
        }
        let entry = &display.entry;
        let entry_date = entry
            .chat
            .at
            .map(|at| at.to_zoned_datetime(tz.clone()).date());
        if display.lane.is_margin() && !wrote_live_divider && !display.archived {
            if let Some(at) = entry.chat.at {
                write_live_divider(out, at, tz, today)?;
            }
            last_date = entry_date;
            last_group = None;
            follows_day_delimiter = true;
            wrote_live_divider = true;
        }
        if display.lane.is_margin()
            && let Some(date) = entry_date
            && Some(date) != last_date
        {
            write_day_delimiter(out, date, today)?;
            last_date = Some(date);
            follows_day_delimiter = true;
            last_group = None;
        }
        let is_ask = entry.kind() == Some(TranscriptKind::Ask);
        let shows_delivery = delivery_stamp(&entry.chat).is_some();
        let continuation = !shows_delivery
            && last_group.as_ref().is_some_and(|group| {
                if is_ask {
                    group.matches_without_window(display, grouped, entry_date)
                } else if entry.is_stage() {
                    group.matches_sender(display, grouped, entry_date)
                } else {
                    group.matches(display, grouped, entry_date)
                }
            });
        let suppress_ask_context = is_ask
            && continuation
            && previous_entry.is_some_and(|previous| {
                !entry.chat.text.trim().is_empty()
                    && entry.chat.text.trim() == previous.chat.text.trim()
            });
        if !continuation && !first_entry && !follows_day_delimiter {
            if previous_block == Some(display.block) && !display.lane.is_margin() {
                writeln!(out, "{}", render::paint(render::palette::faint(), "│"))?;
            } else {
                writeln!(out)?;
            }
        }
        let answer = folded
            .answer_by_ask
            .get(&index)
            .map(|answer| &entries[*answer].entry);
        if display.lane.is_margin() {
            write_entry_content(
                out,
                entry,
                answer,
                continuation,
                suppress_ask_context,
                grouped,
                &brands,
                tz,
                false,
                prose,
                crate::cli::render::prose::prose_width(0),
            )?;
        } else {
            let mut buffer = Vec::new();
            let show_date = display
                .lane
                .root_at()
                .zip(entry.chat.at)
                .is_some_and(|(root, at)| {
                    root.to_zoned_datetime(tz.clone()).date()
                        != at.to_zoned_datetime(tz.clone()).date()
                });
            write_entry_content(
                &mut buffer,
                entry,
                answer,
                continuation,
                suppress_ask_context,
                grouped,
                &brands,
                tz,
                show_date,
                prose,
                crate::cli::render::prose::prose_width(2),
            )?;
            write_thread_lines(out, &buffer)?;
        }
        if is_ask || shows_delivery {
            last_group = None;
        } else {
            last_group = Some(GroupState::new(display, grouped, entry_date));
        }
        first_entry = false;
        follows_day_delimiter = false;
        previous_entry = Some(entry);
        previous_block = Some(display.block);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_entry_content(
    out: &mut impl Write,
    entry: &RenderEntry,
    answer: Option<&RenderEntry>,
    continuation: bool,
    suppress_ask_context: bool,
    grouped: bool,
    brands: &BrandColors,
    tz: &TimeZone,
    show_date: bool,
    prose: Prose,
    width: usize,
) -> Result<()> {
    if !continuation {
        write_entry_header(out, entry, grouped, brands, tz, show_date)?;
    }
    if let Some(stage) = &entry.chat.stage {
        write_stage_line(out, stage, entry, continuation, tz, prose, width)
    } else if entry.kind() == Some(TranscriptKind::Ask) {
        write_ask_card(out, entry, answer, !suppress_ask_context, prose, width)
    } else if entry.kind() == Some(TranscriptKind::Answer)
        && entry.chat.answers.iter().any(|answer| {
            answer
                .question
                .as_deref()
                .is_some_and(|question| !question.trim().is_empty())
        })
    {
        let questions = entry
            .chat
            .answers
            .iter()
            .map(|answer| AskQuestion {
                question: answer.question.clone().unwrap_or_default(),
                options: Vec::new(),
                multi_select: false,
                has_option_previews: false,
            })
            .collect::<Vec<_>>();
        super::ask_card::write_structured_ask_card_with_answers(
            out,
            &questions,
            &entry.chat.answers,
            Some(human_sender(entry)),
        )
    } else if entry.chat.error {
        write_body_lines_with(
            out,
            &entry.chat.text,
            Some(render::palette::alarm()),
            prose,
            width,
        )
    } else {
        write_body_lines(out, &entry.chat.text, prose, width)
    }
}

/// `⇢ Explore → Plan  HH:MM  note`: the transition in the accent tone, the
/// time (only when no header carries it) and the note faint, the note's
/// wrapped lines hanging under it.
fn write_stage_line(
    out: &mut impl Write,
    stage: &StageLine,
    entry: &RenderEntry,
    continuation: bool,
    tz: &TimeZone,
    prose: Prose,
    width: usize,
) -> Result<()> {
    let faint = render::palette::faint();
    let transition = match stage.from.as_deref() {
        Some(from) if from == stage.to => format!("{} · re-opened", stage.to),
        Some(from) => format!("{from} → {}", stage.to),
        None => format!("{} · opened", stage.to),
    };
    let mut line = render::paint(faint, "⇢ ");
    line.push_str(&render::paint(render::palette::accent(), &transition));
    if continuation && let Some(at) = entry.chat.at {
        let time = at
            .to_zoned_datetime(tz.clone())
            .strftime("%H:%M")
            .to_string();
        line.push_str(&render::paint(faint, &format!("  {time}")));
    }
    let note = entry.chat.text.trim();
    let note_lines = if prose == Prose::Raw {
        note.lines()
            .map(|line| render::paint(faint, line))
            .collect()
    } else {
        prose.lines_with_style(note, width.saturating_sub(2), Some(faint))
    };
    let mut note_lines = note_lines.into_iter();
    if let Some(first) = note_lines.next() {
        line.push_str("  ");
        line.push_str(&first);
    }
    writeln!(out, "{line}")?;
    for rest in note_lines {
        if rest.is_empty() {
            writeln!(out)?;
        } else {
            writeln!(out, "  {rest}")?;
        }
    }
    Ok(())
}

fn write_thread_lines(out: &mut impl Write, rendered: &[u8]) -> Result<()> {
    let rendered = std::str::from_utf8(rendered).expect("transcript rendering is utf-8");
    for line in rendered.split_terminator('\n') {
        let spine = render::paint(render::palette::faint(), "│");
        if line.is_empty() {
            writeln!(out, "{spine}")?;
        } else {
            writeln!(out, "{spine} {line}")?;
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct AnswerPairs {
    answer_by_ask: HashMap<usize, usize>,
    suppressed_answers: BTreeSet<usize>,
}

pub(super) fn pair_answers(entries: &[DisplayEntry]) -> AnswerPairs {
    let mut folded = AnswerPairs::default();
    for (answer, ask) in display_answer_asks(entries) {
        folded.answer_by_ask.insert(ask, answer);
        folded.suppressed_answers.insert(answer);
    }
    folded
}

#[derive(Clone, Debug)]
pub(super) struct GroupState {
    from: String,
    to: Option<String>,
    at: Option<jiff::Timestamp>,
    date: Option<Date>,
    lane: Option<usize>,
}

impl GroupState {
    fn new(entry: &DisplayEntry, grouped: bool, date: Option<Date>) -> Self {
        let lane = entry.lane.group_key();
        let (from, to) = group_key(&entry.entry, grouped);
        Self {
            from,
            to,
            at: entry.entry.chat.at,
            date,
            lane,
        }
    }

    fn matches(&self, entry: &DisplayEntry, grouped: bool, date: Option<Date>) -> bool {
        self.matches_without_window(entry, grouped, date)
            && within_window(self.at, entry.entry.chat.at)
    }

    /// A flip continues its flipper's line whoever that line addressed.
    fn matches_sender(&self, entry: &DisplayEntry, grouped: bool, date: Option<Date>) -> bool {
        let (from, _) = group_key(&entry.entry, grouped);
        self.lane == entry.lane.group_key()
            && self.from == from
            && self.date == date
            && within_window(self.at, entry.entry.chat.at)
    }

    fn matches_without_window(
        &self,
        entry: &DisplayEntry,
        grouped: bool,
        date: Option<Date>,
    ) -> bool {
        if self.lane != entry.lane.group_key() {
            return false;
        }
        let (from, to) = group_key(&entry.entry, grouped);
        self.from == from && self.to == to && self.date == date
    }
}

pub(super) fn within_window(
    previous: Option<jiff::Timestamp>,
    current: Option<jiff::Timestamp>,
) -> bool {
    let (Some(previous), Some(current)) = (previous, current) else {
        return false;
    };
    let gap = current.duration_since(previous);
    !gap.is_negative() && gap.as_secs() <= GROUP_WINDOW_SECS
}

/// The sender label rendered in the human view: every RimZ-origin entry
/// renders as the `rimz` chip regardless of its stored `from`.
pub(super) fn human_sender(entry: &RenderEntry) -> &str {
    if entry.is_harness() {
        rimz::transcript::HARNESS_FROM
    } else {
        &entry.chat.from
    }
}

pub(super) fn group_key(entry: &RenderEntry, grouped: bool) -> (String, Option<String>) {
    (
        display_handle(human_sender(entry), grouped).to_owned(),
        entry
            .chat
            .to
            .as_deref()
            .map(|to| display_handle(to, grouped).to_owned()),
    )
}

pub(super) fn write_entry_header(
    out: &mut impl Write,
    entry: &RenderEntry,
    grouped: bool,
    brands: &BrandColors,
    tz: &TimeZone,
    show_date: bool,
) -> Result<()> {
    let mut header = paint_handle(human_sender(entry), grouped, brands);
    if let Some(to) = entry.chat.to.as_deref() {
        header.push_str(&render::paint(render::palette::faint(), " → "));
        header.push_str(&paint_handle(to, grouped, brands));
    }
    if let Some(at) = entry.chat.at {
        header.push_str("  ");
        let format = if show_date {
            DATED_TIME_FORMAT
        } else {
            TIME_FORMAT
        };
        header.push_str(&render::paint(
            render::palette::faint(),
            &at.to_zoned_datetime(tz.clone())
                .strftime(format)
                .to_string(),
        ));
        if let Some(delivered) = delivery_stamp(&entry.chat) {
            let delivered = delivered.to_zoned_datetime(tz.clone());
            let format = if delivered.date() != at.to_zoned_datetime(tz.clone()).date() {
                DATED_TIME_FORMAT
            } else {
                TIME_FORMAT
            };
            header.push_str(&render::paint(
                render::palette::faint(),
                &format!(" · delivered {}", delivered.strftime(format)),
            ));
        }
    }
    writeln!(out, "{header}")?;
    Ok(())
}

pub(super) fn paint_handle(handle: &str, grouped: bool, brands: &BrandColors) -> String {
    match base_handle(handle) {
        rimz::transcript::HUMAN_FROM => {
            chip(render::palette::human_chip(), rimz::transcript::HUMAN_FROM)
        }
        rimz::transcript::HARNESS_FROM => chip(
            render::palette::system_chip(),
            rimz::transcript::HARNESS_FROM,
        ),
        _ => render::paint(brands.style_for(handle), display_handle(handle, grouped)),
    }
}

fn chip(style: anstyle::Style, label: &str) -> String {
    render::paint(style, &format!(" {label} "))
}

pub(super) fn write_body_lines(
    out: &mut impl Write,
    text: &str,
    prose: Prose,
    width: usize,
) -> Result<()> {
    write_body_lines_with(out, text, None, prose, width)
}

pub(super) fn write_body_lines_with(
    out: &mut impl Write,
    text: &str,
    style: Option<anstyle::Style>,
    prose: Prose,
    width: usize,
) -> Result<()> {
    if prose == Prose::Raw {
        for line in text.lines() {
            if line.is_empty() {
                writeln!(out)?;
            } else {
                writeln!(out, "{}", paint_mentions_with(line, style))?;
            }
        }
        return Ok(());
    }
    for line in prose.lines_with_style(text, width, style) {
        if line.is_empty() {
            writeln!(out)?;
        } else {
            writeln!(out, "{line}")?;
        }
    }
    Ok(())
}

pub(super) fn write_day_delimiter(out: &mut impl Write, date: Date, today: Date) -> Result<()> {
    let label = if date == today {
        "Today".to_owned()
    } else {
        date.strftime("%a, %b %-d %Y").to_string()
    };
    write_faint_rule(out, &label)
}

pub(super) fn write_live_divider(
    out: &mut impl Write,
    at: jiff::Timestamp,
    tz: &TimeZone,
    today: Date,
) -> Result<()> {
    write_faint_rule(
        out,
        &format!("Live · {}", format_marker_when(at, tz, today)),
    )
}

pub(super) fn format_marker_when(at: jiff::Timestamp, tz: &TimeZone, today: Date) -> String {
    let zoned = at.to_zoned_datetime(tz.clone());
    let date = zoned.date();
    if date == today {
        format!("earlier today · {}", zoned.strftime("%H:%M"))
    } else {
        date.strftime("%a, %b %-d %Y").to_string()
    }
}

fn write_faint_rule(out: &mut impl Write, label: &str) -> Result<()> {
    let width = render::terminal_columns(48).min(48);
    let label = format!("  {label}  ");
    let dashes = width.saturating_sub(label.chars().count());
    let (left, right) = (dashes / 2, dashes - dashes / 2);
    let rule = format!("{}{label}{}", "─".repeat(left), "─".repeat(right));
    writeln!(out)?;
    writeln!(out, "{}", render::paint(render::palette::rule(), &rule))?;
    writeln!(out)?;
    Ok(())
}
