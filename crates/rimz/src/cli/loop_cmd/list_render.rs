use super::*;
use unicode_width::UnicodeWidthStr;

const ALL_HINT: &str = " · rimz loop list --all";
const ARROW_ALL_HINT: &str = "  → rimz loop list --all";
const CLOSED_TIMER_HINT: &str = "→ tasks fire only with the room open or: rimz loop timer install";
const MIN_TRIGGER_WIDTH: usize = 20;
const TRIGGER_DROP_WIDTH: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FooterState {
    None,
    CompactWithAllHint,
    Expanded,
}

pub(super) fn write(
    out: &mut impl Write,
    model: &ListModel,
    rooms: &[&Room],
    all: bool,
    width: Option<usize>,
    current_root: Option<&Path>,
    mux: Option<rimz::ids::MuxName>,
) -> Result<()> {
    let total = model
        .rooms
        .iter()
        .map(|room| room.tasks.len() + room.retired.len())
        .sum::<usize>();
    if total == 0 {
        let message = "no loop tasks; add one with `rimz loop add`";
        write_wrapped(out, message, width)?;
        return Ok(());
    }
    let mut last_footer = FooterState::None;
    for (index, room) in rooms.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        if room.tasks.is_empty() && room.retired.is_empty() {
            write_empty_room(out, &room.root, total, width)?;
            last_footer = FooterState::None;
            continue;
        }
        heading(out, room, model.timer_active, width)?;
        task_table(out, room, &model.theme, model.now, width)?;
        let footer = one_offs(out, room, &model.theme, model.now, all, width)?;
        last_footer = wake_ups(out, room, model.now, all, width, current_root, mux, footer)?;
    }
    if !all && model.caller_root.is_some() {
        elsewhere(out, model, width, last_footer)?;
    }
    Ok(())
}

fn write_wrapped(out: &mut impl Write, text: &str, width: Option<usize>) -> Result<()> {
    match width {
        Some(width) if text.width() > width => {
            for line in ui::wrap_words(text, width.max(1)) {
                writeln!(out, "{line}")?;
            }
        }
        _ => writeln!(out, "{text}")?,
    }
    Ok(())
}

fn write_empty_room(
    out: &mut impl Write,
    root: &Path,
    total: usize,
    width: Option<usize>,
) -> Result<()> {
    let root = ui::home_relative(&root.to_string_lossy());
    let prefix = "no loop tasks in ";
    let suffix = format!(" · {total} in other rooms: rimz loop list --all");
    if let Some(width) = width
        && prefix.width() + root.width() + suffix.width() > width
    {
        let budget = width.saturating_sub(prefix.width() + suffix.width());
        if budget >= 4 {
            writeln!(
                out,
                "{prefix}{}{suffix}",
                ui::truncate_left_width(&root, budget)
            )?;
        } else {
            let first = format!(
                "{prefix}{}",
                ui::truncate_left_width(&root, width.saturating_sub(prefix.width()))
            );
            let second = format!("  → {total} in other rooms: rimz loop list --all");
            writeln!(out, "{first}")?;
            writeln!(out, "{}", ui::clip_to_width(&second, width))?;
        }
        return Ok(());
    }
    writeln!(out, "{prefix}{root}{suffix}")?;
    Ok(())
}

fn heading(out: &mut impl Write, room: &Room, timer: bool, width: Option<usize>) -> Result<()> {
    let root = ui::home_relative(&room.root.to_string_lossy());
    let suffix = if room.open {
        " · room open"
    } else if timer {
        " · room closed · loop timer on"
    } else {
        " · room closed · loop timer off"
    };
    let line = match width {
        Some(width) if root.width() + suffix.width() > width => {
            let budget = width.saturating_sub(suffix.width());
            if budget >= 4 {
                format!("{}{suffix}", ui::truncate_left_width(&root, budget))
            } else {
                ui::clip_to_width(&format!("{root}{suffix}"), width)
            }
        }
        _ => format!("{root}{suffix}"),
    };
    writeln!(out, "{}", ui::paint(ui::palette::header(), &line))?;
    if !room.open && !timer {
        match width {
            Some(width) if CLOSED_TIMER_HINT.width() > width => {
                let first = "→ tasks fire only with the room open or:";
                let second = "  rimz loop timer install";
                if first.width() <= width && second.width() <= width {
                    writeln!(out, "{}", ui::paint(ui::palette::muted(), first))?;
                    writeln!(out, "{}", ui::paint(ui::palette::muted(), second))?;
                } else {
                    for line in ui::wrap_words(CLOSED_TIMER_HINT, width.max(1)) {
                        writeln!(out, "{}", ui::paint(ui::palette::muted(), &line))?;
                    }
                }
            }
            _ => writeln!(
                out,
                "{}",
                ui::paint(ui::palette::muted(), CLOSED_TIMER_HINT)
            )?,
        }
    }
    Ok(())
}

fn is_problem(status: &attention::Status) -> bool {
    matches!(
        status,
        attention::Status::Invalid(_)
            | attention::Status::Asking(_)
            | attention::Status::NeedsTrust(_)
            | attention::Status::NeedsFix(_)
            | attention::Status::Disabled { .. }
            | attention::Status::CheckoutGone(_)
            | attention::Status::Lost(_)
            | attention::Status::PrClosed(_)
            | attention::Status::NoForge(_)
            | attention::Status::Late { .. }
            | attention::Status::Failing(_)
    )
}

fn will_fire(status: &attention::Status) -> bool {
    matches!(
        status,
        attention::Status::Ok
            | attention::Status::Running
            | attention::Status::Late { .. }
            | attention::Status::Failing(_)
            | attention::Status::Waiting
            | attention::Status::Asking(_)
    )
}

fn task_table(
    out: &mut impl Write,
    room: &Room,
    theme: &rimz::config::ThemeConfig,
    now: Timestamp,
    width: Option<usize>,
) -> Result<()> {
    let mut rows = room
        .tasks
        .iter()
        .filter(|row| {
            row.kind == TaskKind::Routine
                || (row.kind == TaskKind::OneOff && !row.fired)
                || (row.kind == TaskKind::WakeUp && is_problem(&row.status))
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return Ok(());
    }
    rows.sort_by(|a, b| {
        a.status
            .rank()
            .cmp(&b.status.rank())
            .then(a.name.cmp(&b.name))
    });
    let prepared = rows
        .iter()
        .map(|row| {
            let status = status_cell(&row.status, theme);
            let name = rimz::packs::one_line(&row.name);
            let last = last_text(row.last_started_at(), now);
            let next = next_text(row, now);
            let trigger = human_trigger(row);
            (status, name, last, next, trigger)
        })
        .collect::<Vec<_>>();
    let show_trigger = match width {
        None => true,
        Some(width) if width <= TRIGGER_DROP_WIDTH => false,
        Some(width) => {
            let status_w = prepared
                .iter()
                .map(|row| row.0.text().width())
                .max()
                .unwrap_or(0)
                .max("STATUS".width());
            let name_w = prepared
                .iter()
                .map(|row| row.1.width())
                .max()
                .unwrap_or(0)
                .max("NAME".width());
            let last_w = prepared
                .iter()
                .map(|row| row.2.0.width())
                .max()
                .unwrap_or(0)
                .max("LAST".width());
            let next_w = prepared
                .iter()
                .map(|row| row.3.0.width())
                .max()
                .unwrap_or(0)
                .max("NEXT".width());
            let fixed = status_w + 2 + name_w + 2 + last_w + 2 + next_w + 2;
            width.saturating_sub(fixed) >= MIN_TRIGGER_WIDTH
        }
    };
    writeln!(out)?;
    let headers: &[&str] = if show_trigger {
        &["STATUS", "NAME", "LAST", "NEXT", "TRIGGER"]
    } else {
        &["STATUS", "NAME", "LAST", "NEXT"]
    };
    let mut table = ui::Table::new(headers.iter().copied());
    if let Some(width) = width {
        table = table.max_width(width);
    }
    for (status, name, (last, last_faint), (next, next_faint), trigger) in prepared {
        let last = styled_optional_cell(last, last_faint);
        let next = styled_optional_cell(next, next_faint);
        if show_trigger {
            table.row([status.cell(), ui::cell(name), last, next, ui::cell(trigger)]);
        } else {
            table.row([status.cell(), ui::cell(name), last, next]);
        }
    }
    table.render(out)?;
    Ok(())
}

fn styled_optional_cell(text: String, faint: bool) -> ui::Cell {
    if faint {
        ui::cell(text).fg(ui::palette::faint())
    } else {
        ui::cell(text)
    }
}

fn last_text(at: Option<Timestamp>, now: Timestamp) -> (String, bool) {
    match at {
        Some(at) => (ui::rel_age(at, now), false),
        None => ("—".into(), true),
    }
}

fn last_cell(at: Option<Timestamp>, now: Timestamp) -> ui::Cell {
    let (text, faint) = last_text(at, now);
    styled_optional_cell(text, faint)
}

fn next_text(row: &TaskRow, now: Timestamp) -> (String, bool) {
    match row.next_at {
        Some(next) if will_fire(&row.status) => (ui::rel_until(next, now), false),
        _ => ("—".into(), true),
    }
}

fn human_cron(raw: &str) -> String {
    let spec = raw.trim();
    match spec.to_ascii_lowercase().as_str() {
        "@hourly" => return "hourly".into(),
        "@daily" | "@midnight" => return "daily".into(),
        "@weekly" => return "weekly".into(),
        "@monthly" => return "monthly".into(),
        "@yearly" | "@annually" => return "yearly".into(),
        _ => {}
    }
    let fields: Vec<&str> = spec.split_whitespace().collect();
    if let [min, hour, "*", "*", "*"] = fields.as_slice() {
        if *min == "*" && *hour == "*" {
            return "every minute".into();
        }
        if *hour == "*"
            && let Some(step) = min.strip_prefix("*/").and_then(|n| n.parse::<u32>().ok())
        {
            return if step == 1 {
                "every minute".into()
            } else if step > 1 {
                format!("every {step}m")
            } else {
                format!("cron `{spec}`")
            };
        }
        if *min == "0" && *hour == "*" {
            return "hourly".into();
        }
        if *hour == "*"
            && let Ok(minute) = min.parse::<u32>()
            && minute < 60
        {
            return format!("hourly at :{minute:02}");
        }
        if *min == "0"
            && let Some(step) = hour.strip_prefix("*/").and_then(|n| n.parse::<u32>().ok())
        {
            return if step == 1 {
                "hourly".into()
            } else if step > 1 {
                format!("every {step}h")
            } else {
                format!("cron `{spec}`")
            };
        }
        if *min == "0" && *hour == "0" {
            return "daily".into();
        }
        if let (Ok(minute), Ok(hour)) = (min.parse::<u32>(), hour.parse::<u32>())
            && minute < 60
            && hour < 24
        {
            return format!("daily at {hour:02}:{minute:02}");
        }
    }
    format!("cron `{spec}`")
}

fn human_trigger(row: &TaskRow) -> String {
    let mut text = if let (Some(task), Some(timing)) = (&row.task, &row.timing) {
        let entry = task.entry();
        let run_dir = entry.run_dir();
        let mut base = match timing.parsed() {
            Ok(parsed) => match &parsed.trigger {
                Trigger::Schedule(_) => entry
                    .cron
                    .as_deref()
                    .map(human_cron)
                    .unwrap_or_else(|| parsed.describe()),
                Trigger::Condition { expr, .. } => {
                    let prefix = if entry.each_worktree {
                        "each worktree: "
                    } else {
                        "when "
                    };
                    let mut text = format!("{prefix}{expr}");
                    if let Some(hold) = &entry.hold {
                        text.push_str(&format!(", for {hold}"));
                    }
                    text
                }
                Trigger::Signal { selector, matches } => {
                    let mut parts = vec![format!("on {selector}")];
                    parts.extend(
                        matches
                            .iter()
                            .filter(|(key, value)| {
                                !(key.as_str() == "path" && run_dir == Path::new(value))
                            })
                            .map(|(key, value)| format!("{key}={value}")),
                    );
                    parts.join(" · ")
                }
                Trigger::Watch(WatchSpec::Command(_)) => "on command exit".into(),
            },
            Err(schedule::ScheduleErr::Refused(_)) => "refused row".into(),
            Err(_)
                if matches!(
                    timing.state(),
                    schedule::TaskTimingState::Blocked(refusal)
                        if refusal.state() == rimz::trust::ItemState::Unreadable
                            && refusal.requested().is_none()
                ) =>
            {
                "unreadable".into()
            }
            Err(_) => "invalid trigger".into(),
        };
        if entry.each_worktree
            && !matches!(
                timing.parsed(),
                Ok(parsed) if matches!(parsed.trigger, Trigger::Condition { .. })
            )
        {
            base.push_str(" · each worktree");
        }
        base
    } else if let Some(spec) = row
        .head
        .strip_prefix("cron `")
        .and_then(|rest| rest.strip_suffix('`'))
    {
        human_cron(spec)
    } else {
        row.head.clone()
    };
    if let Some(worktree) = &row.worktree {
        text.push_str(&format!(" · in {worktree}"));
    }
    let label = row
        .task
        .as_ref()
        .and_then(|task| task.entry().label.as_deref())
        .or(row.label.as_deref());
    if let Some(label) = label {
        text.push_str(&format!(" · {label}"));
    }
    rimz::packs::one_line(&text)
}

fn one_offs(
    out: &mut impl Write,
    room: &Room,
    theme: &rimz::config::ThemeConfig,
    now: Timestamp,
    all: bool,
    width: Option<usize>,
) -> Result<FooterState> {
    let mut entries = room
        .tasks
        .iter()
        .filter(|row| row.kind == TaskKind::OneOff && row.fired)
        .map(DoneEntry::Task)
        .chain(room.retired.iter().map(DoneEntry::Retired))
        .collect::<Vec<_>>();
    if entries.is_empty() {
        return Ok(FooterState::None);
    }
    entries.sort_by(|a, b| b.at().cmp(&a.at()).then(a.name().cmp(b.name())));
    let count = entries.len();
    let oldest = entries.iter().filter_map(DoneEntry::started_at).min();
    let (full, short) = match (count, oldest) {
        (1, Some(at)) => {
            let text = format!("1 fired {}", ui::rel_age(at, now));
            (text.clone(), text)
        }
        (1, None) => ("1 fired".into(), "1 fired".into()),
        (_, Some(at)) => {
            let span = elapsed(at, now);
            (
                format!("{count} fired in the last {span}"),
                format!("{count} fired in {span}"),
            )
        }
        (_, None) => {
            let text = format!("{count} fired");
            (text.clone(), text)
        }
    };
    writeln!(out)?;
    if !all {
        write_labeled_line(out, "ONE-OFFS", &full, Some(&short), true, width)?;
        return Ok(FooterState::CompactWithAllHint);
    }
    write_labeled_line(out, "ONE-OFFS", &full, Some(&short), false, width)?;
    let mut table = ui::Table::new(["STATUS", "NAME", "LAST"]).indent(2);
    if let Some(width) = width {
        table = table.max_width(width);
    }
    for entry in entries {
        match entry {
            DoneEntry::Task(row) => {
                table.row([
                    status_cell(&row.status, theme).cell(),
                    ui::cell(rimz::packs::one_line(&row.name)),
                    last_cell(row.last_started_at(), now),
                ]);
            }
            DoneEntry::Retired(row) => {
                let mark = render::loop_result_mark(row.result);
                table.row([
                    ui::cell(format!("{} {}", mark.glyph, row.result.label())).fg(mark.style),
                    ui::cell(rimz::packs::one_line(&row.name)),
                    ui::cell(ui::rel_age(row.at, now)),
                ]);
            }
        }
    }
    table.render(out)?;
    Ok(FooterState::Expanded)
}

fn write_labeled_line(
    out: &mut impl Write,
    label: &str,
    full: &str,
    short: Option<&str>,
    with_all_hint: bool,
    width: Option<usize>,
) -> Result<()> {
    let prefix_w = label.width() + 2;
    let painted = ui::paint(ui::palette::header(), label);
    if !with_all_hint {
        let body = match width {
            Some(width) if prefix_w + full.width() > width => {
                let candidate = short.unwrap_or(full);
                ui::clip_to_width(candidate, width.saturating_sub(prefix_w))
            }
            _ => full.to_owned(),
        };
        writeln!(out, "{painted}  {body}")?;
        return Ok(());
    }
    match width {
        Some(width) if prefix_w + full.width() + ALL_HINT.width() > width => {
            if let Some(short) = short
                && prefix_w + short.width() + ALL_HINT.width() <= width
            {
                writeln!(out, "{painted}  {short}{ALL_HINT}")?;
            } else {
                let body = ui::clip_to_width(short.unwrap_or(full), width.saturating_sub(prefix_w));
                writeln!(out, "{painted}  {body}")?;
                writeln!(out, "{}", ui::clip_to_width(ARROW_ALL_HINT, width))?;
            }
        }
        _ => writeln!(out, "{painted}  {full}{ALL_HINT}")?,
    }
    Ok(())
}

fn closed_room_forge_hint(room: &Room, row: &TaskRow) -> Option<&'static str> {
    if room.open {
        return None;
    }
    let parsed = row.task.as_ref()?.trigger().as_ref().ok()?;
    condition::no_room_hint(parsed)
}

#[allow(clippy::too_many_arguments)]
fn wake_ups(
    out: &mut impl Write,
    room: &Room,
    now: Timestamp,
    all: bool,
    width: Option<usize>,
    current_root: Option<&Path>,
    mux: Option<rimz::ids::MuxName>,
    footer: FooterState,
) -> Result<FooterState> {
    use crate::cli::wake_view::{self, WakeRow};

    let rows = room
        .tasks
        .iter()
        .filter(|row| row.kind == TaskKind::WakeUp)
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return Ok(footer);
    }
    let counts = wake_view::counts(None, rows.iter().map(|row| row.owner_class()));
    let need_you = rows.iter().filter(|row| is_problem(&row.status)).count();
    let health = if need_you == 0 {
        "all healthy".into()
    } else {
        format!("{need_you} need you")
    };
    let body = format!("{counts} · {health}");
    if footer != FooterState::CompactWithAllHint {
        writeln!(out)?;
    }
    let show_hint = !all && footer != FooterState::CompactWithAllHint;
    write_labeled_line(out, "WAKE-UPS", &body, None, show_hint, width)?;
    if !all {
        return Ok(FooterState::CompactWithAllHint);
    }
    let ctx = rows
        .iter()
        .any(|row| row.owner_class() == schedule::DeliveryOwner::SelfWait)
        .then(|| StatePaths::for_project_root(&room.root).ok())
        .flatten()
        .and_then(|paths| crate::cli::ctx::Ctx::for_workspace(paths.workspace_id, mux).ok());
    let snapshot = ctx.as_ref().and_then(|ctx| ctx.resolution_snapshot().ok());
    let audit = ctx.as_ref().and_then(|ctx| ctx.store.audit_rows().ok());
    let agents = audit
        .iter()
        .flat_map(|audit| audit.iter())
        .collect::<Vec<_>>();
    let source = wake_view::room_source(&room.root);
    let wakes = rows
        .iter()
        .filter_map(|row| {
            let task = row.task.as_ref()?;
            let wake = WakeRow::new(
                &row.name,
                task.entry(),
                row.timing
                    .as_ref()
                    .map_or(ArmState::Live, |timing| timing.arm_state()),
                row.watcher_pid,
                snapshot.as_ref(),
                &agents,
                &source,
                now,
            );
            Some((row.you, wake))
        })
        .collect::<Vec<_>>();
    let caller = wakes
        .iter()
        .find(|(you, _)| *you)
        .and_then(|(_, wake)| wake.target_key());
    let wakes = wakes.into_iter().map(|(_, wake)| wake).collect::<Vec<_>>();
    let notices = rows
        .iter()
        .filter_map(|row| Some((row.name.as_str(), closed_room_forge_hint(room, row)?)))
        .collect::<BTreeMap<_, _>>();
    wake_view::write_room(
        out,
        &wakes,
        snapshot.as_ref(),
        caller.as_ref(),
        current_root.unwrap_or(&room.root),
        now,
        |wake| notices.get(wake.name.as_str()).copied(),
    )?;
    Ok(FooterState::Expanded)
}

fn elsewhere(
    out: &mut impl Write,
    model: &ListModel,
    width: Option<usize>,
    last_footer: FooterState,
) -> Result<()> {
    let mut problem = model
        .rooms
        .iter()
        .filter(|room| !room.here)
        .flat_map(|room| room.tasks.iter())
        .filter(|row| is_problem(&row.status))
        .collect::<Vec<_>>();
    if problem.is_empty() {
        return Ok(());
    }
    problem.sort_by(|a, b| {
        a.status
            .rank()
            .cmp(&b.status.rank())
            .then(a.name.cmp(&b.name))
    });
    let lead = status_cell(&problem[0].status, &model.theme);
    let mut groups: Vec<(&'static str, Vec<String>)> = Vec::new();
    for row in &problem {
        let word = status_cell(&row.status, &model.theme).word;
        let name = rimz::packs::one_line(&row.name);
        if let Some((_, names)) = groups.iter_mut().find(|(group, _)| *group == word) {
            names.push(name);
        } else {
            groups.push((word, vec![name]));
        }
    }
    let summary = groups
        .into_iter()
        .map(|(word, names)| format!("{} {word}", names.join(", ")))
        .collect::<Vec<_>>()
        .join(" · ");
    if last_footer != FooterState::CompactWithAllHint {
        writeln!(out)?;
    }
    let prefix_w = lead.glyph.width() + " elsewhere: ".width();
    let painted = ui::paint(lead.style, &lead.glyph);
    match width {
        Some(width) if prefix_w + summary.width() + ALL_HINT.width() > width => {
            let clipped = ui::clip_to_width(&summary, width.saturating_sub(prefix_w));
            writeln!(out, "{painted} elsewhere: {clipped}")?;
            writeln!(out, "{}", ui::clip_to_width(ARROW_ALL_HINT, width))?;
        }
        _ => writeln!(out, "{painted} elsewhere: {summary}{ALL_HINT}")?,
    }
    Ok(())
}
