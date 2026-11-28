use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::agents::AgentStatus;
use crate::config::GlyphRole;
use crate::sidebar_pane::render::labels::status_rest_style;
use crate::sidebar_pane::render::layout::{ellipsize, spans_width};
use crate::sidebar_pane::render::theme::{Component, Theme};
use crate::store::snapshot::SidebarWorkflow;

use super::{RowCtx, content_width, pin_right, strip_owner_style};

/// A live run's line: its workflow, the step it names with what that step waits on and for how
/// long, how many more steps are open, and the run's age. An owned line leaves the word to the
/// owner's card. Narrower widths drop the age, the count, the workflow, the step's time, and
/// then cut the summary.
pub(super) fn workflow_line(
    ctx: &RowCtx<'_>,
    run: &SidebarWorkflow,
    owner: Option<AgentStatus>,
) -> Line<'static> {
    let width = content_width(ctx.width);
    let word = match (&run.step, owner) {
        (_, Some(_)) => "",
        (Some(step), None) => step.word.as_str(),
        (None, None) => "running",
    };
    let summary = run.step.as_ref().map_or("", |step| step.summary.as_str());
    for trim in 0..=5 {
        let mut left = vec![Span::raw("  ")];
        if trim < 3 {
            left.push(Span::styled(
                format!("{} ", run.workflow),
                ctx.theme
                    .styled(Component::WorkflowBadge, Modifier::empty()),
            ));
        }
        let style = strip_owner_style(ctx, owner, status_rest_style(ctx.theme, status(run)))
            .add_modifier(Modifier::BOLD);
        left.push(Span::styled(
            ctx.theme.glyph(GlyphRole::PipelineCurrent).to_owned(),
            style,
        ));
        let mut tail = Vec::new();
        if !word.is_empty() {
            tail.push(Span::raw(" "));
            tail.push(Span::styled(word.to_owned(), word_style(ctx.theme, run)));
        }
        if trim < 4
            && let Some(step) = &run.step
        {
            tail.push(Span::styled(
                format!(" {}", elapsed(ctx.now, step.opened)),
                ctx.theme.muted(),
            ));
        }
        if trim < 2 && run.open > 1 {
            tail.push(Span::styled(
                format!(" +{}", run.open - 1),
                ctx.theme
                    .styled(Component::WorkflowOpenSteps, Modifier::empty()),
            ));
        }
        if !summary.is_empty() {
            let budget = width.saturating_sub(spans_width(&left) + spans_width(&tail) + 1);
            if trim < 5 || budget == 0 {
                left.push(Span::raw(" "));
                left.push(Span::styled(summary.to_owned(), style));
            } else {
                left.push(Span::raw(" "));
                left.push(Span::styled(ellipsize(summary, budget), style));
            }
        }
        left.extend(tail);
        let right = if trim == 0 {
            vec![Span::styled(
                elapsed(ctx.now, run.created_at),
                ctx.theme.muted(),
            )]
        } else {
            Vec::new()
        };
        if spans_width(&left) + spans_width(&right) + usize::from(!right.is_empty()) <= width {
            return pin_right(left, right, width);
        }
        if trim == 5 {
            return Line::from(left);
        }
    }
    unreachable!("the final trim always returns")
}

fn status(run: &SidebarWorkflow) -> AgentStatus {
    if run.step.as_ref().is_some_and(|step| step.asking) {
        AgentStatus::Waiting
    } else {
        AgentStatus::Running
    }
}

fn elapsed(now: jiff::Timestamp, since: jiff::Timestamp) -> String {
    crate::theme::fmt::run_duration((now.as_second() - since.as_second()).max(0))
}

fn word_style(theme: &Theme, run: &SidebarWorkflow) -> Style {
    theme.styled(
        if status(run) == AgentStatus::Waiting {
            Component::WorkflowParked
        } else {
            Component::WorkflowState
        },
        Modifier::empty(),
    )
}
