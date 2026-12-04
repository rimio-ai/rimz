//! Self-explaining wait headlines, evidence, and verbatim notes.

use jiff::Timestamp;

use crate::config::{TaskEntry, WaitMeta, WatchSpec};
use crate::harness::signal::{
    ShellProcessState, ShellStatus, Signal, WatchOutcome, WatchVerdict, elapsed_label, one_line,
    signal_details, signal_subject,
};

pub(super) enum Evidence<'a> {
    Scheduled,
    Signal(&'a Signal),
    Condition(&'a crate::harness::when::ConditionEvidence),
    Manual,
}

pub(super) fn compose_wait(
    name: &str,
    task: &TaskEntry,
    meta: Option<&WaitMeta>,
    evidence: Evidence<'_>,
    note: &str,
    now: Timestamp,
) -> String {
    let watch_outcome = match &evidence {
        Evidence::Signal(signal) => signal.watch.as_ref(),
        _ => None,
    };
    let is_shell_status =
        watch_outcome.is_some_and(|watch| matches!(watch.verdict, WatchVerdict::Running { .. }));
    let shell_interval = is_shell_status
        .then(|| {
            task.timeout
                .as_deref()
                .and_then(|raw| crate::utils::time::parse_compact_duration(raw).ok())
                .filter(|duration| !duration.is_zero())
                .map(crate::harness::schedule::arm::duration_label)
        })
        .flatten();
    let is_watch_checkin =
        watch_outcome.is_some_and(|watch| matches!(watch.verdict, WatchVerdict::NotMet { .. }));
    let continuation = if is_watch_checkin {
        " · still watching"
    } else {
        ""
    };
    let mut body = String::new();
    body.push_str(&wait_line(task, meta, &evidence));
    if meta.is_some()
        && let Some(label) = &task.label
    {
        body.push_str(&format!(" · {label}"));
    }
    if let Some(verdict) = verdict_line(task, &evidence, meta, now, name, continuation) {
        body.push('\n');
        body.push_str(&verdict);
    } else {
        body.push_str(&format!(" [{name}]"));
    }
    if let Some(status) = watch_outcome.and_then(|watch| watch.shell_status.as_ref()) {
        append_shell_status_lines(&mut body, status, shell_interval.as_deref());
    }
    if let Evidence::Signal(signal) = &evidence
        && signal.watch.is_none()
    {
        for line in signal_details(signal) {
            body.push('\n');
            body.push_str(&line);
        }
    }
    let readings = match &evidence {
        Evidence::Condition(condition) => Some(&condition.readings),
        Evidence::Signal(signal) => signal.watch.as_ref().map(|watch| &watch.readings),
        Evidence::Scheduled | Evidence::Manual => None,
    };
    if let Some(readings) = readings {
        for (key, reading) in readings {
            let reading = reading
                .as_deref()
                .map_or_else(|| "unknown".to_owned(), one_line);
            body.push_str(&format!("\n{}: {reading}", one_line(key)));
        }
    }
    if is_shell_status {
        let verb = crate::harness::schedule::pending::WaitKind::of(task).verb();
        if shell_is_all_stopped(watch_outcome) {
            let next = shell_interval.as_deref().map_or_else(String::new, |label| {
                format!(" The next status comes in {label}.")
            });
            body.push_str(&format!(
                "\n\nA stopped command does not resume on its own, so its outcome will not come \
                 unless it is continued or stopped.{next} Do not start it again until you have \
                 stopped this one.\nStop it: {verb} cancel {name}"
            ));
        } else {
            let next = shell_interval.as_deref().map_or_else(String::new, |label| {
                format!(", and the next status in {label}")
            });
            body.push_str(&format!(
                "\n\nRimZ has not stopped it. Its outcome comes as a message when it exits{next}. \
                 Read the output file for progress. Do not start it again.\nStop it: {verb} cancel {name}"
            ));
        }
    } else if is_watch_checkin {
        let verb = crate::harness::schedule::pending::WaitKind::of(task).verb();
        body.push_str(&format!("\n\nStop it: {verb} cancel {name}"));
    }
    if !note.is_empty() {
        body.push_str("\n\n");
        body.push_str(note);
    }
    body
}

fn shell_is_all_stopped(watch: Option<&WatchOutcome>) -> bool {
    watch
        .and_then(|watch| watch.shell_status.as_ref())
        .and_then(|status| status.processes.as_ref())
        .is_some_and(|procs| matches!(procs.state, ShellProcessState::AllStopped { .. }))
}

fn append_shell_status_lines(body: &mut String, status: &ShellStatus, interval: Option<&str>) {
    let elapsed_secs = |secs: u64| elapsed_label(secs.saturating_mul(1_000));
    let Some(procs) = &status.processes else {
        if let Some(ago) = status.output_grew_ago_secs {
            body.push_str(&format!("\noutput last grew {} ago", elapsed_secs(ago)));
        }
        return;
    };
    match &procs.state {
        ShellProcessState::Running {
            cpu_secs,
            idle_for_secs,
        } => {
            if let Some(idle_secs) = idle_for_secs {
                body.push_str(&format!(
                    "\nprocesses: {} running · no CPU and no new output in the last {}",
                    procs.count,
                    elapsed_secs(*idle_secs)
                ));
            } else {
                let window =
                    interval.map_or_else(String::new, |label| format!(" in the last {label}"));
                let cpu = if *cpu_secs > 0 {
                    format!("CPU {}{window}", crate::theme::fmt::cpu_duration(*cpu_secs))
                } else {
                    format!("no CPU{window}")
                };
                body.push_str(&format!("\nprocesses: {} running · {cpu}", procs.count));
                if let Some(ago) = status.output_grew_ago_secs {
                    body.push_str(&format!(" · output last grew {} ago", elapsed_secs(ago)));
                }
            }
        }
        ShellProcessState::RunningUnmeasured => {
            body.push_str(&format!("\nprocesses: {} running", procs.count));
            if let Some(ago) = status.output_grew_ago_secs {
                body.push_str(&format!(" · output last grew {} ago", elapsed_secs(ago)));
            }
        }
        ShellProcessState::AllStopped { stopped_for_secs } => {
            body.push_str(&format!(
                "\nprocesses: {}, all stopped by a signal for {} · no CPU and no new output since",
                procs.count,
                elapsed_secs(*stopped_for_secs)
            ));
        }
    }
    if let Some(deepest) = &procs.deepest {
        let command = one_line(&deepest.command);
        let preview = crate::theme::fmt::command_preview(&command);
        body.push_str(&format!("\nnow running: `{preview}` (pid {})", deepest.pid));
    }
}

/// The message a launching fire opens its agent with: the event that fired
/// the rule, then the prompt. A fire with no event is the prompt alone, since
/// the launch reminder's Loop section already carries the standing frame, and
/// an empty prompt leaves the event alone.
pub(super) fn compose_launch(name: &str, evidence: &Evidence<'_>, prompt: &str) -> String {
    let event = match evidence {
        Evidence::Condition(condition) => condition
            .readings
            .iter()
            .map(|(key, reading)| {
                let reading = reading
                    .as_deref()
                    .map_or_else(|| "unknown".to_owned(), one_line);
                format!("{}: {reading}", one_line(key))
            })
            .collect::<Vec<_>>(),
        Evidence::Signal(signal) => {
            let mut event = vec![signal_headline(signal)];
            event.extend(signal_details(signal));
            event
        }
        Evidence::Scheduled | Evidence::Manual => return prompt.to_owned(),
    };
    let event = format!("Rule `{name}` fired here. {}", event.join(" · "));
    if prompt.is_empty() {
        return event;
    }
    format!("{event}\n\n{prompt}")
}

fn wait_line(task: &TaskEntry, meta: Option<&WaitMeta>, evidence: &Evidence<'_>) -> String {
    if let Evidence::Condition(condition) = evidence {
        return format!("waited on {}", condition.when);
    }
    if let Some(clauses) = &task.when
        && let Ok(expr) = crate::harness::when::WhenExpr::parse(clauses)
    {
        return format!("waited on {expr}");
    }
    if let Some(spec) = &task.watch {
        return spec.headline();
    }
    if let Evidence::Signal(signal) = evidence {
        return format!("waited on {}", signal_headline(signal));
    }
    if let Some(selector) = &task.signal {
        return format!("waited on {selector}{}", subscription_scope(task));
    }
    if let Some(delay) = meta.and_then(|meta| meta.delay.as_deref()) {
        return format!("waited {delay}");
    }
    if meta.is_some()
        && let Some(at) = task.fire_at
    {
        return format!(
            "waited until {}",
            crate::harness::schedule::local_minute(at)
        );
    }
    "scheduled wait".to_owned()
}

fn verdict_line(
    task: &TaskEntry,
    evidence: &Evidence<'_>,
    meta: Option<&WaitMeta>,
    now: Timestamp,
    name: &str,
    continuation: &str,
) -> Option<String> {
    let mut verdict = match evidence {
        Evidence::Signal(signal) => match &signal.watch {
            Some(watch) if shell_is_all_stopped(Some(watch)) => {
                format!(
                    "stopped after {}",
                    elapsed_label(watch.verdict.elapsed_ms())
                )
            }
            Some(watch) => watch.verdict.label(),
            None => fired_after(meta, now),
        },
        Evidence::Manual => "fired by hand".to_owned(),
        Evidence::Condition(condition) => condition
            .hold
            .as_ref()
            .map_or_else(|| fired_after(meta, now), |hold| format!("held {hold}")),
        Evidence::Scheduled if meta.is_some() => return None,
        Evidence::Scheduled => "fired".to_owned(),
    };
    verdict.push_str(continuation);
    if let Evidence::Signal(signal) = evidence
        && let Some(watch) = &signal.watch
        && let Some(path) = &watch.output_path
    {
        if !watch.summary.is_empty() {
            verdict.push_str(&format!(
                " · output: {} ({})",
                path.display(),
                watch.summary.label()
            ));
        } else if matches!(task.watch, Some(WatchSpec::Command(_))) {
            // Only a watched command's output is the thing waited on; a polled
            // watch's empty file says nothing about its condition.
            verdict.push_str(" · no output");
        }
    }
    verdict.push_str(&format!(" [{name}]"));
    Some(verdict)
}

/// `fired`, with the time since a self wait was armed.
fn fired_after(meta: Option<&WaitMeta>, now: Timestamp) -> String {
    let Some(meta) = meta else {
        return "fired".to_owned();
    };
    let elapsed_ms = now
        .as_millisecond()
        .saturating_sub(meta.armed_at.as_millisecond())
        .max(0) as u64;
    format!("fired after {}", elapsed_label(elapsed_ms))
}

fn signal_headline(signal: &Signal) -> String {
    let subject = signal_subject(&signal.name, &signal.payload);
    if subject.is_empty() {
        signal.name.to_string()
    } else {
        format!("{} {subject}", signal.name)
    }
}

fn subscription_scope(task: &TaskEntry) -> String {
    let Some(matches) = &task.matches else {
        return String::new();
    };
    for key in ["branch", "path", "instance", "team", "handle", "session"] {
        if let Some(scope) = matches.get(key)
            && !crate::harness::signal::is_match_wildcard(scope)
        {
            return format!(" on {scope}");
        }
    }
    String::new()
}

#[cfg(test)]
mod tests;
