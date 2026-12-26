//! Shared send flags, prompt sources, sender attribution, and outcome presentation.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;

use rimz::message::dispatch::{DispatchOutcome, DispatchStatus, ParkReason, ResumeStart};
use rimz::message::{DeliveryKind, InterruptConfirmation};
use rimz::store::message::AutoCompact;
#[cfg(test)]
use rimz::store::message::MessageSender;

/// The flags shared by immediate and parked message delivery.
#[derive(Debug, Args)]
pub(crate) struct SendFlags {
    /// Restrict matches to one worktree name or path.
    #[arg(long, conflicts_with = "channel")]
    pub(crate) worktree: Option<String>,
    /// Restrict matches to one named channel.
    #[arg(long, value_name = "NAME", conflicts_with = "worktree")]
    pub(crate) channel: Option<String>,
    /// Type the text into the pane even while a prompt is open there. The prompt
    /// receives the keystrokes.
    #[arg(long)]
    pub(crate) force: bool,
    /// Fan out to every agent the address matches. Without it, a selector that
    /// matches more than one agent is an error that lists the handles to pick one.
    #[arg(long)]
    pub(crate) all: bool,
    /// Launch the agent if the address matches none: a kind (`@codex`) or a profile
    /// (`@planner`) opens a fresh agent in the channel with this text as its first
    /// prompt. An instance handle (pet name, ordinal) and `@leader` cannot create.
    #[arg(long)]
    pub(crate) create: bool,
    /// Use RimZ's smart compact-first send when a resting agent's context window is at
    /// least this full: a percentage (`70%`) or an occupied-token count
    /// (`120000`, `180k`). Defaults from the recipient's role or profile, then
    /// `[harness] smart_compact`, when omitted.
    #[arg(long, value_name = "PCT|TOKENS", value_parser = AutoCompact::parse)]
    pub(crate) smart_compact: Option<AutoCompact>,
    /// Read the prompt verbatim from a file instead of inline argv. A file already
    /// carries real newlines and literal backslashes, so it is sent as-is with no
    /// `\n`/`\\` interpretation. Conflicts with inline text and `--stdin`.
    #[arg(long, value_name = "PATH")]
    pub(crate) file: Option<PathBuf>,
    /// Read stdin to EOF as prompt content. With inline text, the instruction
    /// goes first and stdin follows inside `<stdin>` tags. Conflicts with `--file`.
    #[arg(long, conflicts_with = "file")]
    pub(crate) stdin: bool,
    /// Deliver the text verbatim with no message header.
    #[arg(long)]
    pub(crate) no_from: bool,
    /// Mark the message as wanting a message back: the receiver's `From:` line
    /// ends with `, wants a reply`. Only an agent can ask; refused with `--no-from`
    /// and `--create`, which deliver no header.
    #[arg(long)]
    pub(crate) reply_wanted: bool,
}

/// Resolve the prompt a send-style invocation carries from inline argv,
/// `--stdin`, or a `--file` path. A file is read verbatim (it already holds real
/// newlines and literal backslashes), while inline argv goes through `\n`/`\\`
/// interpretation. Explicit stdin is also verbatim and follows an inline
/// instruction inside `<stdin>` tags when both are present.
pub(crate) fn resolve_message(
    parts: &[String],
    file: Option<&Path>,
    piped: Option<&str>,
) -> Result<String> {
    match file {
        Some(path) => {
            if !parts.is_empty() {
                bail!("pass a prompt inline or with `--file`, not both");
            }
            read_prompt_file(path)
        }
        None => {
            let inline = message_text(parts);
            combine_text_prompt(inline.as_deref(), piped).ok_or_else(|| {
                anyhow::anyhow!("expected non-empty text inline, from `--stdin`, or with `--file`")
            })
        }
    }
}

/// Build a text-mode prompt with the positional instruction first; when both
/// positional text and explicit stdin are present, wrap stdin in `<stdin>` tags.
pub(crate) fn combine_text_prompt(positional: Option<&str>, piped: Option<&str>) -> Option<String> {
    let positional = positional
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty());
    let piped = piped.map(str::trim).filter(|prompt| !prompt.is_empty());
    match (positional, piped) {
        (Some(positional), Some(piped)) => {
            Some(format!("{positional}\n\n<stdin>\n{piped}\n</stdin>"))
        }
        (Some(positional), None) => Some(positional.to_owned()),
        (None, Some(piped)) => Some(piped.to_owned()),
        (None, None) => None,
    }
}

pub(crate) fn read_stdin_prompt() -> Result<Option<String>> {
    use std::io::Read as _;

    let mut buf = String::new();
    std::io::stdin()
        .lock()
        .read_to_string(&mut buf)
        .context("reading stdin")?;
    Ok(Some(buf))
}

#[cfg(unix)]
fn buffered_stdin_bytes(fd: std::os::fd::BorrowedFd<'_>) -> Option<u64> {
    rustix::io::ioctl_fionread(fd).ok()
}

pub(crate) fn warn_ignored_stdin() {
    use std::io::IsTerminal as _;

    // Forwarded CLI commands warn on the in-view client before forwarding;
    // the host child must not emit a second or spurious warning on its relay pipe.
    if rimz::sandbox::is_forwarded() {
        return;
    }
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return;
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::fd::AsFd as _;

        if buffered_stdin_bytes(stdin.as_fd()).is_some_and(|bytes| bytes > 0) {
            let _ = writeln!(
                std::io::stderr().lock(),
                "rimz: stdin has data but --stdin was not passed; ignoring it"
            );
        }
    }
}

#[cfg(test)]
use rimz::launcher::context::resolve_caller_from;
pub(crate) use rimz::launcher::context::{resolve_caller, sender_for};

pub(crate) fn render_dispatch_outcome(
    kind: DeliveryKind,
    outcome: &DispatchOutcome,
) -> Option<String> {
    let named = named_target(outcome);
    let label = &outcome.label;
    let id = &outcome.message_id;
    match (kind, &outcome.status) {
        (
            DeliveryKind::Interrupt,
            DispatchStatus::Queued {
                reason: None | Some(ParkReason::NoPane),
            },
        ) => {
            let message_id = id.shown();
            return Some(format!(
                "queued for {named} ({message_id}): delivery deferred; send now: rimz message interrupt {message_id}"
            ));
        }
        (DeliveryKind::Steer, DispatchStatus::CompactionPending) => {
            return Some(format!(
                "queued for {named} ({}; waiting for compaction)",
                id.shown()
            ));
        }
        _ => {}
    }
    match &outcome.status {
        DispatchStatus::Sent { .. } => Some(format!("sent to {named} ({})", id.shown())),
        DispatchStatus::Queued { reason } => Some({
            let message_id = id.shown();
            match reason {
                Some(ParkReason::TypingHeld { until }) => format!(
                    "held for {named} ({message_id}) — {}",
                    typing_hold_detail(*until)
                ),
                Some(ParkReason::Status(status)) => format!(
                    "queued for {named} ({message_id}) — {named} is {}; send now: rimz message steer {message_id}",
                    status.as_str()
                ),
                Some(ParkReason::WaitingOnPrompt) => format!(
                    "queued for {named} ({message_id}) — {named} has a prompt open and will not read this until it is answered\n  see it: rimz asks show {label}      answer it: rimz answer {label} <choice>"
                ),
                Some(ParkReason::PaneHeld) => format!(
                    "queued for {named} ({message_id}) — {named} ended its turn on a provider error; its pane is held until its next activity in case a background approval is still open\n  check it: rimz pane capture {label}      send now: rimz message steer {message_id} --force"
                ),
                Some(ParkReason::Scheduled(time)) => format!(
                    "queued for {named} ({message_id}) — opens {} ({})",
                    super::render::rel_until(*time, jiff::Timestamp::now()),
                    time.strftime("%Y-%m-%dT%H:%M:%SZ")
                ),
                Some(ParkReason::After(address)) => {
                    format!("queued for {named} ({message_id}) — after {address}")
                }
                Some(ParkReason::When {
                    address,
                    status,
                    dwell_secs,
                }) => format!(
                    "queued for {named} ({message_id}) — when {address} {} {}",
                    status.as_str(),
                    rimz::store::message::format_dwell(*dwell_secs)
                ),
                Some(ParkReason::Behind(blocker)) => {
                    format!(
                        "queued for {named} ({message_id}) — behind {}",
                        blocker.shown()
                    )
                }
                Some(ParkReason::ModelHeld(hold)) => {
                    format!("queued for {named} ({message_id}) — {hold}")
                }
                Some(ParkReason::NoPane) => {
                    format!("queued for {named} ({message_id}) — no live pane")
                }
                Some(ParkReason::InterruptWithheld { cause, pressed }) => format!(
                    "queued for {named} ({message_id}) — {}",
                    rimz::message::interrupt_withheld_detail(cause, *pressed, id)
                ),
                Some(ParkReason::NotHosted { blocker }) => format!(
                    "queued for {named} ({message_id}) — {}",
                    blocker.strip_prefix("stuck: ").unwrap_or(blocker)
                ),
                None => format!("queued for {named} ({message_id})"),
                Some(ParkReason::ProviderStarting) => format!(
                    "queued for {named} ({message_id}) — {named} is resuming; delivers once its provider starts or the provider-start hold ends; send now: rimz message steer {message_id}"
                ),
                Some(ParkReason::WakeRefused { next_at }) => format!(
                    "queued for {named} ({message_id}) — {named} is hibernating and its last wake was refused; tries again {} ({})\n  see why: rimz agents show {label}",
                    super::render::rel_until(*next_at, jiff::Timestamp::now()),
                    next_at.strftime("%Y-%m-%dT%H:%M:%SZ")
                ),
                Some(ParkReason::Resuming {
                    register_by,
                    start: ResumeStart::Reported,
                    ..
                }) => format!(
                    "queued for {named} ({message_id}) — {named} is resuming; delivers once its provider starts a session; fails if none has started by {register_by}"
                ),
                Some(ParkReason::Resuming {
                    register_by,
                    start: ResumeStart::Timed,
                    ..
                }) => format!(
                    "queued for {named} ({message_id}) — {named} is resuming; delivers one delivery window after its pane comes up; fails if it has not come up by {register_by}"
                ),
            }
        }),
        DispatchStatus::CompactionPending => Some(format!(
            "compacting {named}; queued {} (delivers when compaction completes)",
            id.shown()
        )),
        DispatchStatus::SkippedWaiting { .. } => None,
    }
}

/// The target as a reader sees it: its address with a differing name beside it.
fn named_target(outcome: &DispatchOutcome) -> String {
    rimz::address::handle_with_name(&outcome.label, outcome.name.as_deref())
}

fn typing_hold_detail(until: jiff::Timestamp) -> String {
    let local = until.to_zoned_datetime(crate::cli::machine_config().time_zone());
    format!(
        "someone is using the receiver's pane; retry at {}",
        local.strftime("%Y-%m-%d %H:%M:%S %Z")
    )
}

/// Present dispatch outcomes shared by direct messages and loop delivery.
pub(crate) fn report_dispatch(
    kind: DeliveryKind,
    target: &str,
    outcomes: &[DispatchOutcome],
    compacted: &[String],
) -> Result<()> {
    match kind {
        DeliveryKind::Boundary => report_boundary(outcomes, compacted),
        DeliveryKind::Steer => report_steer(target, outcomes, compacted),
        DeliveryKind::Interrupt => report_interrupt(outcomes, compacted),
    }
}

fn report_interrupt(outcomes: &[DispatchOutcome], compacted: &[String]) -> Result<()> {
    for outcome in outcomes {
        let line = match outcome.status {
            DispatchStatus::SkippedWaiting { reason } => {
                bail!("{} {reason}", named_target(outcome))
            }
            DispatchStatus::Sent { interrupt } => {
                print_compacted_if_needed(&outcome.label, &named_target(outcome), compacted);
                report_interrupt_confirmation(&outcome.label, &named_target(outcome), interrupt);
                render_dispatch_outcome(DeliveryKind::Interrupt, outcome)
            }
            _ => render_dispatch_outcome(DeliveryKind::Interrupt, outcome),
        };
        if let Some(line) = line {
            #[expect(clippy::print_stdout, reason = "message confirmation")]
            {
                println!("{line}");
            }
        }
    }
    Ok(())
}

/// Warn on stderr that an interrupt did not land: `named` is the target in prose, `label` its
/// address in the command to copy.
pub(crate) fn report_interrupt_confirmation(
    label: &str,
    named: &str,
    confirmation: InterruptConfirmation,
) {
    use std::io::Write as _;

    let Some(detail) = confirmation.warning(label) else {
        return;
    };
    let warning = super::render::paint(super::render::palette::warn().bold(), "warning:");
    let _ = writeln!(super::render::err(), "{warning} {named}: {detail}");
}

pub(crate) fn write_boundary_dispatch(
    w: &mut impl std::io::Write,
    outcomes: &[DispatchOutcome],
    compacted: &[String],
) -> Result<()> {
    for label in compacted {
        writeln!(w, "compacted {}", compacted_named(label, outcomes))?;
    }
    for outcome in outcomes {
        if let Some(line) = render_dispatch_outcome(DeliveryKind::Boundary, outcome) {
            writeln!(w, "{line}")?;
        }
    }
    Ok(())
}

fn report_boundary(outcomes: &[DispatchOutcome], compacted: &[String]) -> Result<()> {
    write_boundary_dispatch(&mut std::io::stdout().lock(), outcomes, compacted)
}

fn report_steer(target: &str, outcomes: &[DispatchOutcome], compacted: &[String]) -> Result<()> {
    let mut sent = Vec::new();
    let mut sent_labels = Vec::new();
    let mut queued = Vec::new();
    let mut pending = Vec::new();
    for outcome in outcomes {
        let named = named_target(outcome);
        match &outcome.status {
            DispatchStatus::Sent { .. } => {
                sent.push(format!("{named} ({})", outcome.message_id.shown()));
                sent_labels.push(outcome.label.as_str());
            }
            DispatchStatus::Queued { reason } => {
                let message_id = outcome.message_id.shown();
                queued.push(match reason {
                    Some(ParkReason::TypingHeld { until }) => format!(
                        "{named} ({message_id}; held: {})",
                        typing_hold_detail(*until)
                    ),
                    _ => format!("{named} ({message_id})"),
                });
            }
            DispatchStatus::CompactionPending => {
                queued.push(format!(
                    "{named} ({}; waiting for compaction)",
                    outcome.message_id.shown()
                ));
            }
            DispatchStatus::SkippedWaiting { .. } => {
                pending.push(format!("{named} ({})", outcome.message_id.shown()));
            }
        }
    }
    if outcomes.len() == 1 {
        if let Some(outcome) = outcomes.first()
            && matches!(outcome.status, DispatchStatus::Queued { .. })
            && let Some(line) = render_dispatch_outcome(DeliveryKind::Steer, outcome)
        {
            use std::io::Write as _;
            writeln!(super::render::out(), "{line}")?;
            return Ok(());
        }
        if !sent.is_empty() {
            let label = sent_labels[0];
            print_compacted_if_needed(label, &named_target(&outcomes[0]), compacted);
            #[expect(clippy::print_stdout, reason = "message confirmation")]
            {
                println!("sent to {}", sent[0]);
            }
            return Ok(());
        }
        if !queued.is_empty() {
            #[expect(clippy::print_stdout, reason = "message confirmation")]
            {
                println!("queued for {}", queued[0]);
            }
            return Ok(());
        }
        match outcomes.first() {
            Some(
                outcome @ DispatchOutcome {
                    status: DispatchStatus::SkippedWaiting { reason },
                    ..
                },
            ) => {
                bail!(
                    "{} ({}) {reason}",
                    named_target(outcome),
                    outcome.message_id.shown()
                )
            }
            Some(DispatchOutcome {
                status: DispatchStatus::CompactionPending,
                ..
            }) => {
                unreachable!("compaction-pending outcomes are included in queued summary")
            }
            _ => bail!("no agent matches `{target}`"),
        }
    }
    let mut line = format!("sent {} agent(s)", sent.len());
    if !sent.is_empty() {
        line.push_str(&format!(": {}", sent.join(", ")));
    }
    if !queued.is_empty() {
        line.push_str(&format!("; queued: {}", queued.join(", ")));
    }
    if !compacted.is_empty() {
        let compacted: Vec<String> = compacted
            .iter()
            .map(|label| compacted_named(label, outcomes))
            .collect();
        line.push_str(&format!("; compacted: {}", compacted.join(", ")));
    }
    if !pending.is_empty() {
        line.push_str(&format!("; waiting in pane: {}", pending.join(", ")));
    }
    #[expect(clippy::print_stdout, reason = "message fan-out summary")]
    {
        println!("{line}");
    }
    if sent.is_empty() && queued.is_empty() && !pending.is_empty() {
        return Err(anyhow::Error::new(super::render::AlreadyReported).context(
            super::ExitCodeError {
                code: 1,
                message: line,
            },
        ));
    }
    Ok(())
}

fn print_compacted_if_needed(label: &str, named: &str, compacted: &[String]) {
    if compacted.iter().any(|compacted| compacted == label) {
        #[expect(clippy::print_stdout, reason = "message compact confirmation")]
        {
            println!("compacted {named}");
        }
    }
}

/// A compacted target in prose: its address, named as the outcome for that address names it.
fn compacted_named(label: &str, outcomes: &[DispatchOutcome]) -> String {
    outcomes
        .iter()
        .find(|outcome| outcome.label == label)
        .map_or_else(|| label.to_owned(), named_target)
}

/// Read a prompt file as-is, trimming only the trailing newline an editor adds so
/// it never lands as a blank composer line before the submit.
pub(crate) fn read_prompt_file(path: &Path) -> Result<String> {
    let host = rimz::sandbox::map_caller_path(path);
    let raw = std::fs::read_to_string(&host)
        .with_context(|| format!("reading prompt file `{}`", path.display()))?;
    let text = raw.trim_end_matches(['\r', '\n']);
    if text.is_empty() {
        bail!("prompt file `{}` is empty", path.display());
    }
    Ok(text.to_owned())
}

/// Join inline argv into one message, interpreting `\n` as a soft newline and
/// `\\` as a literal backslash, so a multi-line prompt can be typed inline. The
/// bracketed-paste send path delivers each `\n` as a composer line break rather
/// than a submit. Every other escape keeps its backslash, so a regex or a
/// Windows path in a prompt (`\d+`, `C:\tmp`) survives untouched.
fn message_text(parts: &[String]) -> Option<String> {
    let text = unescape(&parts.join(" "));
    (!text.is_empty()).then_some(text)
}

fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            // Keep unknown escapes verbatim so prose, regexes, and paths survive.
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            // A trailing lone backslash stays literal.
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_sender_identity(
        agent: rimz::agents::AgentState,
        caller: Option<rimz::harness::ancestry::CallerIdentity>,
    ) {
        use rimz::harness::ancestry::{LaunchAncestry, resolve_launch_ancestry};
        let Some(LaunchAncestry::Peer {
            launched_by: Some(launcher),
            ..
        }) = resolve_launch_ancestry(Some(&agent), false, 10).unwrap()
        else {
            panic!("peer ancestry");
        };
        let caller = resolve_caller_from(&[agent], caller).expect("caller");
        let sender = sender_for(
            Some(&caller),
            Some(&rimz::ids::LaneName::dashed("work")),
            false,
        );
        let encoded = serde_json::to_value(&sender).unwrap();
        assert_eq!(
            encoded["agent_id"],
            serde_json::to_value(&launcher.agent_id).unwrap()
        );
        assert_eq!(
            encoded["kind"],
            serde_json::to_value(&launcher.kind).unwrap()
        );
        assert_eq!(sender.render(), "@launcher#work");
        assert_eq!(sender_for(Some(&caller), None, true), MessageSender::System);
        assert_eq!(sender_for(None, None, false), MessageSender::Human);
    }

    #[test]
    fn sender_identity_matches_launch_ancestry() {
        let mut agent =
            rimz::testkit::agent_state("claude", "session", jiff::Timestamp::UNIX_EPOCH);
        agent.launch_id = Some("launch-parent".into());
        agent.name = Some("launcher".to_owned());
        let caller = rimz::harness::ancestry::CallerIdentity {
            kind: agent.kind.clone(),
            launch_id: agent.launch_id.clone(),
            pane_id: None,
            name: agent.name.clone(),
            profile: None,
            role: None,
        };
        assert_sender_identity(agent, Some(caller));
    }

    #[test]
    fn legacy_sender_identity_matches_launch_ancestry() {
        for launch_id in [None, Some("launch-parent".into())] {
            let mut agent =
                rimz::testkit::agent_state("claude", "session", jiff::Timestamp::UNIX_EPOCH);
            agent.launch_id = launch_id;
            agent.name = Some("launcher".to_owned());
            let pane_id = rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Tmux, "%1");
            agent.pane = Some(rimz::pane::PaneRef::from_id(pane_id.clone()));
            let caller = rimz::harness::ancestry::CallerIdentity {
                kind: agent.kind.clone(),
                launch_id: None,
                pane_id: Some(pane_id),
                name: agent.name.clone(),
                profile: None,
                role: None,
            };
            assert_sender_identity(agent, Some(caller));
        }
    }

    #[cfg(unix)]
    #[test]
    fn process_ancestry_sender_identity_matches_launch_ancestry() {
        for launch_id in [None, Some("launch-parent".into())] {
            let mut agent =
                rimz::testkit::agent_state("claude", "session", jiff::Timestamp::UNIX_EPOCH);
            agent.launch_id = launch_id;
            agent.name = Some("launcher".to_owned());
            agent.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "parent",
                std::os::unix::process::parent_id(),
                None,
            ));
            assert_sender_identity(agent, None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn fionread_counts_buffered_pipe_bytes() {
        use std::os::fd::AsFd as _;

        let (read_end, write_end) = nix::unistd::pipe().unwrap();
        assert_eq!(buffered_stdin_bytes(read_end.as_fd()), Some(0));
        nix::unistd::write(&write_end, b"x").unwrap();
        assert_eq!(buffered_stdin_bytes(read_end.as_fd()), Some(1));
    }

    #[test]
    fn boundary_confirmations_distinguish_delivery_and_park_reasons() {
        let message_id = rimz::ids::MessageId::parse("msg_0123456789abcdef").unwrap();
        let label = "@coder".to_owned();
        let outcome = |reason| DispatchOutcome {
            label: label.clone(),
            name: None,
            message_id: message_id.clone(),
            status: DispatchStatus::Queued { reason },
        };

        assert_eq!(
            render_dispatch_outcome(
                DeliveryKind::Boundary,
                &DispatchOutcome {
                    label: label.clone(),
                    name: None,
                    message_id: message_id.clone(),
                    status: DispatchStatus::Sent {
                        interrupt: InterruptConfirmation::NotChecked,
                    },
                }
            )
            .as_deref(),
            Some("sent to @coder (msg_89abcdef)")
        );
        assert_eq!(
            render_dispatch_outcome(
                DeliveryKind::Boundary,
                &outcome(Some(
                    ParkReason::Status(rimz::agents::AgentStatus::Running,)
                ))
            )
            .as_deref(),
            Some(
                "queued for @coder (msg_89abcdef) — @coder is running; send now: rimz message steer msg_89abcdef"
            )
        );
        assert_eq!(
            render_dispatch_outcome(
                DeliveryKind::Boundary,
                &outcome(Some(ParkReason::WaitingOnPrompt))
            )
            .as_deref(),
            Some(
                "queued for @coder (msg_89abcdef) — @coder has a prompt open and will not read this until it is answered\n  see it: rimz asks show @coder      answer it: rimz answer @coder <choice>"
            )
        );
        assert_eq!(
            render_dispatch_outcome(DeliveryKind::Boundary, &outcome(Some(ParkReason::PaneHeld)))
                .as_deref(),
            Some(
                "queued for @coder (msg_89abcdef) — @coder ended its turn on a provider error; its pane is held until its next activity in case a background approval is still open\n  check it: rimz pane capture @coder      send now: rimz message steer msg_89abcdef --force"
            )
        );
        assert_eq!(
            render_dispatch_outcome(DeliveryKind::Boundary, &outcome(None)).as_deref(),
            Some("queued for @coder (msg_89abcdef)")
        );
        assert_eq!(
            render_dispatch_outcome(
                DeliveryKind::Boundary,
                &outcome(Some(ParkReason::ProviderStarting))
            )
            .as_deref(),
            Some(
                "queued for @coder (msg_89abcdef) — @coder is resuming; delivers once its provider starts or the provider-start hold ends; send now: rimz message steer msg_89abcdef"
            )
        );
    }

    #[test]
    fn a_receipt_for_a_refused_agent_says_when_it_is_tried_again() {
        let next_at = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(119);
        let line = render_dispatch_outcome(
            DeliveryKind::Boundary,
            &DispatchOutcome {
                label: "@coder".to_owned(),
                name: None,
                message_id: rimz::ids::MessageId::parse("msg_0123456789abcdef").unwrap(),
                status: DispatchStatus::Queued {
                    reason: Some(ParkReason::WakeRefused { next_at }),
                },
            },
        )
        .unwrap();
        assert!(
            line.starts_with(
                "queued for @coder (msg_89abcdef) — @coder is hibernating and its last wake was refused; tries again in "
            ) && line.ends_with("\n  see why: rimz agents show @coder"),
            "{line}"
        );
    }

    #[test]
    fn receipts_pair_a_differing_name_in_prose_and_keep_commands_bare() {
        let message_id = rimz::ids::MessageId::parse("msg_0123456789abcdef").unwrap();
        let outcome = |name: &str, reason| DispatchOutcome {
            label: "@coder#auth".to_owned(),
            name: Some(name.to_owned()),
            message_id: message_id.clone(),
            status: DispatchStatus::Queued { reason },
        };
        let render = |outcome: &DispatchOutcome| {
            render_dispatch_outcome(DeliveryKind::Boundary, outcome).unwrap()
        };
        assert_eq!(
            render(&outcome("coder", None)),
            "queued for @coder#auth (msg_89abcdef)"
        );
        assert_eq!(
            render(&DispatchOutcome {
                label: "@coder#auth".to_owned(),
                name: Some("round-binder".to_owned()),
                message_id: message_id.clone(),
                status: DispatchStatus::Sent {
                    interrupt: InterruptConfirmation::NotChecked,
                },
            }),
            "sent to @coder#auth (@round-binder) (msg_89abcdef)"
        );
        assert_eq!(
            render(&outcome("round-binder", Some(ParkReason::WaitingOnPrompt))),
            "queued for @coder#auth (@round-binder) (msg_89abcdef) — @coder#auth (@round-binder) has a prompt open and will not read this until it is answered\n  see it: rimz asks show @coder#auth      answer it: rimz answer @coder#auth <choice>"
        );
        assert_eq!(
            render(&outcome("round-binder", Some(ParkReason::ProviderStarting))),
            "queued for @coder#auth (@round-binder) (msg_89abcdef) — @coder#auth (@round-binder) is resuming; delivers once its provider starts or the provider-start hold ends; send now: rimz message steer msg_89abcdef"
        );
        assert_eq!(
            render(&DispatchOutcome {
                label: "@coder#auth".to_owned(),
                name: Some("round-binder".to_owned()),
                message_id: message_id.clone(),
                status: DispatchStatus::CompactionPending,
            }),
            "compacting @coder#auth (@round-binder); queued msg_89abcdef (delivers when compaction completes)"
        );
        let outcomes = [outcome("round-binder", None)];
        assert_eq!(
            compacted_named("@coder#auth", &outcomes),
            "@coder#auth (@round-binder)"
        );
        assert_eq!(compacted_named("@other", &outcomes), "@other");
    }

    #[test]
    fn resumed_child_receipt_names_registration_deadline_in_every_send_mode() {
        let register_by = "2026-01-01T00:02:00Z".parse().unwrap();
        let outcome = |start| DispatchOutcome {
            label: "@otter".to_owned(),
            name: None,
            message_id: "msg_0123456789abcdef".parse().unwrap(),
            status: DispatchStatus::Queued {
                reason: Some(ParkReason::Resuming {
                    register_by,
                    attempt: rimz::store::writer::ResumeAttempt::Started,
                    start,
                }),
            },
        };
        let receipt =
            |cause: &str| format!("queued for @otter (msg_89abcdef) — @otter is resuming; {cause}");
        let pane_deadline = "fails if it has not come up by 2026-01-01T00:02:00Z";
        for kind in [
            DeliveryKind::Boundary,
            DeliveryKind::Steer,
            DeliveryKind::Interrupt,
        ] {
            assert_eq!(
                render_dispatch_outcome(kind, &outcome(ResumeStart::Reported)),
                Some(receipt(
                    "delivers once its provider starts a session; fails if none has started by 2026-01-01T00:02:00Z"
                ))
            );
            assert_eq!(
                render_dispatch_outcome(kind, &outcome(ResumeStart::Timed)),
                Some(receipt(&format!(
                    "delivers one delivery window after its pane comes up; {pane_deadline}"
                )))
            );
        }
    }

    #[test]
    fn parked_receipts_name_the_delivery_cause() {
        let actual = [
            ParkReason::Scheduled(jiff::Timestamp::UNIX_EPOCH),
            ParkReason::After("@planner".to_owned()),
            ParkReason::When {
                address: "@coder".to_owned(),
                status: rimz::agents::AgentStatus::Idle,
                dwell_secs: 3480,
            },
            ParkReason::Behind("msg_0000000000000001".parse().unwrap()),
            ParkReason::NoPane,
        ]
        .into_iter()
        .map(|reason| {
            render_dispatch_outcome(
                DeliveryKind::Boundary,
                &DispatchOutcome {
                    label: "@coder".to_owned(),
                    name: None,
                    message_id: "msg_0123456789abcdef".parse().unwrap(),
                    status: DispatchStatus::Queued {
                        reason: Some(reason),
                    },
                },
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
        let expected = [
            "opens due (1970-01-01T00:00:00Z)",
            "after @planner",
            "when @coder idle 58m",
            "behind msg_00000001",
            "no live pane",
        ]
        .map(|cause| format!("queued for @coder (msg_89abcdef) — {cause}"));
        assert_eq!(actual, expected);
    }

    #[test]
    fn joins_argv_with_spaces() {
        let parts = ["fix".to_owned(), "the".to_owned(), "parser".to_owned()];
        assert_eq!(message_text(&parts).unwrap(), "fix the parser");
    }

    #[test]
    fn interprets_a_newline_escape() {
        assert_eq!(
            message_text(&["first\\nsecond".to_owned()]).unwrap(),
            "first\nsecond"
        );
    }

    #[test]
    fn keeps_unknown_escapes_literal() {
        // Only `\n` and `\\` are special; a regex or path in a prompt is untouched.
        let raw = r"match \d+ then open C:\tmp";
        assert_eq!(message_text(&[raw.to_owned()]).unwrap(), raw);
    }

    #[test]
    fn an_escaped_backslash_yields_a_literal_backslash_n() {
        // `\\n` is how a prompt asks for a literal backslash-n, not a newline.
        assert_eq!(message_text(&[r"a\\nb".to_owned()]).unwrap(), r"a\nb");
    }

    #[test]
    fn rejects_empty_text() {
        assert!(message_text(&[]).is_none());
        assert!(message_text(&[String::new()]).is_none());
    }

    #[test]
    fn resolve_takes_inline_text_when_no_file() {
        let parts = ["fix".to_owned(), "the".to_owned(), "parser".to_owned()];
        assert_eq!(
            resolve_message(&parts, None, None).unwrap(),
            "fix the parser"
        );
    }

    #[test]
    fn resolve_trims_inline_text() {
        assert_eq!(
            resolve_message(&["  review this\\n  ".to_owned()], None, None).unwrap(),
            "review this"
        );
    }

    #[test]
    fn resolve_rejects_text_and_file_together() {
        // A conflict fails before the path is touched, so the bogus path is safe.
        let err = resolve_message(&["hi".to_owned()], Some(Path::new("/nope")), None)
            .expect_err("text and file conflict");
        assert!(err.to_string().contains("not both"), "{err}");
    }

    #[test]
    fn resolve_rejects_no_source() {
        let err = resolve_message(&[], None, None).expect_err("missing prompt source");
        let message = err.to_string();
        assert!(message.contains("inline"), "{message}");
        assert!(message.contains("--stdin"), "{message}");
        assert!(message.contains("--file"), "{message}");
    }

    #[test]
    fn resolve_accepts_piped_text() {
        assert_eq!(
            resolve_message(&[], None, Some("piped body\n")).unwrap(),
            "piped body"
        );
        assert_eq!(
            resolve_message(&[String::new()], None, Some("piped body\n")).unwrap(),
            "piped body"
        );
    }

    #[test]
    fn resolve_wraps_piped_text_after_inline_instruction() {
        assert_eq!(
            resolve_message(&["review this".to_owned()], None, Some("diff body\n")).unwrap(),
            "review this\n\n<stdin>\ndiff body\n</stdin>"
        );
    }

    #[test]
    fn text_prompt_accepts_positional_only() {
        assert_eq!(
            combine_text_prompt(Some("explain"), None).as_deref(),
            Some("explain")
        );
    }

    #[test]
    fn text_prompt_ignores_empty_piped_input() {
        assert_eq!(
            combine_text_prompt(Some("ping"), Some("\n\t")).as_deref(),
            Some("ping")
        );
    }

    #[test]
    fn text_prompt_trims_surrounding_whitespace() {
        assert_eq!(
            combine_text_prompt(Some("  explain  "), Some("\nboom\t")).as_deref(),
            Some("explain\n\n<stdin>\nboom\n</stdin>")
        );
    }

    #[test]
    fn text_prompt_rejects_empty_inputs() {
        assert_eq!(combine_text_prompt(Some("  "), Some("\n\t")), None);
    }

    #[test]
    fn report_steer_exits_nonzero_only_when_every_fanout_target_is_skipped() {
        let skipped = |label: &str, id: &str| DispatchOutcome {
            label: label.to_owned(),
            name: None,
            message_id: id.parse().unwrap(),
            status: DispatchStatus::SkippedWaiting {
                reason: rimz::message::InputWait::Human,
            },
        };
        let sent = |label: &str, id: &str| DispatchOutcome {
            label: label.to_owned(),
            name: None,
            message_id: id.parse().unwrap(),
            status: DispatchStatus::Sent {
                interrupt: InterruptConfirmation::NotChecked,
            },
        };
        let queued = |label: &str, id: &str| DispatchOutcome {
            label: label.to_owned(),
            name: None,
            message_id: id.parse().unwrap(),
            status: DispatchStatus::Queued { reason: None },
        };

        let all_skipped = [
            skipped("@a", "msg_0000000000000001"),
            skipped("@b", "msg_0000000000000002"),
        ];
        let err = report_steer("@all", &all_skipped, &[])
            .expect_err("all-skipped fan-out steer must exit 1");
        assert!(
            err.downcast_ref::<crate::cli::render::AlreadyReported>()
                .is_some()
        );
        assert_eq!(
            err.downcast_ref::<crate::cli::ExitCodeError>()
                .map(|exit| exit.code),
            Some(1)
        );

        let partial_sent = [
            sent("@a", "msg_0000000000000001"),
            skipped("@b", "msg_0000000000000002"),
        ];
        assert!(report_steer("@all", &partial_sent, &[]).is_ok());

        let partial_queued = [
            queued("@a", "msg_0000000000000001"),
            skipped("@b", "msg_0000000000000002"),
        ];
        assert!(report_steer("@all", &partial_queued, &[]).is_ok());
    }
}
