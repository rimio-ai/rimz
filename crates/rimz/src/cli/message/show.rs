use super::*;
use rimz::store::event::MessageEventMethod;

#[derive(Clone, Debug, Serialize)]
pub(super) struct MessageTimelineRow {
    #[serde(serialize_with = "serialize_timeline_method")]
    method: MessageEventMethod,
    at: Timestamp,
    attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn serialize_timeline_method<S: serde::Serializer>(
    method: &MessageEventMethod,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(method.as_str())
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct MessageDeliveryJson {
    check: deliver::DeliveryCheck,
    verdict: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct MessageShowJson {
    message: MessageListRow,
    timeline: Vec<MessageTimelineRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery: Option<MessageDeliveryJson>,
}

pub(super) fn show_message(token: MessageToken, json: bool, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let store = &ctx.store;
    let cached_snapshot = ctx.cached_snapshot()?;
    let projected = projected_messages(store)?;
    let Some(message_id) = token
        .newest(projected.iter().map(|message| &message.message_id))
        .cloned()
    else {
        bail!("message {token} not found");
    };
    let Some(message) = projected
        .into_iter()
        .find(|message| message.message_id == message_id)
    else {
        bail!("message {token} not found");
    };
    let timeline = message_timeline(store, &message_id)?;
    let live_messages = store.list_messages()?;
    let now = Timestamp::now();
    let delivery = open_delivery(&ctx, &message, &live_messages, now, json)?;
    if json {
        return render::json_pretty(&MessageShowJson {
            message,
            timeline,
            delivery,
        });
    }

    let agents = rimz::address::addressable_agents(&cached_snapshot);
    let lane_label = message.channel.as_ref().map(rimz::ids::LaneName::as_str);
    let raw_target = message_target(&message, &agents);
    let target = scoped_handle(raw_target.clone(), lane_label);
    let sender = scoped_handle(message_sender(&message.sender, &agents), lane_label);
    let prose = render::prose::Prose::for_stdout();
    let mut out = render::out();
    writeln!(
        out,
        "{} — {}",
        render::paint(
            render::palette::accent().bold(),
            &message.message_id.shown()
        ),
        render::paint(
            render::status::message(message.status),
            message.status.as_str()
        )
    )?;
    let kv = render_message_kv(&message, &target, &sender, lane_label, now);
    kv.render(&mut out)?;
    writeln!(out)?;
    writeln!(out, "{}", render::paint(render::palette::header(), "TEXT"))?;
    if let Some(text) = message.text.as_deref() {
        write_indented_block(&mut out, text, prose)?;
    } else {
        writeln!(out, "  ({})", textless_location(&message, &raw_target))?;
    }
    writeln!(out)?;
    render_timeline(&mut out, &timeline, now)?;
    if let Some(delivery) = delivery {
        render_delivery_check(
            &mut out,
            &message.message_id,
            &delivery.check,
            &delivery.verdict,
            &raw_target,
            now,
        )?;
    }
    Ok(())
}

fn open_delivery(
    ctx: &Ctx,
    message: &MessageListRow,
    live_messages: &[MessageRecord],
    now: Timestamp,
    json: bool,
) -> Result<Option<MessageDeliveryJson>> {
    if !message.status.is_open() {
        return Ok(None);
    }
    let Some(record) = live_messages
        .iter()
        .find(|record| record.message_id == message.message_id)
    else {
        return Ok(None);
    };
    let snapshot = ctx.fold_agent_context(ctx.resolution_snapshot()?);
    let (mut check, mut verdict) = deliver::explain_before_claim(
        &ctx.workspace,
        &ctx.store,
        record,
        live_messages,
        &snapshot,
        now,
        &rimz::harness::CardStatus::new(&ctx.store),
    );
    let agents = rimz::address::addressable_agents(&snapshot);
    let target = message_target(message, &agents);
    let audit_receiver = if verdict == deliver::DeliveryVerdict::ReceiverEnded {
        snapshot
            .agents
            .iter()
            .find(|agent| record.same_agent_card(agent))
            .cloned()
    } else if verdict == deliver::DeliveryVerdict::ReceiverGone {
        ctx.store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .ok()
            .and_then(|projection| {
                projection
                    .agents
                    .into_iter()
                    .find(|agent| record.same_agent_card(agent))
            })
    } else {
        None
    };
    if audit_receiver
        .as_ref()
        .is_some_and(|receiver| receiver.ended_at.is_some())
    {
        check.agent.present = true;
        check.agent.ended = true;
        verdict = check.verdict();
    }
    Ok(Some(MessageDeliveryJson {
        verdict: render_verdict(&verdict, &target, audit_receiver.as_ref(), now, json),
        check,
    }))
}

fn render_message_kv(
    message: &MessageListRow,
    target: &str,
    sender: &str,
    lane_label: Option<&str>,
    now: Timestamp,
) -> render::KeyVals {
    let mut kv = render::KeyVals::new().indent(2);
    kv.push("from", render::cell(sender).fg(render::palette::meta()));
    kv.push(
        "to",
        render::cell(rimz::address::handle_with_name(
            target,
            message.agent_name.as_deref(),
        ))
        .fg(render::palette::meta()),
    );
    kv.push("channel", render::cell(lane_label.unwrap_or("-")).dash());
    if message.body != MessageBody::Prompt {
        kv.push("body", render::cell(message.body.as_str()));
    }
    if message.gate != DeliveryGate::Done {
        kv.push("gate", render::cell(message.gate.as_str()));
    }
    if message.force {
        kv.push("force", render::cell("true"));
    }
    if message.reply_wanted {
        kv.push("reply", render::cell("wanted"));
    }
    kv.push(
        "created",
        render::cell(time_with_absolute(message.enqueued_at, now)),
    );
    if let Some(delivered) = message.delivered_at {
        kv.push(
            "delivered",
            render::cell(time_with_absolute(delivered, now)),
        );
    }
    if let Some(not_before) = message.not_before {
        kv.push(
            "schedule",
            render::cell(time_until_with_absolute(not_before, now)),
        );
    }
    if !message.after.is_empty() {
        kv.push(
            "after",
            render::cell(
                message
                    .after
                    .iter()
                    .map(|condition| match condition.met_at {
                        Some(_) => format!("{} ✓", condition.address),
                        None => format!("{} waiting", condition.address),
                    })
                    .collect::<Vec<_>>()
                    .join(" · "),
            ),
        );
    }
    if !message.when.is_empty() {
        kv.push(
            "when",
            render::cell(
                message
                    .when
                    .iter()
                    .map(|condition| {
                        let met = condition.met_at.is_some();
                        let label = format!(
                            "{} {} {}",
                            condition.address,
                            condition.status.as_str(),
                            rimz::store::message::format_dwell(condition.dwell_secs)
                        );
                        if met {
                            format!("{label} ✓")
                        } else {
                            format!("{label} waiting")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" · "),
            ),
        );
    }
    if message.attempts > 0 {
        kv.push("attempts", render::cell(message.attempts.to_string()));
    }
    if message.unconfirmed_sends > 0 {
        kv.push(
            "unconfirmed_sends",
            render::cell(message.unconfirmed_sends.to_string()),
        );
    }
    let premises = premise_labels(message, now);
    if !premises.is_empty() {
        kv.push("premises", render::cell(premises.join(" · ")));
    }
    if let Some(last_error) = message.last_error.as_deref() {
        kv.push(
            if message.withdrawn {
                "withdrawn"
            } else {
                "last_error"
            },
            render::cell(last_error),
        );
    }
    kv
}

/// Every premise the record is delivered under, in the words `message show` prints.
fn premise_labels(message: &MessageListRow, now: Timestamp) -> Vec<String> {
    let run = message
        .about_run
        .as_ref()
        .map(|run| format!("run {run} not ended"));
    let idle = message
        .idle_since
        .map(|at| format!("no turn since {}", time_with_absolute(at, now)));
    let cycle = (message.soft_compact == Some(rimz::store::message::SoftCompactStep::Continue))
        .then(|| "compaction continue still owed".to_owned());
    let join = matches!(&message.sender, MessageSender::Harness { notice } if notice.awaits_join())
        .then(|| "linked runs not all joined".to_owned());
    [run, idle, cycle, join]
        .into_iter()
        .flatten()
        .chain(
            message
                .premises
                .iter()
                .map(|premise| premise_label(premise, now)),
        )
        .collect()
}

/// What a premise needs to keep holding, in the words `message show` prints.
fn premise_label(premise: &rimz::store::message::Premise, now: Timestamp) -> String {
    use rimz::store::message::Premise;

    match premise {
        Premise::Lifespan { until } => format!("until {}", time_until_with_absolute(*until, now)),
        Premise::NotPromptedSince {
            last_prompt_at: Some(at),
        } => format!("not prompted since {}", time_with_absolute(*at, now)),
        Premise::NotPromptedSince {
            last_prompt_at: None,
        } => "never prompted".to_owned(),
        Premise::StageVisit { stage, .. } => format!("stage {stage} not left"),
        Premise::ProviderPark { parked_since } => format!(
            "provider-limit park since {} still open",
            time_with_absolute(*parked_since, now)
        ),
        Premise::StillQueued { message_id } => format!("{} still queued", message_id.shown()),
        Premise::OverHandOffLimit { threshold } => {
            format!("still over the {threshold}-token hand-off limit, cache warm")
        }
        Premise::OverCeiling { threshold } => {
            format!("open turn still at or over the {threshold}-token auto-compact ceiling")
        }
        Premise::StillStalled { quiet_since } => {
            format!(
                "open turn still quiet since {}",
                time_with_absolute(*quiet_since, now)
            )
        }
        Premise::Other(_) => "a premise a newer RimZ wrote".to_owned(),
    }
}

struct CollapsedTimelineRow<'a> {
    latest: &'a MessageTimelineRow,
    oldest: Timestamp,
    count: usize,
}

fn collapsed_timeline_rows(timeline: &[MessageTimelineRow]) -> Vec<CollapsedTimelineRow<'_>> {
    let mut rows = Vec::<CollapsedTimelineRow<'_>>::new();
    for event in timeline {
        // Only requeues repeat one fact: the reasons of other events name which condition
        // was met or which fields were edited, so those events keep a row each.
        if let Some(row) = rows.last_mut()
            && row.latest.method == MessageEventMethod::Queued
            && event.method == MessageEventMethod::Queued
            && row.latest.attempts == event.attempts
            && row.latest.reason.is_some() == event.reason.is_some()
        {
            row.count += 1;
            row.oldest = row.oldest.min(event.at);
            if event.at >= row.latest.at {
                row.latest = event;
            }
            continue;
        }
        rows.push(CollapsedTimelineRow {
            latest: event,
            oldest: event.at,
            count: 1,
        });
    }
    rows
}

fn render_timeline(
    out: &mut impl Write,
    timeline: &[MessageTimelineRow],
    now: Timestamp,
) -> Result<()> {
    writeln!(
        out,
        "{}",
        render::paint(render::palette::header(), "TIMELINE")
    )?;
    if timeline.is_empty() {
        writeln!(out, "  -")?;
        return Ok(());
    }
    let rows = collapsed_timeline_rows(timeline);
    let show_attempts = timeline.iter().any(|event| event.attempts > 0);
    let show_note = rows.iter().any(|row| row.count > 1)
        || timeline.iter().any(|event| {
            event
                .reason
                .as_deref()
                .is_some_and(|reason| !reason.is_empty())
        });
    let mut headers = vec!["EVENT", "WHEN"];
    if show_attempts {
        headers.push("ATTEMPT");
    }
    if show_note {
        headers.push("NOTE");
    }
    let mut table = render::Table::new(headers).indent(2);
    for folded in rows {
        let event = folded.latest;
        let method = event.method.as_str();
        let label = method.strip_prefix("message.").unwrap_or(method);
        let label = if folded.count > 1 {
            format!("{label} ×{}", folded.count)
        } else {
            label.to_owned()
        };
        let mut row = vec![
            render::cell(label),
            render::cell(time_with_absolute(event.at, now)),
        ];
        if show_attempts {
            row.push(render::cell(event.attempts.to_string()));
        }
        if show_note {
            let reason = event.reason.as_deref().filter(|reason| !reason.is_empty());
            let span = (folded.count > 1)
                .then(|| render::folded_span(folded.oldest, event.at))
                .flatten();
            let note = match (span, reason) {
                (Some(span), Some(reason)) => format!("{span} · {reason}"),
                (Some(span), None) => span,
                (None, Some(reason)) => reason.to_owned(),
                (None, None) => "-".to_owned(),
            };
            row.push(render::cell(note).dash());
        }
        table.row(row);
    }
    table.render(out)?;
    Ok(())
}

pub(super) fn message_timeline(
    store: &rimz::Store,
    message_id: &MessageId,
) -> Result<Vec<MessageTimelineRow>> {
    let mut rows = Vec::new();
    for event in store.read_events()? {
        let EventKind::Message { method, payload } = event.kind() else {
            continue;
        };
        if payload.message_id != *message_id {
            continue;
        }
        rows.push(MessageTimelineRow {
            method,
            at: event.timestamp,
            attempts: payload.attempts,
            reason: payload.reason,
        });
    }
    Ok(rows)
}

pub(super) fn steer_failure(
    check: &deliver::DeliveryCheck,
    target: &str,
    message_id: &MessageId,
) -> String {
    let message_id = message_id.shown();
    let verdict = check.verdict();
    if matches!(verdict, deliver::DeliveryVerdict::Expired { .. }) {
        return render_verdict(&verdict, target, None, Timestamp::now(), false);
    }
    if check.ask.waiting {
        let reason = if check.ask.permission_review {
            rimz::message::InputWait::PermissionReview
        } else if check.ask.turn_ended {
            rimz::message::InputWait::TurnEnded
        } else {
            rimz::message::InputWait::Human
        };
        return format!("{target} ({message_id}) {reason}");
    }
    if !check.agent.present {
        return format!("receiver {target} is gone; cannot steer {message_id}");
    }
    if !check.pane.present {
        return format!("no live pane for {target}; cannot steer {message_id}");
    }
    if check.passes() {
        return format!(
            "{message_id} has a recent delivery attempt in progress; retry in a few seconds"
        );
    }
    render_verdict(&verdict, target, None, Timestamp::now(), false)
}

pub(super) fn time_with_absolute(ts: Timestamp, now: Timestamp) -> String {
    let absolute = ts.strftime("%Y-%m-%dT%H:%M:%SZ");
    format!("{} ({absolute})", render::rel_age(ts, now))
}

pub(super) fn time_until_with_absolute(ts: Timestamp, now: Timestamp) -> String {
    let absolute = ts.strftime("%Y-%m-%dT%H:%M:%SZ");
    format!("{} ({absolute})", render::rel_until(ts, now))
}

pub(super) fn write_indented_block(
    out: &mut impl Write,
    text: &str,
    prose: render::prose::Prose,
) -> Result<()> {
    if text.is_empty() {
        writeln!(out, "  ")?;
        return Ok(());
    }
    if prose == render::prose::Prose::Raw {
        for line in text.split('\n') {
            writeln!(out, "  {line}")?;
        }
        return Ok(());
    }
    for line in prose.lines(text, render::prose::prose_width(2)) {
        writeln!(out, "  {line}")?;
    }
    Ok(())
}

pub(super) fn textless_location(message: &MessageListRow, target: &str) -> String {
    if let Some(reason) = message
        .last_error
        .as_deref()
        .filter(|reason| !reason.is_empty())
    {
        return format!("content not retained in the event log; {reason}");
    }
    if message.status == MessageStatus::Delivered {
        format!("content in `rimz transcript {target}`")
    } else {
        "content not retained in the event log".to_owned()
    }
}

pub(super) fn render_delivery_check(
    out: &mut impl Write,
    message_id: &MessageId,
    check: &deliver::DeliveryCheck,
    verdict: &str,
    target: &str,
    now: Timestamp,
) -> Result<()> {
    writeln!(out)?;
    writeln!(
        out,
        "{}",
        render::paint(render::palette::header(), "DELIVERY CHECK")
    )?;
    let mut kv = render::KeyVals::new().indent(2);
    if let Some(hold) = check.typing_hold {
        kv.push(
            "typing hold",
            condition_cell(
                false,
                format!(
                    "someone is using the receiver's pane; retry {}",
                    time_until_with_absolute(hold.until, now)
                ),
            ),
        );
    }
    let (ok, detail) = schedule_detail(check, now);
    kv.push("schedule", condition_cell(ok, detail));
    if !check.after.is_empty() {
        let (ok, detail) = after_detail(check);
        kv.push("after", condition_cell(ok, detail));
    }
    if !check.when.is_empty() {
        let (ok, detail) = when_detail(check, now);
        kv.push("when", condition_cell(ok, detail));
    }
    let (ok, detail) = fifo_detail(check);
    kv.push("fifo", condition_cell(ok, detail));
    kv.push(
        "agent",
        condition_cell(
            check.agent.present && !check.agent.ended,
            if check.agent.ended {
                "receiver ended".to_owned()
            } else if check.agent.present {
                "ok".to_owned()
            } else {
                "receiver gone".to_owned()
            },
        ),
    );
    let (ok, detail) = gate_detail(check);
    kv.push("gate", condition_cell(ok, detail));
    if let Some(hold) = &check.hold {
        kv.push("hold", condition_cell(false, hold.to_string()));
    }
    let (ok, detail) = ask_detail(check);
    kv.push("ask", condition_cell(ok, detail));
    let (ok, detail) = pane_detail(check);
    kv.push("pane", condition_cell(ok, detail));
    kv.render(out)?;
    writeln!(out, "  {verdict}")?;
    // A model hold stops every mode, so no command would send it now.
    if check.hold.is_none()
        && let Some(hint) = delivery_action_hint(&check.verdict(), message_id, target)
    {
        writeln!(out, "  {}", render::paint(render::palette::faint(), &hint))?;
    }
    Ok(())
}

fn schedule_detail(check: &deliver::DeliveryCheck, now: Timestamp) -> (bool, String) {
    let detail = if check.schedule.ready {
        match check.schedule.retry_after {
            Some(retry_after) if retry_after > now => format!(
                "ok; retry wait {}",
                time_until_with_absolute(retry_after, now)
            ),
            Some(retry_after) => format!("ok; retry wait {}", time_with_absolute(retry_after, now)),
            None => "ok".to_owned(),
        }
    } else {
        check
            .schedule
            .not_before
            .map(|not_before| format!("opens {}", time_until_with_absolute(not_before, now)))
            .unwrap_or_else(|| "not ready".to_owned())
    };
    (check.schedule.ready, detail)
}

fn after_detail(check: &deliver::DeliveryCheck) -> (bool, String) {
    let ready = check.after.iter().all(|condition| condition.met);
    let detail = check
        .after
        .iter()
        .map(|condition| {
            if condition.met {
                format!("{} ok", condition.address)
            } else if condition.agent_present {
                format!("{} waiting", condition.address)
            } else {
                format!("{} not running", condition.address)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    (ready, detail)
}

fn when_detail(check: &deliver::DeliveryCheck, now: Timestamp) -> (bool, String) {
    let ready = check.when.iter().all(|condition| condition.met);
    let detail = check
        .when
        .iter()
        .map(|condition| {
            let wanted = format!(
                "{} {} {}",
                condition.address,
                condition.expected.as_str(),
                rimz::store::message::format_dwell(condition.dwell_secs)
            );
            if condition.met {
                format!("{wanted} ok")
            } else if let Some(elapsed) = condition.dwell_so_far_secs {
                let progress = format!(
                    "{wanted}; {} so far",
                    rimz::store::message::format_dwell(elapsed)
                );
                condition.trip_at.map_or(progress.clone(), |trip_at| {
                    format!(
                        "{progress}; trips {}",
                        time_until_with_absolute(trip_at, now)
                    )
                })
            } else if let Some(status) = condition.status {
                format!("{wanted}; currently {}", status.as_str())
            } else {
                format!("{wanted}; agent ended")
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    (ready, detail)
}

fn fifo_detail(check: &deliver::DeliveryCheck) -> (bool, String) {
    let detail = if check.fifo.head {
        "ok".to_owned()
    } else {
        check
            .fifo
            .blocker
            .as_ref()
            .map(|blocker| format!("behind {}", blocker.shown()))
            .unwrap_or_else(|| "head unavailable".to_owned())
    };
    (check.fifo.head, detail)
}

fn gate_detail(check: &deliver::DeliveryCheck) -> (bool, String) {
    let detail = if check.gate.open && check.gate.next_wake_at.is_some() {
        "hibernating, and its last wake was refused".to_owned()
    } else if check.gate.open && check.gate.provider_start_pending {
        "waiting for the resumed provider to start or the provider-start hold to end".to_owned()
    } else if check.gate.resume_recovered == Some(false) {
        "waiting for provider recovery".to_owned()
    } else if check.gate.open {
        match check.gate.status {
            Some(status) => format!("ok (status {})", status.as_str()),
            None => "ok".to_owned(),
        }
    } else {
        match check.gate.status {
            Some(status) => format!(
                "closed (status {}, gate {})",
                status.as_str(),
                check.gate.gate
            ),
            None => format!("closed (gate {})", check.gate.gate),
        }
    };
    (check.gate_ready(), detail)
}

fn ask_detail(check: &deliver::DeliveryCheck) -> (bool, String) {
    let detail = if check.ask.turn_ended {
        "held after a provider error".to_owned()
    } else if check.ask.waiting {
        "waiting in pane".to_owned()
    } else if check.ask.force {
        "ok (forced)".to_owned()
    } else {
        "ok".to_owned()
    };
    (!check.ask.waiting, detail)
}

fn pane_detail(check: &deliver::DeliveryCheck) -> (bool, String) {
    let detail = if check.pane.present {
        check
            .pane
            .pane_id
            .as_ref()
            .map(|pane_id| format!("ok ({pane_id})"))
            .unwrap_or_else(|| "ok".to_owned())
    } else {
        "no live pane".to_owned()
    };
    (check.pane.present, detail)
}

pub(super) fn condition_cell(ok: bool, text: String) -> render::Cell {
    let style = if ok {
        render::palette::good()
    } else {
        render::palette::warn()
    };
    render::cell(text).fg(style)
}

/// The verdict's line; `stored_ids` names a blocker by its stored id, for text built for JSON.
pub(super) fn render_verdict(
    verdict: &deliver::DeliveryVerdict,
    target: &str,
    audit_receiver: Option<&AgentState>,
    now: Timestamp,
    stored_ids: bool,
) -> String {
    match verdict {
        deliver::DeliveryVerdict::TypingHeld { until } => format!(
            "held: someone is using the receiver's pane; retry {}",
            time_until_with_absolute(*until, now)
        ),
        deliver::DeliveryVerdict::Expired { expires_at } => {
            let validity = rimz::store::message::command_validity();
            let queued_at = *expires_at - validity;
            let age = now.duration_since(queued_at).as_secs().max(0) as u64;
            format!(
                "expired: automatic command valid for {}, queued {} ago; the next sweep records it expired",
                rimz::store::message::format_dwell(validity.as_secs()),
                rimz::store::message::format_dwell(age),
            )
        }
        deliver::DeliveryVerdict::WaitingForRegistration { register_by } => format!(
            "waiting for {target}'s resumed provider to start a session; fails if none has started by {register_by} (UTC)"
        ),
        deliver::DeliveryVerdict::Scheduled { not_before } => not_before
            .as_ref()
            .copied()
            .map(|not_before| {
                format!(
                    "scheduled: opens {}",
                    time_until_with_absolute(not_before, now)
                )
            })
            .unwrap_or_else(|| "scheduled: waiting for readiness floor".to_owned()),
        deliver::DeliveryVerdict::WaitingOnAfter {
            address,
            agent_present,
        } => {
            if *agent_present {
                format!("waiting on {address} to finish")
            } else {
                format!("waiting on {address} to finish ({address} not running)")
            }
        }
        deliver::DeliveryVerdict::WaitingOnWhen {
            address,
            expected,
            current,
            dwell_secs,
            dwell_so_far_secs,
        } => {
            let dwell = rimz::store::message::format_dwell(*dwell_secs);
            if let Some(elapsed) = dwell_so_far_secs {
                format!(
                    "waiting for {address} {} ≥ {dwell} — {} {} so far",
                    expected.as_str(),
                    expected.as_str(),
                    rimz::store::message::format_dwell(*elapsed)
                )
            } else {
                let current = current
                    .map(|status| status.as_str())
                    .unwrap_or("not running");
                format!(
                    "waiting for {address} to be {} (currently {current})",
                    expected.as_str()
                )
            }
        }
        deliver::DeliveryVerdict::BehindFifo { blocker } => blocker
            .as_ref()
            .map(|blocker| {
                let name = if stored_ids {
                    blocker.to_string()
                } else {
                    blocker.shown()
                };
                format!("blocked: behind {name}")
            })
            .unwrap_or_else(|| "blocked: FIFO head unavailable".to_owned()),
        deliver::DeliveryVerdict::ReceiverGone => audit_receiver.map_or_else(
            || format!("stuck: receiver {target} is gone"),
            |receiver| {
                format!(
                    "stuck: receiver {target} is gone; its session record survives (last seen {}), but no live process claims it; try `rimz agents resume`",
                    time_with_absolute(receiver.last_seen, now)
                )
            },
        ),
        deliver::DeliveryVerdict::ReceiverEnded => {
            let mut sentence = format!("stuck: receiver {target} has ended");
            if audit_receiver.is_some_and(AgentState::is_launched_child) {
                sentence.push_str(&format!("; rimz message {target} resumes it"));
            }
            sentence
        }
        deliver::DeliveryVerdict::Compacting => {
            format!("waiting: {target} is compacting its context")
        }
        deliver::DeliveryVerdict::GateClosed { gate, status } => {
            let status = status
                .as_ref()
                .copied()
                .map(|status| status.as_str())
                .unwrap_or("unknown");
            if *gate == DeliveryGate::Resume {
                format!(
                    "waiting: {target} is {status}; resume gate opens when the agent is paused and provider recovery passes"
                )
            } else {
                format!("waiting: {target} is {status}; gate '{gate}' opens at next turn end")
            }
        }
        deliver::DeliveryVerdict::ResumeUnrecovered => {
            format!("waiting: {target} is paused; resume gate opens after provider recovery")
        }
        deliver::DeliveryVerdict::ProviderStarting => {
            format!("waiting: {target} is resuming; delivers once its provider starts or the provider-start hold ends")
        }
        deliver::DeliveryVerdict::WakeRefused { next_at } => format!(
            "waiting: {target} is hibernating and its last wake was refused; tries again {}",
            time_until_with_absolute(*next_at, now)
        ),
        deliver::DeliveryVerdict::AskWaiting => {
            format!("waiting: {target} is waiting on input in its pane")
        }
        deliver::DeliveryVerdict::PaneHeld => format!(
            "waiting: {target} ended its turn on a provider error; its pane is held until its next activity in case a background approval is still open"
        ),
        deliver::DeliveryVerdict::ModelHeld(hold) => format!("held: {target}: {hold}"),
        deliver::DeliveryVerdict::NoPane => format!("{} for {target}", deliver::NO_LIVE_PANE),
        deliver::DeliveryVerdict::NotHosted { blocker } => format!("{blocker} for {target}"),
        deliver::DeliveryVerdict::Ready => "ready: delivery conditions pass".to_owned(),
    }
}

pub(super) fn delivery_action_hint(
    verdict: &deliver::DeliveryVerdict,
    message_id: &MessageId,
    target: &str,
) -> Option<String> {
    let message_id = message_id.shown();
    match verdict {
        deliver::DeliveryVerdict::Scheduled { .. } => Some(format!(
            "force now: rimz message steer {message_id}  ·  or: rimz message edit {message_id} --no-schedule"
        )),
        deliver::DeliveryVerdict::WaitingOnAfter { .. }
        | deliver::DeliveryVerdict::WaitingOnWhen { .. }
        | deliver::DeliveryVerdict::BehindFifo { .. }
        | deliver::DeliveryVerdict::ReceiverGone
        | deliver::DeliveryVerdict::Compacting
        | deliver::DeliveryVerdict::GateClosed { .. }
        | deliver::DeliveryVerdict::ProviderStarting
        | deliver::DeliveryVerdict::ResumeUnrecovered => {
            Some(format!("force now: rimz message steer {message_id}"))
        }
        deliver::DeliveryVerdict::WakeRefused { .. } => {
            Some(format!("see why: rimz agents show {target}"))
        }
        deliver::DeliveryVerdict::AskWaiting => Some(format!(
            "see it: rimz asks show {target}      answer it: rimz answer {target} <choice>"
        )),
        deliver::DeliveryVerdict::PaneHeld => Some(format!(
            "check it: rimz pane capture {target}      send now: rimz message steer {message_id} --force"
        )),
        deliver::DeliveryVerdict::NoPane
        | deliver::DeliveryVerdict::NotHosted { .. }
        | deliver::DeliveryVerdict::Ready => None,
        deliver::DeliveryVerdict::ReceiverEnded => None,
        // Nothing RimZ sends goes in; the user changes the model in the agent's own pane.
        deliver::DeliveryVerdict::ModelHeld(_) => None,
        deliver::DeliveryVerdict::WaitingForRegistration { .. } => None,
        deliver::DeliveryVerdict::Expired { .. } => None,
        deliver::DeliveryVerdict::TypingHeld { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_to_row_names_the_target_beside_its_handle_and_from_stays_bare() {
        use rimz::store::message::{DeliveryGate, MessageRecord};
        let now = Timestamp::UNIX_EPOCH;
        let agent = rimz::testkit::agent_state("claude", "sess", now);
        let workspace = rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/w"));
        let mut row = MessageListRow::from_record(MessageRecord::new(
            workspace,
            &agent,
            "text".to_owned(),
            DeliveryGate::Done,
        ));
        row.agent_name = Some("round-binder".to_owned());
        let mut out = anstream::StripStream::new(Vec::new());
        render_message_kv(&row, "@coder", "@planner", None, now)
            .render(&mut out)
            .unwrap();
        let text = String::from_utf8(out.into_inner()).unwrap();
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.trim_start().strip_prefix(key)?.strip_prefix(':'))
                .map(str::trim)
                .unwrap_or_else(|| panic!("no {key} row: {text}"))
                .to_owned()
        };
        assert_eq!(value("to"), "@coder (@round-binder)", "{text}");
        assert_eq!(value("from"), "@planner", "{text}");
    }

    #[test]
    fn timeline_requeues_fold_with_the_newest_reason_and_time() {
        let events = vec![
            timeline_event(MessageEventMethod::Queued, 0, 0, None),
            timeline_event(MessageEventMethod::Queued, 60, 0, Some("older reason")),
            timeline_event(MessageEventMethod::Queued, 240, 0, Some("newest reason")),
            timeline_event(MessageEventMethod::Sent, 241, 1, None),
        ];
        let output = timeline_output(&events);
        assert!(output.contains("queued ×2"), "{output}");
        assert_eq!(output.matches("queued").count(), 2, "{output}");
        assert!(output.contains("over 3m · newest reason"), "{output}");
        assert!(!output.contains("older reason"), "{output}");
        assert!(
            output.contains(&time_with_absolute(events[0].at, timeline_now())),
            "{output}"
        );
        let folded = output.lines().find(|line| line.contains('×')).unwrap();
        assert!(
            folded.contains(&time_with_absolute(events[2].at, timeline_now())),
            "{output}"
        );
        assert!(output.contains("ATTEMPT"), "{output}");
    }

    #[test]
    fn timeline_reason_presence_splits_but_reason_content_does_not() {
        let events = [
            timeline_event(MessageEventMethod::Queued, 0, 0, None),
            timeline_event(MessageEventMethod::Queued, 1, 0, Some("")),
            timeline_event(MessageEventMethod::Queued, 2, 0, Some("newest reason")),
        ];
        let output = timeline_output(&events);
        assert!(output.contains("queued ×2"), "{output}");
        assert_eq!(output.matches("queued").count(), 2, "{output}");
        assert!(output.contains("over 1s · newest reason"), "{output}");
        assert!(!output.contains("ATTEMPT"), "{output}");
    }

    #[test]
    fn timeline_fold_key_uses_method_attempt_and_reason_presence() {
        let first = timeline_event(MessageEventMethod::Queued, 0, 1, Some("first reason"));
        let cases = [
            timeline_event(MessageEventMethod::Edited, 1, 1, Some("next reason")),
            timeline_event(MessageEventMethod::Queued, 1, 2, Some("next reason")),
            timeline_event(MessageEventMethod::Queued, 1, 1, None),
            timeline_event(MessageEventMethod::Queued, 1, 1, Some("different reason")),
        ];
        let folds = cases.map(|next| timeline_output(&[first.clone(), next]).contains("×2"));
        assert_eq!(folds, [false, false, false, true]);
    }

    #[test]
    fn timeline_events_whose_reason_names_a_subject_never_fold() {
        for (method, reasons) in [
            (MessageEventMethod::AfterMet, ["@a finished", "@b finished"]),
            (MessageEventMethod::Edited, ["text", "gate, force"]),
        ] {
            let events = reasons.map(|reason| timeline_event(method, 0, 0, Some(reason)));
            let output = timeline_output(&events);
            assert!(!output.contains('×'), "{output}");
            assert!(output.contains(reasons[0]), "{output}");
            assert!(output.contains(reasons[1]), "{output}");
        }
    }

    #[test]
    fn timeline_fold_alone_adds_a_note_column() {
        let events = [
            timeline_event(MessageEventMethod::Queued, 0, 0, None),
            timeline_event(MessageEventMethod::Queued, 60, 0, None),
        ];
        let output = timeline_output(&events);
        assert!(output.contains("NOTE"), "{output}");
        assert!(output.contains("queued ×2"), "{output}");
        assert!(output.contains("over 1m"), "{output}");
        assert!(
            output.contains(&time_with_absolute(events[1].at, timeline_now())),
            "{output}"
        );
        assert!(!output.contains("ATTEMPT"), "{output}");
    }

    #[test]
    fn timeline_methods_and_attempts_keep_reconcile_cycles_separate() {
        let events = [
            timeline_event(MessageEventMethod::Queued, 0, 0, None),
            timeline_event(MessageEventMethod::Sent, 1, 1, None),
            timeline_event(MessageEventMethod::Queued, 2, 1, Some("reconcile")),
            timeline_event(MessageEventMethod::Sent, 3, 2, None),
            timeline_event(MessageEventMethod::Queued, 4, 2, Some("reconcile")),
            timeline_event(MessageEventMethod::Delivered, 5, 2, None),
        ];
        let output = timeline_output(&events);
        assert!(!output.contains('×'), "{output}");
        assert!(!output.contains("over "), "{output}");
        assert_eq!(output.matches("queued").count(), 3, "{output}");
        assert_eq!(output.matches("sent").count(), 2, "{output}");
        assert!(output.contains("delivered"), "{output}");
    }

    #[test]
    fn timeline_json_keeps_each_event_and_its_method_string() {
        let events = [
            timeline_event(MessageEventMethod::Queued, 0, 0, None),
            timeline_event(MessageEventMethod::Queued, 1, 0, Some("first reason")),
            timeline_event(MessageEventMethod::Queued, 2, 0, Some("second reason")),
        ];
        assert_eq!(
            serde_json::to_value(events).unwrap(),
            serde_json::json!([
                {"method": "message.queued", "at": "1970-01-01T00:00:00Z", "attempts": 0},
                {"method": "message.queued", "at": "1970-01-01T00:00:01Z", "attempts": 0,
                 "reason": "first reason"},
                {"method": "message.queued", "at": "1970-01-01T00:00:02Z", "attempts": 0,
                 "reason": "second reason"}
            ])
        );
    }

    fn timeline_event(
        method: MessageEventMethod,
        second: i64,
        attempts: u32,
        reason: Option<&str>,
    ) -> MessageTimelineRow {
        MessageTimelineRow {
            method,
            at: Timestamp::from_second(second).unwrap(),
            attempts,
            reason: reason.map(str::to_owned),
        }
    }

    fn timeline_now() -> Timestamp {
        Timestamp::from_second(3600).unwrap()
    }

    fn timeline_output(events: &[MessageTimelineRow]) -> String {
        let mut out = Vec::new();
        render_timeline(&mut out, events, timeline_now()).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn prompt_wait_hint_routes_to_the_prompt_and_answer() {
        let id = "msg_0000000000000001".parse().unwrap();
        assert_eq!(
            delivery_action_hint(&deliver::DeliveryVerdict::AskWaiting, &id, "@coder").as_deref(),
            Some("see it: rimz asks show @coder      answer it: rimz answer @coder <choice>")
        );
        assert_eq!(
            delivery_action_hint(&deliver::DeliveryVerdict::PaneHeld, &id, "@coder").as_deref(),
            Some(
                "check it: rimz pane capture @coder      send now: rimz message steer msg_00000001 --force"
            )
        );
    }

    use rimz::agents::AgentStatus;
    use rimz::ids::{MessageId, MuxName, PaneId};

    #[test]
    fn the_premises_row_names_the_premises_the_older_fields_hold_too() {
        use rimz::store::message::{
            DeliveryGate, HarnessNotice, MessageRecord, MessageSender, Premise, SoftCompactStep,
        };
        let now = Timestamp::UNIX_EPOCH;
        let agent = rimz::testkit::agent_state("claude", "sess", now);
        let workspace = rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/w"));
        let run = rimz::ids::RunId::new();
        let mut message =
            MessageRecord::new(workspace, &agent, "text".to_owned(), DeliveryGate::Done)
                .with_about_run(Some(run.clone()));
        message.idle_since = Some(now);
        message.soft_compact = Some(SoftCompactStep::Continue);
        message.sender = MessageSender::Harness {
            notice: HarnessNotice::TeamReport,
        };
        message.premises = vec![
            Premise::StillQueued {
                message_id: MessageId::parse("msg_0000000000000001").unwrap(),
            },
            Premise::OverHandOffLimit { threshold: 160_000 },
            Premise::OverCeiling { threshold: 272_000 },
            Premise::StillStalled { quiet_since: now },
        ];
        assert_eq!(
            premise_labels(&MessageListRow::from_record(message), now),
            [
                format!("run {run} not ended"),
                format!("no turn since {}", time_with_absolute(now, now)),
                "compaction continue still owed".to_owned(),
                "linked runs not all joined".to_owned(),
                "msg_00000001 still queued".to_owned(),
                "still over the 160000-token hand-off limit, cache warm".to_owned(),
                "open turn still at or over the 272000-token auto-compact ceiling".to_owned(),
                format!(
                    "open turn still quiet since {}",
                    time_with_absolute(now, now)
                ),
            ]
        );
    }

    #[test]
    fn ended_verdict_offers_only_a_launched_child_the_parent_message_retry() {
        let verdict = deliver::DeliveryVerdict::ReceiverEnded;
        let id = MessageId::parse("msg_0000000000000001").unwrap();
        let mut receiver = rimz::testkit::agent_state("claude", "child", Timestamp::UNIX_EPOCH);
        receiver.ended_at = Some(Timestamp::UNIX_EPOCH);
        assert_eq!(
            render_verdict(
                &verdict,
                "@otter",
                Some(&receiver),
                Timestamp::UNIX_EPOCH,
                false
            ),
            "stuck: receiver @otter has ended"
        );
        receiver.parent_agent_id = Some("parent".into());
        receiver.launch_depth = Some(1);
        assert_eq!(
            render_verdict(
                &verdict,
                "@otter",
                Some(&receiver),
                Timestamp::UNIX_EPOCH,
                false
            ),
            "stuck: receiver @otter has ended; rimz message @otter resumes it"
        );
        assert_eq!(delivery_action_hint(&verdict, &id, "@otter"), None);
    }

    #[test]
    fn resuming_verdict_names_registration_and_steer() {
        let verdict = deliver::DeliveryVerdict::ProviderStarting;
        let id = MessageId::parse("msg_0000000000000001").unwrap();
        assert_eq!(
            render_verdict(&verdict, "@otter", None, Timestamp::UNIX_EPOCH, false),
            "waiting: @otter is resuming; delivers once its provider starts or the provider-start hold ends"
        );
        assert_eq!(
            delivery_action_hint(&verdict, &id, "@otter"),
            Some(format!("force now: rimz message steer {}", id.shown()))
        );
    }

    #[test]
    fn refused_wake_verdict_names_the_next_try_and_offers_no_steer() {
        let verdict = deliver::DeliveryVerdict::WakeRefused {
            next_at: "1970-01-01T00:02:00Z".parse().unwrap(),
        };
        let id = MessageId::parse("msg_0000000000000001").unwrap();
        assert_eq!(
            render_verdict(&verdict, "@otter", None, Timestamp::UNIX_EPOCH, false),
            "waiting: @otter is hibernating and its last wake was refused; tries again in 2m (1970-01-01T00:02:00Z)"
        );
        assert_eq!(
            delivery_action_hint(&verdict, &id, "@otter").as_deref(),
            Some("see why: rimz agents show @otter")
        );
    }

    #[test]
    fn delivery_checks_report_recent_attempt_and_after_blocker() {
        let message_id = MessageId::parse("msg_0000000000000001").unwrap();
        let mut check = deliver::DeliveryCheck {
            typing_hold: None,
            register_by: None,
            expiry: deliver::ExpiryCheck {
                expired: false,
                expires_at: None,
            },
            schedule: deliver::ScheduleCheck {
                ready: true,
                not_before: None,
                retry_after: None,
            },
            after: Vec::new(),
            when: Vec::new(),
            fifo: deliver::FifoCheck {
                head: true,
                blocker: None,
            },
            agent: deliver::AgentCheck {
                present: true,
                ended: false,
            },
            gate: deliver::GateCheck {
                provider_start_pending: false,
                gate: DeliveryGate::Done,
                status: Some(AgentStatus::Idle),
                compacting: false,
                open: true,
                resume_recovered: None,
                next_wake_at: None,
            },
            hold: None,
            ask: deliver::AskCheck {
                waiting: false,
                force: false,
                permission_review: false,
                turn_ended: false,
            },
            pane: deliver::PaneCheck {
                present: true,
                pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_3")),
            },
        };

        let message = steer_failure(&check, "@claude", &message_id);

        assert!(message.contains("recent delivery attempt"), "{message}");
        assert!(!message.contains("ready: delivery conditions pass"));

        check.after.push(deliver::AfterConditionCheck {
            address: "@planner".to_owned(),
            met: false,
            met_at: None,
            agent_present: false,
            status: None,
        });
        assert!(!check.passes());
        assert_eq!(
            render_verdict(&check.verdict(), "@claude", None, Timestamp::now(), false),
            "waiting on @planner to finish (@planner not running)"
        );

        check.schedule.ready = true;
        check.after.clear();
        check.agent.present = false;
        check.gate.open = false;
        assert_eq!(
            delivery_action_hint(&check.verdict(), &message_id, "@claude"),
            Some("force now: rimz message steer msg_00000001".to_owned())
        );
        check.expiry = deliver::ExpiryCheck {
            expired: true,
            expires_at: Some(Timestamp::UNIX_EPOCH),
        };
        check.ask.waiting = true;
        check.agent.present = false;
        assert!(
            steer_failure(&check, "@claude", &message_id)
                .starts_with("expired: automatic command valid for 10m")
        );
        assert_eq!(
            delivery_action_hint(&check.verdict(), &message_id, "@claude"),
            None
        );

        // A message queued behind a held head shows the hold and offers no `force now`.
        check.expiry.expired = false;
        check.ask.waiting = false;
        check.agent.present = true;
        check.gate.open = true;
        check.fifo = deliver::FifoCheck {
            head: false,
            blocker: Some(MessageId::parse("msg_0000000000000002").unwrap()),
        };
        let mut rendered = Vec::new();
        render_delivery_check(
            &mut rendered,
            &message_id,
            &check,
            "",
            "@claude",
            Timestamp::now(),
        )
        .unwrap();
        let rendered = String::from_utf8(rendered).unwrap();
        assert!(rendered.contains("force now"), "{rendered}");
        check.hold = Some(rimz::agents::ModelHold::Unconfirmed {
            until: Timestamp::now(),
        });
        let mut rendered = Vec::new();
        render_delivery_check(
            &mut rendered,
            &message_id,
            &check,
            "",
            "@claude",
            Timestamp::now(),
        )
        .unwrap();
        let rendered = String::from_utf8(rendered).unwrap();
        assert!(!rendered.contains("force now"), "{rendered}");
        assert!(
            rendered.contains("waiting for the account's usage read"),
            "{rendered}"
        );
    }

    #[test]
    fn receiver_gone_names_a_surviving_audit_record() {
        let now = Timestamp::from_second(120).expect("fixed now");
        let receiver = rimz::testkit::agent_state(
            "codex",
            "sess-resumed",
            Timestamp::from_second(60).expect("fixed last seen"),
        );

        assert_eq!(
            render_verdict(
                &deliver::DeliveryVerdict::ReceiverGone,
                "@coder#lane",
                Some(&receiver),
                now,
                false,
            ),
            "stuck: receiver @coder#lane is gone; its session record survives (last seen 1m ago (1970-01-01T00:01:00Z)), but no live process claims it; try `rimz agents resume`"
        );
        assert_eq!(
            render_verdict(
                &deliver::DeliveryVerdict::ReceiverGone,
                "@coder#lane",
                None,
                now,
                false,
            ),
            "stuck: receiver @coder#lane is gone"
        );
    }
}
