//! `rimz message` — parse command input, call message domain, and render output.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use jiff::Timestamp;
use serde::Serialize;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(super) use super::Ctx;
use super::GlobalFlags;
use super::address;
use super::select;
use super::send::{self, SendFlags, resolve_message};
use super::usage::{UsageError, shell_command};
use crate::cli::render;
use rimz::address::LaneSelector;
use rimz::agents::AgentState;
use rimz::ids::{
    AgentKind, AgentSessionId, LaneName, MessageId, MessageToken, PaneId, WorkspaceId,
};
use rimz::message::deliver;
use rimz::message::dispatch::WhenRequest;
use rimz::message::parse_schedule_at;
use rimz::store::event::{EventEnvelope, EventKind, MessageEventPayload};
use rimz::store::message::{
    AfterCondition, AutoCompact, DeliveryGate, MessageBody, MessageRecord, MessageSender,
    MessageStatus, WhenCondition,
};
use rimz::store::snapshot::SidebarSnapshot;
use rimz::store::{writer::EditOutcome, writer::MessageEdit};

const LONG_ABOUT: &str = r#"Send text to an agent, and manage what you have sent.

  rimz message @coder "rebase first"             now if free, else at turn end
  rimz message --steer @coder "use the cache"    type into its running turn
  rimz message --interrupt @coder "stop"         stop its turn, then type
  rimz message --reply-wanted @coder "landed?"   ask for a message back
  rimz message                                   what you sent in this lane
  rimz message show msg_89abcdef                 why a message has not landed"#;

#[derive(Debug, Args)]
#[command(
    about = "Send text to an agent, and manage what you have sent",
    long_about = LONG_ABOUT,
    override_usage = "rimz message <TARGET> <TEXT> [OPTIONS]\n       rimz message <COMMAND>"
)]
pub struct MessageArgs {
    #[command(subcommand)]
    command: Option<MessageSubcmd>,
    /// Agent mention (`@handle`, `@leader`, `@me`, `@all`, or `@handle#lane`) for the bare
    /// message form, or `-` to read one address per line from stdin; with `--filter`, the message
    /// instead.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::message_targets
    ))]
    target: Option<String>,
    /// The message, as one quoted argument. Omit it and pass `--stdin` or
    /// `--file` to deliver external contents verbatim.
    text: Option<String>,
    /// Which turn outcomes release a parked message: `done` (the default) after a turn that
    /// succeeded or went idle, `any` after a failed turn too.
    #[arg(long, value_parser = parse_gate, conflicts_with = "steer")]
    on: Option<DeliveryGate>,
    /// Write into the live turn now instead of parking for a turn boundary.
    #[arg(long, conflicts_with_all = ["schedule", "on"])]
    steer: bool,
    /// Stop the agent's running turn with its interrupt key, wait up to 5s for the stop, then type
    /// the text and send it at once. A resting agent gets no key.
    #[arg(long, conflicts_with_all = ["steer", "on", "schedule", "after", "when"])]
    interrupt: bool,
    /// Park the message until at least this duration or configured-zone `HH:MM`.
    #[arg(long, value_name = "DUR|HH:MM", conflicts_with = "steer")]
    schedule: Option<String>,
    /// Hold delivery until this agent finishes its queued work (repeatable; all must finish).
    #[arg(long, value_name = "ADDR", conflicts_with = "steer")]
    after: Vec<String>,
    /// Hold delivery until an agent stays in a status for a duration (repeatable; all must match).
    #[arg(long, value_name = "'ADDR STATUS DUR'", conflicts_with = "steer")]
    #[arg(value_parser = parse_when_request)]
    when: Vec<WhenRequest>,
    /// Withdraw the message, unsent and without a notice, if it is still queued this long after
    /// sending (`30s`, `10m`, `2h`, `1d`).
    #[arg(long, value_name = "DUR", value_parser = parse_ttl, conflicts_with_all = ["steer", "interrupt"])]
    ttl: Option<std::time::Duration>,
    /// Withdraw the message, unsent and without a notice, if the agent takes any other prompt
    /// before it is delivered.
    #[arg(long, conflicts_with_all = ["steer", "interrupt"])]
    unless_prompted: bool,
    /// Send to the agents matching `field=value` terms, as `agents list --filter` reads
    /// them; repeatable, `--filter help` lists fields.
    #[arg(
        long = "filter",
        value_name = "QUERY",
        add = clap_complete::ArgValueCompleter::new(crate::cli::complete::filter_terms)
    )]
    filters: Vec<String>,
    #[command(flatten)]
    send: SendFlags,
}

fn parse_ttl(raw: &str) -> std::result::Result<std::time::Duration, String> {
    rimz::utils::time::parse_compact_duration(raw).map_err(|err| err.to_string())
}

#[derive(Debug, Subcommand)]
enum MessageSubcmd {
    /// List message records for the current lane: the conversation, newest first.
    List(ListArgs),
    /// Show one message record with timeline and delivery diagnosis.
    #[command(alias = "status")]
    Show {
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::all_message_ids
        ))]
        message_id: MessageToken,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change a queued message.
    Edit {
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::queued_message_ids
        ))]
        message_id: MessageToken,
        #[command(flatten)]
        edit: EditFlags,
    },
    /// Deliver a queued message now.
    Steer {
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::queued_message_ids
        ))]
        message_id: MessageToken,
        /// Type the text into the pane even while a prompt is open there. The prompt receives the
        /// keystrokes.
        #[arg(long)]
        force: bool,
    },
    /// Stop the agent's running turn, wait up to 5s for the stop, then type a queued message and
    /// send it at once.
    Interrupt {
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::queued_message_ids
        ))]
        message_id: MessageToken,
        /// Also cancel a native prompt waiting for input.
        #[arg(long)]
        force: bool,
    },
    /// Queue a new copy of a finished message.
    Requeue {
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::all_message_ids
        ))]
        message_id: MessageToken,
        #[command(flatten)]
        edit: EditFlags,
    },
    /// Cancel queued messages; the record is kept.
    #[command(alias = "remove")]
    Cancel {
        #[arg(
            value_name = "MESSAGE_ID",
            num_args = 1..,
            required = true,
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::queued_message_ids)
        )]
        message_ids: Vec<MessageToken>,
    },
    /// Cancel open messages for an agent, or in the scoped channel.
    Clear {
        /// Optional agent address whose open messages are canceled.
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::message_targets
        ))]
        target: Option<String>,
        /// Cancel open messages in this worktree or lane.
        #[arg(
            long,
            conflicts_with = "channel",
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::worktrees)
        )]
        worktree: Option<String>,
        /// Cancel open messages in this channel.
        #[arg(
            long,
            value_name = "NAME",
            conflicts_with = "worktree",
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::channels)
        )]
        channel: Option<String>,
    },
    /// Deliver one queued message. Spawned by lifecycle hooks.
    #[command(hide = true)]
    Deliver {
        #[arg(long)]
        message_id: MessageId,
    },
    /// Deliver due scheduled messages and cross-agent triggers.
    #[command(hide = true)]
    Sweep {
        /// Open the recorded room by id instead of resolving the current directory.
        #[arg(long)]
        workspace_id: Option<WorkspaceId>,
    },
}

#[derive(Debug, Default, Args)]
struct ListArgs {
    /// Emit JSON.
    #[arg(long)]
    json: bool,
    /// Include every channel and archived messages.
    #[arg(long)]
    all: bool,
    /// Include system traffic: waits, signals, subagent digests, stage notices, automatic
    /// compaction commands, and --no-from text.
    #[arg(long)]
    system: bool,
    /// Exact status filter.
    #[arg(long, value_name = "STATUS", value_parser = parse_status)]
    status: Option<MessageStatus>,
    /// Filter by channel name.
    #[arg(
        long,
        value_name = "NAME",
        add = clap_complete::ArgValueCandidates::new(crate::cli::complete::channels)
    )]
    channel: Option<String>,
    /// Max rows to show, newest first; machine repeats fold. With --json, count messages
    /// instead of rows. 0 lists all.
    #[arg(long, value_name = "N")]
    limit: Option<usize>,
    /// Optional target filter.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::message_targets
    ))]
    target: Option<String>,
}

#[derive(Debug, Args)]
struct EditFlags {
    /// Replace the message text.
    #[arg(long, value_name = "TEXT", conflicts_with = "file")]
    text: Option<String>,
    /// Replace the message text from a file.
    #[arg(long, value_name = "PATH", conflicts_with = "text")]
    file: Option<PathBuf>,
    /// Deliver after a successful/idle turn (`done`) or after success/idle/failure (`any`).
    #[arg(long, value_parser = parse_gate)]
    on: Option<DeliveryGate>,
    /// Park the message until at least this duration or configured-zone `HH:MM`.
    #[arg(long, value_name = "DUR|HH:MM", conflicts_with = "no_schedule")]
    schedule: Option<String>,
    /// Clear the earliest-delivery floor.
    #[arg(long, conflicts_with = "schedule")]
    no_schedule: bool,
    /// Type the text into the pane even while a prompt is open there. The prompt receives the
    /// keystrokes.
    #[arg(long, conflicts_with = "no_force")]
    force: bool,
    /// Hold delivery while a prompt is open, as by default.
    #[arg(long, conflicts_with = "force")]
    no_force: bool,
    /// Compact first when context is at least this full.
    #[arg(long, value_name = "PCT|TOKENS", value_parser = AutoCompact::parse, conflicts_with = "no_smart_compact")]
    smart_compact: Option<AutoCompact>,
    /// Clear smart compact.
    #[arg(long, conflicts_with = "smart_compact")]
    no_smart_compact: bool,
}

impl MessageArgs {
    /// Whether this command forwards to the host wrapper when run inside a mount view.
    pub(super) fn forward_spec(&self) -> Option<super::ForwardSpec> {
        if self.command.is_some() {
            return None;
        }
        if self.target.is_none() && self.filters.is_empty() {
            return None;
        }
        let wants_stdin = self.send.stdin || self.target.as_deref() == Some("-");
        let warn_ignored_stdin = !wants_stdin
            && self.filters.is_empty()
            && self
                .target
                .as_deref()
                .is_some_and(|target| target.starts_with('@') || target.contains(':'));
        Some(super::ForwardSpec {
            wants_stdin,
            warn_ignored_stdin,
            ..super::ForwardSpec::standard()
        })
    }
}

pub fn run(mut args: MessageArgs, globals: &GlobalFlags) -> Result<()> {
    if let Some(worktree) = &mut args.send.worktree {
        let path = std::path::Path::new(worktree.as_str());
        if path.is_absolute() {
            *worktree = rimz::sandbox::map_caller_path(path).display().to_string();
        }
    }
    let references = Vec::from_iter(args.target.clone());
    if select::selects(&references, &args.filters) {
        if args.command.is_some() {
            // Clap read the text as a subcommand's name: after `--` it reads none.
            return Err(UsageError::new(
                "a selection takes no subcommand; to send text that starts with `-` or names one, put it after `--`: rimz message --filter <QUERY> -- <TEXT>".to_owned(),
            )
            .into());
        }
        return send_selected(args, globals);
    }
    if args.target.is_none() {
        targetless_send(&args)?;
    }
    match args.command {
        Some(MessageSubcmd::List(args)) => list_messages(args, globals),
        Some(MessageSubcmd::Show { message_id, json }) => show_message(message_id, json, globals),
        Some(MessageSubcmd::Edit { message_id, edit }) => edit_message(message_id, edit, globals),
        Some(MessageSubcmd::Steer { message_id, force }) => push_queued_message(
            message_id,
            deliver::DeliveryPolicy::Steer { force },
            globals,
        ),
        Some(MessageSubcmd::Interrupt { message_id, force }) => push_queued_message(
            message_id,
            deliver::DeliveryPolicy::Interrupt { force },
            globals,
        ),
        Some(MessageSubcmd::Requeue { message_id, edit }) => {
            requeue_message(message_id, edit, globals)
        }
        Some(MessageSubcmd::Cancel { message_ids }) => cancel_messages(message_ids, globals),
        Some(MessageSubcmd::Clear {
            target,
            worktree,
            channel,
        }) => clear_messages(target, worktree, channel, globals),
        Some(MessageSubcmd::Deliver { message_id }) => deliver_message(message_id, globals),
        Some(MessageSubcmd::Sweep { workspace_id }) => sweep_messages(workspace_id, globals),
        None => {
            let Some(target) = args.target.as_ref() else {
                return list_messages(ListArgs::default(), globals);
            };
            let target = target.to_owned();
            if !target.starts_with('@') && !target.contains(':') {
                if target.starts_with("msg_") {
                    return Err(UsageError::new(format!(
                        "did you mean `rimz message show {target}`?"
                    ))
                    .into());
                }
                // Clap has already matched every real subcommand, so the word is
                // one of two mistakes. Text behind it makes the intent a send,
                // and the fix is the one word `require_mention` names; a bare
                // word with nothing to deliver is a mistyped subcommand.
                if args.text.is_some() || args.send.stdin || args.send.file.is_some() {
                    rimz::address::require_mention(&target)
                        .map_err(|err| UsageError::new(err.to_string()))?;
                }
                return Err(UsageError::new(format!(
                    "unknown subcommand `{target}`; expected list, show <id>, edit <id>, steer <id>, interrupt <id>, requeue <id>, cancel <id>..., clear [target], or an @agent target"
                )).into());
            }
            let send = args.send;
            let piped = if send.stdin {
                send::read_stdin_prompt()?
            } else {
                send::warn_ignored_stdin();
                None
            };
            let text = args.text.into_iter().collect();
            if args.interrupt {
                send_message(target, SendKind::Interrupt, send, text, piped, globals)
            } else if args.steer {
                send_message(target, SendKind::Steer, send, text, piped, globals)
            } else {
                send_message(
                    target,
                    SendKind::Boundary {
                        gate: args.on.unwrap_or(DeliveryGate::Done),
                        schedule: args.schedule,
                        after: args.after,
                        when: args.when,
                        ttl: args.ttl,
                        unless_prompted: args.unless_prompted,
                    },
                    send,
                    text,
                    piped,
                    globals,
                )
            }
        }
    }
}

const DEFAULT_MESSAGE_LIST_LIMIT: usize = 200;

/// A send to the agents `--filter` or stdin selects: with `--filter` the one
/// positional is the text; with `-` the body comes inline or from `--file`,
/// since stdin carries the addresses.
fn send_selected(args: MessageArgs, globals: &GlobalFlags) -> Result<()> {
    if select::filter_help(&args.filters)? {
        return Ok(());
    }
    let from_stdin = args.filters.is_empty();
    let (references, text) = if from_stdin {
        (Vec::from_iter(args.target), args.text)
    } else {
        if args.text.is_some() {
            return Err(UsageError::new(
                "--filter names the recipients, so message takes only the text: rimz message --filter <QUERY> <TEXT>".to_owned(),
            )
            .into());
        }
        (Vec::new(), args.target)
    };
    if from_stdin && args.send.stdin {
        return Err(UsageError::new(
            "`-` reads the recipients' addresses from stdin, so the body cannot come from --stdin too; pass it inline or with --file".to_owned(),
        )
        .into());
    }
    if from_stdin && text.is_none() && args.send.file.is_none() {
        return Err(UsageError::new(
            "`-` reads the recipients' addresses from stdin; pass the body inline or with --file"
                .to_owned(),
        )
        .into());
    }
    if args.send.create {
        return Err(UsageError::new(
            "--create launches an agent for an address that matches none; it does not apply to --filter or `-`".to_owned(),
        )
        .into());
    }
    let piped = if args.send.stdin {
        send::read_stdin_prompt()?
    } else {
        None
    };
    let ctx = Ctx::open(globals)?;
    let flags = select::TargetFlags {
        references: &references,
        filters: &args.filters,
        all: args.send.all,
        room: false,
    };
    let select::Targets::Selected(selected) = select::select_targets(&ctx, "message", flags)?
    else {
        return Ok(());
    };
    let mode = if args.interrupt {
        SendKind::Interrupt
    } else if args.steer {
        SendKind::Steer
    } else {
        SendKind::Boundary {
            gate: args.on.unwrap_or(DeliveryGate::Done),
            schedule: args.schedule,
            after: args.after,
            when: args.when,
            ttl: args.ttl,
            unless_prompted: args.unless_prompted,
        }
    };
    let text = text.into_iter().collect();
    send_message_to(
        Recipients::Selected(selected),
        mode,
        args.send,
        text,
        piped,
        globals,
    )
}

fn targetless_send(args: &MessageArgs) -> Result<()> {
    let MessageArgs {
        command: _,
        target: _,
        text: _,
        filters: _,
        on,
        steer,
        interrupt,
        schedule,
        after,
        when,
        ttl,
        unless_prompted,
        send:
            SendFlags {
                worktree,
                channel,
                force,
                all,
                create,
                smart_compact,
                file,
                stdin,
                no_from,
                reply_wanted,
            },
    } = args;
    let send_only = [
        (on.is_some(), "--on <ON>"),
        (*steer, "--steer"),
        (*interrupt, "--interrupt"),
        (schedule.is_some(), "--schedule <DUR|HH:MM>"),
        (!after.is_empty(), "--after <ADDR>"),
        (!when.is_empty(), "--when <'ADDR STATUS DUR'>"),
        (ttl.is_some(), "--ttl <DUR>"),
        (*unless_prompted, "--unless-prompted"),
        (worktree.is_some(), "--worktree <WORKTREE>"),
        (*force, "--force"),
        (*create, "--create"),
        (smart_compact.is_some(), "--smart-compact <PCT|TOKENS>"),
        (file.is_some(), "--file <PATH>"),
        (*stdin, "--stdin"),
        (*no_from, "--no-from"),
        (*reply_wanted, "--reply-wanted"),
    ];
    if let Some((_, flag)) = send_only.into_iter().find(|(given, _)| *given) {
        return Err(UsageError::new(format!(
            "{flag} needs a target and text: rimz message {flag} @agent \"text\"\nto list messages: rimz message list"
        )).into());
    }
    let mut list = vec!["rimz", "message", "list"];
    if let Some(channel) = channel {
        list.extend(["--channel", channel]);
    }
    if *all {
        list.push("--all");
    }
    let explanation = if channel.is_some() {
        "--channel here restricts recipients. for one lane's messages"
    } else if *all {
        "--all here fans a send out. for every lane's messages"
    } else {
        return Ok(());
    };
    Err(UsageError::new(format!("{explanation}: {}", shell_command(list))).into())
}

mod dispatch;
mod edit;
mod list;
mod show;

use dispatch::*;
use edit::*;
use list::*;
use show::*;

/// The message a typed id names: a stored id as typed, read nowhere, which each command then
/// looks up as it always has; else the newest record `rimz message list` projects whose shown
/// form matches.
fn named_message(store: &rimz::Store, token: &MessageToken) -> Result<Option<MessageId>> {
    if let Ok(id) = MessageId::parse(&token.to_string()) {
        return Ok(Some(id));
    }
    Ok(token
        .newest(
            projected_messages(store)?
                .iter()
                .map(|message| &message.message_id),
        )
        .cloned())
}

pub(crate) fn parse_gate(raw: &str) -> std::result::Result<DeliveryGate, String> {
    match raw {
        "done" => Ok(DeliveryGate::Done),
        "any" => Ok(DeliveryGate::Any),
        other => Err(format!(
            "unknown delivery gate `{other}`; expected done or any"
        )),
    }
}

fn parse_when_request(expression: &str) -> std::result::Result<WhenRequest, String> {
    let fields = expression.split_whitespace().collect::<Vec<_>>();
    let [address, status, duration] = fields.as_slice() else {
        return Err(format!(
            "invalid --when `{expression}`; use `@handle <status> <duration>` (for example `@coder idle 58m`)"
        ));
    };
    rimz::address::require_mention(address).map_err(|err| err.to_string())?;
    Ok(WhenRequest {
        address: (*address).to_owned(),
        status: rimz::message::parse_when_status(status)?,
        dwell_secs: rimz::message::parse_when_duration(duration)?,
        expression: expression.to_owned(),
    })
}

fn parse_status(raw: &str) -> std::result::Result<MessageStatus, String> {
    match raw {
        "queued" | "pending" => Ok(MessageStatus::Queued),
        "claimed" => Ok(MessageStatus::Claimed),
        "sent" => Ok(MessageStatus::Sent),
        "delivered" => Ok(MessageStatus::Delivered),
        "timed_out" => Ok(MessageStatus::TimedOut),
        "errored" => Ok(MessageStatus::Errored),
        "canceled" | "cancelled" | "removed" => Ok(MessageStatus::Canceled),
        "abandoned" => Ok(MessageStatus::Abandoned),
        "expired" => Ok(MessageStatus::Expired),
        "archived" => Ok(MessageStatus::Archived),
        other => Err(format!(
            "unknown message status `{other}`; expected queued, claimed, sent, delivered, timed_out, errored, canceled, abandoned, expired, archived"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};

    use crate::cli::Cli;

    fn help_of(subcommand: &[&str]) -> String {
        let argv = ["rimz", "message"]
            .into_iter()
            .chain(subcommand.iter().copied())
            .chain(["--help"]);
        Cli::command()
            .try_get_matches_from(argv)
            .expect_err("--help exits through clap")
            .to_string()
    }

    fn one_line(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn message_help_opens_with_examples_that_parse() {
        let help = help_of(&[]);
        assert!(
            help.starts_with("Send text to an agent, and manage what you have sent.\n\n"),
            "{help}"
        );
        assert!(
            help.contains(
                "Usage: rimz message <TARGET> <TEXT> [OPTIONS]\n       rimz message <COMMAND>\n"
            ),
            "{help}"
        );
        let examples = help
            .lines()
            .filter_map(|line| line.strip_prefix("  rimz message"))
            .map(|rest| format!("rimz message{}", rest.split("  ").next().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(examples.len(), 6, "{help}");
        for example in examples {
            let words = shlex::split(&example).unwrap();
            Cli::try_parse_from(words).unwrap_or_else(|err| panic!("`{example}`: {err}"));
        }
    }

    #[test]
    fn message_flag_helps_state_what_the_flags_do() {
        const FORCE: &str = "Type the text into the pane even while a prompt is open there. The prompt receives the keystrokes";
        let send = one_line(&help_of(&[]));
        let interrupt = one_line(&help_of(&["interrupt"]));
        let steer = one_line(&help_of(&["steer"]));
        let edit = one_line(&help_of(&["edit"]));
        let list = one_line(&help_of(&["list"]));
        for (help, wanted) in [
            (
                &send,
                "Stop the agent's running turn with its interrupt key, wait up to 5s for the stop",
            ),
            (
                &interrupt,
                "wait up to 5s for the stop, then type a queued message and send it at once",
            ),
            (&send, FORCE),
            (&steer, FORCE),
            (&edit, FORCE),
            (
                &list,
                "stage notices, automatic compaction commands, and --no-from text",
            ),
        ] {
            assert!(help.contains(wanted), "missing `{wanted}` in {help}");
        }
        for unwanted in [
            "Stop the live turn, then deliver",
            "when the agent is Waiting",
            "nudges",
        ] {
            for help in [&send, &interrupt, &steer, &edit, &list] {
                assert!(!help.contains(unwanted), "`{unwanted}` in {help}");
            }
        }
    }

    #[test]
    fn invalid_message_status_lists_valid_values() {
        assert_eq!(parse_status("expired"), Ok(MessageStatus::Expired));
        assert_eq!(
            parse_status("bogus").unwrap_err(),
            "unknown message status `bogus`; expected queued, claimed, sent, delivered, timed_out, errored, canceled, abandoned, expired, archived"
        );
    }

    #[derive(Debug, Parser)]
    struct Harness {
        #[command(flatten)]
        args: MessageArgs,
    }

    #[test]
    fn targetless_list_hints_parse_and_keep_all_shared_flags() {
        for flags in [
            vec!["--all"],
            vec!["--channel", "auth space"],
            vec!["--all", "--channel", "auth space"],
        ] {
            let args =
                Harness::try_parse_from(std::iter::once("rimz").chain(flags.iter().copied()))
                    .unwrap()
                    .args;
            let error = targetless_send(&args).unwrap_err().to_string();
            let (_, command) = error.split_once(": rimz message list").expect("list hint");
            let words = shlex::split(&format!("rimz list{command}")).unwrap();
            let parsed = Harness::try_parse_from(words).unwrap().args;
            let Some(MessageSubcmd::List(list)) = parsed.command else {
                panic!("list")
            };
            assert!(!list.json);
            assert_eq!(list.all, args.send.all);
            assert_eq!(list.channel, args.send.channel);
        }
        let args = Harness::try_parse_from(["rimz", "--all", "--file", "missing"])
            .unwrap()
            .args;
        assert!(
            targetless_send(&args)
                .unwrap_err()
                .to_string()
                .starts_with("--file <PATH> needs a target and text:")
        );
        let json = Harness::try_parse_from(["rimz", "--json"]).unwrap_err();
        assert_eq!(json.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn send_refuses_unescaped_hyphen_text_and_accepts_double_dash_escape() {
        for text in ["--dry-run first", "-x"] {
            for argv in [
                ["rimz", "@coder", "--steer", text],
                ["rimz", "@coder", text, "--steer"],
            ] {
                let err = Harness::try_parse_from(argv).expect_err("hyphen text needs --");
                assert_eq!(
                    err.kind(),
                    clap::error::ErrorKind::UnknownArgument,
                    "{argv:?}"
                );
            }
        }
        for argv in [
            ["rimz", "@coder", "--steer", "plain text"],
            ["rimz", "@coder", "plain text", "--steer"],
        ] {
            let args = Harness::try_parse_from(argv).expect("parse message").args;
            assert!(args.command.is_none());
            assert_eq!(args.target.as_deref(), Some("@coder"));
            assert_eq!(args.text.as_deref(), Some("plain text"));
            assert!(args.steer);
        }
        for text in ["--dry-run first", "-x", "--steer", "-h", "--help"] {
            let args = Harness::try_parse_from(["rimz", "@coder", "--steer", "--", text])
                .unwrap()
                .args;
            assert_eq!(args.text.as_deref(), Some(text));
            assert!(args.steer);
        }
        let args = Harness::try_parse_from(["rimz", "list", "--json"])
            .unwrap()
            .args;
        assert!(matches!(
            args.command,
            Some(MessageSubcmd::List(ListArgs { json: true, .. }))
        ));
        let args = Harness::try_parse_from(["rimz", "show", "msg_0000000000000001", "--json"])
            .unwrap()
            .args;
        assert!(matches!(
            args.command,
            Some(MessageSubcmd::Show { json: true, .. })
        ));
    }
}
