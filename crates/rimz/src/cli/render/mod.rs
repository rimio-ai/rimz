//! Human-facing CLI presentation: one styled stdout path plus terminal prose,
//! borderless auto-fit tables, and aligned key/value blocks, so every `rimz`
//! command reads consistently and in the room's palette.
//!
//! `--json` output and snapshot tests stay byte-clean: [`out`] writes through
//! `anstream`, which strips ANSI when stdout is not a terminal or color is
//! disabled (`NO_COLOR`/`CLICOLOR`, or `--color never`). Writes go through
//! `writeln!`, not the `print!` macros, matching the `print_json` stdout path —
//! the `print_stdout` lint still guards the protocol surface.

pub(crate) mod announce;
pub(crate) mod diff;
mod harness_refusal;
pub(super) mod launch_suggestions;
pub(crate) mod palette;
pub(crate) mod prose;
pub(crate) mod room;
mod roster;
pub(crate) mod status;

pub(crate) use roster::{Roster, RosterRow, RosterSignal};

use std::io::Write;

use jiff::Timestamp;
use unicode_width::UnicodeWidthChar;
use unicode_width::UnicodeWidthStr;

pub(super) fn tui_color(tone: rimz::theme::Tone) -> ratatui::style::Color {
    match tone {
        rimz::theme::Tone::Indexed(index) => ratatui::style::Color::Indexed(index),
        rimz::theme::Tone::Rgb(red, green, blue) => ratatui::style::Color::Rgb(red, green, blue),
    }
}

pub(crate) fn one_line_list(items: &[String]) -> String {
    items
        .iter()
        .map(|item| rimz::packs::one_line(item))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn truncate_left_width(text: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let content_width = max_width.saturating_sub(1);
    let mut width = 0;
    let mut suffix = Vec::new();
    for character in text.chars().rev() {
        let character_width = UnicodeWidthChar::width(character).unwrap_or(0);
        if width + character_width > content_width {
            break;
        }
        width += character_width;
        suffix.push(character);
    }
    let suffix = suffix.into_iter().rev().collect::<String>();
    format!("…{suffix}")
}

/// Prefix every written line with the loop output gutter.
pub(crate) struct GutterWriter<W: Write> {
    inner: W,
    at_line_start: bool,
    prefix: String,
}

impl<W: Write> GutterWriter<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            at_line_start: true,
            prefix: format!("  {}", paint(palette::faint(), "│ ")),
        }
    }
}

impl<W: Write> Write for GutterWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.at_line_start {
            self.inner.write_all(self.prefix.as_bytes())?;
            self.at_line_start = false;
        }
        let end = buf
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(buf.len(), |idx| idx + 1);
        let written = self.inner.write(&buf[..end])?;
        if written > 0 {
            self.at_line_start = buf[written - 1] == b'\n';
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Styled stdout for human command output. Lock it once and write the whole
/// block through it.
pub(crate) fn out() -> anstream::AutoStream<std::io::StdoutLock<'static>> {
    anstream::AutoStream::auto(std::io::stdout().lock())
}

/// Styled stderr for human progress and consent output — the [`out`] sibling
/// for surfaces that must not touch the stdout protocol channel. ANSI is
/// stripped when stderr is not a terminal or color is disabled.
pub(crate) fn err() -> anstream::AutoStream<std::io::StderrLock<'static>> {
    anstream::AutoStream::auto(std::io::stderr().lock())
}

pub(crate) fn warn_unreadable_lanes(lifetimes: &rimz::agents::attribution::LaneLifetimes) {
    for (path, reason) in lifetimes.unreadable() {
        let _ = writeln!(
            err(),
            "{} {}: {reason}; its sessions are left out of seat totals",
            paint(palette::warn().bold(), "warning:"),
            path.display()
        );
    }
}

/// Render browser customization, authentication and lifecycle warnings on stderr.
pub(crate) fn web_warnings(warnings: &[rimz::web::WebWarning]) {
    let mut stderr = err();
    for warning in warnings {
        let skipped = match warning {
            rimz::web::WebWarning::BrowserClientSkipped(detail) => {
                Some(("browser terminal fixes", detail))
            }
            rimz::web::WebWarning::BrowserFontSkipped(detail) => Some(("browser font", detail)),
            rimz::web::WebWarning::BrowserThemeSkipped(detail) => Some(("browser theme", detail)),
            rimz::web::WebWarning::HeaderAuthUnprotected(detail) => {
                let _ = writeln!(stderr, "rimz: warning: {detail}");
                None
            }
            rimz::web::WebWarning::BroadcastUnauthenticated(detail)
            | rimz::web::WebWarning::DaemonRestartFailed(detail) => {
                let _ = writeln!(stderr, "rimz: warning: {detail}");
                None
            }
        };
        if let Some((surface, detail)) = skipped {
            let _ = writeln!(stderr, "rimz: skipping {surface}: {detail}");
        }
    }
}

/// Render a command failure for a human, suppressing source messages already
/// embedded in their parent error. A stderr write failure cannot replace the
/// command failure that brought us here.
pub(crate) fn report(error: &anyhow::Error) {
    // Lazy theme loading must not prepend config warnings to the failure being reported.
    let _ = tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        write_report(&mut err(), error)
    });
}

fn write_report(w: &mut impl Write, error: &anyhow::Error) -> std::io::Result<()> {
    write_report_with_args(w, error, &invocation_args())
}

pub(crate) fn strip_host_relay_flag(args: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--host-relay-fd" {
            let _ = iter.next();
            continue;
        }
        if arg.starts_with("--host-relay-fd=") {
            continue;
        }
        out.push(arg);
    }
    out
}

fn invocation_args() -> Vec<String> {
    strip_host_relay_flag(
        std::env::args_os()
            .map(|arg| arg.into_string())
            .collect::<Result<Vec<_>, _>>()
            .unwrap_or_default(),
    )
}

#[cfg(test)]
pub(crate) fn format_report_for_test(error: &anyhow::Error, argv: &[&str]) -> String {
    let args: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
    let mut stream = anstream::StripStream::new(Vec::new());
    let _ = write_report_with_args(&mut stream, error, &args);
    String::from_utf8(stream.into_inner()).expect("UTF-8 CLI error report")
}

fn write_report_with_args(
    w: &mut impl Write,
    error: &anyhow::Error,
    argv: &[String],
) -> std::io::Result<()> {
    if let Some(ambiguity) = error.downcast_ref::<AmbiguousAgents>() {
        return ambiguity.write(w, argv);
    }
    if error.downcast_ref::<AlreadyReported>().is_some() {
        return Ok(());
    }
    if let Some(blocker) = error.downcast_ref::<rimz::blocker::Blocker>() {
        return write_blocker(w, blocker, &paint(palette::alarm().bold(), "error:"));
    }
    let mut messages = distinct_messages(error).into_iter();
    let Some(message) = messages.next() else {
        return Ok(());
    };
    let mut lines = message.lines();
    match lines.next() {
        Some(line) => writeln!(w, "{} {line}", paint(palette::alarm().bold(), "error:"))?,
        None => writeln!(w, "{}", paint(palette::alarm().bold(), "error:"))?,
    }
    for line in lines {
        write_continuation(w, line)?;
    }
    for message in messages {
        for line in message.lines() {
            write_continuation(w, line)?;
        }
    }
    let miss = error.chain().find_map(|cause| {
        cause
            .downcast_ref::<rimz::address::TargetErr>()
            .or_else(
                || match cause.downcast_ref::<rimz::message::dispatch::DispatchErr>() {
                    Some(rimz::message::dispatch::DispatchErr::Recipient(error)) => Some(error),
                    _ => None,
                },
            )
    });
    if let Some(rimz::address::TargetErr::NoMatchInChannel {
        target,
        correction_channel: Some(channel),
        channel_flag,
        ..
    }) = miss
        && let Some(command) = corrected_command(argv, target, channel, *channel_flag)
    {
        writeln!(w, "  try: {command}")?;
    }
    write_legacy_trust_notice(w, error)?;
    Ok(())
}

fn held_in_effective(
    err: &rimz::config::effective::EffectiveConfigErr,
) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::config::effective::EffectiveConfigErr::Held(refusal) => Some(refusal),
        _ => None,
    }
}

fn held_in_login(err: &rimz::agents::login::RoomLoginErr) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::agents::login::RoomLoginErr::Blocked(refusal) => Some(refusal),
        rimz::agents::login::RoomLoginErr::Resolution(inner) => held_in_login(inner),
        _ => None,
    }
}

fn held_in_compile(
    err: &rimz::harness::launch::AgentProcessCompileErr,
) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::harness::launch::AgentProcessCompileErr::BlockedEnv(refusal) => Some(refusal),
        rimz::harness::launch::AgentProcessCompileErr::Login(login) => held_in_login(login),
        _ => None,
    }
}

fn held_in_store(err: &rimz::store::StoreErr) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::store::StoreErr::RoomLogin(login) => held_in_login(login),
        _ => None,
    }
}

fn held_in_send(err: &rimz::message::send::SendErr) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::message::send::SendErr::Store(store) => held_in_store(store),
        rimz::message::send::SendErr::Hibernate(rimz::harness::hibernate::HibernateErr::Store(
            store,
        )) => held_in_store(store),
        _ => None,
    }
}

fn held_in_deliver(
    err: &rimz::message::deliver::DeliverErr,
) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::message::deliver::DeliverErr::Store(store) => held_in_store(store),
        rimz::message::deliver::DeliverErr::Send(send) => held_in_send(send),
        rimz::message::deliver::DeliverErr::Produce(rimz::sidebar::produce::ProduceErr::Store(
            store,
        )) => held_in_store(store),
        _ => None,
    }
}

fn held_in_dispatch(
    err: &rimz::message::dispatch::DispatchErr,
) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::message::dispatch::DispatchErr::Store(store) => held_in_store(store),
        rimz::message::dispatch::DispatchErr::Deliver(deliver) => held_in_deliver(deliver),
        rimz::message::dispatch::DispatchErr::Login(login) => held_in_login(login),
        rimz::message::dispatch::DispatchErr::Resolution(
            rimz::sidebar::produce::ProduceErr::Store(store),
        ) => held_in_store(store),
        _ => None,
    }
}

fn held_in_flip(err: &rimz::harness::team_stage::FlipErr) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::harness::team_stage::FlipErr::Store(store) => held_in_store(store),
        rimz::harness::team_stage::FlipErr::Dispatch(dispatch) => held_in_dispatch(dispatch),
        _ => None,
    }
}

fn held_in_swap(err: &rimz::launcher::swap::SwapErr) -> Option<&rimz::trust::HeldItemRefusal> {
    match err {
        rimz::launcher::swap::SwapErr::Store(store) => held_in_store(store),
        rimz::launcher::swap::SwapErr::Config(effective) => held_in_effective(effective),
        rimz::launcher::swap::SwapErr::Planning(inner) => find_held_refusal(inner),
        _ => None,
    }
}

fn find_held_refusal(error: &anyhow::Error) -> Option<&rimz::trust::HeldItemRefusal> {
    use rimz::agents::login::RoomLoginErr;
    use rimz::config::effective::EffectiveConfigErr;
    use rimz::harness::hibernate::HibernateErr;
    use rimz::harness::launch::{AgentProcessCompileErr, AgentProcessStageErr};
    use rimz::harness::launch_plan::LaunchPlanErr;
    use rimz::harness::plan::ResolveLaunchError;
    use rimz::harness::team_stage::{CohortFlipErr, FlipErr};
    use rimz::harness::workflow_precedence::WorkflowPrecedenceErr;
    use rimz::launcher::molt::MoltErr;
    use rimz::launcher::swap::SwapErr;
    use rimz::lsp::LspErr;
    use rimz::lsp::invoke::ServerSelectErr;
    use rimz::lsp::query::QueryErr;
    use rimz::message::compact::CompactErr;
    use rimz::message::deliver::DeliverErr;
    use rimz::message::dispatch::DispatchErr;
    use rimz::message::send::SendErr;
    use rimz::sidebar::produce::ProduceErr;
    use rimz::store::StoreErr;
    use rimz::trust::HeldItemRefusal;

    error.chain().find_map(|cause| {
        if let Some(refusal) = cause.downcast_ref::<HeldItemRefusal>() {
            return Some(refusal);
        }
        if let Some(err) = cause.downcast_ref::<EffectiveConfigErr>() {
            return held_in_effective(err);
        }
        if let Some(WorkflowPrecedenceErr::Held(refusal)) =
            cause.downcast_ref::<WorkflowPrecedenceErr>()
        {
            return Some(refusal);
        }
        if let Some(LspErr::Held(refusal)) = cause.downcast_ref::<LspErr>() {
            return Some(refusal);
        }
        if let Some(QueryErr::Failed(LspErr::Held(refusal))) = cause.downcast_ref::<QueryErr>() {
            return Some(refusal);
        }
        if let Some(ServerSelectErr::Held(refusal)) = cause.downcast_ref::<ServerSelectErr>() {
            return Some(refusal);
        }
        if let Some(err) = cause.downcast_ref::<RoomLoginErr>() {
            return held_in_login(err);
        }
        if let Some(err) = cause.downcast_ref::<AgentProcessCompileErr>() {
            return held_in_compile(err);
        }
        if let Some(AgentProcessStageErr::Compile(err)) =
            cause.downcast_ref::<AgentProcessStageErr>()
        {
            return held_in_compile(err);
        }
        if let Some(err) = cause.downcast_ref::<LaunchPlanErr>() {
            return match err {
                LaunchPlanErr::Process(AgentProcessStageErr::Compile(compile)) => {
                    held_in_compile(compile)
                }
                LaunchPlanErr::Login(login) => held_in_login(login),
                _ => None,
            };
        }
        if let Some(ResolveLaunchError::Effective(err)) = cause.downcast_ref::<ResolveLaunchError>()
        {
            return held_in_effective(err);
        }
        if let Some(err) = cause.downcast_ref::<StoreErr>() {
            return held_in_store(err);
        }
        if let Some(HibernateErr::Store(store)) = cause.downcast_ref::<HibernateErr>() {
            return held_in_store(store);
        }
        if let Some(ProduceErr::Store(store)) = cause.downcast_ref::<ProduceErr>() {
            return held_in_store(store);
        }
        if let Some(err) = cause.downcast_ref::<SendErr>() {
            return held_in_send(err);
        }
        if let Some(err) = cause.downcast_ref::<DeliverErr>() {
            return held_in_deliver(err);
        }
        if let Some(err) = cause.downcast_ref::<CompactErr>() {
            return match err {
                CompactErr::Store(store) => held_in_store(store),
                CompactErr::Deliver(deliver) => held_in_deliver(deliver),
                _ => None,
            };
        }
        if let Some(err) = cause.downcast_ref::<DispatchErr>() {
            return held_in_dispatch(err);
        }
        if let Some(err) = cause.downcast_ref::<FlipErr>() {
            return held_in_flip(err);
        }
        if let Some(err) = cause.downcast_ref::<CohortFlipErr>() {
            return match err {
                CohortFlipErr::Config(effective) => held_in_effective(effective),
                CohortFlipErr::Flip(flip) => held_in_flip(flip),
                _ => None,
            };
        }
        if let Some(err) = cause.downcast_ref::<SwapErr>() {
            return held_in_swap(err);
        }
        if let Some(err) = cause.downcast_ref::<MoltErr>() {
            return match err {
                MoltErr::Swap(swap) => held_in_swap(swap),
                MoltErr::Other(inner) => find_held_refusal(inner),
                _ => None,
            };
        }
        None
    })
}

pub(crate) fn write_legacy_trust_notice(
    w: &mut impl Write,
    error: &anyhow::Error,
) -> std::io::Result<()> {
    if let Some(root) =
        find_held_refusal(error).and_then(rimz::trust::HeldItemRefusal::project_root)
        && matches!(rimz::trust::consume_legacy_notice(root), Ok(true))
    {
        writeln!(
            w,
            "{} {}",
            paint(palette::warn().bold(), "note:"),
            rimz::trust::LEGACY_TRUST_NOTICE
        )?;
    }
    Ok(())
}

/// A command failure whose reason the user already read, so `report` prints
/// nothing and the exit code is the only trace.
#[derive(Debug, thiserror::Error)]
#[error("declined")]
pub(crate) struct AlreadyReported;

/// A start precondition: the problem under `head`, then each fix with its
/// copyable command on its own line. A privacy or security fix says RimZ will
/// not change it.
pub(crate) fn write_blocker(
    w: &mut impl Write,
    blocker: &rimz::blocker::Blocker,
    head: &str,
) -> std::io::Result<()> {
    let mut lines = blocker.problem.lines();
    writeln!(w, "{head} {}", lines.next().unwrap_or_default())?;
    for line in lines {
        write_continuation(w, line)?;
    }
    for fix in &blocker.fixes {
        writeln!(w, "  - {}{}", fix.summary, fix.surface)?;
        if let Some(command) = &fix.command {
            writeln!(w, "      {command}")?;
        }
    }
    Ok(())
}

/// Indent one continuation line of an error under its `error:` head; a blank
/// line stays empty rather than ending in the indent's trailing spaces.
fn write_continuation(w: &mut impl Write, line: &str) -> std::io::Result<()> {
    if line.is_empty() {
        writeln!(w)
    } else {
        writeln!(w, "  {line}")
    }
}

const AMBIGUITY_ROW_CAP: usize = 8;

#[derive(Debug, thiserror::Error)]
#[error("`{target}` matches {count} {pool} agents; pick one:", count = .rows.len())]
pub(crate) struct AmbiguousAgents {
    target: String,
    pool: &'static str,
    rows: Vec<AmbiguityRow>,
    all_matches: Option<AllMatches>,
}

#[derive(Debug)]
enum AllMatches {
    Verb(&'static str),
    Message,
}

#[derive(Debug)]
struct AmbiguityRow {
    address: String,
    status: Option<rimz::agents::AgentStatus>,
    phase: rimz::agents::TurnPhase,
    activity: Option<Timestamp>,
    description: Option<String>,
}

impl AmbiguityRow {
    fn new(
        address: String,
        agent: Option<&rimz::agents::AgentState>,
        snapshot: &rimz::store::snapshot::SidebarSnapshot,
    ) -> Self {
        let card = agent.and_then(|agent| {
            snapshot
                .rows()
                .find(|row| row.is_agent() && row.id == agent.agent_id.as_str())
                .and_then(rimz::store::snapshot::SidebarRow::as_agent)
        });
        Self {
            address,
            status: agent.map(|agent| {
                card.map_or_else(|| agent.effective_status(snapshot.now), |card| card.status)
            }),
            phase: card.map_or(rimz::agents::TurnPhase::Idle, |card| card.phase),
            activity: agent.map(rimz::agents::AgentState::effective_last_activity),
            description: agent.and_then(|agent| agent_activity_line(agent, card)),
        }
    }
}

impl AmbiguousAgents {
    pub(crate) fn new(
        target: &str,
        matches: &[&rimz::agents::AgentState],
        snapshot: &rimz::store::snapshot::SidebarSnapshot,
        reader: &rimz::address::AddressContext,
        recorded: bool,
    ) -> Self {
        let rows = matches
            .iter()
            .map(|agent| {
                AmbiguityRow::new(
                    rimz::address::paste_address(agent, snapshot, reader),
                    Some(agent),
                    snapshot,
                )
            })
            .collect::<Vec<_>>();
        Self::from_rows(target, rows, recorded)
    }

    fn from_rows(target: &str, mut rows: Vec<AmbiguityRow>, recorded: bool) -> Self {
        rows.sort_by_key(|row| {
            (
                match row.status {
                    Some(rimz::agents::AgentStatus::Waiting) => 0,
                    Some(rimz::agents::AgentStatus::Running) => 1,
                    _ => 2,
                },
                std::cmp::Reverse(row.activity),
            )
        });
        Self {
            target: target.to_owned(),
            pool: if recorded { "recorded" } else { "live" },
            rows,
            all_matches: None,
        }
    }

    /// Close the refusal with the `rimz agents <verb> <target> --all` retry.
    pub(crate) fn offer_all(&mut self, verb: &'static str) {
        self.all_matches = Some(AllMatches::Verb(verb));
    }

    pub(crate) fn from_matches(
        target: &str,
        matches: &[rimz::message::dispatch::FanoutMatch],
        recorded: bool,
        snapshot: &rimz::store::snapshot::SidebarSnapshot,
    ) -> Self {
        let rows = matches
            .iter()
            .map(|matched| {
                AmbiguityRow::new(matched.address.clone(), matched.agent.as_ref(), snapshot)
            })
            .collect();
        let mut error = Self::from_rows(target, rows, recorded);
        error.all_matches = Some(AllMatches::Message);
        error
    }

    fn write(&self, w: &mut impl Write, argv: &[String]) -> std::io::Result<()> {
        writeln!(w, "{} {self}", paint(palette::alarm().bold(), "error:"))?;
        let now = Timestamp::now();
        let mut table = Table::new(["COMMAND", "STATUS", "AGE", "DESCRIPTION"])
            .without_headers()
            .indent(2);
        for row in self.rows.iter().take(AMBIGUITY_ROW_CAP) {
            let command = argv
                .iter()
                .position(|arg| arg == &self.target)
                .and_then(|index| {
                    let mut args = argv.to_vec();
                    args[index] = row.address.clone();
                    // A row that names its lane carries it into the channel flag,
                    // which would otherwise contradict the address.
                    if let Ok((_, Some(lane))) = rimz::address::parse_selector(&row.address) {
                        rewrite_channel_flags(&mut args, &lane)?;
                    }
                    shlex::try_join(args.iter().map(String::as_str)).ok()
                })
                .unwrap_or_else(|| row.address.clone());
            table.row([
                cell(command),
                cell(row.status.map_or("", rimz::agents::AgentStatus::as_str)).fg(row
                    .status
                    .map_or_else(palette::muted, |state| status::agent(state, row.phase))),
                cell(
                    row.activity
                        .map(|at| age_short(at, now))
                        .unwrap_or_default(),
                ),
                cell(row.description.as_deref().unwrap_or_default()),
            ]);
        }
        table.render(w)?;
        if self.rows.len() > AMBIGUITY_ROW_CAP {
            writeln!(
                w,
                "  … and {} more (rimz agents list --all)",
                self.rows.len() - AMBIGUITY_ROW_CAP
            )?;
        }
        let (verb, command) = match self.all_matches {
            Some(AllMatches::Verb(verb)) => (verb, retry_with_all(argv, |_| false)),
            // The text follows the target, so `--all` goes before it.
            Some(AllMatches::Message) => {
                ("message", retry_with_all(argv, |arg| arg == self.target))
            }
            None => return Ok(()),
        };
        if let Some(command) = command {
            writeln!(w, "  or {verb} every match: {command}")?;
        }
        Ok(())
    }
}

/// The invocation `argv` again under the name `rimz`, with `--all` inserted
/// before the first `--` or the first argument `before` picks, else appended.
pub(crate) fn retry_with_all(argv: &[String], before: impl Fn(&str) -> bool) -> Option<String> {
    let mut retry = argv.to_vec();
    if let Some(program) = retry.first_mut() {
        "rimz".clone_into(program);
    }
    let at = retry
        .iter()
        .skip(1)
        .position(|arg| arg == "--" || before(arg))
        .map_or(retry.len(), |index| index + 1);
    retry.insert(at, "--all".to_owned());
    shlex::try_join(retry.iter().map(String::as_str)).ok()
}

fn corrected_command(
    argv: &[String],
    target: &str,
    channel: &str,
    channel_flag: bool,
) -> Option<String> {
    let target_index = argv.iter().position(|arg| arg == target)?;
    let (selector, _) = rimz::address::parse_selector(target).ok()?;
    let mut argv = argv.to_vec();
    argv[target_index] = format!("@{selector}");
    if !channel_flag {
        argv[target_index].push_str(&format!("#{channel}"));
        return shlex::try_join(argv.iter().map(String::as_str)).ok();
    }
    rewrite_channel_flags(&mut argv, channel)?
        .then(|| shlex::try_join(argv.iter().map(String::as_str)).ok())
        .flatten()
}

/// Point every `--channel`/`--worktree`/`-w` value before any `--` at
/// `channel`, returning whether one was rewritten, or `None` when a flag lacks
/// its value.
fn rewrite_channel_flags(argv: &mut [String], channel: &str) -> Option<bool> {
    let mut rewritten = false;
    let mut index = 1;
    while index < argv.len() {
        let arg = &argv[index];
        if arg == "--" {
            break;
        }
        if matches!(arg.as_str(), "--channel" | "--worktree" | "-w") {
            index += 1;
            *argv.get_mut(index)? = channel.to_owned();
            rewritten = true;
        } else if let Some(prefix) = ["--channel=", "--worktree=", "-w"]
            .into_iter()
            .find(|prefix| arg.starts_with(prefix))
        {
            argv[index] = format!("{prefix}{channel}");
            rewritten = true;
        }
        index += 1;
    }
    Some(rewritten)
}

/// An error's messages outermost first, each trimmed, without any source the
/// message kept before it already contains.
fn distinct_messages(error: &anyhow::Error) -> Vec<String> {
    harness_refusal::rewrite_messages(error, harness_refusal::CLI_SURFACE)
}

fn rewrite_harness_refusal(
    error: anyhow::Error,
    surface: rimz::config::HarnessRefusalSurface,
) -> anyhow::Error {
    if harness_refusal::find_refusal(&error).is_none() {
        return error;
    }
    anyhow::anyhow!(harness_refusal::rewrite_messages(&error, surface).join(": "))
}

/// Rewrite any [`rimz::config::HarnessRefusal`] in `error` into CLI flag terms without `--tier`,
/// for commands (such as `rimz agents molt`) that accept `--harness` and `--model` but no
/// `--tier`. Any other error passes through unchanged.
pub(crate) fn rewrite_harness_refusal_without_tier(error: anyhow::Error) -> anyhow::Error {
    rewrite_harness_refusal(error, harness_refusal::CLI_NO_TIER_SURFACE)
}

/// Rewrite any [`rimz::config::HarnessRefusal`] in `error` into fanout task JSON field terms
/// (`harness`, `model`, `tier`) so `rimz subagents fanout` never advises CLI `--` flags it does
/// not accept. Any other error passes through unchanged.
pub(crate) fn rewrite_harness_refusal_for_fanout(error: anyhow::Error) -> anyhow::Error {
    rewrite_harness_refusal(error, harness_refusal::FANOUT_TASK_SURFACE)
}

pub(in crate::cli) fn render_harness_refusal(refusal: &rimz::config::HarnessRefusal) -> String {
    refusal.render(harness_refusal::CLI_SURFACE)
}

/// The error chain as plain text for a durable record: what `report` prints,
/// joined by `: ` in place of its prefix, indentation, and color.
pub(crate) fn error_line(error: &anyhow::Error) -> String {
    distinct_messages(error).join(": ")
}

/// Finish a stdout emission, treating a consumer that stopped reading as a
/// clean end rather than a fault. Any other write error propagates.
///
/// A broken pipe calls `std::process::exit(0)` on the spot, so call this
/// after every side effect the command owes, never inside a loop that still
/// has work to do.
pub(crate) fn finish(write: std::io::Result<()>) -> anyhow::Result<()> {
    match write {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => std::process::exit(0),
        Err(err) => Err(err.into()),
    }
}

/// `--filter help`: the selector's field table, the grammar in brief, then the
/// listing's own `defaults` line.
pub(crate) fn filter_help(w: &mut impl Write, defaults: &str) -> std::io::Result<()> {
    use rimz::address::selector::Field;
    let mut table = Table::new(["FIELD", "TYPE", "VALUES"]);
    for field in Field::ALL {
        let values = field.values();
        let values = if values.is_empty() {
            field.kind().hint().to_owned()
        } else {
            values.join(", ")
        };
        table.row([cell(field.name()), cell(field.kind().label()), cell(values)]);
    }
    table.render(w)?;
    writeln!(w)?;
    for line in [
        "term: <field><op><value>[,<value>...]; ops: = != and, on age, ctx, tokens, cost, > >= < <=",
        "every term and every --filter must match; under = any value matches, under != none may",
        "none matches a missing value and * any present one; quote a value holding spaces or commas",
        defaults,
    ] {
        writeln!(w, "{line}")?;
    }
    Ok(())
}

/// Emit one compact JSON document followed by one newline.
pub(crate) fn json<T: serde::Serialize + ?Sized>(value: &T) -> anyhow::Result<()> {
    write_json(&mut std::io::stdout().lock(), value, false)
}

/// Emit one pretty-printed JSON document followed by one newline.
pub(crate) fn json_pretty<T: serde::Serialize + ?Sized>(value: &T) -> anyhow::Result<()> {
    write_json(&mut std::io::stdout().lock(), value, true)
}

fn write_json<W: Write, T: serde::Serialize + ?Sized>(
    writer: &mut W,
    value: &T,
    pretty: bool,
) -> anyhow::Result<()> {
    let serialized = if pretty {
        serde_json::to_writer_pretty(&mut *writer, value)
    } else {
        serde_json::to_writer(&mut *writer, value)
    };
    match serialized {
        Ok(()) => {}
        Err(error) if error.io_error_kind() == Some(std::io::ErrorKind::BrokenPipe) => {
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    }
    match writer.write_all(b"\n") {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Wrap `text` in `style`'s ANSI for inline use inside a larger line — the
/// `anstream` stream strips it when color is off. Cells in [`Table`]/[`KeyVals`]
/// carry their own style; reach for this only when one styled span sits within
/// an otherwise plain `writeln!`.
pub(crate) fn paint(style: anstyle::Style, text: &str) -> String {
    format!("{}{text}{}", style.render(), style.render_reset())
}

/// A shape-readable verdict glyph paired with its typed state tone.
pub(crate) fn verdict(role: status::StateRole) -> (&'static str, anstyle::Style) {
    let glyph = match role {
        status::StateRole::Success => "✓",
        status::StateRole::Working => "▸",
        status::StateRole::Waiting => "!",
        status::StateRole::Paused => "⏸",
        status::StateRole::Failed | status::StateRole::Unavailable => "✗",
        status::StateRole::Neutral => "·",
        status::StateRole::Unknown => "?",
    };
    (glyph, status::role(role))
}

/// Workflow and loop run-state glyph paired with its typed state tone (`○` for Waiting).
pub(crate) fn run_mark(role: status::StateRole) -> (&'static str, anstyle::Style) {
    let glyph = match role {
        status::StateRole::Waiting => "○",
        other => verdict(other).0,
    };
    (glyph, status::role(role))
}

/// Frame captured pane text in quiet terminal chrome, with `title` embedded in
/// the top border. ANSI inside the capture remains intact and does not affect
/// the frame or its padding.
pub(crate) fn pane_frame(w: &mut impl Write, title: &str, text: &str) -> std::io::Result<()> {
    let title_width = title.width();
    let inner_width = text
        .split_terminator('\n')
        .map(|line| anstream::adapter::strip_str(line).to_string().width())
        .max()
        // The leading dash and spaces around the title need one more column
        // than the content itself for every edge to stay aligned.
        .unwrap_or(0)
        .max(title_width + 1);
    let top_fill = inner_width - title_width - 1;
    let border_fill = inner_width + 2;

    write!(w, "{}", paint(palette::faint(), "╭─ "))?;
    write!(w, "{}", paint(palette::muted(), title))?;
    writeln!(
        w,
        "{}",
        paint(palette::faint(), &format!(" {}╮", "─".repeat(top_fill)))
    )?;

    for line in text.split_terminator('\n') {
        let line_width = anstream::adapter::strip_str(line).to_string().width();
        write!(w, "{}", paint(palette::faint(), "│ "))?;
        write!(w, "{line}{}", anstyle::Reset.render())?;
        write!(w, "{:width$}", "", width = inner_width - line_width)?;
        writeln!(w, "{}", paint(palette::faint(), " │"))?;
    }

    writeln!(
        w,
        "{}",
        paint(palette::faint(), &format!("╰{}╯", "─".repeat(border_fill)))
    )
}

/// Render an absolute path relative to `$HOME` as `~`/`~/rest`, so cwd columns
/// read at a glance. Leaves any path outside `$HOME` (or when `$HOME` is unset)
/// untouched.
pub(crate) fn home_relative(path: &str) -> String {
    rimz::theme::fmt::home_relative(path)
}

/// Render a path a command holds as a [`Path`]: `..` folded away, then the home
/// directory abbreviated. The worktree directory template is `../{repo}-worktrees`
/// by default, so a configured tree reaches its printer unfolded: the two
/// surfaces that print one from the template, the create report and the agent
/// exit hint, come through here to agree with `rimz worktree list`. The sweep
/// and cleanup rows print git-resolved paths and do not.
pub(crate) fn home_relative_path(path: &std::path::Path) -> String {
    let home = std::env::var_os("HOME");
    home_relative_path_to(home.as_ref().and_then(|home| home.to_str()), path)
}

/// [`home_relative_path`] against a home the caller supplies.
pub(crate) fn home_relative_path_to(home: Option<&str>, path: &std::path::Path) -> String {
    rimz::theme::fmt::home_relative_path_to(home, path)
}

pub(crate) fn agent_activity_line(
    agent: &rimz::agents::AgentState,
    card: Option<&rimz::store::snapshot::AgentCard>,
) -> Option<String> {
    use rimz::store::snapshot::CardDescription;
    let Some(card) = card else {
        return agent.activity_line();
    };
    match card.description(jiff::Timestamp::now()) {
        CardDescription::Error(text)
        | CardDescription::Retrying(text)
        | CardDescription::Wait(text)
        | CardDescription::Activity(text)
        | CardDescription::PredecessorEnded(text) => Some(text),
        CardDescription::None => None,
    }
}

/// Collapse a diagnostic into one terminal-friendly line.
pub(crate) fn one_line(message: &str) -> String {
    rimz::theme::fmt::one_line(message)
}

/// Render an error's actionable source without repeating its outer context.
pub(crate) fn one_line_error(error: &(dyn std::error::Error + 'static)) -> String {
    one_line(
        &error
            .source()
            .map(ToString::to_string)
            .unwrap_or_else(|| error.to_string()),
    )
}

pub(crate) use rimz::theme::fmt::fmt_bytes;

/// Format large counts compactly for token-oriented CLI surfaces.
pub(crate) fn compact_count(value: u64) -> String {
    rimz::theme::fmt::compact_count(value)
}

pub(crate) fn rel_age(ts: Timestamp, now: Timestamp) -> String {
    rimz::theme::fmt::rel_age(ts, now)
}

/// The state word `lsp list`, `lsp status`, and `doctor` print for a registry state.
pub(crate) fn lsp_state_label(state: &rimz::lsp::registry::State) -> String {
    use rimz::lsp::registry::State;
    match state {
        State::Starting => "starting".into(),
        State::Indexing => "indexing".into(),
        State::Ready => "ready".into(),
        State::Dormant { reason, .. } => reason.map_or_else(
            || "not started".into(),
            |reason| format!("dormant: {reason}"),
        ),
        State::Stopped { reason, .. } => format!("stopped: {reason}"),
    }
}

pub(crate) fn age_label(secs: u64) -> String {
    rimz::theme::fmt::age_label(secs)
}

pub(super) fn range_label(min: String, max: String) -> String {
    if min == max {
        min
    } else {
        format!("{min}–{max}")
    }
}

pub(crate) use rimz::theme::fmt::format_compact_duration;

pub(crate) fn age_short(ts: Timestamp, now: Timestamp) -> String {
    rimz::theme::fmt::age_short(ts, now)
}

pub(crate) fn minutes_until(at: Option<Timestamp>, now: Timestamp) -> Option<String> {
    let secs = at?.duration_since(now).as_secs_f64();
    (secs > 0.0).then(|| format!("{}m", (secs / 60.0).ceil()))
}

/// A burst inside one second has no span worth naming; reporting it as
/// "over 0s" reads as a broken clock rather than a tight cluster.
pub(super) fn folded_span(earliest: Timestamp, latest: Timestamp) -> Option<String> {
    let seconds = u64::try_from(latest.duration_since(earliest).as_secs()).ok()?;
    (seconds > 0).then(|| format!("over {}", age_label(seconds)))
}

pub(crate) struct NeedsYouRow {
    pub handle: String,
    pub kind: Option<String>,
    pub status: Option<rimz::agents::AgentStatus>,
    pub since: Timestamp,
    pub reason: Option<String>,
}

pub(crate) fn needs_you(
    w: &mut impl Write,
    rows: &[NeedsYouRow],
    now: Timestamp,
) -> std::io::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    writeln!(w, "\n{}", paint(palette::header(), "needs you"))?;
    let mut rows = rows.iter().collect::<Vec<_>>();
    rows.sort_by_key(|row| row.since);
    let mut table = Table::new(["", "", "", ""])
        .without_headers()
        .indent(2)
        .right(&[2]);
    for row in rows {
        table.row([
            cell(&row.handle).fg(row
                .kind
                .as_deref()
                .map_or_else(palette::accent, palette::identity)),
            cell(
                row.status
                    .map_or("not live", rimz::agents::AgentStatus::as_str),
            )
            .fg(row.status.map_or_else(palette::warn, |state| {
                status::agent(state, rimz::agents::TurnPhase::Idle)
            })),
            cell(age_short(row.since, now)).fg(palette::muted()),
            cell(one_line(row.reason.as_deref().unwrap_or("-"))).fg(palette::muted()),
        ]);
    }
    table.render(w)?;
    writeln!(w)
}

/// What is left of a window, in the tone the sidebar's budget bar has there.
pub(crate) fn percent_left_cell(left: u8) -> Cell {
    cell(format!("{left}%")).fg(palette::budget(left))
}

/// Name every deciding layer present among the displayed kinds.
pub(crate) fn account_marker_legend(
    displayed: &std::collections::BTreeSet<&str>,
    deciding: &std::collections::BTreeMap<rimz::ids::AgentKind, rimz::room::Deciding>,
    machine_marker: bool,
) -> Option<String> {
    use rimz::room::Deciding;
    let layers: Vec<_> = [Deciding::Room, Deciding::Project, Deciding::Machine]
        .into_iter()
        .filter_map(|layer| {
            let kinds: std::collections::BTreeSet<_> = deciding
                .iter()
                .filter(|(kind, source)| **source == layer && displayed.contains(kind.as_str()))
                .map(|(kind, _)| kind.as_str())
                .collect();
            (!kinds.is_empty()).then_some((layer, kinds))
        })
        .collect();
    let active = match layers.as_slice() {
        [] => None,
        [(layer, _)] => {
            let words = match layer {
                Deciding::Room => "this room",
                Deciding::Project => "this project",
                Deciding::Machine => "machine default",
            };
            Some(format!(
                "{} next launch from here ({words})",
                paint(palette::accent(), "●")
            ))
        }
        _ => {
            let groups = layers
                .iter()
                .map(|(layer, kinds)| {
                    let words = match layer {
                        Deciding::Room => "pinned by this room",
                        Deciding::Project => "pinned by this project",
                        Deciding::Machine => "by machine default",
                    };
                    format!(
                        "{} {words}",
                        kinds.iter().copied().collect::<Vec<_>>().join(", ")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            Some(format!(
                "{} next launch from here: {groups}",
                paint(palette::accent(), "●")
            ))
        }
    };
    let new_rooms = machine_marker.then(|| format!("{} new rooms", paint(palette::muted(), "○")));
    let halves: Vec<_> = active.into_iter().chain(new_rooms).collect();
    (!halves.is_empty()).then(|| halves.join("   "))
}

fn pace_text(ratio: f64) -> String {
    let rounded = (ratio * 10.0).round() / 10.0;
    if rounded >= 10.0 {
        return ">10x".to_owned();
    }
    format!("{rounded:.1}x")
}

fn window_pace(
    window: &rimz::agents::RateLimitWindow,
    now: Timestamp,
) -> Option<(String, anstyle::Style)> {
    if window.lifted || window.not_started(now) || window.is_spent() {
        return None;
    }
    let reading = window.pace(now)?;
    Some(if reading.past_floor() {
        (pace_text(reading.ratio), palette::pace(reading))
    } else {
        ("–".to_owned(), palette::faint())
    })
}

/// The detail view's trailing pace span, absent when the window has no displayable pace.
pub(crate) fn window_pace_cell(
    window: &rimz::agents::RateLimitWindow,
    now: Timestamp,
) -> Option<Cell> {
    let (text, style) = window_pace(window, now)?;
    Some(cell(" · pace").suffix(text, style))
}

/// Paid usage beyond the subscription as one table cell: what is left, else
/// what was used, `∞` for unlimited credit, `off`, or a faint `–` without a figure. `paying` marks
/// an account whose spend ladder is drawing on it now.
pub(crate) fn extra_credits_cell(extra: Option<&rimz::agents::ExtraCredits>, paying: bool) -> Cell {
    use rimz::agents::ExtraCredits;
    let money = |usd: f64| cell(rimz::theme::fmt::dollars2(usd)).fg(palette::money());
    let value = match extra {
        Some(ExtraCredits::Unlimited) => cell("∞"),
        Some(ExtraCredits::Disabled) => cell("off"),
        Some(ExtraCredits::Known {
            remaining_usd: Some(remaining),
            ..
        }) => money(*remaining),
        Some(ExtraCredits::Known {
            used_usd: Some(used),
            ..
        }) => money(*used).suffix("used", palette::body()),
        Some(ExtraCredits::Known { .. }) | None => cell("–").fg(palette::faint()),
    };
    if paying {
        value.suffix("· paying", palette::body())
    } else {
        value
    }
}

/// Align each window's percentage and countdown within one table column.
pub(crate) fn window_cells<'a>(
    windows: impl Iterator<Item = Option<&'a rimz::agents::RateLimitWindow>>,
    now: Timestamp,
) -> Vec<Option<Cell>> {
    let windows: Vec<_> = windows.collect();
    let parts: Vec<_> = windows
        .iter()
        .map(|window| {
            let window = (*window)?;
            if window.lifted {
                return None;
            }
            let left = window.remaining_percentage(now)?;
            let countdown = if window.not_started(now) {
                Some("ready".to_owned())
            } else {
                window
                    .resets_at
                    .map(|deadline| rimz::theme::fmt::reset_countdown(deadline, now))
            };
            Some((left, countdown))
        })
        .collect();
    let percent_width = parts
        .iter()
        .flatten()
        .map(|(left, _)| format!("{left}%").len())
        .max()
        .unwrap_or(0);
    let countdown_width = parts
        .iter()
        .flatten()
        .filter_map(|(_, countdown)| countdown.as_ref())
        .map(String::len)
        .max()
        .unwrap_or(0);
    windows
        .into_iter()
        .zip(parts)
        .map(|(window, parts)| {
            let window = window?;
            if window.lifted {
                return Some(cell("no limit"));
            }
            let (left, countdown) = parts?;
            let mut percent =
                cell(format!("{:>percent_width$}", format!("{left}%"))).fg(palette::budget(left));
            let pace = window_pace(window, now);
            if let Some(countdown) = countdown {
                percent =
                    percent.suffix(format!("· {countdown:>countdown_width$}"), palette::body());
            } else if pace.is_some() {
                percent = percent.suffix(format!("· {:countdown_width$}", ""), palette::body());
            }
            if let Some((text, style)) = pace {
                percent = percent.suffix("·", palette::body()).suffix(text, style);
            }
            Some(percent)
        })
        .collect()
}

pub(crate) fn terminal_columns(fallback: usize) -> usize {
    let probed =
        terminal_size::terminal_size().map(|(terminal_size::Width(width), _)| usize::from(width));
    let columns = std::env::var_os("COLUMNS");
    terminal_columns_from(probed, columns.as_deref(), fallback)
}

pub(crate) fn columns_env() -> Option<usize> {
    parse_columns_env(std::env::var_os("COLUMNS").as_deref())
}

fn parse_columns_env(columns_env: Option<&std::ffi::OsStr>) -> Option<usize> {
    columns_env
        .and_then(|value| value.to_str())
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&width| width > 0)
}

fn terminal_columns_from(
    probed: Option<usize>,
    columns_env: Option<&std::ffi::OsStr>,
    fallback: usize,
) -> usize {
    probed
        .filter(|&width| width > 0)
        .or_else(|| parse_columns_env(columns_env))
        .unwrap_or(fallback)
}

pub(crate) fn terminal_rows(fallback: usize) -> usize {
    terminal_size::terminal_size()
        .map(|(_, terminal_size::Height(height))| usize::from(height))
        .unwrap_or(fallback)
}

pub(crate) fn rel_until(ts: Timestamp, now: Timestamp) -> String {
    rimz::theme::fmt::rel_until(ts, now)
}

pub(crate) fn until_label(ts: Timestamp, now: Timestamp) -> String {
    let until = ts.duration_since(now);
    if until.is_negative() || until.is_zero() {
        return "due".to_owned();
    }
    age_label(until.as_secs().max(0) as u64)
}

/// One column's horizontal alignment within an auto-fit [`Table`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Right,
}

/// A single table or key/value cell: plain text plus an optional palette style.
#[derive(Clone)]
pub(crate) struct Cell {
    text: String,
    style: Option<anstyle::Style>,
    suffixes: Vec<(String, anstyle::Style)>,
}

/// Start a plain (unstyled) cell from any text.
pub(crate) fn cell(text: impl Into<String>) -> Cell {
    Cell {
        text: text.into(),
        style: None,
        suffixes: Vec::new(),
    }
}

impl Cell {
    /// Paint this cell with a palette style.
    pub(crate) fn fg(mut self, style: anstyle::Style) -> Self {
        self.style = Some(style);
        self
    }

    /// Append a separately styled label after this cell's primary text.
    pub(crate) fn suffix(mut self, text: impl Into<String>, style: anstyle::Style) -> Self {
        self.suffixes.push((text.into(), style));
        self
    }

    /// Render a placeholder dash faintly; a no-op for any other text. Lets
    /// optional columns recede their empty `-` without a branch at each call.
    pub(crate) fn dash(self) -> Self {
        if self.text == "-" {
            self.fg(palette::faint())
        } else {
            self
        }
    }

    fn width(&self) -> usize {
        self.text.width()
            + self
                .suffixes
                .iter()
                .map(|(text, _)| 1 + text.width())
                .sum::<usize>()
    }

    fn write_styled(&self, w: &mut impl Write) -> std::io::Result<()> {
        match self.style {
            Some(style) => write!(w, "{}{}{}", style.render(), self.text, style.render_reset()),
            None => write!(w, "{}", self.text),
        }?;
        for (text, style) in &self.suffixes {
            write!(w, " {}{}{}", style.render(), text, style.render_reset())?;
        }
        Ok(())
    }

    fn clipped(&self, width: usize) -> Self {
        if self.width() <= width {
            return self.clone();
        }
        let suffix_width: usize = self.suffixes.iter().map(|(text, _)| 1 + text.width()).sum();
        if width > suffix_width {
            return Cell {
                text: clip_to_width(&self.text, width - suffix_width),
                style: self.style,
                suffixes: self.suffixes.clone(),
            };
        }
        let mut flat = self.text.clone();
        for (text, _) in &self.suffixes {
            if !flat.is_empty() {
                flat.push(' ');
            }
            flat.push_str(text);
        }
        Cell {
            text: clip_to_width(&flat, width),
            style: self.style,
            suffixes: Vec::new(),
        }
    }

    fn write_padded(&self, w: &mut impl Write, width: usize, align: Align) -> std::io::Result<()> {
        let pad = width.saturating_sub(self.width());
        match align {
            Align::Left => {
                self.write_styled(w)?;
                write!(w, "{:pad$}", "", pad = pad)
            }
            Align::Right => {
                write!(w, "{:pad$}", "", pad = pad)?;
                self.write_styled(w)
            }
        }
    }
}

/// One body entry: a dense row, an atomic card with optional detail, or a
/// section label heading a group of following rows.
enum Body {
    Row(Vec<Cell>),
    Card {
        cells: Vec<Cell>,
        detail: Option<Cell>,
    },
    Section(Vec<Cell>),
}

impl Body {
    fn row_cells(&self) -> Option<&[Cell]> {
        match self {
            Self::Row(cells) | Self::Card { cells, .. } => Some(cells),
            Self::Section(_) => None,
        }
    }

    fn is_card(&self) -> bool {
        matches!(self, Self::Card { .. })
    }
}

const CARD_DETAIL_MAX_LINES: usize = 3;

/// A borderless table whose columns auto-fit their widest cell. Headers render
/// in the [`palette::header()`] tone; every body cell keeps its own style. Cells
/// are joined with a two-space gap, and a left-aligned trailing column is never
/// padded, while a right-aligned one ([`Table::right`]) is. Each width counts the
/// header; a section prints a blank line before its label, consecutive cards are
/// separated by a blank line, and card detail indents two past the table.
/// [`Table::section`] groups rows under a spanning label while every row shares
/// one width computation, so groups stay column-aligned.
pub(crate) struct Table {
    headers: Vec<String>,
    show_headers: bool,
    align: Vec<Align>,
    rows: Vec<Body>,
    indent: usize,
    /// Section labels' indent, and whether a blank line comes before each.
    section_indent: usize,
    section_gap: bool,
    max_width: Option<usize>,
}

impl Table {
    pub(crate) fn new<I, S>(headers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let headers: Vec<String> = headers.into_iter().map(Into::into).collect();
        let align = vec![Align::Left; headers.len()];
        Table {
            headers,
            show_headers: true,
            align,
            rows: Vec::new(),
            indent: 0,
            section_indent: 0,
            section_gap: true,
            max_width: None,
        }
    }

    /// Hide headers and omit missing trailing cells, without trailing padding.
    pub(crate) fn without_headers(mut self) -> Self {
        self.show_headers = false;
        self
    }

    /// Mark these column indexes right-aligned, for numeric columns.
    pub(crate) fn right(mut self, cols: &[usize]) -> Self {
        for &col in cols {
            if let Some(slot) = self.align.get_mut(col) {
                *slot = Align::Right;
            }
        }
        self
    }

    /// Indent the header row and body rows by `n` spaces.
    pub(crate) fn indent(mut self, n: usize) -> Self {
        self.indent = n;
        self
    }

    /// Indent section labels by `n` spaces, after a blank line only when `gap`.
    pub(crate) fn sections(mut self, n: usize, gap: bool) -> Self {
        self.section_indent = n;
        self.section_gap = gap;
        self
    }

    pub(crate) fn row<I: IntoIterator<Item = Cell>>(&mut self, cells: I) {
        self.rows.push(Body::Row(cells.into_iter().collect()));
    }

    /// Add one card row and its optional full-width detail. Detail text must be
    /// pre-collapsed to one line; [`Self::max_width`] wraps it when configured.
    pub(crate) fn card<I: IntoIterator<Item = Cell>>(&mut self, cells: I, detail: Option<Cell>) {
        self.rows.push(Body::Card {
            cells: cells.into_iter().collect(),
            detail,
        });
    }

    pub(crate) fn max_width(mut self, max_total_width: usize) -> Self {
        self.max_width = Some(max_total_width);
        self
    }

    /// Open a group: a blank line then `label` in the shared heading treatment,
    /// row pushed until the next section.
    pub(crate) fn section(&mut self, label: impl Into<String>) {
        self.section_cells(vec![cell(label).fg(palette::header())]);
    }

    /// Open a group with styled spans joined by one space.
    pub(crate) fn section_cells(&mut self, cells: Vec<Cell>) {
        self.rows.push(Body::Section(cells));
    }

    pub(crate) fn render(&self, w: &mut impl Write) -> std::io::Result<()> {
        let widths = self.column_widths();
        let header_cells: Vec<Cell> = self
            .headers
            .iter()
            .map(|h| cell(h.clone()).fg(palette::header()))
            .collect();
        if self.show_headers {
            self.write_row(w, &header_cells, &widths)?;
        }
        let mut previous_was_card = false;
        for body in &self.rows {
            self.write_body(w, body, &widths, previous_was_card)?;
            previous_was_card = body.is_card();
        }
        Ok(())
    }

    fn column_widths(&self) -> Vec<usize> {
        let cols = self.headers.len();
        let mut widths: Vec<usize> = self
            .headers
            .iter()
            .map(|h| if self.show_headers { h.width() } else { 0 })
            .collect();
        for row in self.rows.iter().filter_map(Body::row_cells) {
            for (col, cell) in row.iter().enumerate().take(cols) {
                widths[col] = widths[col].max(cell.width());
            }
        }
        if let Some(max_total_width) = self.max_width
            && cols > 0
        {
            fit_column_widths(&mut widths, self.indent, max_total_width);
        }
        widths
    }

    fn write_body(
        &self,
        w: &mut impl Write,
        body: &Body,
        widths: &[usize],
        previous_was_card: bool,
    ) -> std::io::Result<()> {
        match body {
            Body::Row(row) => self.write_row(w, row, widths),
            Body::Card { cells, detail } => {
                if previous_was_card {
                    writeln!(w)?;
                }
                self.write_row(w, cells, widths)?;
                if let Some(detail) = detail {
                    self.write_card_detail(w, detail)?;
                }
                Ok(())
            }
            Body::Section(cells) => self.write_section(w, cells),
        }
    }

    fn write_section(&self, w: &mut impl Write, cells: &[Cell]) -> std::io::Result<()> {
        if self.section_gap {
            writeln!(w)?;
        }
        write!(w, "{:width$}", "", width = self.section_indent)?;
        for (idx, cell) in cells.iter().enumerate() {
            if idx > 0 {
                write!(w, " ")?;
            }
            cell.write_styled(w)?;
        }
        writeln!(w)
    }

    fn write_card_detail(&self, w: &mut impl Write, cell: &Cell) -> std::io::Result<()> {
        let indent = self.indent + 2;
        let Some(max_width) = self.max_width else {
            write!(w, "{:indent$}", "", indent = indent)?;
            cell.write_styled(w)?;
            writeln!(w)?;
            return Ok(());
        };
        let budget = max_width.saturating_sub(indent);
        let mut lines = wrap_words(&cell.text, budget);
        let truncated = lines.len() > CARD_DETAIL_MAX_LINES;
        lines.truncate(CARD_DETAIL_MAX_LINES);
        if truncated
            && budget > 0
            && let Some(last) = lines.last_mut()
        {
            while last.width() > budget - 1 {
                last.pop();
            }
            last.push('…');
        }
        for line in lines {
            write!(w, "{:indent$}", "", indent = indent)?;
            Cell {
                text: line,
                style: cell.style,
                suffixes: Vec::new(),
            }
            .write_styled(w)?;
            writeln!(w)?;
        }
        Ok(())
    }

    fn write_row(
        &self,
        w: &mut impl Write,
        cells: &[Cell],
        widths: &[usize],
    ) -> std::io::Result<()> {
        let cols = cells
            .iter()
            .take(self.headers.len())
            .rposition(|cell| cell.width() > 0)
            .map_or(0, |last| last + 1);
        let blank = cell("");
        write!(w, "{:indent$}", "", indent = self.indent)?;
        for (col, (&width, &align)) in widths.iter().zip(&self.align).take(cols).enumerate() {
            if col > 0 {
                write!(w, "  ")?;
            }
            let c = cells.get(col).unwrap_or(&blank);
            let clipped;
            let c = if self.max_width.is_some() && c.width() > width {
                clipped = c.clipped(width);
                &clipped
            } else {
                c
            };
            // The last left-aligned column needs no padding, keeping line ends clean.
            if col + 1 == cols && align == Align::Left {
                c.write_styled(w)?;
            } else {
                c.write_padded(w, width, align)?;
            }
        }
        writeln!(w)
    }
}

fn fit_column_widths(widths: &mut [usize], indent: usize, max_total_width: usize) {
    let active_cols = widths
        .iter()
        .rposition(|&w| w > 0)
        .map_or(0, |last| last + 1);
    let active = &mut widths[..active_cols];
    if active.is_empty() {
        return;
    }
    let gaps = 2 * (active.len() - 1);
    let total: usize = active.iter().sum::<usize>() + gaps + indent;
    if total <= max_total_width {
        return;
    }
    let mut excess = total - max_total_width;
    for width in active.iter_mut().rev() {
        if excess == 0 {
            break;
        }
        let shrink = (*width).saturating_sub(1).min(excess);
        *width -= shrink;
        excess -= shrink;
    }
}

/// Greedily wrap pre-collapsed single-line text to `width` display columns.
/// Tokens wider than the budget are hard-split on character boundaries.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if !current.is_empty() && current.width() + 1 + word.width() <= width {
            current.push(' ');
            current.push_str(word);
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        if word.width() <= width {
            current.push_str(word);
            continue;
        }

        let mut used = 0;
        for ch in word.chars() {
            let char_width = ch.width().unwrap_or(0);
            if char_width > width {
                if !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                    used = 0;
                }
                lines.push(clip_to_width(&ch.to_string(), width));
                continue;
            }
            if !current.is_empty() && used + char_width > width {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(ch);
            used += char_width;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub(crate) fn clip_to_width(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    let body_width = max_width - 1;
    for ch in text.chars() {
        let width = ch.width().unwrap_or(0);
        if used + width > body_width {
            break;
        }
        out.push(ch);
        used += width;
    }
    out.push('…');
    out
}

/// A block of aligned `key: value` lines. Keys render in [`palette::muted()`]; the
/// value column aligns to the widest key, and each value keeps its own style.
/// Reports that nest pairs under a heading set an [`KeyVals::indent`]. The value
/// column starts at `indent + longest key + 2` (the colon and one space).
pub(crate) struct KeyVals {
    rows: Vec<(String, Vec<Vec<Cell>>)>,
    indent: usize,
}

impl KeyVals {
    pub(crate) fn new() -> Self {
        KeyVals {
            rows: Vec::new(),
            indent: 0,
        }
    }

    /// Indent every line by `n` spaces, nesting the block under a heading.
    pub(crate) fn indent(mut self, n: usize) -> Self {
        self.indent = n;
        self
    }

    pub(crate) fn push(&mut self, key: impl Into<String>, value: Cell) {
        self.push_spans(key, [value]);
    }

    /// Add one value line composed of independently styled adjacent spans.
    pub(crate) fn push_spans(
        &mut self,
        key: impl Into<String>,
        spans: impl IntoIterator<Item = Cell>,
    ) {
        self.rows
            .push((key.into(), vec![spans.into_iter().collect()]));
    }

    /// Add a value block whose follow-on lines align to the value column.
    pub(crate) fn push_lines(
        &mut self,
        key: impl Into<String>,
        lines: impl IntoIterator<Item = Vec<Cell>>,
    ) {
        self.rows.push((key.into(), lines.into_iter().collect()));
    }

    pub(crate) fn render(&self, w: &mut impl Write) -> std::io::Result<()> {
        // Align values one column past the widest `key:` label.
        let label_w = self
            .rows
            .iter()
            .map(|(key, _)| key.width() + 1)
            .max()
            .unwrap_or(0);
        for (key, lines) in &self.rows {
            let label = format!("{key}:");
            let pad = label_w.saturating_sub(label.width());
            for (line_index, spans) in lines.iter().enumerate() {
                write!(w, "{:indent$}", "", indent = self.indent)?;
                if line_index == 0 {
                    cell(label.clone()).fg(palette::muted()).write_styled(w)?;
                    write!(w, "{:pad$} ", "", pad = pad)?;
                } else {
                    write!(w, "{:value_indent$}", "", value_indent = label_w + 1)?;
                }
                for span in spans {
                    span.write_styled(w)?;
                }
                writeln!(w)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

/// The cell of the first row after `header`'s header line that contains `row_key`, read
/// from the column `header` starts at; fails when the row's cell does not start there.
#[cfg(test)]
pub(crate) fn cell_under(text: &str, header: &str, row_key: &str) -> String {
    let lines = text.lines().collect::<Vec<_>>();
    let head = lines
        .iter()
        .position(|line| line.split_whitespace().any(|word| word == header))
        .unwrap_or_else(|| panic!("no {header} header: {text}"));
    let head_chars = lines[head].chars().collect::<Vec<_>>();
    let header_chars = header.chars().collect::<Vec<_>>();
    let col = (0..head_chars.len())
        .find(|&at| {
            head_chars[at..].starts_with(&header_chars)
                && (at == 0 || head_chars[at - 1] == ' ')
                && head_chars
                    .get(at + header_chars.len())
                    .is_none_or(|c| *c == ' ')
        })
        .unwrap_or_else(|| panic!("no {header} column: {text}"));
    let row = lines[head + 1..]
        .iter()
        .find(|line| line.contains(row_key))
        .unwrap_or_else(|| panic!("no row with {row_key}: {text}"))
        .chars()
        .collect::<Vec<_>>();
    assert!(
        col == 0 || row.get(col - 1) == Some(&' '),
        "{row_key}'s {header} cell is not aligned under its header: {text}"
    );
    row.iter().skip(col).take_while(|c| **c != ' ').collect()
}
