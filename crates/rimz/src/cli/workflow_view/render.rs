//! Human renderers for `rimz workflow show <RUN>` and `rimz workflow show <RUN> <STEP>`.

use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};

use jiff::Timestamp;
use rimz::store::workflow_run::{TimeoutAgentState, TimeoutChildKind};
use rimz::theme::fmt::{active_duration, age_label, group_thousands, local_clock};
use rimz::transcript::EntryOrigin;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::cli::render::prose::Prose;
use crate::cli::render::status::{self, StateRole};
use crate::cli::render::{
    self, clip_to_width, one_line, paint, palette, run_mark, truncate_left_width,
};

use super::model::{
    ConversationView, RunEndingView, RunView, StepItem, StepView, TimeoutChildView, TimeoutView,
    watch_readings_from_result,
};
use super::value::{
    cap_two_lines, clip_styled, display_width, plural, render_compact_value, render_input_object,
    render_markdown_preview, render_text_preview, render_value, render_watch_readings,
    wrap_at_spaces, wrap_preserving_lines, wrap_styled_at_spaces,
};

pub(in crate::cli) const PIPE_WIDTH: usize = 100;
const CONVERSATION_FOLD_KEEP: usize = 4;

pub(in crate::cli) struct RenderOpts {
    pub(crate) width: usize,
    pub(crate) tz: jiff::tz::TimeZone,
    pub(crate) now: Timestamp,
    pub(crate) full: bool,
}

pub(in crate::cli) fn stdout_width() -> usize {
    let tty = io::stdout().is_terminal();
    let probed = tty.then(|| render::terminal_columns(PIPE_WIDTH));
    let columns_env = (!tty).then(render::columns_env).flatten();
    width_for_tty(tty, probed, columns_env)
}

pub(super) fn width_for_tty(
    stdout_is_tty: bool,
    probed: Option<usize>,
    columns_env: Option<usize>,
) -> usize {
    if stdout_is_tty {
        probed.unwrap_or(PIPE_WIDTH)
    } else {
        columns_env.unwrap_or(PIPE_WIDTH)
    }
}

pub(in crate::cli) fn render_run(
    w: &mut impl Write,
    view: &RunView,
    opts: &RenderOpts,
) -> io::Result<()> {
    let run = &view.run;
    writeln!(w, "{}", run.id)?;

    let (state_role, state_phrase) = match run.state.as_str() {
        "done" => (
            StateRole::Success,
            format!(
                "{} in {}",
                paint(status::role(StateRole::Success), "done"),
                format_took(run.took_ms)
            ),
        ),
        "failed" => (
            StateRole::Failed,
            format!(
                "{} after {}",
                paint(status::role(StateRole::Failed), "failed"),
                format_took(run.took_ms)
            ),
        ),
        "canceled" => (
            StateRole::Waiting,
            format!(
                "{} after {}",
                paint(status::role(StateRole::Waiting), "canceled"),
                format_took(run.took_ms)
            ),
        ),
        _ => (
            StateRole::Working,
            format!(
                "{} {}",
                paint(status::role(StateRole::Working), "running"),
                format_took(run.took_ms)
            ),
        ),
    };
    let _ = state_role;
    let failed_clause = if !run.failed_steps.is_empty() {
        format!(
            " · {}",
            paint(
                status::role(StateRole::Failed),
                &format!(
                    "{} of {} steps failed",
                    run.failed_steps.len(),
                    view.steps.len()
                )
            )
        )
    } else {
        String::new()
    };
    writeln!(
        w,
        "{} · {state_phrase}{failed_clause}",
        paint(palette::body().bold(), &one_line(&run.workflow))
    )?;
    writeln!(
        w,
        "{}  {}",
        paint(palette::muted(), "checkout"),
        render::home_relative_path(&run.checkout)
    )?;

    let timeout_clause = match (&run.timeout, run.timeout_paused, run.expires) {
        (Some(timeout), Some(paused), _) => format!(
            " · timeout {timeout} paused since {} (step {} waits on you)",
            local_clock(paused.since, opts.now, &opts.tz),
            paused.step,
        ),
        (None, Some(paused), _) => format!(
            " · timeout paused since {} (step {} waits on you)",
            local_clock(paused.since, opts.now, &opts.tz),
            paused.step,
        ),
        (Some(timeout), None, _) => format!(" · timeout {timeout}"),
        (None, None, Some(expires)) => {
            format!(" · gives up {}", local_clock(expires, opts.now, &opts.tz))
        }
        (None, None, None) => String::new(),
    };
    writeln!(
        w,
        "{}   {} · launches {} of {}{timeout_clause}",
        paint(palette::muted(), "started"),
        format_full_timestamp(run.started, &opts.tz),
        run.launches.made,
        run.launches.cap
    )?;

    let mut current_phase: Option<&str> = None;
    let mut emitted_any_step = false;
    for step in &view.steps {
        if let Some(phase) = step.phase.as_deref() {
            if current_phase != Some(phase) {
                writeln!(w)?;
                writeln!(w, "{}", format_rule(phase, opts.width))?;
                current_phase = Some(phase);
                emitted_any_step = true;
            }
        } else if !emitted_any_step {
            writeln!(w)?;
            emitted_any_step = true;
        }
        render_step_row(w, step, step.parent.is_some(), opts)?;
    }

    if let Some(ending) = &run.ending {
        writeln!(w)?;
        render_run_ending(w, ending, opts.width)?;
    }

    if !view.next.is_empty() {
        writeln!(w)?;
        for item in &view.next {
            writeln!(w, "{} {}", paint(palette::muted(), "→"), item.command)?;
        }
    }
    Ok(())
}

fn render_run_ending(w: &mut impl Write, ending: &RunEndingView, width: usize) -> io::Result<()> {
    match ending {
        RunEndingView::Done { returned } => {
            let (glyph, style) = run_mark(StateRole::Success);
            writeln!(w, "{}", paint(style, &format!("{glyph} returned")))?;
            for line in render_value(returned, 4, width) {
                writeln!(w, "{line}")?;
            }
        }
        RunEndingView::Failed { step, reason } => {
            let (glyph, style) = run_mark(StateRole::Failed);
            let head = match step {
                Some(n) => format!("{glyph} failed at step {n}"),
                None => format!("{glyph} failed"),
            };
            writeln!(w, "{}", paint(style, &head))?;
            let avail = width.saturating_sub(4).max(1);
            for line in wrap_at_spaces(reason, avail) {
                writeln!(w, "    {line}")?;
            }
        }
        RunEndingView::Canceled => {
            let (glyph, style) = run_mark(StateRole::Waiting);
            writeln!(w, "{}", paint(style, &format!("{glyph} canceled")))?;
        }
    }
    Ok(())
}

pub(in crate::cli) fn render_step(
    w: &mut impl Write,
    view: &StepView,
    opts: &RenderOpts,
) -> io::Result<()> {
    let step = &view.step;
    writeln!(w, "{}", view.run.id)?;
    let phase_suffix = step
        .phase
        .as_deref()
        .map(|phase| format!(" · {}", one_line(phase)))
        .unwrap_or_default();
    let header = format!(
        "{} · step {} of {}{phase_suffix}",
        paint(palette::body().bold(), &one_line(&view.run.workflow)),
        step.number,
        view.total_steps
    );
    for line in wrap_styled_at_spaces(&header, opts.width) {
        writeln!(w, "{line}")?;
    }
    writeln!(w)?;

    // Title line 1: `<glyph> <block>  <what_ran>` (provider kept at every width; wrapped on
    // narrow widths except for single-line shell commands, which clip left).
    let (glyph, glyph_style) = step_glyph(step);
    let is_faint_now = step.block == "now" && step.state == "done";
    let head_prefix_plain = format!("{glyph} {}  ", step.block);
    let what_budget = (step.block == "shell" && step.label.is_none())
        .then(|| opts.width.saturating_sub(head_prefix_plain.width()).max(1));
    let what_ran = format_what_ran(step, true, what_budget);
    if is_faint_now {
        writeln!(w, "{}", paint(palette::faint(), "  now"))?;
    } else if what_ran.is_empty() {
        writeln!(
            w,
            "{} {}",
            paint(glyph_style, glyph),
            paint(palette::muted(), &step.block)
        )?;
    } else {
        let title_one = format!(
            "{} {}  {what_ran}",
            paint(glyph_style, glyph),
            paint(palette::muted(), &step.block)
        );
        if display_width(&title_one) <= opts.width {
            writeln!(w, "{title_one}")?;
        } else {
            let cont_avail = opts.width.saturating_sub(2).max(1);
            for (idx, line) in wrap_styled_at_spaces(&title_one, cont_avail)
                .into_iter()
                .enumerate()
            {
                if idx == 0 {
                    writeln!(w, "{line}")?;
                } else {
                    writeln!(w, "  {line}")?;
                }
            }
        }
    }

    // Title line 2: outcome, duration, time span, timeout (wrapped at narrow widths).
    let outcome = step_title_outcome(step, opts);
    let time_span = step_title_time_span(step, &opts.tz);
    let timeout_dur = step
        .input
        .as_ref()
        .and_then(|input| input.get("timeout"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let timeout_suffix = match (timeout_dur, step.timeout_paused) {
        (Some(dur), Some(paused)) if paused.step == step.number => format!(
            " · timeout {dur} paused since {}",
            format_hms_rel(paused.since, opts.now, &opts.tz)
        ),
        (Some(dur), Some(paused)) => format!(
            " · timeout {dur} paused since {} (step {} waits on you)",
            format_hms_rel(paused.since, opts.now, &opts.tz),
            paused.step,
        ),
        (None, Some(paused)) if paused.step == step.number => format!(
            " · timeout paused since {}",
            format_hms_rel(paused.since, opts.now, &opts.tz)
        ),
        (None, Some(paused)) => format!(
            " · timeout paused since {} (step {} waits on you)",
            format_hms_rel(paused.since, opts.now, &opts.tz),
            paused.step,
        ),
        (Some(dur), None) => format!(" · timeout {dur}"),
        (None, None) => String::new(),
    };
    let title_two = format!("{outcome} · {time_span}{timeout_suffix}");
    let title_two_avail = opts.width.saturating_sub(2).max(1);
    for line in wrap_at_spaces(&title_two, title_two_avail) {
        writeln!(w, "  {line}")?;
    }

    // Section 1: Why it ended (failed steps)
    if step.state == "failed" {
        render_why_it_ended(w, step, opts)?;
    }

    // Section 2: Now (open steps)
    if matches!(step.state.as_str(), "running" | "held" | "due" | "starting") {
        render_now_section(w, step, opts)?;
    }

    // Section 3: Output
    render_output_section(w, view, opts)?;

    // Section 4: Conversation (agent/team steps)
    if let Some(conv) = &view.conversation
        && !conv.human_entries.is_empty()
    {
        render_conversation_section(w, step, conv, opts)?;
    }

    // Section 5: Steps (workflow call)
    if let Some(children) = &view.steps
        && !children.is_empty()
    {
        writeln!(w)?;
        writeln!(w, "{}", format_rule("Steps", opts.width))?;
        for child in children {
            let nested = child.parent.is_some_and(|parent| parent != step.number);
            render_step_row(w, child, nested, opts)?;
        }
    }

    // Section 6: Input
    if let Some(input) = &step.input {
        let lines = render_input_object(input, 2, opts.width, opts.full);
        if !lines.is_empty() {
            writeln!(w)?;
            writeln!(w, "{}", format_rule("Input", opts.width))?;
            for line in lines {
                writeln!(w, "{line}")?;
            }
        }
    }

    // Section 7: Agent / Seats / Files
    render_identity_or_files_section(w, view, opts)?;

    // Next commands (always last, never wrapped)
    if !view.next.is_empty() {
        writeln!(w)?;
        for item in &view.next {
            writeln!(w, "{} {}", paint(palette::muted(), "→"), item.command)?;
        }
    }
    Ok(())
}

fn render_step_row(
    w: &mut impl Write,
    step: &StepItem,
    nested: bool,
    opts: &RenderOpts,
) -> io::Result<()> {
    let is_faint_now = step.block == "now" && step.state == "done";
    let (glyph, glyph_style) = step_glyph(step);
    let num_field = format!("  {:>3} ", step.number);
    let block_field = format_block_field(&step.block, nested);
    let prefix_w = num_field.width() + 1 + 2 + block_field.width(); // 19 for 1..=999

    let has_times =
        step.opened.is_some() && !matches!(step.state.as_str(), "held" | "due" | "starting");
    let start_text = step.opened.map(|at| format_hhmm(at, &opts.tz));
    let took_text = step.took_ms.map(format_took);

    let show_provider = opts.width >= 80;
    let result_indent: usize;

    if opts.width >= 80 {
        result_indent = 19;
        if has_times
            && let (Some(start), Some(took)) = (start_text.as_deref(), took_text.as_deref())
        {
            let took_w = took.width().max(5);
            let right_w = 2 + 5 + 2 + took_w;
            let name_budget = opts.width.saturating_sub(prefix_w + right_w);
            let what_ran = format_what_ran(step, show_provider, Some(name_budget));
            let what_w = display_width(&what_ran);
            let pad = opts.width.saturating_sub(prefix_w + what_w + right_w);
            if is_faint_now {
                let raw = format!(
                    "{num_field}   {block_field}{:pad$}  {start:5}  {took:>took_w$}",
                    ""
                );
                writeln!(w, "{}", paint(palette::faint(), &raw))?;
            } else {
                writeln!(
                    w,
                    "{}{}  {}{what_ran}{:pad$}  {}  {took:>took_w$}",
                    paint(palette::muted(), &num_field),
                    paint(glyph_style, glyph),
                    paint(palette::muted(), &block_field),
                    "",
                    paint(palette::muted(), &format!("{start:5}")),
                )?;
            }
        } else {
            let name_budget = opts.width.saturating_sub(prefix_w);
            let what_ran = format_what_ran(step, show_provider, Some(name_budget));
            write_untimed_head(
                w,
                is_faint_now,
                &num_field,
                glyph,
                glyph_style,
                &block_field,
                &what_ran,
            )?;
        }
    } else if opts.width >= 50 {
        result_indent = 19;
        if has_times && let Some(took) = took_text.as_deref() {
            let took_w = took.width().max(5);
            let right_w = 2 + took_w;
            let name_budget = opts.width.saturating_sub(prefix_w + right_w);
            let what_ran = format_what_ran(step, false, Some(name_budget));
            let what_w = display_width(&what_ran);
            let pad = opts.width.saturating_sub(prefix_w + what_w + right_w);
            if is_faint_now {
                let raw = format!("{num_field}   {block_field}{:pad$}  {took:>took_w$}", "");
                writeln!(w, "{}", paint(palette::faint(), &raw))?;
            } else {
                writeln!(
                    w,
                    "{}{}  {}{what_ran}{:pad$}  {took:>took_w$}",
                    paint(palette::muted(), &num_field),
                    paint(glyph_style, glyph),
                    paint(palette::muted(), &block_field),
                    "",
                )?;
            }
        } else {
            let name_budget = opts.width.saturating_sub(prefix_w);
            let what_ran = format_what_ran(step, false, Some(name_budget));
            write_untimed_head(
                w,
                is_faint_now,
                &num_field,
                glyph,
                glyph_style,
                &block_field,
                &what_ran,
            )?;
        }
    } else {
        result_indent = 9;
        let block_trimmed = block_field.trim_end();
        let block_trimmed_w = block_trimmed.width();
        let compact_prefix_w = num_field.width() + 1 + 2 + block_trimmed_w;
        if has_times && let Some(took) = took_text.as_deref() {
            let took_w = took.width().max(5);
            let pad = opts.width.saturating_sub(compact_prefix_w + took_w);
            if is_faint_now {
                let raw = format!("{num_field}   {block_trimmed}{:pad$}{took:>took_w$}", "");
                writeln!(w, "{}", paint(palette::faint(), &raw))?;
            } else {
                writeln!(
                    w,
                    "{}{}  {}{:pad$}{took:>took_w$}",
                    paint(palette::muted(), &num_field),
                    paint(glyph_style, glyph),
                    paint(palette::muted(), block_trimmed),
                    "",
                )?;
            }
        } else if is_faint_now {
            writeln!(
                w,
                "{}",
                paint(palette::faint(), &format!("{num_field}   {block_trimmed}"))
            )?;
        } else {
            writeln!(
                w,
                "{}{}  {}",
                paint(palette::muted(), &num_field),
                paint(glyph_style, glyph),
                paint(palette::muted(), block_trimmed),
            )?;
        }
    }

    let content_width = opts.width.saturating_sub(result_indent).max(1);
    let pad = " ".repeat(result_indent);

    if opts.width < 50 && !is_faint_now {
        let what_ran = format_what_ran(step, false, Some(content_width));
        if !what_ran.is_empty() {
            writeln!(w, "{pad}{what_ran}")?;
        }
    }

    for line in run_row_result_lines(step, content_width, opts) {
        if line.is_empty() {
            writeln!(w)?;
        } else {
            writeln!(w, "{pad}{line}")?;
        }
    }
    Ok(())
}

fn write_untimed_head(
    w: &mut impl Write,
    is_faint_now: bool,
    num_field: &str,
    glyph: &str,
    glyph_style: anstyle::Style,
    block_field: &str,
    what_ran: &str,
) -> io::Result<()> {
    if is_faint_now {
        writeln!(
            w,
            "{}",
            paint(
                palette::faint(),
                &format!("{num_field}   {}", block_field.trim_end())
            )
        )
    } else if what_ran.is_empty() {
        writeln!(
            w,
            "{}{}  {}",
            paint(palette::muted(), num_field),
            paint(glyph_style, glyph),
            paint(palette::muted(), block_field.trim_end()),
        )
    } else {
        writeln!(
            w,
            "{}{}  {}{what_ran}",
            paint(palette::muted(), num_field),
            paint(glyph_style, glyph),
            paint(palette::muted(), block_field),
        )
    }
}

fn format_block_field(block: &str, nested: bool) -> String {
    if !nested {
        return format!("{block:<8}  ");
    }
    match block.width() {
        0..=6 => format!("  {block:<6}  "),
        7 => format!("  {block} "),
        _ => format!(" {block} "),
    }
}

fn step_glyph(step: &StepItem) -> (&'static str, anstyle::Style) {
    if step.block == "now" && step.state == "done" {
        return (" ", palette::faint());
    }
    match step.state.as_str() {
        "done" => run_mark(StateRole::Success),
        "failed" => run_mark(StateRole::Failed),
        "running" => run_mark(StateRole::Working),
        _ => run_mark(StateRole::Waiting),
    }
}

fn agent_or_team_what_ran(step: &StepItem) -> String {
    let input_key = if step.block == "team" {
        "team"
    } else {
        "profile"
    };
    if let Some(from_input) = step
        .input
        .as_ref()
        .and_then(|input| input.get(input_key))
        .and_then(Value::as_str)
        .map(one_line)
        .filter(|s| !s.is_empty())
    {
        return from_input;
    }
    let summary = one_line(&step.summary);
    strip_trailing_paren(&summary).to_owned()
}

fn strip_trailing_paren(text: &str) -> &str {
    if let Some(before) = text.strip_suffix(')')
        && let Some((head, inner)) = before.rsplit_once(" (")
        && !head.trim().is_empty()
        && !inner.is_empty()
        && !inner.contains('(')
    {
        return head;
    }
    text
}

fn format_what_ran(step: &StepItem, show_provider: bool, budget: Option<usize>) -> String {
    match step.block.as_str() {
        "now" => String::new(),
        "agent" | "team" => {
            let name = agent_or_team_what_ran(step);
            let handle = step.display_handle();
            let provider = step.agent.as_ref().map(|a| a.provider.as_str());
            let mut parts = name;
            if let Some(handle) = handle {
                let handle_styled = match provider {
                    Some(p) => paint(palette::identity(p), handle),
                    None => handle.to_owned(),
                };
                if !parts.is_empty() {
                    parts.push_str("  ");
                }
                parts.push_str(&handle_styled);
                if show_provider && let Some(p) = provider {
                    let pname = palette::identity_name(p);
                    parts.push_str(" · ");
                    parts.push_str(&paint(palette::identity(p), &pname));
                }
            } else if show_provider && let Some(p) = provider {
                let pname = palette::identity_name(p);
                if !parts.is_empty() {
                    parts.push_str("  ");
                }
                parts.push_str(&paint(palette::identity(p), &pname));
            }
            match budget {
                Some(max) => clip_styled(&parts, max),
                None => parts,
            }
        }
        "shell" => {
            if let Some(label) = step.label.as_deref() {
                let text = one_line(label);
                return budget.map_or(text.clone(), |max| clip_to_width(&text, max));
            }
            let cmd = step
                .input
                .as_ref()
                .and_then(|input| input.get("command"))
                .and_then(Value::as_str)
                .map(one_line)
                .unwrap_or_else(|| one_line(&step.summary));
            budget.map_or(cmd.clone(), |max| truncate_left_width(&cmd, max))
        }
        "watch" => {
            let raw = step
                .label
                .as_deref()
                .map(one_line)
                .or_else(|| {
                    step.input
                        .as_ref()
                        .and_then(|input| input.get("when"))
                        .and_then(Value::as_str)
                        .map(one_line)
                })
                .unwrap_or_else(|| one_line(&step.summary));
            budget.map_or(raw.clone(), |max| clip_to_width(&raw, max))
        }
        "sleep" => {
            let raw = step
                .input
                .as_ref()
                .and_then(|input| input.get("for"))
                .and_then(Value::as_str)
                .map(one_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| one_line(&step.summary));
            budget.map_or(raw.clone(), |max| clip_to_width(&raw, max))
        }
        "workflow" => {
            let name = step
                .input
                .as_ref()
                .and_then(|input| {
                    if let Some(target) = input
                        .get("name")
                        .or_else(|| input.get("path"))
                        .and_then(Value::as_str)
                        .map(one_line)
                        .filter(|s| !s.is_empty())
                    {
                        Some(target)
                    } else if input.get("script").and_then(Value::as_str).is_some() {
                        Some("(script)".to_owned())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| {
                    let raw = one_line(&step.summary);
                    if let Some(rest) = raw
                        .strip_prefix("name ")
                        .or_else(|| raw.strip_prefix("path "))
                    {
                        rest.to_owned()
                    } else if raw.starts_with("script ") || raw == "script" {
                        "(script)".to_owned()
                    } else {
                        raw
                    }
                });
            budget.map_or(name.clone(), |max| clip_to_width(&name, max))
        }
        _ => {
            let text = one_line(&step.summary);
            budget.map_or(text.clone(), |max| clip_to_width(&text, max))
        }
    }
}

fn run_row_result_lines(step: &StepItem, width: usize, opts: &RenderOpts) -> Vec<String> {
    if step.stopped_with_call {
        return vec![paint(
            status::role(StateRole::Failed),
            "stopped with the call",
        )];
    }
    if step.block == "now" && step.state == "done" {
        return Vec::new();
    }
    match step.state.as_str() {
        "done" => run_row_done_lines(step, width),
        "failed" => run_row_failed_lines(step, width, opts),
        "held" => run_row_held_lines(step, width, opts),
        "due" => vec!["due".to_owned()],
        "starting" => vec!["starting".to_owned()],
        "running" => run_row_running_lines(step, width, opts),
        _ => Vec::new(),
    }
}

fn run_row_done_lines(step: &StepItem, width: usize) -> Vec<String> {
    match step.block.as_str() {
        "shell" => {
            let Some(res) = &step.result else {
                return Vec::new();
            };
            let code = res.get("code").and_then(Value::as_i64).unwrap_or(0);
            let stdout = res.get("stdout").and_then(Value::as_str).unwrap_or("");
            if stdout.trim().is_empty() && code == 0 {
                return Vec::new();
            }
            if let Ok(parsed) = serde_json::from_str::<Value>(stdout.trim()) {
                return render_compact_value(&parsed, width);
            }
            render_text_preview(stdout, width)
        }
        "agent" | "team" => {
            if let Some(report) = step.plain_report() {
                return render_markdown_preview(report, width);
            }
            step.result
                .as_ref()
                .map(|val| render_compact_value(val, width))
                .unwrap_or_default()
        }
        "watch" => step
            .result
            .as_ref()
            .and_then(watch_readings_from_result)
            .map(|readings| cap_two_lines(render_watch_readings(None, &readings, width), width))
            .unwrap_or_default(),
        "sleep" => Vec::new(),
        _ => step
            .result
            .as_ref()
            .map(|val| render_compact_value(val, width))
            .unwrap_or_default(),
    }
}

fn run_row_failed_lines(step: &StepItem, width: usize, opts: &RenderOpts) -> Vec<String> {
    let mut lines = Vec::new();
    let reason = run_view_failure_reason(step);
    for line in wrap_at_spaces(&reason, width) {
        lines.push(paint(status::role(StateRole::Failed), &line));
    }
    let ref_ts = step.settled.unwrap_or(opts.now);
    if let Some(timeout) = &step.at_timeout {
        let state_line = format_timeout_state_line(step, timeout, ref_ts, &opts.tz);
        lines.extend(wrap_styled_at_spaces(&state_line, width));
        if !timeout.children.is_empty() {
            let stopped_line =
                format_timeout_children_line(step.display_handle(), &timeout.children);
            lines.extend(wrap_at_spaces(&stopped_line, width));
        }
    }
    if step.block == "watch"
        && let Some(look) = &step.last_look
    {
        let prefix = paint(
            palette::muted(),
            &format!("last look {}", local_clock(look.at, ref_ts, &opts.tz)),
        );
        lines.extend(render_watch_readings(Some(&prefix), &look.readings, width));
    }
    lines
}

fn run_view_failure_reason(step: &StepItem) -> String {
    let Some(failure) = &step.failure else {
        return "failed".to_owned();
    };
    let cause = failure.get("cause").and_then(Value::as_str).unwrap_or("");
    let reason = failure
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("failed");

    if step.block == "shell"
        && cause == "exit"
        && let Some(code) = failure.get("code").and_then(Value::as_i64)
    {
        return match step.shell_last_line.as_deref() {
            Some(last) => format!("exit {code} · {}", one_line(last)),
            None => format!("exit {code}"),
        };
    }

    let base = if cause == "timeout"
        && let Some((_, tail)) = split_timeout_reason(reason)
        && let Some(dur) = timeout_elapsed_label(step, reason)
    {
        format!("timed out after {dur}{tail}")
    } else {
        reason.to_owned()
    };

    if step.block == "shell"
        && let Some(last) = step.shell_last_line.as_deref()
    {
        format!("{base} · {}", one_line(last))
    } else {
        base
    }
}

fn format_timeout_state_line(
    step: &StepItem,
    timeout: &TimeoutView,
    ref_ts: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> String {
    let agent = &timeout.agent;
    let mut text = match agent.state {
        TimeoutAgentState::AtRest => match agent.since {
            Some(since) => format!("at rest since {}", local_clock(since, ref_ts, tz)),
            None => "at rest".to_owned(),
        },
        TimeoutAgentState::MidTurn => {
            let mut s = match agent.since {
                Some(since) => format!("mid-turn since {}", local_clock(since, ref_ts, tz)),
                None => "mid-turn".to_owned(),
            };
            if let Some(last) = agent.last_activity {
                s.push_str(&format!(
                    ", last activity {}",
                    local_clock(last, ref_ts, tz)
                ));
            }
            s
        }
        TimeoutAgentState::AskingUser => {
            let mut s = match agent.since {
                Some(since) => format!("asking you since {}", local_clock(since, ref_ts, tz)),
                None => "asking you".to_owned(),
            };
            if let Some(ask) = agent.ask.as_deref().map(one_line).filter(|a| !a.is_empty()) {
                s.push_str(": ");
                s.push_str(&ask);
            }
            s
        }
        TimeoutAgentState::NotRegistered => {
            "never registered: the launch made no agent session".to_owned()
        }
        TimeoutAgentState::Unknown => match agent.last_activity {
            Some(last) => format!(
                "state unknown, last activity {}",
                local_clock(last, ref_ts, tz)
            ),
            None => "state unknown".to_owned(),
        },
    };
    if matches!(agent.state, TimeoutAgentState::AtRest)
        && let Some(first) = timeout.children.first()
    {
        let kind = child_kind_word(first.kind);
        let handle = child_display_handle(first);
        let provider = palette::identity_name(&first.provider);
        let meta = match first.profile.as_deref() {
            Some(profile) if !profile.is_empty() => format!("{profile} · {provider}"),
            _ => provider,
        };
        let extra = if timeout.children.len() > 1 {
            format!(" and {} more", timeout.children.len() - 1)
        } else {
            String::new()
        };
        text.push_str(&format!(", {kind} {handle} ({meta}){extra} still running"));
    }
    if let Some(seat_handle) = agent.handle.as_deref()
        && Some(seat_handle) != step.display_handle()
    {
        let styled = match agent.provider.as_deref() {
            Some(provider) => paint(palette::identity(provider), seat_handle),
            None => seat_handle.to_owned(),
        };
        return format!("{styled} {text}");
    }
    text
}

fn format_timeout_children_line(
    parent_handle: Option<&str>,
    children: &[TimeoutChildView],
) -> String {
    let Some(first) = children.first() else {
        return String::new();
    };
    let handle = child_display_handle(first);
    let extra = if children.len() > 1 {
        format!(" and {} more", children.len() - 1)
    } else {
        String::new()
    };
    if let (Some(started), Some(stopped)) = (first.started, first.stopped_at) {
        let dur_ms = stopped.duration_since(started).as_millis().max(0) as u64;
        let dur = format_took(dur_ms);
        return format!("RimZ stopped {handle} {dur} after it started{extra}");
    }
    match parent_handle {
        Some(parent) => format!("RimZ stopped {handle}{extra} with {parent}"),
        None => format!("RimZ stopped {handle}{extra}"),
    }
}

fn run_row_held_lines(step: &StepItem, width: usize, opts: &RenderOpts) -> Vec<String> {
    let Some(hold) = &step.hold else {
        return vec!["held".to_owned()];
    };
    let age = age_label(opts.now.duration_since(hold.since).as_secs().max(0) as u64);
    let phrase = if hold.by == "parallel" {
        format!("held {age} by the run's parallel cap")
    } else {
        let reason = hold.reason.as_deref().unwrap_or("");
        format!("held {age} by the room: {reason}")
    };
    let mut lines = wrap_at_spaces(&phrase, width);
    if let Some(until) = hold.gives_up {
        lines.push(format!(
            "gives up {}",
            local_clock(until, opts.now, &opts.tz)
        ));
    }
    lines
}

fn run_row_running_lines(step: &StepItem, width: usize, opts: &RenderOpts) -> Vec<String> {
    if step.is_agent_or_team() {
        let Some(live) = &step.live else {
            return vec!["running · state unknown".to_owned()];
        };
        if live.asks_user || live.state == TimeoutAgentState::AskingUser {
            let waits = paint(status::role(StateRole::Waiting), "waits on you");
            let handle = live
                .actor_handle
                .as_deref()
                .or_else(|| step.display_handle())
                .unwrap_or("agent");
            let provider = live
                .actor_provider
                .as_deref()
                .or_else(|| step.agent.as_ref().map(|a| a.provider.as_str()));
            let handle_styled = match provider {
                Some(p) => paint(palette::identity(p), handle),
                None => handle.to_owned(),
            };
            return vec![format!("{waits} · {handle_styled} asks")];
        }
        let detail = match live.state {
            TimeoutAgentState::AtRest => match live.since {
                Some(since) => format!("at rest since {}", local_clock(since, opts.now, &opts.tz)),
                None => "at rest".to_owned(),
            },
            TimeoutAgentState::MidTurn => match live.since {
                Some(since) => format!("mid-turn since {}", local_clock(since, opts.now, &opts.tz)),
                None => "mid-turn".to_owned(),
            },
            TimeoutAgentState::AskingUser => "asks".to_owned(),
            TimeoutAgentState::NotRegistered | TimeoutAgentState::Unknown => {
                "state unknown".to_owned()
            }
        };
        return vec![format!("running · {detail}")];
    }
    if step.block == "watch" {
        if let Some(look) = &step.last_look {
            let prefix = paint(
                palette::muted(),
                &format!("last look {}", local_clock(look.at, opts.now, &opts.tz)),
            );
            return render_watch_readings(Some(&prefix), &look.readings, width);
        }
        return vec!["watching".to_owned()];
    }
    if step.block == "sleep" {
        if let Some(until) = step.until {
            let phrase = format!("sleeping until {}", local_clock(until, opts.now, &opts.tz));
            return wrap_at_spaces(&phrase, width);
        }
        return vec!["sleeping".to_owned()];
    }
    if step.block == "workflow"
        && let Some(paused) = step.timeout_paused
    {
        let phrase = format!(
            "running · timeout paused since {} (step {} waits on you)",
            local_clock(paused.since, opts.now, &opts.tz),
            paused.step,
        );
        return wrap_at_spaces(&phrase, width);
    }
    vec!["running".to_owned()]
}

fn render_why_it_ended(w: &mut impl Write, step: &StepItem, opts: &RenderOpts) -> io::Result<()> {
    writeln!(w)?;
    writeln!(w, "{}", format_rule("Why it ended", opts.width))?;
    let reason = step
        .failure
        .as_ref()
        .and_then(|f| f.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or("failed");
    let body_avail = opts.width.saturating_sub(2).max(1);
    for line in wrap_at_spaces(reason, body_avail) {
        writeln!(w, "  {}", paint(status::role(StateRole::Failed), &line))?;
    }
    if let Some(stage) = step.board.as_deref() {
        writeln!(w, "  {}  Stage: {stage}", paint(palette::muted(), "board"))?;
    }
    if let Some(timeout) = &step.at_timeout {
        writeln!(w)?;
        render_timeout_detail(w, step, timeout, opts)?;
    }
    if step.block == "watch"
        && let Some(look) = &step.last_look
    {
        writeln!(w)?;
        let ref_ts = step.settled.unwrap_or(opts.now);
        writeln!(
            w,
            "  {}  {}",
            paint(palette::muted(), "last look"),
            format_hms_rel(look.at, ref_ts, &opts.tz)
        )?;
        write_readings_kv(w, &look.readings, 4)?;
    }
    Ok(())
}

fn render_timeout_detail(
    w: &mut impl Write,
    step: &StepItem,
    timeout: &TimeoutView,
    opts: &RenderOpts,
) -> io::Result<()> {
    let ref_ts = step.settled.unwrap_or(opts.now);
    let parent_handle = step.display_handle();
    let step_provider = step.agent.as_ref().map(|agent| agent.provider.as_str());
    let (subject_handle, subject_provider) = match (
        timeout.agent.handle.as_deref(),
        timeout.agent.provider.as_deref(),
    ) {
        (Some(handle), provider) => (Some(handle), provider.or(step_provider)),
        (None, Some(provider)) if step_provider.is_some_and(|step_p| step_p != provider) => {
            (None, Some(provider))
        }
        (None, provider) => (parent_handle, provider.or(step_provider)),
    };
    if timeout.agent.state == TimeoutAgentState::NotRegistered
        && subject_handle.is_none()
        && timeout.children.is_empty()
    {
        writeln!(w, "  never registered: the launch made no agent session")?;
        return Ok(());
    }

    let subject_label = subject_handle.unwrap_or("(agent)");
    let col_w = std::iter::once(subject_label.width())
        .chain(
            timeout
                .children
                .iter()
                .map(|child| child_display_handle(child).width()),
        )
        .max()
        .unwrap_or(0)
        + 3;
    let val_indent = 2 + col_w;
    let val_avail = opts.width.saturating_sub(val_indent).max(1);
    let cont_pad = " ".repeat(val_indent);

    let subject_styled = match subject_provider {
        Some(provider) => paint(palette::identity(provider), subject_label),
        None => subject_label.to_owned(),
    };
    let subject_gap = col_w.saturating_sub(subject_label.width());
    let agent_desc = format_step_timeout_agent(timeout, ref_ts, &opts.tz);
    let wrapped = wrap_at_spaces(&agent_desc, val_avail);
    for (idx, line) in wrapped.into_iter().enumerate() {
        if idx == 0 {
            writeln!(w, "  {subject_styled}{:subject_gap$}{line}", "")?;
        } else {
            writeln!(w, "{cont_pad}{line}")?;
        }
    }

    for child in &timeout.children {
        let ch_label = child_display_handle(child);
        let ch_styled = paint(palette::identity(&child.provider), &ch_label);
        let ch_gap = col_w.saturating_sub(ch_label.width());
        let kind = child_kind_word(child.kind);
        let provider_name = palette::identity_name(&child.provider);
        let title_line = match child.profile.as_deref() {
            Some(profile) if !profile.is_empty() => format!(
                "{kind} {profile} · {}",
                paint(palette::identity(&child.provider), &provider_name)
            ),
            _ => format!(
                "{kind} · {}",
                paint(palette::identity(&child.provider), &provider_name)
            ),
        };
        for (idx, line) in wrap_styled_at_spaces(&title_line, val_avail)
            .into_iter()
            .enumerate()
        {
            if idx == 0 {
                writeln!(w, "  {ch_styled}{:ch_gap$}{line}", "")?;
            } else {
                writeln!(w, "{cont_pad}{line}")?;
            }
        }

        let mut meta_parts = Vec::new();
        if let Some(started) = child.started {
            meta_parts.push(format!(
                "started {}",
                format_hms_rel(started, ref_ts, &opts.tz)
            ));
        }
        meta_parts.push(timeout_state_words(child.state).to_owned());
        if let Some(last) = child.last_activity {
            meta_parts.push(format!(
                "last activity {}",
                format_hms_rel(last, ref_ts, &opts.tz)
            ));
        }
        for line in wrap_at_spaces(&meta_parts.join(" · "), val_avail) {
            writeln!(w, "{cont_pad}{line}")?;
        }

        if let Some(task) = child
            .task
            .as_deref()
            .map(one_line)
            .filter(|t| !t.is_empty())
        {
            let task_avail = val_avail.saturating_sub(6).max(1);
            let task_pad = " ".repeat(val_indent + 6);
            for (idx, line) in wrap_at_spaces(&task, task_avail).into_iter().enumerate() {
                if idx == 0 {
                    writeln!(w, "{cont_pad}{}  {line}", paint(palette::muted(), "task"))?;
                } else {
                    writeln!(w, "{task_pad}{line}")?;
                }
            }
        }

        let stop_line = match (child.stopped_at, parent_handle) {
            (Some(at), Some(parent)) => format!(
                "RimZ stopped it with {parent} at {}",
                format_hms_rel(at, ref_ts, &opts.tz)
            ),
            (Some(at), None) => format!(
                "RimZ stopped it at {}",
                format_hms_rel(at, ref_ts, &opts.tz)
            ),
            (None, Some(parent)) => format!("RimZ stopped {ch_label} with {parent}"),
            (None, None) => format!("RimZ stopped {ch_label}"),
        };
        for line in wrap_at_spaces(&stop_line, val_avail) {
            writeln!(w, "{cont_pad}{line}")?;
        }
    }
    Ok(())
}

fn format_step_timeout_agent(
    timeout: &TimeoutView,
    ref_ts: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> String {
    let agent = &timeout.agent;
    match agent.state {
        TimeoutAgentState::AtRest => match agent.since {
            Some(since) => {
                let before_ms = ref_ts.duration_since(since).as_millis().max(0) as u64;
                format!(
                    "at rest since {}, {} before the timeout",
                    format_hms_rel(since, ref_ts, tz),
                    format_took(before_ms)
                )
            }
            None => "at rest".to_owned(),
        },
        TimeoutAgentState::MidTurn => {
            let mut parts = Vec::new();
            parts.push(match agent.since {
                Some(since) => format!("mid-turn since {}", format_hms_rel(since, ref_ts, tz)),
                None => "mid-turn".to_owned(),
            });
            if let Some(last) = agent.last_activity {
                parts.push(format!(
                    "last activity {}",
                    format_hms_rel(last, ref_ts, tz)
                ));
            }
            parts.join(" · ")
        }
        TimeoutAgentState::AskingUser => {
            let mut s = match agent.since {
                Some(since) => format!("asking you since {}", format_hms_rel(since, ref_ts, tz)),
                None => "asking you".to_owned(),
            };
            if let Some(ask) = agent.ask.as_deref().map(one_line).filter(|a| !a.is_empty()) {
                s.push_str(": ");
                s.push_str(&ask);
            }
            s
        }
        TimeoutAgentState::NotRegistered => {
            "never registered: the launch made no agent session".to_owned()
        }
        TimeoutAgentState::Unknown => match agent.last_activity {
            Some(last) => format!(
                "state unknown · last activity {}",
                format_hms_rel(last, ref_ts, tz)
            ),
            None => "state unknown".to_owned(),
        },
    }
}

fn render_now_section(w: &mut impl Write, step: &StepItem, opts: &RenderOpts) -> io::Result<()> {
    writeln!(w)?;
    writeln!(w, "{}", format_rule("Now", opts.width))?;
    let body_avail = opts.width.saturating_sub(2).max(1);
    if step.state == "held" {
        for line in run_row_held_lines(step, body_avail, opts) {
            writeln!(w, "  {line}")?;
        }
        return Ok(());
    }
    if step.state == "due" || step.state == "starting" {
        writeln!(w, "  {}", step.state)?;
        return Ok(());
    }
    if step.is_agent_or_team() {
        let live_ref = step.live.as_ref();
        let handle = live_ref
            .and_then(|live| live.actor_handle.as_deref())
            .or_else(|| step.display_handle());
        let provider = live_ref
            .and_then(|live| live.actor_provider.as_deref())
            .or_else(|| step.agent.as_ref().map(|a| a.provider.as_str()));
        let handle_prefix = handle.map(|h| match provider {
            Some(p) => format!("{}  ", paint(palette::identity(p), h)),
            None => format!("{h}  "),
        });
        let detail = match &step.live {
            Some(live) => {
                let mut parts = Vec::new();
                match live.state {
                    TimeoutAgentState::AtRest => parts.push(match live.since {
                        Some(since) => format!(
                            "at rest since {}",
                            format_hms_rel(since, opts.now, &opts.tz)
                        ),
                        None => "at rest".to_owned(),
                    }),
                    TimeoutAgentState::MidTurn => parts.push(match live.since {
                        Some(since) => format!(
                            "mid-turn since {}",
                            format_hms_rel(since, opts.now, &opts.tz)
                        ),
                        None => "mid-turn".to_owned(),
                    }),
                    TimeoutAgentState::AskingUser => {
                        let mut s = match live.since {
                            Some(since) => format!(
                                "{} since {}",
                                paint(status::role(StateRole::Waiting), "waits on you"),
                                format_hms_rel(since, opts.now, &opts.tz)
                            ),
                            None => paint(status::role(StateRole::Waiting), "waits on you"),
                        };
                        if let Some(ask) =
                            live.ask.as_deref().map(one_line).filter(|a| !a.is_empty())
                        {
                            s.push_str(": ");
                            s.push_str(&ask);
                        }
                        parts.push(s);
                    }
                    TimeoutAgentState::NotRegistered | TimeoutAgentState::Unknown => {
                        parts.push("state unknown".to_owned());
                    }
                }
                if let Some(last) = live.last_activity {
                    parts.push(format!(
                        "last activity {}",
                        format_hms_rel(last, opts.now, &opts.tz)
                    ));
                }
                parts.join(" · ")
            }
            None => "state unknown".to_owned(),
        };
        let combined = format!("{}{detail}", handle_prefix.unwrap_or_default());
        for line in wrap_styled_at_spaces(&combined, body_avail) {
            writeln!(w, "  {line}")?;
        }
        return Ok(());
    }
    if step.block == "watch"
        && let Some(look) = &step.last_look
    {
        writeln!(
            w,
            "  {}  {}",
            paint(palette::muted(), "last look"),
            format_hms_rel(look.at, opts.now, &opts.tz)
        )?;
        write_readings_kv(w, &look.readings, 4)?;
        return Ok(());
    }
    if step.block == "sleep" {
        if let Some(until) = step.until {
            let line = format!(
                "{}  {}",
                paint(palette::muted(), "sleeping until"),
                format_full_timestamp(until, &opts.tz)
            );
            for wrapped in wrap_styled_at_spaces(&line, body_avail) {
                writeln!(w, "  {wrapped}")?;
            }
        } else {
            writeln!(w, "  sleeping")?;
        }
        return Ok(());
    }
    writeln!(w, "  running")
}

fn render_output_section(w: &mut impl Write, view: &StepView, opts: &RenderOpts) -> io::Result<()> {
    let step = &view.step;
    match step.block.as_str() {
        "shell" => render_shell_output(w, view, opts),
        "agent" | "team" => {
            if step.state != "done" {
                return Ok(());
            }
            if let Some(report) = step.plain_report() {
                writeln!(w)?;
                writeln!(w, "{}", format_rule("Output", opts.width))?;
                for line in Prose::Light.lines(report, opts.width.saturating_sub(2).max(1)) {
                    if line.is_empty() {
                        writeln!(w)?;
                    } else {
                        writeln!(w, "  {line}")?;
                    }
                }
                return Ok(());
            }
            if let Some(res) = &step.result {
                writeln!(w)?;
                writeln!(w, "{}", format_rule("Output", opts.width))?;
                for line in render_value(res, 2, opts.width) {
                    writeln!(w, "{line}")?;
                }
            }
            Ok(())
        }
        "watch" => {
            if let Some(readings) = step.result.as_ref().and_then(watch_readings_from_result) {
                writeln!(w)?;
                writeln!(w, "{}", format_rule("Output", opts.width))?;
                write_readings_kv(w, &readings, 2)?;
            }
            Ok(())
        }
        "now" => {
            if let Some(ms) = step.result.as_ref().and_then(Value::as_i64)
                && let Ok(ts) = Timestamp::from_millisecond(ms)
            {
                writeln!(w)?;
                writeln!(w, "{}", format_rule("Output", opts.width))?;
                writeln!(w, "  {}", format_full_timestamp(ts, &opts.tz))?;
            }
            Ok(())
        }
        "sleep" => {
            if let Some(res) = &step.result
                && !res.is_null()
            {
                writeln!(w)?;
                writeln!(w, "{}", format_rule("Output", opts.width))?;
                for line in render_value(res, 2, opts.width) {
                    writeln!(w, "{line}")?;
                }
            }
            Ok(())
        }
        _ => {
            if let Some(res) = &step.result {
                writeln!(w)?;
                writeln!(w, "{}", format_rule("Output", opts.width))?;
                for line in render_value(res, 2, opts.width) {
                    writeln!(w, "{line}")?;
                }
            }
            Ok(())
        }
    }
}

fn render_shell_output(w: &mut impl Write, view: &StepView, opts: &RenderOpts) -> io::Result<()> {
    let step = &view.step;
    let stdout = step
        .result
        .as_ref()
        .or(step.failure.as_ref())
        .and_then(|val| val.get("stdout"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let has_stdout = !stdout.trim().is_empty();
    let show_log = view
        .log
        .as_ref()
        .is_some_and(|log| log.lines > 0 && !log.matches_stdout);
    if !has_stdout && !show_log && step.state != "failed" {
        return Ok(());
    }

    writeln!(w)?;
    writeln!(w, "{}", format_rule("Output", opts.width))?;

    if has_stdout {
        let content_indent = if show_log {
            writeln!(w, "  {}", paint(palette::muted(), "stdout"))?;
            4
        } else {
            2
        };
        if let Ok(parsed) = serde_json::from_str::<Value>(stdout.trim()) {
            for line in render_value(&parsed, content_indent, opts.width) {
                writeln!(w, "{line}")?;
            }
        } else {
            let avail = opts.width.saturating_sub(content_indent).max(1);
            let pad = " ".repeat(content_indent);
            for line in wrap_preserving_lines(stdout, avail) {
                if line.is_empty() {
                    writeln!(w)?;
                } else {
                    writeln!(w, "{pad}{line}")?;
                }
            }
        }
    } else {
        writeln!(
            w,
            "  {}  {}",
            paint(palette::muted(), "stdout"),
            paint(palette::faint(), "(empty)")
        )?;
    }

    if show_log && let Some(log) = &view.log {
        let label = paint(palette::muted(), "log");
        let summary = if log.lines > log.tail.len() {
            format!(
                "last {} of {} lines",
                log.tail.len(),
                group_thousands(log.lines as u64)
            )
        } else {
            format!(
                "{} {}",
                group_thousands(log.lines as u64),
                plural(log.lines, "line", "lines")
            )
        };
        if has_stdout {
            writeln!(w)?;
        }
        writeln!(w, "  {label}     {summary}")?;
        writeln!(w)?;
        let avail = opts.width.saturating_sub(4).max(1);
        for line in &log.tail {
            if line.trim().is_empty() {
                writeln!(w)?;
            } else {
                for wrapped in wrap_preserving_lines(line, avail) {
                    if wrapped.is_empty() {
                        writeln!(w)?;
                    } else {
                        writeln!(w, "    {wrapped}")?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn render_conversation_section(
    w: &mut impl Write,
    step: &StepItem,
    conv: &ConversationView,
    opts: &RenderOpts,
) -> io::Result<()> {
    let shown = conv.human_entries.len();
    let count_phrase = if shown == conv.total {
        format!("{} {}", conv.total, plural(conv.total, "entry", "entries"))
    } else {
        format!(
            "last {shown} of {} {}",
            conv.total,
            plural(conv.total, "entry", "entries")
        )
    };
    let drop_suffix = match (conv.dropped_prompt, conv.dropped_report) {
        (true, true) => ", without the prompt and the report",
        (true, false) => ", without the prompt",
        (false, true) => ", without the report",
        (false, false) => "",
    };
    let leader_prefix = if step.block == "team"
        && let Some(handle) = step.display_handle()
    {
        format!(" · {handle}")
    } else {
        String::new()
    };
    let title = format!("Conversation{leader_prefix} · {count_phrase}{drop_suffix}");
    writeln!(w)?;
    writeln!(w, "{}", format_rule(&title, opts.width))?;

    let ref_ts = step.settled.unwrap_or(opts.now);
    let provider = step.agent.as_ref().map(|a| a.provider.as_str());
    let body_width = opts.width.saturating_sub(4).max(1);

    for (idx, entry) in conv.human_entries.iter().enumerate() {
        if idx > 0 {
            writeln!(w)?;
        }
        let clock = paint(
            palette::muted(),
            &format_hms_rel(entry.at, ref_ts, &opts.tz),
        );
        let sender = match entry.origin {
            EntryOrigin::Human => paint(palette::cool(), &entry.human_from),
            EntryOrigin::Harness => paint(palette::muted(), &entry.human_from),
            EntryOrigin::Agent => match provider {
                Some(p) => paint(palette::identity(p), &entry.human_from),
                None => entry.human_from.clone(),
            },
        };
        writeln!(w, "  {clock}  {sender}")?;

        let lines = Prose::Light.lines(&entry.text, body_width);
        let is_newest = idx + 1 == conv.human_entries.len();
        if !opts.full && !is_newest && lines.len() > CONVERSATION_FOLD_KEEP {
            let remaining = lines.len() - CONVERSATION_FOLD_KEEP;
            for line in lines.into_iter().take(CONVERSATION_FOLD_KEEP) {
                if line.is_empty() {
                    writeln!(w)?;
                } else {
                    writeln!(w, "    {line}")?;
                }
            }
            writeln!(
                w,
                "    {}",
                paint(
                    palette::faint(),
                    &format!("… +{remaining} {}", plural(remaining, "line", "lines"))
                )
            )?;
        } else {
            for line in lines {
                if line.is_empty() {
                    writeln!(w)?;
                } else {
                    writeln!(w, "    {line}")?;
                }
            }
        }
    }
    Ok(())
}

fn render_identity_or_files_section(
    w: &mut impl Write,
    view: &StepView,
    opts: &RenderOpts,
) -> io::Result<()> {
    let step = &view.step;
    if step.block == "shell" {
        let mut rows: Vec<(&str, String)> = Vec::new();
        if let Some(log) = &view.log_path {
            rows.push(("log", log.display().to_string()));
        }
        if let Some(ctx) = &view.context_path {
            rows.push(("context", ctx.display().to_string()));
        }
        if !rows.is_empty() {
            writeln!(w)?;
            writeln!(w, "{}", format_rule("Files", opts.width))?;
            write_simple_kv(w, &rows, 2)?;
        }
        return Ok(());
    }

    if step.block == "team"
        && let Some(seats) = step.seats.as_deref()
        && !seats.is_empty()
    {
        writeln!(w)?;
        writeln!(w, "{}", format_rule("Seats", opts.width))?;
        let labels: Vec<String> = seats
            .iter()
            .map(|seat| {
                seat.handle
                    .clone()
                    .or_else(|| seat.name.as_deref().map(|n| format!("@{n}")))
                    .or_else(|| seat.role.as_deref().map(|r| format!("@{r}")))
                    .unwrap_or_else(|| "@seat".to_owned())
            })
            .collect();
        let col_w = labels.iter().map(|s| s.width()).max().unwrap_or(0) + 2;
        let cont_pad = " ".repeat(2 + col_w);
        for (seat, label) in seats.iter().zip(&labels) {
            let styled_label = paint(palette::identity(&seat.provider), label);
            let gap = col_w.saturating_sub(label.width());
            let mut parts = Vec::new();
            if let Some(role) = seat.role.as_deref().filter(|r| !r.is_empty()) {
                parts.push(role.to_owned());
            }
            if seat.leader {
                parts.push("leader".to_owned());
            }
            let pname = palette::identity_name(&seat.provider);
            parts.push(paint(palette::identity(&seat.provider), &pname));
            writeln!(w, "  {styled_label}{:gap$}{}", "", parts.join(" · "))?;

            let mut meta = Vec::new();
            if let Some(session) = seat.session.as_deref() {
                meta.push(format!("session {session}"));
            }
            if let Some(run) = seat.run.as_deref() {
                meta.push(format!("run {run}"));
            }
            if !meta.is_empty() {
                writeln!(w, "{cont_pad}{}", meta.join(" · "))?;
            }
        }
        return Ok(());
    }

    if step.is_agent_or_team()
        && let Some(agent) = &step.agent
    {
        let pname = palette::identity_name(&agent.provider);
        let agent_val = match agent.handle.as_deref() {
            Some(handle) => format!(
                "{} · {}",
                paint(palette::identity(&agent.provider), handle),
                paint(palette::identity(&agent.provider), &pname)
            ),
            None => paint(palette::identity(&agent.provider), &pname),
        };
        let mut rows: Vec<(&str, String)> = vec![("agent", agent_val)];
        if let Some(session) = &agent.session {
            rows.push(("session", session.clone()));
        }
        if let Some(run) = &agent.run {
            rows.push(("run", run.clone()));
        }
        if let Some(transcript) = &agent.transcript {
            rows.push(("transcript", transcript.clone()));
        }
        writeln!(w)?;
        writeln!(w, "{}", format_rule("Agent", opts.width))?;
        let key_w = rows.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
        write_simple_kv(w, &rows, 2)?;
        if agent.transcript.is_some() {
            let note_pad = " ".repeat(2 + key_w + 2);
            writeln!(
                w,
                "{note_pad}{}",
                paint(
                    palette::muted(),
                    &format!("{pname}'s own record, with every tool call")
                )
            )?;
        }
    }
    Ok(())
}

fn write_simple_kv(w: &mut impl Write, rows: &[(&str, String)], indent: usize) -> io::Result<()> {
    let pad = " ".repeat(indent);
    let key_w = rows.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
    for (key, value) in rows {
        let gap = key_w.saturating_sub(key.width()) + 2;
        writeln!(w, "{pad}{}{:gap$}{value}", paint(palette::muted(), key), "")?;
    }
    Ok(())
}

fn write_readings_kv(
    w: &mut impl Write,
    readings: &BTreeMap<String, Option<String>>,
    indent: usize,
) -> io::Result<()> {
    let pad = " ".repeat(indent);
    let key_w = readings.keys().map(|k| k.width()).max().unwrap_or(0);
    for (key, val) in readings {
        let gap = key_w.saturating_sub(key.width()) + 2;
        let rendered = match val {
            Some(v) => v.clone(),
            None => paint(palette::faint(), "—"),
        };
        writeln!(
            w,
            "{pad}{}{:gap$}{rendered}",
            paint(palette::muted(), key),
            ""
        )?;
    }
    Ok(())
}

fn format_rule(title: &str, width: usize) -> String {
    let clean = one_line(title);
    let max_title = width.saturating_sub(5).max(1);
    let shown = clip_to_width(&clean, max_title);
    let fill = width.saturating_sub(3 + shown.width() + 1);
    format!(
        "{} {}{}",
        paint(palette::faint(), "──"),
        paint(palette::header(), &shown),
        paint(palette::faint(), &format!(" {}", "─".repeat(fill)))
    )
}

fn step_title_outcome(step: &StepItem, opts: &RenderOpts) -> String {
    let dur = step.took_ms.map(format_took);
    match step.state.as_str() {
        "done" => {
            if step.block == "workflow" {
                dur.map_or_else(|| "returned".into(), |d| format!("returned after {d}"))
            } else {
                dur.map_or_else(|| "done".into(), |d| format!("done in {d}"))
            }
        }
        "failed" => {
            let reason = step
                .failure
                .as_ref()
                .and_then(|f| f.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if step.stopped_with_call || reason == "stopped with the call" {
                return "stopped with the call".to_owned();
            }
            if reason == "stopped with the run" {
                return "stopped with the run".to_owned();
            }
            let cause = step
                .failure
                .as_ref()
                .and_then(|f| f.get("cause"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if cause == "timeout" {
                return match timeout_elapsed_label(step, reason) {
                    Some(d) => format!("timed out after {d}"),
                    None => "timed out".to_owned(),
                };
            }
            let prefix = match cause {
                "exit" => step
                    .failure
                    .as_ref()
                    .and_then(|f| f.get("code"))
                    .and_then(Value::as_i64)
                    .map_or_else(|| "exited".into(), |c| format!("exit {c}")),
                "died" => "died".to_owned(),
                _ => "failed".to_owned(),
            };
            dur.map_or(prefix.clone(), |d| format!("{prefix} after {d}"))
        }
        "running" => dur.map_or_else(|| "running".into(), |d| format!("running {d}")),
        "held" => match &step.hold {
            Some(hold) => format!(
                "held {}",
                age_label(opts.now.duration_since(hold.since).as_secs().max(0) as u64)
            ),
            None => "held".to_owned(),
        },
        other => other.to_owned(),
    }
}

fn step_title_time_span(step: &StepItem, tz: &jiff::tz::TimeZone) -> String {
    match (step.opened, step.settled) {
        (Some(start), Some(end)) => {
            let s = start.to_zoned_datetime(tz.clone());
            let e = end.to_zoned_datetime(tz.clone());
            if s.date() == e.date() {
                format!(
                    "{} → {}",
                    s.strftime("%a %Y-%m-%d %H:%M:%S"),
                    e.strftime("%H:%M:%S %:z")
                )
            } else {
                format!(
                    "{} → {}",
                    s.strftime("%a %Y-%m-%d %H:%M:%S"),
                    e.strftime("%a %Y-%m-%d %H:%M:%S %:z")
                )
            }
        }
        (None, Some(end)) => format!("settled {}", format_full_timestamp(end, tz)),
        (Some(start), None) => format!("since {}", format_full_timestamp(start, tz)),
        (None, None) => "unknown time".to_owned(),
    }
}

fn format_took(ms: u64) -> String {
    if ms < 1_000 {
        "<1s".to_owned()
    } else {
        active_duration(ms / 1_000)
    }
}

/// Split `"the call ran past its timeout of <budget>[<tail>]"` into `(budget, tail)` where `tail`
/// is empty or starts with whitespace (such as `" while held by the room: ..."`).
fn split_timeout_reason(reason: &str) -> Option<(&str, &str)> {
    let rest = reason.strip_prefix("the call ran past its timeout of ")?;
    let (budget, tail) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    (!budget.is_empty()).then_some((budget, tail))
}

/// Shared duration label for `timed out after <dur>` across the run row and the step title so the
/// two cannot drift. Uses elapsed `took_ms` in `format_took`'s form, a whole hour or day in the
/// budget's short form (`3h`, not `3h00m`), falling back to the budget in `reason` only when
/// `took_ms` is absent.
fn timeout_elapsed_label(step: &StepItem, reason: &str) -> Option<String> {
    step.took_ms
        .map(format_timeout_elapsed)
        .or_else(|| split_timeout_reason(reason).map(|(budget, _)| budget.to_owned()))
}

fn format_timeout_elapsed(ms: u64) -> String {
    let took = format_took(ms);
    match took
        .strip_suffix("00m")
        .or_else(|| took.strip_suffix("00h"))
    {
        Some(whole) => whole.to_owned(),
        None => took,
    }
}

fn format_full_timestamp(at: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    at.to_zoned_datetime(tz.clone())
        .strftime("%a %Y-%m-%d %H:%M:%S %:z")
        .to_string()
}

fn format_hhmm(at: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    at.to_zoned_datetime(tz.clone())
        .strftime("%H:%M")
        .to_string()
}

fn format_hms_rel(at: Timestamp, ref_ts: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    let local = at.to_zoned_datetime(tz.clone());
    let ref_date = ref_ts.to_zoned_datetime(tz.clone()).date();
    if local.date() == ref_date {
        local.strftime("%H:%M:%S").to_string()
    } else {
        local.strftime("%a %H:%M:%S").to_string()
    }
}

fn child_kind_word(kind: TimeoutChildKind) -> &'static str {
    match kind {
        TimeoutChildKind::Subagent => "subagent",
        TimeoutChildKind::Agent => "agent",
    }
}

fn child_display_handle(child: &TimeoutChildView) -> String {
    if let Some(handle) = child.handle.as_deref().filter(|h| !h.is_empty()) {
        return handle.to_owned();
    }
    if let Some(session) = child.session.as_deref().filter(|s| !s.is_empty()) {
        return format!("@{session}");
    }
    "child".to_owned()
}

fn timeout_state_words(state: TimeoutAgentState) -> &'static str {
    match state {
        TimeoutAgentState::AtRest => "at rest",
        TimeoutAgentState::MidTurn => "mid-turn",
        TimeoutAgentState::AskingUser => "asking you",
        TimeoutAgentState::NotRegistered => "never registered",
        TimeoutAgentState::Unknown => "state unknown",
    }
}
