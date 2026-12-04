//! `rimz answer` — drive a native prompt or dispatch a reply to raised attention.

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Args;
use serde::Deserialize;

use super::{Ctx, GlobalFlags, ask_commands, ask_pane_owner, resolve_open_ask};
use rimz::agents::{
    AnswerErr, AnswerRequest, AnswerStep, AskKind, OptionRef, QuestionAnswer, QuestionAnswerErr,
    QuestionAnswers,
};
use rimz::ids::AskId;
use rimz::mux::PaneWriter;
use rimz::transcript::{AskAnswer, AskQuestion, TranscriptEntry, TranscriptKind};
use rimz::utils::time::{DurationUnit, parse_duration_units};

const DEFAULT_ANSWER_WAIT: Duration = Duration::from_secs(30);
const CONFIRM_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Args)]
pub struct AnswerArgs {
    /// Current ask id or agent address.
    target: String,
    /// One selector per question. Commas select several options.
    selectors: Vec<String>,
    /// Free-text answer for a single question.
    #[arg(long)]
    text: Option<String>,
    /// Read structured answers from FILE, or stdin when FILE is omitted.
    #[arg(long, value_name = "FILE", num_args = 0..=1)]
    json: Option<Option<PathBuf>>,
    /// Confirmation timeout.
    #[arg(long, value_name = "DURATION", value_parser = parse_wait, conflicts_with = "no_wait")]
    wait: Option<Duration>,
    /// Return after sending without waiting for lifecycle confirmation.
    #[arg(long)]
    no_wait: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct JsonAnswer {
    #[serde(default)]
    pick: Vec<JsonPick>,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum JsonPick {
    Index(usize),
    Label(String),
}

pub fn run(args: AnswerArgs, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let store = &ctx.store;
    let snapshot = ctx.cached_snapshot()?;
    let peers = rimz::address::addressable_agents(&snapshot);
    let (agent, target_id) =
        resolve_current_agent(store, &snapshot, &args.target, &ctx.address_context())
            .unwrap_or_else(|error| {
                super::render::report(&error);
                std::process::exit(2);
            });
    let detail = rimz::agents::read_open_ask(store.paths(), agent, target_id.as_ref())
        .unwrap_or_else(|err| answer_exit(2, &err.to_string()))
        .unwrap_or_else(|| {
            answer_exit(
                2,
                &format!(
                    "{} is not asking anything",
                    rimz::address::named_handle(agent, &peers, true)
                ),
            )
        });
    let ask_id = detail.open.id.clone();
    let shown = ask_id.shown();
    let kind = agent.kind.clone();
    let agent_id = agent.agent_id.clone();
    let (owner, child_name) = ask_pane_owner(agent, &snapshot.agents)
        .unwrap_or_else(|| answer_exit(2, &format!("ask `{shown}` has no live bound pane")));
    let handle = rimz::address::agent_handle(owner, &peers, true);
    let named = rimz::address::handle_with_name(&handle, owner.name.as_deref());
    let who = child_name
        .as_ref()
        .map(|name| format!("{name} (via {named})"))
        .unwrap_or_else(|| named.clone());
    let commands = ask_commands::AskCommands {
        detail: &detail,
        pane: &handle,
        target: if child_name.is_some() || detail.delivery == rimz::agents::AskDelivery::Raised {
            shown.clone()
        } else {
            handle.clone()
        },
    };
    if let Some(message) = commands.pane_refusal(&who) {
        answer_exit(3, &message);
    }
    if args.selectors.is_empty() && args.text.is_none() && args.json.is_none() {
        answer_exit(3, &commands.missing_answer(&who));
    }
    let replies =
        parse_replies(&args, &commands).unwrap_or_else(|message| answer_exit(3, &message));
    if detail.delivery == rimz::agents::AskDelivery::Raised {
        return answer_raised(&ctx, agent, &detail, &replies, &handle, globals);
    }
    let adapter = rimz::agents::definition_by_kind(kind.as_str())
        .unwrap_or_else(|err| answer_exit(3, &err.to_string()));
    let request = build_request(&detail, adapter, &replies, &commands)
        .unwrap_or_else(|message| answer_exit(3, &message));
    let steps = adapter
        .plan_answer(&request)
        .unwrap_or_else(|err| answer_exit(3, &format!("{err}; in the pane: {}", commands.focus())));

    let writer = owner_writer(&ctx, owner, &handle, &ask_id)?;

    // Re-read immediately before the first keystroke. This is the compare half
    // of the ask-id CAS; a prompt answered or superseded during validation gets
    // no input from this command.
    let current = store.snapshot_cached().context("rechecking current ask")?;
    let still_current = current.agents.iter().any(|agent| {
        agent.kind == kind
            && agent.agent_id == agent_id
            && agent.actionable_asks().any(|(ask, _)| ask.id == ask_id)
    });
    if !still_current {
        answer_exit(
            2,
            &format!("ask `{shown}` was answered or replaced before any key was sent"),
        );
    }

    let mut pacer = rimz::message::send::Pacer::from_env();
    for step in steps {
        pacer.tick();
        let result = match step {
            AnswerStep::Text(text) => writer.type_text(&text),
            AnswerStep::Key(key) => writer.press(key),
            AnswerStep::Paste(text) => writer.paste(&text),
        };
        if let Err(err) = result {
            answer_exit(2, &format!("sending answer to {handle}: {err}"));
        }
    }
    drop(writer);

    if args.no_wait {
        let mut out = super::render::out();
        writeln!(
            out,
            "sent answer to {who}: {}  {shown}",
            ask_commands::choice(&replies)
        )?;
        return Ok(());
    }

    let wait = args.wait.unwrap_or(DEFAULT_ANSWER_WAIT);
    if !wait_for_confirmation(store, &kind, &agent_id, &ask_id, wait)? {
        answer_exit(
            4,
            &format!(
                "typed the answer into {handle}'s pane, but it did not confirm within {wait:?}\n  do not resend. check: rimz asks show {}   or look: rimz pane capture {handle}",
                commands.target
            ),
        );
    }
    record_answer_if_missing(&ctx.workspace, store, agent, &ask_id, &replies)?;
    let mut out = super::render::out();
    writeln!(
        out,
        "answered {who}: {}  {shown}",
        ask_commands::choice(&replies)
    )?;
    Ok(())
}

/// The writer of the pane the lookup answers for the ask's owner, read again once it is
/// locked; a pane that cannot be woken fails as an error (exit 1), and any other answer exits
/// 2, nothing typed either way. The ask belongs to the owner's session,
/// so a pane that holds another session of its launch is refused too.
fn owner_writer(
    ctx: &Ctx,
    owner: &rimz::agents::AgentState,
    handle: &str,
    ask_id: &AskId,
) -> Result<PaneWriter> {
    use rimz::launcher::agent_pane::FindErr;
    let mut notices = Vec::new();
    let found = rimz::launcher::agent_pane::open_writer(
        &ctx.workspace,
        &ctx.store,
        ctx.mux(),
        &owner.kind,
        owner.launch_key(),
        &mut notices,
    );
    super::render::room::print_notices(notices)?;
    match found {
        Ok((pane, writer)) if pane.holder.0 == owner.kind && pane.holder.1 == owner.agent_id => {
            Ok(writer)
        }
        Ok((pane, _)) => answer_exit(
            2,
            &format!(
                "another session of {handle}, {}, holds its pane {}, not the session asking \
                 `{}`; no key was sent",
                pane.holder.1,
                pane.pane_id,
                ask_id.shown()
            ),
        ),
        Err(err @ FindErr::Wake { .. }) => Err(err.into()),
        Err(FindErr::Nowhere) => answer_exit(2, &format!("{handle} has no live bound pane")),
        Err(FindErr::Lock { source, .. }) => {
            answer_exit(2, &format!("sending answer to {handle}: {source}"))
        }
        Err(err) => answer_exit(2, &format!("{handle}: {err}; no key was sent")),
    }
}

fn answer_raised(
    ctx: &Ctx,
    agent: &rimz::agents::AgentState,
    detail: &rimz::agents::OpenAskDetail,
    replies: &[QuestionAnswer<'_>],
    handle: &str,
    globals: &GlobalFlags,
) -> Result<()> {
    use rimz::message::dispatch::{DispatchMode, DispatchOutcome, DispatchRequest};
    let caller = rimz::launcher::context::resolve_caller(&ctx.store)?;
    let sender = rimz::launcher::context::sender_for(caller.as_ref(), ctx.channel(), false);
    let actor = caller.as_ref().map(|_| sender.render());
    // A raised ask offers no options, so validation left only text.
    let text = replies
        .iter()
        .filter_map(|reply| reply.text().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n");
    let current = ctx.cached_snapshot()?;
    if !current.agents.iter().any(|row| {
        row.kind == agent.kind
            && row.agent_id == agent.agent_id
            && row
                .raised_ask
                .as_ref()
                .is_some_and(|ask| ask.ask_id == detail.open.id)
    }) {
        answer_exit(2, "the raised ask was answered or replaced before dispatch");
    }
    let result = rimz::message::dispatch::dispatch(
        &ctx.workspace,
        &ctx.store,
        DispatchRequest {
            about_run: None,
            selected: Vec::new(),
            reply_wanted: false,
            premises: rimz::store::message::Premise::NONE,
            target: handle.to_owned(),
            text,
            target_scope: None,
            current_channel: ctx.address_context(),
            caller,
            sender,
            automated: false,
            allow_fanout: false,
            mux: globals.mux,
            force: false,
            auto_compact: None,
            mode: DispatchMode::Boundary {
                gate: rimz::store::message::DeliveryGate::Done,
                not_before: None,
                after: vec![],
                when: vec![],
            },
            resuming_recipient: None,
        },
    )?;
    let message_id = match result
        .outcomes
        .first()
        .context("answer dispatch returned no outcome")?
    {
        DispatchOutcome::Sent { message_id, .. }
        | DispatchOutcome::Queued { message_id, .. }
        | DispatchOutcome::CompactionPending { message_id, .. }
        | DispatchOutcome::SkippedWaiting { message_id, .. } => message_id,
    };
    if rimz::store::raised::withdraw(
        ctx.store.paths(),
        &agent.kind,
        &agent.agent_id,
        Some(&detail.open.id),
    )?
    .is_some()
    {
        let mut params = serde_json::json!({"ask_id": detail.open.id, "cause": "answered"});
        if let Some(actor) = actor {
            params["actor"] = serde_json::json!(actor);
        }
        rimz::store::raised::audit(
            &ctx.store,
            &ctx.workspace.session_name,
            "ask.closed",
            &agent.kind,
            &agent.agent_id,
            params,
        )?;
    }
    writeln!(
        super::render::out(),
        "answered {handle}: {}  {}  message {}",
        ask_commands::choice(replies),
        detail.open.id.shown(),
        message_id.shown()
    )?;
    Ok(())
}

fn resolve_current_agent<'a>(
    store: &rimz::Store,
    snapshot: &'a rimz::store::snapshot::SidebarSnapshot,
    target: &str,
    channel: &rimz::address::AddressContext,
) -> Result<(&'a rimz::agents::AgentState, Option<AskId>)> {
    let (agent, ask_id) = resolve_open_ask(store, snapshot, target, channel)?
        .ok_or_else(|| anyhow::anyhow!(ask_commands::unknown_ask(target)))?;
    if agent.actionable_asks().next().is_none() {
        let peers = rimz::address::addressable_agents(snapshot);
        return Err(anyhow::anyhow!(
            "{} is not asking anything",
            rimz::address::named_handle(agent, &peers, true)
        ));
    }
    Ok((agent, ask_id))
}

fn build_request<'a>(
    detail: &'a rimz::agents::OpenAskDetail,
    adapter: &rimz::agents::AgentDefinition,
    replies: &'a [QuestionAnswer<'a>],
    commands: &ask_commands::AskCommands<'_>,
) -> std::result::Result<AnswerRequest<'a>, String> {
    let actions = adapter.answer_actions();
    // A permission or plan ask reaches here only on the shell route, which
    // read_open_ask grants only when its first question has options, so
    // menu_refusal is always Some; the fallback keeps the adapter's wording.
    let menu_err = || {
        commands.menu_refusal().unwrap_or_else(|| {
            let err = AnswerErr::Unsupported {
                kind: adapter.spec().kind,
                ask_kind: detail.open.kind,
            };
            format!("{err}; in the pane: {}", commands.focus())
        })
    };
    match detail.open.kind {
        AskKind::Permission => match replies {
            [reply] if reply.text().is_none() => match reply.picks() {
                [pick] => actions
                    .permission_decision(&pick.option().label)
                    .map(AnswerRequest::Permission)
                    .ok_or_else(menu_err),
                _ => Err(menu_err()),
            },
            _ => Err(menu_err()),
        },
        AskKind::PlanApproval => match replies {
            [reply] if reply.text().is_none() => match reply.picks() {
                [pick] => actions
                    .plan_decision(&pick.option().label)
                    .map(AnswerRequest::PlanApproval)
                    .ok_or_else(menu_err),
                _ => Err(menu_err()),
            },
            _ => Err(menu_err()),
        },
        AskKind::Question => QuestionAnswers::new(&detail.questions, replies)
            .map(AnswerRequest::Question)
            .map_err(|err| format!("{err}; in the pane: {}", commands.focus())),
    }
}

fn parse_replies<'a>(
    args: &AnswerArgs,
    commands: &ask_commands::AskCommands<'a>,
) -> std::result::Result<Vec<QuestionAnswer<'a>>, String> {
    let questions = &commands.detail.questions;
    let menu_refusal = commands.menu_refusal();
    if let Some(file) = args.json.as_ref() {
        if !args.selectors.is_empty() || args.text.is_some() {
            return Err("--json cannot be combined with positional selectors or --text".to_owned());
        }
        let raw = match file {
            Some(path) => fs::read_to_string(path)
                .map_err(|err| format!("reading `{}`: {err}", path.display()))?,
            None => {
                let mut raw = String::new();
                std::io::stdin()
                    .read_to_string(&mut raw)
                    .map_err(|err| format!("reading JSON answers from stdin: {err}"))?;
                raw
            }
        };
        let values: Vec<JsonAnswer> =
            serde_json::from_str(&raw).map_err(|err| format!("invalid answer JSON: {err}"))?;
        return normalize_json_answers(&values, questions, menu_refusal.as_deref());
    }

    if args.text.is_some() && questions.len() != 1 {
        return Err("--text is single-question-only; use --json for multiple questions".to_owned());
    }
    if args.text.is_some() && !args.selectors.is_empty() {
        return Err("mixing picks and text requires --json".to_owned());
    }
    if args.selectors.len() != questions.len()
        && !(questions.len() == 1 && args.selectors.is_empty() && args.text.is_some())
    {
        return Err(format!(
            "expected {} positional answer{}, got {}",
            questions.len(),
            if questions.len() == 1 { "" } else { "s" },
            args.selectors.len()
        ));
    }
    questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let picks = args
                .selectors
                .get(index)
                .map(|raw| {
                    raw.split(',')
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(|value| {
                            resolve_selector(value, question)
                                .map_err(|message| menu_refusal.clone().unwrap_or(message))
                        })
                        .collect::<std::result::Result<Vec<_>, _>>()
                })
                .transpose()?
                .unwrap_or_default();
            validate_reply(question, picks, args.text.clone(), menu_refusal.as_deref())
        })
        .collect()
}

fn normalize_json_answers<'a>(
    values: &[JsonAnswer],
    questions: &'a [AskQuestion],
    menu_refusal: Option<&str>,
) -> std::result::Result<Vec<QuestionAnswer<'a>>, String> {
    if values.len() != questions.len() {
        return Err(format!(
            "expected {} JSON answer objects, got {}",
            questions.len(),
            values.len()
        ));
    }
    values
        .iter()
        .zip(questions)
        .map(|(value, question)| {
            let picks = value
                .pick
                .iter()
                .map(|pick| {
                    match pick {
                        JsonPick::Index(index) => resolve_index(*index, question),
                        JsonPick::Label(label) => resolve_selector(label, question),
                    }
                    .map_err(|message| menu_refusal.map_or(message, str::to_owned))
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            validate_reply(question, picks, value.text.clone(), menu_refusal)
        })
        .collect()
}

fn validate_reply<'a>(
    question: &'a AskQuestion,
    picks: Vec<OptionRef<'a>>,
    text: Option<String>,
    menu_refusal: Option<&str>,
) -> std::result::Result<QuestionAnswer<'a>, String> {
    if text.is_some()
        && let Some(message) = menu_refusal
    {
        return Err(message.to_owned());
    }
    QuestionAnswer::new(question, picks, text).map_err(|err| match err {
        QuestionAnswerErr::EmptyAnswer => {
            format!(
                "answer is empty; valid options: {}",
                valid_options(question)
            )
        }
        QuestionAnswerErr::MultipleOnSingleSelect => format!(
            "question is single-select; valid options: {}",
            valid_options(question)
        ),
        other => other.to_string(),
    })
}

fn resolve_selector<'a>(
    selector: &str,
    question: &'a AskQuestion,
) -> std::result::Result<OptionRef<'a>, String> {
    if let Ok(index) = selector.parse::<usize>() {
        return resolve_index(index, question);
    }
    let matches = question
        .options
        .iter()
        .enumerate()
        .filter(|(_, option)| option.label.eq_ignore_ascii_case(selector))
        .filter_map(|(index, _)| OptionRef::from_question(question, index))
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [picked] => Ok(*picked),
        [] => Err(format!(
            "unknown option `{selector}`; valid options: {}",
            valid_options(question)
        )),
        _ => Err(format!("option label `{selector}` is ambiguous")),
    }
}

fn resolve_index<'a>(
    index: usize,
    question: &'a AskQuestion,
) -> std::result::Result<OptionRef<'a>, String> {
    index
        .checked_sub(1)
        .and_then(|zero_based| OptionRef::from_question(question, zero_based))
        .ok_or_else(|| {
            format!(
                "option {index} is out of range; valid options: {}",
                valid_options(question)
            )
        })
}

fn valid_options(question: &AskQuestion) -> String {
    question
        .options
        .iter()
        .enumerate()
        .map(|(index, option)| format!("{}={}", index + 1, option.label))
        .collect::<Vec<_>>()
        .join(", ")
}

fn wait_for_confirmation(
    store: &rimz::Store,
    kind: &rimz::ids::AgentKind,
    agent_id: &rimz::ids::AgentSessionId,
    ask_id: &AskId,
    timeout: Duration,
) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let snapshot = store
            .snapshot_cached()
            .context("checking answer confirmation")?;
        let still_open = snapshot.agents.iter().any(|agent| {
            &agent.kind == kind
                && &agent.agent_id == agent_id
                && agent.actionable_asks().any(|(ask, _)| &ask.id == ask_id)
        });
        if !still_open || transcript_has_answer(store.paths(), ask_id)? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        sleep(CONFIRM_POLL);
    }
}

fn record_answer_if_missing(
    workspace: &rimz::workspace::ResolvedWorkspace,
    store: &rimz::Store,
    agent: &rimz::agents::AgentState,
    ask_id: &AskId,
    replies: &[QuestionAnswer<'_>],
) -> Result<()> {
    if transcript_has_answer(store.paths(), ask_id)? {
        return Ok(());
    }
    let answers = replies
        .iter()
        .map(|reply| {
            let mut chosen = reply
                .picks()
                .iter()
                .map(|pick| pick.option().label.clone())
                .collect::<Vec<_>>();
            if let Some(text) = reply.text() {
                chosen.push(text.to_owned());
            }
            AskAnswer {
                question: Some(reply.question().question.clone()),
                chosen,
                note: None,
            }
        })
        .collect::<Vec<_>>();
    let mut entry = TranscriptEntry::new(
        jiff::Timestamp::now(),
        agent.kind.clone(),
        agent.agent_id.clone(),
        TranscriptKind::Answer,
        rimz::transcript::answers_text(&answers),
    );
    entry.id = Some(ask_id.clone());
    entry.channel = super::hooks::entry_lane_name(workspace, Some(agent), None);
    entry.name = agent.name.clone();
    entry.profile = agent.profile.clone();
    entry.role = agent.role.clone();
    entry.from = Some(rimz::transcript::HUMAN_FROM.to_owned());
    entry.answers = answers;
    rimz::transcript::append_answer_if_missing(store.paths(), &entry)?;
    Ok(())
}

fn transcript_has_answer(paths: &rimz::StatePaths, ask_id: &AskId) -> Result<bool> {
    Ok(
        rimz::transcript::read_since(paths, rimz::transcript::recent_floor())?
            .entries
            .into_iter()
            .any(|entry| {
                entry.entry == TranscriptKind::Answer && entry.id.as_ref() == Some(ask_id)
            }),
    )
}

fn parse_wait(raw: &str) -> std::result::Result<Duration, String> {
    parse_duration_units(
        raw,
        &[
            DurationUnit::Second,
            DurationUnit::Minute,
            DurationUnit::Hour,
        ],
    )
    .map_err(|err| err.to_string())
}

fn answer_exit(code: i32, message: &str) -> ! {
    let mut err = super::render::err();
    let _ = writeln!(err, "error: {message}");
    std::process::exit(code);
}

#[cfg(test)]
mod tests;
