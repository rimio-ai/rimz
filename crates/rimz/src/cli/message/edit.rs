use super::*;

pub(super) fn edit_from_flags(flags: EditFlags) -> Result<MessageEdit> {
    let EditFlags {
        text,
        file,
        on,
        schedule,
        no_schedule,
        force,
        no_force,
        smart_compact,
        no_smart_compact,
    } = flags;
    let text = match (text, file) {
        (Some(text), None) => Some(resolve_message(&[text], None, None)?),
        (None, Some(path)) => Some(resolve_message(&[], Some(path.as_path()), None)?),
        (None, None) => None,
        (Some(_), Some(_)) => unreachable!("clap enforces --text/--file conflicts"),
    };
    let machine_config = crate::cli::machine_config();
    let now = Timestamp::now().to_zoned_datetime(machine_config.time_zone());
    let not_before = if no_schedule {
        Some(None)
    } else {
        schedule
            .as_deref()
            .map(|raw| parse_schedule_at(raw, &now).map_err(anyhow::Error::msg))
            .transpose()?
            .map(Some)
    };
    let force = force.then_some(true).or_else(|| no_force.then_some(false));
    let auto_compact = smart_compact
        .map(Some)
        .or_else(|| no_smart_compact.then_some(None));
    Ok(MessageEdit {
        text,
        gate: on,
        not_before,
        force,
        auto_compact,
    })
}

pub(super) fn edit_message(
    token: MessageToken,
    flags: EditFlags,
    globals: &GlobalFlags,
) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let (workspace, store) = (&ctx.workspace, &ctx.store);
    let Some(message_id) = named_message(store, &token)? else {
        bail!("message {token} not found");
    };
    let shown = message_id.shown();
    let edit = edit_from_flags(flags)?;
    let fields = edit.changed_fields();
    if fields.is_empty() {
        bail!("nothing to edit; pass --text, --file, --on, --schedule, or another edit flag");
    }
    match store.edit_message(&message_id, edit, &workspace.session_name)? {
        EditOutcome::Edited(_) => {
            #[expect(clippy::print_stdout, reason = "command result")]
            {
                println!("edited {shown} ({})", fields.join(", "));
            }
            Ok(())
        }
        EditOutcome::NotOpen(MessageStatus::Claimed) => {
            bail!("{shown} delivery in progress; retry in a moment")
        }
        EditOutcome::NotOpen(status) if status.is_terminal() => {
            bail!("{shown} is {status}; use `rimz message requeue {shown}`")
        }
        EditOutcome::NotOpen(status) => {
            bail!("{shown} is {status}; only queued messages can be edited")
        }
        EditOutcome::NotFound => bail!("message {token} not found"),
    }
}

pub(super) fn push_queued_message(
    token: MessageToken,
    policy: deliver::DeliveryPolicy,
    globals: &GlobalFlags,
) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let (workspace, store) = (&ctx.workspace, &ctx.store);
    let Some(message_id) = named_message(store, &token)? else {
        bail!("message {token} not found");
    };
    let shown = message_id.shown();
    let messages = store.list_messages()?;
    let Some(record) = messages
        .iter()
        .find(|record| record.message_id == message_id)
    else {
        if let Some(history) = store
            .list_message_history()?
            .into_iter()
            .find(|record| record.message_id == message_id)
        {
            bail!(
                "{shown} is {}; use `rimz message requeue {shown}`",
                history.status
            );
        }
        bail!("message {token} not found");
    };
    match record.status {
        MessageStatus::Queued => {}
        MessageStatus::Claimed => bail!("{shown} delivery in progress; retry in a moment"),
        status if status.is_terminal() => {
            bail!("{shown} is {status}; use `rimz message requeue {shown}`")
        }
        status => bail!("{shown} is {status}; only queued messages can be steered"),
    }
    let snapshot = ctx.fold_agent_context(ctx.resolution_snapshot()?);
    let label = message_target_for_record(record, &snapshot);
    let delivered =
        deliver::deliver_one_report(workspace, store, &message_id, globals.mux, policy)?;
    if let deliver::DeliveryReport::Sent { interrupt } = delivered {
        let named = rimz::address::handle_with_name(&label, record.agent_name.as_deref());
        #[expect(clippy::print_stdout, reason = "command result")]
        {
            println!("sent to {named} ({shown})");
        }
        send::report_interrupt_confirmation(&label, &named, interrupt);
        return Ok(());
    }
    let parked = match &delivered {
        deliver::DeliveryReport::Refused(deliver::DeliveryVerdict::TypingHeld { until }) => {
            Some(rimz::message::dispatch::ParkReason::TypingHeld { until: *until })
        }
        deliver::DeliveryReport::Refused(deliver::DeliveryVerdict::ProviderStarting) => {
            Some(rimz::message::dispatch::ParkReason::ProviderStarting)
        }
        deliver::DeliveryReport::Refused(deliver::DeliveryVerdict::WakeRefused { next_at }) => {
            Some(rimz::message::dispatch::ParkReason::WakeRefused { next_at: *next_at })
        }
        deliver::DeliveryReport::InterruptWithheld { cause, pressed } => {
            Some(rimz::message::dispatch::ParkReason::InterruptWithheld {
                cause,
                pressed: *pressed,
            })
        }
        _ => None,
    };
    if let Some(reason) = parked {
        let outcome = rimz::message::dispatch::DispatchOutcome {
            label,
            name: record.agent_name.clone(),
            message_id,
            status: rimz::message::dispatch::DispatchStatus::Queued {
                reason: Some(reason),
            },
        };
        if let Some(line) =
            send::render_dispatch_outcome(rimz::message::DeliveryKind::Steer, &outcome)
        {
            writeln!(render::out(), "{line}")?;
        }
        return Ok(());
    }
    // The snapshot cannot see the hosting lookup, so a lookup wait names its own cause.
    if let deliver::DeliveryReport::Refused(
        verdict @ (deliver::DeliveryVerdict::NotHosted { .. } | deliver::DeliveryVerdict::NoPane),
    ) = &delivered
    {
        bail!(
            "{}",
            render_verdict(verdict, &label, None, Timestamp::now(), false)
        );
    }
    let messages = store.list_messages()?;
    let Some(record) = messages
        .iter()
        .find(|record| record.message_id == message_id)
    else {
        bail!("message {shown} is no longer queued");
    };
    let check = deliver::explain(
        record,
        &messages,
        &snapshot,
        Timestamp::now(),
        &rimz::harness::CardStatus::new(store),
    );
    bail!("{}", steer_failure(&check, &label, &message_id))
}

pub(super) fn requeue_message(
    token: MessageToken,
    flags: EditFlags,
    globals: &GlobalFlags,
) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let (workspace, store) = (&ctx.workspace, &ctx.store);
    let Some(message_id) = named_message(store, &token)? else {
        bail!("message {token} not found");
    };
    let shown = message_id.shown();
    let record = if let Some(record) = store
        .list_message_history()?
        .into_iter()
        .find(|record| record.message_id == message_id)
    {
        record
    } else if let Some(record) = store
        .list_messages()?
        .into_iter()
        .find(|record| record.message_id == message_id)
    {
        record
    } else if projected_messages(store)?
        .into_iter()
        .any(|row| row.message_id == message_id)
    {
        bail!("message {shown} content is not retained; send a new message instead");
    } else {
        bail!("message {token} not found");
    };
    if record.soft_compact == Some(rimz::store::message::SoftCompactStep::WrapUp) {
        bail!("{shown} is a steer-only smart-compaction reminder and is never requeued");
    }
    if !record.status.is_terminal() {
        if matches!(
            record.status,
            MessageStatus::Queued | MessageStatus::Claimed
        ) {
            bail!("{shown} is still queued; use `rimz message edit` or `rimz message steer`");
        }
        bail!(
            "{shown} is {}; wait for it to finish before requeueing",
            record.status
        );
    }
    if record.text.is_empty() {
        bail!("message {shown} content is not retained; send a new message instead");
    }
    let edit = edit_from_flags(flags)?;
    let mut copy = MessageRecord::requeue_from(&record);
    edit.apply(&mut copy);
    let new_id = copy.message_id.shown();
    store.queue_message(&copy, &workspace.session_name)?;
    let snapshot = store.snapshot_cached().context("reading agent snapshot")?;
    let label = message_target_for_record(&copy, &snapshot);
    #[expect(clippy::print_stdout, reason = "command result")]
    {
        println!(
            "queued for {} ({new_id})  (from {shown})",
            rimz::address::handle_with_name(&label, copy.agent_name.as_deref())
        );
    }
    Ok(())
}

pub(super) fn message_target_for_record(
    record: &MessageRecord,
    snapshot: &SidebarSnapshot,
) -> String {
    let row = MessageListRow::from_record(record.clone());
    let agents = rimz::address::addressable_agents(snapshot);
    let lane = row.channel.as_ref().map(rimz::ids::LaneName::as_str);
    scoped_handle(message_target(&row, &agents), lane)
}

pub(super) fn cancel_messages(tokens: Vec<MessageToken>, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let (workspace, store) = (&ctx.workspace, &ctx.store);
    let mut failed = false;
    for token in tokens {
        let message_id = named_message(store, &token)?;
        if let Some(message_id) = message_id
            && store.cancel_message(&message_id, &workspace.session_name, "cancel")?
        {
            #[expect(clippy::print_stdout, reason = "command result")]
            {
                println!("canceled {}", message_id.shown());
            }
        } else {
            failed = true;
            #[expect(clippy::print_stdout, reason = "command result")]
            {
                println!("{token} cannot be canceled");
            }
        }
    }
    if failed {
        std::process::exit(1);
    }
    Ok(())
}

pub(super) fn clear_messages(
    target: Option<String>,
    worktree: Option<String>,
    channel_flag: Option<String>,
    globals: &GlobalFlags,
) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let (workspace, store) = (&ctx.workspace, &ctx.store);
    let snapshot = ctx.cached_snapshot()?;
    let channel = ctx.channel().map(rimz::ids::LaneName::as_str);
    if let Some(target) = target {
        rimz::address::require_mention(&target)?;
        let agent = crate::cli::resolve_agent_one(
            store,
            &snapshot,
            &target,
            worktree.as_deref().or(channel_flag.as_deref()),
            &ctx.address_context(),
        )?;
        let canceled = store.clear_messages_matching(
            |message| message.same_agent_card(agent),
            &workspace.session_name,
        )?;
        print_canceled_summary(&format!("for {target}"), &canceled);
        return Ok(());
    }
    let lane = worktree
        .as_deref()
        .or(channel_flag.as_deref())
        .or(channel)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "message clear needs an @agent target or scoped channel; pass --channel NAME or run from a RimZ channel"
            )
        })?;
    let selector = LaneSelector::parse(Some(lane));
    let canceled = match selector.name().filter(|_| !selector.is_trunk()) {
        Some(name) => store.clear_messages_matching(
            |message| message.channel.as_ref() == Some(name),
            &workspace.session_name,
        )?,
        None => store.clear_messages_matching(
            |message| selector.holds_record(message.channel.as_ref()),
            &workspace.session_name,
        )?,
    };
    let lane = selector.label();
    print_canceled_summary(&format!("in #{lane}"), &canceled);
    Ok(())
}

pub(super) fn print_canceled_summary(scope: &str, canceled: &[MessageRecord]) {
    let ids: Vec<String> = canceled
        .iter()
        .map(|message| message.message_id.shown())
        .collect();
    #[expect(clippy::print_stdout, reason = "final user-facing message")]
    {
        if ids.is_empty() {
            println!("canceled 0 message(s) {scope}");
        } else {
            println!(
                "canceled {} message(s) {scope}: {}",
                ids.len(),
                ids.join(", ")
            );
        }
    }
}

pub(super) fn deliver_message(message_id: MessageId, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let (workspace, store) = (&ctx.workspace, &ctx.store);
    // Settle so the agent's state stabilizes after the hook fired; the ordered check below is the
    // decision.
    std::thread::sleep(rimz::message::settle_duration_from_env());
    deliver::deliver_one_report(
        workspace,
        store,
        &message_id,
        globals.mux,
        deliver::DeliveryPolicy::Boundary,
    )?;
    Ok(())
}

pub(super) fn sweep_messages(
    workspace_id: Option<WorkspaceId>,
    globals: &GlobalFlags,
) -> Result<()> {
    let nudge = |store: &rimz::Store| {
        if let Err(error) = rimz::hook_drain::nudge(store, 0) {
            tracing::warn!(%error, "could not wake hook drainer for held messages");
        }
    };
    if let Some(workspace_id) = workspace_id {
        let ctx = Ctx::for_workspace(workspace_id, globals.mux)?;
        deliver::sweep(&ctx.workspace, &ctx.store, globals.mux, || {
            nudge(&ctx.store)
        })?;
        return Ok(());
    }
    let workspace =
        rimz::workspace::WorkspaceResolver::resolve_participant(".", globals.root.clone())
            .context("resolving current workspace")?;
    let store = crate::cli::open_existing_store(&workspace)?.with_context(|| {
        format!(
            "{}; nothing to sweep",
            super::super::no_room(format_args!("at {}", workspace.project_root.display()))
        )
    })?;
    deliver::sweep(&workspace, &store, globals.mux, || nudge(&store))?;
    Ok(())
}
