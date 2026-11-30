//! Supervised-run text and JSON output.

use std::io::Write;

use anyhow::Result;
use rimz::harness::run::RunLiveStatus;
use rimz::store::run::{ReportTo, RunRecord, RunStatus};

use crate::cli::render;
use crate::cli::render::prose::Prose;

pub(crate) fn print_run_output(
    record: &RunRecord,
    out: &mut impl Write,
    err: &mut impl Write,
    prose: Prose,
    width: usize,
) -> Result<()> {
    print_final_message(
        FinalMessage {
            scope: "run",
            message: record.last_message.as_deref(),
            completed: record.status == RunStatus::Completed,
        },
        out,
        err,
        prose,
        width,
    )?;
    print_run_forensics(record, err)
}

/// Tell the launcher of background runs what happens next, one line per
/// step: an agent learns that one fleet report will reach it (or, with
/// `--report=false`, that none will), then where each response lands and the
/// wait command, which checks on a reporting run and collects a no-report one;
/// a shell learns how to print the answers. Every target is a bare name.
/// `response_path` is the first name's path as the launching agent sees it,
/// `None` for a shell launch.
pub(crate) fn write_background_receipt(
    err: &mut impl Write,
    names: &[&str],
    response_path: Option<&std::path::Path>,
    subagent: bool,
    report_to: ReportTo,
) -> Result<()> {
    let names_list = names.join(" ");
    let Some(response_path) = response_path else {
        let (pronoun, noun) = match names {
            [_] => ("its", "response"),
            _ => ("their", "responses"),
        };
        writeln!(
            err,
            "Running in the background. To print {pronoun} final {noun}: rimz agents wait {names_list}"
        )?;
        return Ok(());
    };
    let (noun, report_noun, report, wait) = if subagent {
        (
            "subagent",
            "subagent",
            "SUBAGENT_REPORT",
            "rimz subagents wait",
        )
    } else {
        (
            "agent",
            "reporting agent",
            "AGENT_REPORT",
            "rimz agents wait",
        )
    };
    let (lands, collect, check) = match names {
        [_] => (
            format!(
                "Its response lands at {} when it settles.",
                response_path.display()
            ),
            "To collect it",
            "To check on it",
        ),
        _ => (
            format!(
                "Each response lands at {} when its {noun} settles.",
                response_path.with_file_name("<name>.output").display()
            ),
            "To collect them",
            "To check on them",
        ),
    };
    if report_to == ReportTo::Nobody {
        writeln!(
            err,
            "Running in the background: no {report} will reach you."
        )?;
        writeln!(err, "{lands} {collect}: {wait} {names_list}")?;
        return Ok(());
    }
    writeln!(
        err,
        "Running in the background. Keep working or end your turn: one {report} reaches you once every {report_noun} you launched has settled."
    )?;
    writeln!(err, "{lands} {check}: {wait} {names_list}")?;
    Ok(())
}

/// A settled run's or turn's final assistant message, as `wait` presents it.
pub(crate) struct FinalMessage<'a> {
    pub(crate) scope: &'static str,
    pub(crate) message: Option<&'a str>,
    pub(crate) completed: bool,
}

pub(crate) fn print_final_message(
    final_message: FinalMessage<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
    prose: Prose,
    width: usize,
) -> Result<()> {
    if let Some(message) = trimmed_message(final_message.message) {
        write_prose(out, message, prose, width)?;
    } else if final_message.completed {
        writeln!(
            err,
            "rimz: {} completed but no final assistant message was extracted",
            final_message.scope
        )?;
    }
    Ok(())
}

pub(super) fn print_run_forensics<W: Write + ?Sized>(
    record: &RunRecord,
    err: &mut W,
) -> Result<()> {
    if record.status != RunStatus::Completed {
        let reason = record
            .cancel_reason
            .filter(|_| record.status == RunStatus::Canceled)
            .map_or(String::new(), |reason| format!("; {}", reason.label()));
        writeln!(
            err,
            "rimz: run {} (exit {}){reason}",
            render::paint(render::status::run(record.status), record.status.label()),
            record.status.exit_code()
        )?;
        if let Some(tail) = record
            .failure_tail
            .as_deref()
            .filter(|tail| !tail.trim().is_empty())
        {
            writeln!(err, "{}", render::paint(render::palette::faint(), tail))?;
        }
        if let Some(verify) = record.verify.as_ref().filter(|verify| !verify.passed) {
            write_verify_failure(err, verify, "", None)?;
            if !verify.output.trim().is_empty() {
                writeln!(
                    err,
                    "{}",
                    render::paint(render::palette::faint(), &verify.output)
                )?;
            }
        }
        if let Some(transcript) = record.transcript_path.as_deref() {
            writeln!(
                err,
                "{}",
                render::paint(
                    render::palette::muted(),
                    &format!("transcript: {transcript}")
                )
            )?;
        }
    }
    Ok(())
}

pub(super) fn verify_status_label(verify: &rimz::store::run::RunVerify) -> String {
    if verify.timed_out {
        "timeout".to_owned()
    } else {
        verify
            .code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_owned())
    }
}

pub(crate) fn write_verify_failure<W: Write + ?Sized>(
    out: &mut W,
    verify: &rimz::store::run::RunVerify,
    prefix: &str,
    style: Option<anstyle::Style>,
) -> std::io::Result<()> {
    let status = verify_status_label(verify);
    let sentence = format!(
        "{prefix}verify `{}` exited {status} (attempt {})",
        verify.cmd, verify.attempts,
    );
    match style {
        Some(style) => writeln!(out, "{}", render::paint(style, &sentence)),
        None => writeln!(out, "{sentence}"),
    }
}

pub(crate) enum StreamSink<'a> {
    Text {
        out: &'a mut dyn Write,
        err: &'a mut dyn Write,
        last_emitted: Option<String>,
        prose: Prose,
        width: usize,
    },
    Ndjson {
        out: &'a mut dyn Write,
        last_live: Option<RunLiveStatus>,
    },
}

impl<'a> StreamSink<'a> {
    pub(crate) fn text(
        out: &'a mut dyn Write,
        err: &'a mut dyn Write,
        prose: Prose,
        width: usize,
    ) -> Self {
        Self::Text {
            out,
            err,
            last_emitted: None,
            prose,
            width,
        }
    }

    pub(crate) fn ndjson(out: &'a mut dyn Write) -> Self {
        Self::Ndjson {
            out,
            last_live: None,
        }
    }

    pub(crate) fn is_text(&self) -> bool {
        matches!(self, Self::Text { .. })
    }

    pub(crate) fn message(&mut self, text: String) -> Result<()> {
        match self {
            Self::Text {
                out,
                last_emitted,
                prose,
                width,
                ..
            } => emit_text_message(&mut **out, last_emitted, &text, *prose, *width),
            Self::Ndjson { out, .. } => emit_ndjson(&mut **out, &RunStreamEvent::Message { text }),
        }
    }

    pub(crate) fn status(&mut self, live: RunLiveStatus) -> Result<()> {
        match self {
            Self::Text { .. } => Ok(()),
            Self::Ndjson { out, last_live } => {
                if last_live.as_ref() == Some(&live) {
                    return Ok(());
                }
                emit_ndjson(&mut **out, &RunStreamEvent::Status { live: live.clone() })?;
                *last_live = Some(live);
                Ok(())
            }
        }
    }

    pub(super) fn end_record(&mut self, record: &RunRecord) -> Result<()> {
        self.end_status(record.status, record.last_message.as_deref())?;
        if let Self::Text { err, .. } = self {
            print_run_forensics(record, &mut **err)?;
        }
        Ok(())
    }

    pub(crate) fn end_status(
        &mut self,
        status: RunStatus,
        last_message: Option<&str>,
    ) -> Result<()> {
        match self {
            Self::Text {
                out,
                last_emitted,
                prose,
                width,
                ..
            } => {
                if let Some(message) = trimmed_message(last_message)
                    && last_emitted.as_deref() != Some(message)
                {
                    emit_text_message(&mut **out, last_emitted, message, *prose, *width)?;
                }
                Ok(())
            }
            Self::Ndjson { out, .. } => emit_ndjson(
                &mut **out,
                &RunStreamEvent::End {
                    status,
                    last_message: last_message.map(str::to_owned),
                },
            ),
        }
    }

    pub(crate) fn timeout(&mut self) -> Result<()> {
        if let Self::Text { err, .. } = self {
            writeln!(&mut **err, "rimz: wait timed out")?;
        }
        Ok(())
    }
}

fn emit_text_message(
    out: &mut dyn Write,
    last_emitted: &mut Option<String>,
    text: &str,
    prose: Prose,
    width: usize,
) -> Result<()> {
    let Some(message) = trimmed_message(Some(text)) else {
        return Ok(());
    };
    if last_emitted.is_some() {
        writeln!(out)?;
    }
    write_prose(out, message, prose, width)?;
    out.flush()?;
    *last_emitted = Some(message.to_owned());
    Ok(())
}

fn write_prose(out: &mut dyn Write, message: &str, prose: Prose, width: usize) -> Result<()> {
    for line in prose.lines(message, width) {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

fn emit_ndjson(out: &mut dyn Write, value: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn trimmed_message(message: Option<&str>) -> Option<&str> {
    message.map(str::trim).filter(|message| !message.is_empty())
}

#[derive(Debug, PartialEq, serde::Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum RunStreamEvent {
    Message {
        text: String,
    },
    Status {
        #[serde(flatten)]
        live: RunLiveStatus,
    },
    End {
        status: RunStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_message: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use rimz::agents::PermissionMode;
    use rimz::ids::{AgentKind, WorkspaceId};

    fn record(status: RunStatus) -> RunRecord {
        let mut record = RunRecord::new(
            WorkspaceId::from_project_root(Path::new("/tmp/rimz-run")),
            AgentKind::new_unchecked("codex"),
            PermissionMode::Auto,
            "go".to_owned(),
            Path::new("/tmp/rimz-run").to_path_buf(),
        );
        record.status = status;
        record
    }

    #[test]
    fn completed_run_prints_last_message_to_stdout_only() {
        let mut record = record(RunStatus::Completed);
        record.last_message = Some("done\n".to_owned());
        let mut out = Vec::new();
        let mut err = Vec::new();

        print_run_output(&record, &mut out, &mut err, Prose::Raw, 100).unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "done\n");
        assert!(err.is_empty());
    }

    #[test]
    fn completed_run_renders_markdown_when_requested() {
        let mut record = record(RunStatus::Completed);
        record.last_message = Some("**done**\n\n- checked".to_owned());
        let mut out = Vec::new();
        let mut err = Vec::new();

        print_run_output(&record, &mut out, &mut err, Prose::Markdown, 40).unwrap();

        let plain = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
        assert_eq!(plain, "done\n\n• checked\n");
        assert!(err.is_empty());
    }

    #[test]
    fn failed_run_prints_forensics_to_stderr() {
        let mut record = record(RunStatus::Failed);
        record.failure_tail = Some("agent died\nfatal error".to_owned());
        record.transcript_path = Some("/tmp/transcript.jsonl".to_owned());
        let mut out = Vec::new();
        let mut err = Vec::new();

        print_run_output(&record, &mut out, &mut err, Prose::Raw, 100).unwrap();

        assert!(out.is_empty());
        let raw = String::from_utf8(err).unwrap();
        assert!(raw.contains(&render::paint(
            render::status::run(RunStatus::Failed),
            "failed"
        )));
        let err = anstream::adapter::strip_str(&raw).to_string();
        assert!(err.contains("rimz: run failed (exit 1)"));
        assert!(err.contains("agent died\nfatal error"));
        assert!(err.contains("transcript: /tmp/transcript.jsonl"));
    }

    #[test]
    fn a_run_canceled_because_its_parent_ended_says_so() {
        let mut record = record(RunStatus::Canceled);
        let mut out = Vec::new();
        let mut err = Vec::new();
        print_run_output(&record, &mut out, &mut err, Prose::Raw, 100).unwrap();
        let stopped = anstream::adapter::strip_str(&String::from_utf8(err).unwrap()).to_string();
        assert!(
            stopped.contains("rimz: run canceled (exit 130)\n"),
            "{stopped}"
        );

        record.cancel_reason = Some(rimz::store::run::CancelReason::ParentEnded);
        let mut err = Vec::new();
        print_run_output(&record, &mut out, &mut err, Prose::Raw, 100).unwrap();
        let err = anstream::adapter::strip_str(&String::from_utf8(err).unwrap()).to_string();
        assert!(
            err.contains("rimz: run canceled (exit 130); its parent agent ended\n"),
            "{err}"
        );
    }

    #[test]
    fn verify_failed_run_prints_answer_and_verify_forensics() {
        let mut record = record(RunStatus::VerifyFailed);
        record.last_message = Some("claimed done".to_owned());
        record.verify = Some(rimz::store::run::RunVerify {
            cmd: "cargo xtask test auth".to_owned(),
            attempts: 3,
            passed: false,
            code: Some(7),
            timed_out: false,
            output: "still broken".to_owned(),
        });
        let mut out = Vec::new();
        let mut err = Vec::new();

        print_run_output(&record, &mut out, &mut err, Prose::Raw, 100).unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "claimed done\n");
        let err = anstream::adapter::strip_str(&String::from_utf8(err).unwrap()).to_string();
        assert!(err.contains("rimz: run verify failed (exit 123)"));
        assert!(err.contains("verify `cargo xtask test auth` exited 7 (attempt 3)"));
        assert!(err.contains("still broken"));
    }

    #[test]
    fn verify_failure_writer_styles_the_full_prefixed_sentence() {
        let verify = rimz::store::run::RunVerify {
            cmd: "cargo xtask gate".to_owned(),
            attempts: 2,
            passed: false,
            code: None,
            timed_out: true,
            output: String::new(),
        };
        let mut out = Vec::new();

        write_verify_failure(&mut out, &verify, "  ", Some(render::palette::muted())).unwrap();

        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!(
                "{}\n",
                render::paint(
                    render::palette::muted(),
                    "  verify `cargo xtask gate` exited timeout (attempt 2)"
                )
            )
        );
    }

    #[test]
    fn text_stream_dedupes_already_streamed_final_message() {
        let mut record = record(RunStatus::Completed);
        record.last_message = Some("done".to_owned());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut sink = StreamSink::text(&mut out, &mut err, Prose::Raw, 100);

        sink.message("done".to_owned()).unwrap();
        sink.end_record(&record).unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "done\n");
        assert!(err.is_empty());
    }

    #[test]
    fn text_stream_prints_unstreamed_final_message() {
        let mut record = record(RunStatus::Completed);
        record.last_message = Some("done".to_owned());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut sink = StreamSink::text(&mut out, &mut err, Prose::Raw, 100);

        sink.end_record(&record).unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "done\n");
        assert!(err.is_empty());
    }
}
