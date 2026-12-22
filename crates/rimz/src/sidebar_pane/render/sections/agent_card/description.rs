use super::*;
use crate::agents::state::question_sentence;
use crate::sidebar_pane::render::layout::wrap_words;
use crate::store::snapshot::CardDescription;

/// The open ask while waiting, led by its permission tool and target, or its
/// plan excerpt, or first question (or a raised ask's line whole), word-wrapped
/// over at most two lines with an ellipsis for omitted text, then ` +N` for
/// extra questions.
/// Other descriptions keep their single full-width line. Rich context metadata
/// wins the fallback; for Codex that is thread `name`, then app-server `preview`.
/// Named sessions and live task/prompt fallbacks keep the row labelled when
/// richer metadata is absent. An idle agent with nothing to show
/// yet contributes no line; any non-idle empty description falls to an em dash.
/// A turn that failed or paused on a provider API error takes the line over the
/// fall-through — the soft upstream error text (`turn_error_label`, quoted
/// verbatim) is the row's most important fact while the failure or pause holds,
/// and the fall-through returns once it clears. The row emphasis that drives
/// the glyph and name also drives the description: unread actionable rows and
/// unread results blink, rows worth a look or selected rows read at full body
/// weight, and calm unselected rows soften.
pub(super) fn description_lines(
    ctx: &RowCtx<'_>,
    row: &SidebarRow,
    attention: CardAttention,
) -> Vec<Line<'static>> {
    let width = content_width(ctx.width);
    let Some((agent, text, ask_lead)) = row.as_agent().and_then(|agent| {
        if let Some(tool) = agent.permission_tool() {
            let text = match tool.target.as_deref() {
                Some(target) => format!("{} {target}", tool.name),
                None => tool.name.clone(),
            };
            Some((
                agent,
                text,
                Some((Component::PermissionTool, tool.name.clone())),
            ))
        } else if let Some(excerpt) = agent.plan_excerpt() {
            Some((
                agent,
                format!("plan {excerpt}"),
                Some((Component::PlanBody, "plan".to_owned())),
            ))
        } else {
            agent.open_ask().map(|ask| {
                // A raised ask, the one open ask beside an overlay stamp, already chose its card
                // line (`RaisedAsk::detail`), so its brief shows whole.
                let text = if agent.overlay_raised_at.is_some() {
                    ask.to_owned()
                } else {
                    question_sentence(ask).to_owned()
                };
                (agent, text, None)
            })
        }
    }) else {
        let mut spans = vec![Span::raw("  ")];
        spans.extend(description_spans(ctx, row, attention));
        let marks = message_marks(ctx, row, width.saturating_sub(3), 0);
        let right = current_tool_right_spans(ctx, row, &spans, marks, width);
        return vec![pin_right(spans, right, width)];
    };
    let suffix = if agent.extra_questions > 0 {
        format!(" +{}", agent.extra_questions)
    } else {
        String::new()
    };
    let wrap_width = width.saturating_sub(2);
    // The count wraps as the text's last word, so only the line it lands on
    // gives up its width.
    let counted = format!("{text}{suffix}");
    let mut lines = wrap_words(&counted, wrap_width);
    let omitted = lines.len() > 2
        || counted
            .split_whitespace()
            .any(|word| text_width(word) > wrap_width);
    if omitted {
        lines = wrap_words(&text, wrap_width);
        lines.truncate(2);
        if let Some(last) = lines.last_mut() {
            let budget = wrap_width.saturating_sub(text_width(&suffix));
            *last = format!("{}{suffix}", ellipsize(&format!("{last}…"), budget));
        }
    }
    let marks = message_marks(
        ctx,
        row,
        wrap_width.saturating_sub(text_width(&suffix) + 1),
        0,
    );
    if !marks.is_empty()
        && let Some(last) = lines.last_mut()
    {
        let question = last
            .strip_suffix(suffix.trim_start())
            .unwrap_or(last)
            .trim_end();
        let budget = wrap_width.saturating_sub(text_width(&suffix) + spans_width(&marks) + 1);
        // A count that wrapped alone keeps no lead space before it.
        *last = format!("{}{suffix}", ellipsize(question, budget))
            .trim_start()
            .to_owned();
    }
    let only_line = lines.len() == 1;
    let mut rendered: Vec<_> = lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let mut spans = vec![Span::raw("  ")];
            if index == 0
                && let Some((component, lead)) = ask_lead.as_ref()
            {
                let (lead_part, rest) = split_ask_lead_line(&line, lead, &suffix, only_line);
                if !lead_part.is_empty() {
                    spans.extend(ask_lead_spans(ctx.theme, *component, attention, lead_part));
                }
                if !rest.is_empty() {
                    spans.extend(body_spans(ctx.theme, attention, rest, false));
                }
            } else {
                spans.extend(body_spans(ctx.theme, attention, &line, false));
            }
            Line::from(trim_spans_to_width(spans, width))
        })
        .collect();
    if let Some(last) = rendered.last_mut() {
        *last = pin_right(std::mem::take(&mut last.spans), marks, width);
    }
    rendered
}

fn split_ask_lead_line<'a>(
    line: &'a str,
    lead: &str,
    suffix: &str,
    only_line: bool,
) -> (&'a str, &'a str) {
    if let Some(rest) = line.strip_prefix(lead)
        && (rest.is_empty() || rest.starts_with([' ', '…']))
    {
        return (&line[..lead.len()], rest);
    }
    let (head, tail) = if only_line && !suffix.is_empty() {
        if line == suffix.trim_start() {
            return ("", line);
        }
        line.strip_suffix(suffix)
            .map_or((line, ""), |head| (head, &line[head.len()..]))
    } else {
        (line, "")
    };
    let stem = head.strip_suffix('…').unwrap_or(head);
    if !head.is_empty() && lead.starts_with(stem) {
        (head, tail)
    } else {
        ("", line)
    }
}

fn ask_lead_spans(
    theme: &Theme,
    component: Component,
    attention: CardAttention,
    text: &str,
) -> Vec<Span<'static>> {
    let color = theme.component(component);
    match attention.emphasis {
        CardEmphasis::Blink => unread_run_spans(theme, Some(color), attention.anim, text),
        CardEmphasis::Normal => vec![Span::styled(
            text.to_owned(),
            theme.styled(component, Modifier::empty()),
        )],
        CardEmphasis::Soft => vec![Span::styled(text.to_owned(), theme.body_brand(color))],
    }
}

fn current_tool_right_spans(
    ctx: &RowCtx<'_>,
    row: &SidebarRow,
    left: &[Span<'static>],
    marks: Vec<Span<'static>>,
    width: usize,
) -> Vec<Span<'static>> {
    const MIN_TOOL_NAME_STEM: usize = 4;
    const MIN_TOOL_TARGET_STEM: usize = 3;

    let Some(tool) = row
        .as_agent()
        .and_then(crate::store::snapshot::AgentCard::current_tool)
    else {
        return marks;
    };
    let full_marks_w = full_message_marks_width(ctx, row);
    let marks_w = if full_marks_w == 0 {
        0
    } else {
        spans_width(&marks).max(full_marks_w + GAUGE_AGE_WIDTH)
    };
    let marks_gap = usize::from(marks_w > 0);
    let avail = width.saturating_sub(marks_w + marks_gap);
    let left_full_w = spans_width(left);
    let desc_floor = left_full_w.min(width.div_ceil(2));
    let tool_budget = avail.saturating_sub(desc_floor + 1);
    let name = tool.name.as_str();
    let name_w = text_width(name);
    let shown_name = if name_w <= tool_budget {
        name.to_owned()
    } else if tool_budget >= name_w.min(MIN_TOOL_NAME_STEM) {
        ellipsize(name, tool_budget)
    } else {
        return marks;
    };
    let shown_name_w = text_width(&shown_name);
    let shown_target = (shown_name == name)
        .then_some(tool.target.as_deref())
        .flatten()
        .and_then(|target| {
            let target_room = tool_budget.saturating_sub(shown_name_w + 1);
            let target_w = text_width(target);
            if target_w <= target_room {
                Some(target.to_owned())
            } else if target_room >= MIN_TOOL_TARGET_STEM {
                Some(ellipsize(target, target_room))
            } else {
                None
            }
        });
    let tool_text = match shown_target {
        Some(target) => format!("{shown_name} {target}"),
        None => shown_name,
    };
    let mut right = vec![Span::styled(
        tool_text,
        ctx.theme.styled(Component::CurrentTool, Modifier::empty()),
    )];
    if !marks.is_empty() {
        right.push(Span::raw(" "));
        right.extend(marks);
    }
    right
}

fn body_spans(
    theme: &Theme,
    attention: CardAttention,
    text: &str,
    italic: bool,
) -> Vec<Span<'static>> {
    // The shared unread treatment, on a concrete body tone so the description
    // lifts in unison with the lead glyph and the name. Shimmer flows one span
    // per character; blink and bright stay a single span; calm rows read at the
    // terminal-default (normal) or muted body (soft) tone.
    let spans = match attention.emphasis {
        CardEmphasis::Blink => {
            unread_run_spans(theme, Some(theme.body_tone()), attention.anim, text)
        }
        CardEmphasis::Normal => vec![Span::styled(text.to_owned(), Style::default())],
        CardEmphasis::Soft => vec![Span::styled(text.to_owned(), theme.body())],
    };
    if italic {
        spans
            .into_iter()
            .map(|mut span| {
                span.style = span.style.add_modifier(Modifier::ITALIC);
                span
            })
            .collect()
    } else {
        spans
    }
}

pub(super) fn description_spans(
    ctx: &RowCtx<'_>,
    row: &SidebarRow,
    attention: CardAttention,
) -> Vec<Span<'static>> {
    let theme = ctx.theme;
    let mut left = Vec::new();
    let description = match row.as_agent() {
        Some(agent) => agent
            .wake_error
            .clone()
            .map_or_else(|| agent.description(ctx.now), CardDescription::Error),
        None => CardDescription::None,
    };
    match description {
        CardDescription::Error(label) => left.extend(body_spans(theme, attention, &label, true)),
        CardDescription::Retrying(label) => left.push(Span::styled(
            label,
            theme.styled(Component::RequestRetry, Modifier::ITALIC),
        )),
        CardDescription::Wait(label) => left.push(Span::styled(
            label,
            theme.body().add_modifier(Modifier::ITALIC),
        )),
        CardDescription::Activity(text) => left.extend(body_spans(theme, attention, &text, false)),
        CardDescription::PredecessorEnded(label) => left.push(Span::styled(
            label,
            theme.styled(Component::PredecessorEnded, Modifier::ITALIC),
        )),
        CardDescription::None => left.push(Span::raw("—".to_owned())),
    }
    // The agent parked its turn on still-in-flight background work: keep the
    // real activity above and add a distinct, faint secondary marker rather than
    // overwriting the description with a synthetic "N background tasks" count.
    if row.phase() == TurnPhase::Parked {
        left.push(Span::styled(
            format!("  {} bg", theme.glyph(GlyphRole::CardParkedBg)),
            theme.faint(),
        ));
    }
    left
}

/// An idle agent with no submitted prompt or authored pre-prompt label. Rich
/// session names and previews are deliberately not evidence: providers may
/// fill those fields with presentation text before the user submits anything.
pub(super) fn awaiting_first_prompt(row: &SidebarRow) -> bool {
    let Some(agent) = row.as_agent() else {
        return false;
    };
    matches!(row.status().unwrap_or(AgentStatus::Idle), AgentStatus::Idle)
        && agent.prompt.is_none()
        && agent.wake_error.is_none()
        && agent.predecessor_end_reason().is_none()
        && agent
            .description
            .as_deref()
            .is_none_or(|description| !crate::agents::usable_description(description))
        && agent
            .task
            .as_deref()
            .is_none_or(|task| !crate::agents::usable_description(task))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_sentence_leads_with_the_first_question() {
        for (text, expected) in [
            ("Ready. Which path?", "Which path?"),
            ("Which path? Here is why.", "Which path?"),
            ("Which path? Or that one?", "Which path?"),
            ("No question here.", "No question here."),
            (
                r#"Bash: {"command":"ls a?b"}"#,
                r#"Bash: {"command":"ls a?b"}"#,
            ),
            ("Ready! Two options: A or B?", "Two options: A or B?"),
        ] {
            assert_eq!(question_sentence(text), expected);
        }
    }
}
