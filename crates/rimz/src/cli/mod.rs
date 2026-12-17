//! CLI parsing surface. Each subcommand has its own file under `cli/` and
//! exposes a single `run(...)` entry called from `dispatch`.

mod accounts;
mod address;
mod agents_cmd;
mod answer;
mod ask_commands;
mod asks;
mod budget;
mod catalog;
mod codex;
mod complete;
mod config;
mod coverage;
mod ctx;
mod daemon;
mod doctor;
mod events;
mod first_run;
mod folder_trust;
mod gc;
mod help;
mod hooks;
mod keys;
mod launch_interaction;
mod list;
mod list_pets;
mod list_themes;
mod loop_cmd;
mod loop_launch;
mod loop_timer;
mod lsp;
mod mcp;
mod message;
mod middleware;
mod notes;
mod packs;
mod palette;
mod pane;
mod paths;
mod pricing_refresh;
mod profile_report;
mod reload;
mod remote;
mod render;
mod reset;
mod room;
mod select;
mod send;
mod sessions;
mod setup;
mod sidebar;
mod spinner;
mod stats;
mod statusline;
mod subagents;
mod submit;
mod supervised;
mod tab;
mod teams;
mod transcript;
mod trust;
mod uninstall;
mod update;
mod usage;
mod wait;
mod wake_view;
mod web;
#[cfg(feature = "testkit")]
mod work_log;
mod workflow;
mod workflow_view;
mod workspace;
mod worktree;
mod worktree_protection;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use rimz::agents::AgentState;
use rimz::ids::{AskId, AskToken, MuxName, WorkspaceId};
use rimz::launcher::checkout::pinned_room_root;
use rimz::store::snapshot::SidebarSnapshot;
use rimz::{RuntimePaths, StatePaths, Store};

pub(crate) use ctx::Ctx;
pub(crate) use usage::ExitCodeError;
pub use usage::UsageError;

enum BrowserLaunch {
    Launched(&'static str),
    NotInstalled(&'static str),
    Failed {
        opener: &'static str,
        error: std::io::Error,
    },
    SshWithoutDisplay,
}

impl BrowserLaunch {
    /// The opener that took the URL, or why none did.
    fn opened(self) -> std::result::Result<&'static str, String> {
        match self {
            Self::Launched(opener) => Ok(opener),
            Self::NotInstalled(opener) => Err(format!("{opener} is not installed")),
            Self::Failed { opener, error } => Err(format!("{opener} failed to start: {error}")),
            Self::SshWithoutDisplay => Err("this is an SSH session with no display".to_owned()),
        }
    }
}

/// Whether this process runs in an SSH session that cannot show a page here.
fn ssh_without_display() -> bool {
    let ssh = std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
    ssh && (cfg!(target_os = "macos")
        || (std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none()))
}

fn platform_opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

/// Whether this process can open a page itself: it can show one, and its
/// platform opener is installed.
pub(crate) fn can_open_pages() -> bool {
    !ssh_without_display() && which::which(platform_opener()).is_ok()
}

/// Start the platform opener on `url`, reaped once it exits, since a long-lived
/// caller such as `rimz remote connect` starts one per relayed URL.
fn launch_browser(url: &str) -> BrowserLaunch {
    if ssh_without_display() {
        return BrowserLaunch::SshWithoutDisplay;
    }
    let opener = platform_opener();
    if which::which(opener).is_err() {
        return BrowserLaunch::NotInstalled(opener);
    }
    let spawned = rimz::child_process::spawn_detached_reaped(
        opener,
        |command| {
            command.arg(url);
            rimz::remote::browser::restore_user_browser_env(command);
            Ok(())
        },
        "browser-opener",
    );
    match spawned {
        Ok(_) => BrowserLaunch::Launched(opener),
        Err(error) => BrowserLaunch::Failed { opener, error },
    }
}

fn open_browser(url: &str) {
    let message = match launch_browser(url) {
        BrowserLaunch::Launched(opener) => format!("launched {opener}"),
        BrowserLaunch::NotInstalled(opener) => {
            format!("no browser launched ({opener} is not installed); open the URL above")
        }
        BrowserLaunch::Failed { opener, error } => {
            format!("no browser launched ({opener} failed to start: {error}); open the URL above")
        }
        BrowserLaunch::SshWithoutDisplay => {
            "no browser launched (this is an SSH session with no display); open the URL above"
                .to_owned()
        }
    };
    let _ = writeln!(std::io::stderr().lock(), "rimz: {message}");
}

/// Render a command failure at the binary boundary.
pub fn report(error: &anyhow::Error) {
    render::report(error);
}

/// Serve environment-activated completion before any normal startup work can
/// write stdout or install process-wide reporting.
pub fn complete_env() {
    clap_complete::CompleteEnv::with_factory(
        || help::customize(<Cli as CommandFactory>::command()),
    )
    .complete();
}

#[cfg(unix)]
pub(super) fn restore_hook_environment() -> Option<Cli> {
    if !needs_hook_environment(std::env::args_os().skip(1)) {
        return None;
    }
    let cli = try_hot_cli(std::env::args_os().collect())
        .map(|(_, cli)| cli)
        .or_else(|| Cli::try_parse().ok())?;
    let Some(Subcmd::Hooks(args)) = &cli.subcommand else {
        return None;
    };
    if let Err(error) = args.restore_owner_env() {
        let _ = writeln!(
            std::io::stderr().lock(),
            "rimz: cannot restore hook owner environment: {error}; continuing with hook environment"
        );
    }
    Some(cli)
}

fn needs_hook_environment(args: impl Iterator<Item = OsString>) -> bool {
    let mut hooks = false;
    let mut feed = false;
    for arg in args {
        hooks |= arg == "hooks";
        feed |= arg == "feed";
    }
    hooks && feed
}

#[derive(Debug, Parser)]
#[command(bin_name = "rimz")]
struct HotCli {
    #[command(flatten)]
    global: GlobalFlags,
    #[command(subcommand)]
    subcommand: HotSubcmd,
}

#[derive(Debug, Subcommand)]
enum HotSubcmd {
    Hooks(hooks::HooksArgs),
    Statusline(statusline::StatuslineArgs),
    Mod(statusline::ModArgs),
}

fn try_hot_cli(args: Vec<OsString>) -> Option<(String, Cli)> {
    if !args
        .iter()
        .any(|arg| arg == "hooks" || arg == "statusline" || arg == "mod")
        || !args.iter().any(|arg| arg == "feed" || arg == "apply")
    {
        return None;
    }
    let hot = HotCli::try_parse_from(args).ok()?;
    let (canonical, subcommand) = match hot.subcommand {
        HotSubcmd::Hooks(args) if matches!(args.scope().0, "hooks feed" | "hooks apply") => {
            ("hooks", Subcmd::Hooks(args))
        }
        HotSubcmd::Statusline(args) => ("statusline", Subcmd::Statusline(args)),
        HotSubcmd::Mod(args) => ("mod", Subcmd::Mod(args)),
        _ => return None,
    };
    Some((
        canonical.to_owned(),
        Cli {
            global: hot.global,
            attach: AttachFlags::default(),
            no_resume: false,
            refresh_ms: None,
            host_relay_fd: None,
            subcommand: Some(subcommand),
        },
    ))
}

/// Parse `args` through `cmd`, rewriting clap's stock `-- <arg>` tip on passthrough launches so
/// unknown flags point at `--prompt <TEXT>` rather than the provider passthrough separator.
fn try_parse_cli_matches_from<I, T>(
    mut cmd: clap::Command,
    args: I,
) -> std::result::Result<clap::ArgMatches, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    cmd.try_get_matches_from_mut(&args)
        .map_err(|err| rewrite_passthrough_unknown_arg_tip(&cmd, &args, err))
}

fn try_parse_cli_from<I, T>(args: I) -> std::result::Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let mut matches = try_parse_cli_matches_from(<Cli as CommandFactory>::command(), args)?;
    Cli::from_arg_matches_mut(&mut matches)
}

/// On agent and subagent launches, `--` feeds provider passthrough, so clap's stock
/// `to pass '<arg>' as a value, use '-- <arg>'` tip would launch the provider with the text as an
/// argument. Replace that `ContextKind::Suggested` entry with a fixed tip naming `--prompt <TEXT>`.
fn rewrite_passthrough_unknown_arg_tip(
    cmd: &clap::Command,
    args: &[OsString],
    err: clap::Error,
) -> clap::Error {
    if err.kind() != clap::error::ErrorKind::UnknownArgument {
        return err;
    }
    let Ok(matches) = <Cli as CommandFactory>::command()
        .ignore_errors(true)
        .try_get_matches_from(args)
    else {
        return err;
    };
    let mut target = cmd;
    let mut current_matches = &matches;
    while let Some((name, sub_matches)) = current_matches.subcommand() {
        let Some(sub_cmd) = target.find_subcommand(name) else {
            return err;
        };
        target = sub_cmd;
        current_matches = sub_matches;
    }
    rewrite_passthrough_unknown_arg_tip_for_target(target, err)
}

fn rewrite_passthrough_unknown_arg_tip_for_target(
    target: &clap::Command,
    mut err: clap::Error,
) -> clap::Error {
    use std::fmt::Write as _;

    use clap::builder::StyledStr;
    use clap::error::{ContextKind, ContextValue, ErrorKind};

    if err.kind() != ErrorKind::UnknownArgument || !is_passthrough_launch(target) {
        return err;
    }
    let Some(ContextValue::String(invalid_arg)) = err.get(ContextKind::InvalidArg) else {
        return err;
    };
    let styles = target.get_styles();
    let invalid = styles.get_invalid();
    let valid = styles.get_valid();
    let mut stock = StyledStr::new();
    let _ = write!(
        stock,
        "to pass '{invalid}{invalid_arg}{invalid:#}' as a value, use '{valid}-- {invalid_arg}{valid:#}'",
    );
    let mut replacement = StyledStr::new();
    let _ = write!(
        replacement,
        "to pass a prompt starting with '-', use '{valid}--prompt <TEXT>{valid:#}' ('{valid}--{valid:#}' passes what follows to the provider)",
    );
    let Some(ContextValue::StyledStrs(suggestions)) = err.get(ContextKind::Suggested) else {
        return err;
    };
    let mut updated = suggestions.clone();
    let mut changed = false;
    for entry in &mut updated {
        if *entry == stock {
            *entry = replacement.clone();
            changed = true;
        }
    }
    if changed {
        err.insert(ContextKind::Suggested, ContextValue::StyledStrs(updated));
    }
    err
}

/// Whether `cmd` reserves `--` for provider passthrough and accepts a value-taking `--prompt`.
fn is_passthrough_launch(cmd: &clap::Command) -> bool {
    let has_last = cmd.get_arguments().any(clap::Arg::is_last_set);
    let has_value_prompt = cmd
        .get_arguments()
        .any(|arg| arg.get_long() == Some("prompt") && arg.get_action().takes_values());
    has_last && has_value_prompt
}

/// Entry point used by `main.rs`.
pub(super) fn dispatch(preparsed: Option<Cli>) -> Result<()> {
    reject_removed_top_level_tokens()?;
    let preparsed = preparsed
        .map(|cli| ("hooks".to_owned(), cli))
        .or_else(|| try_hot_cli(std::env::args_os().collect()));
    let (canonical_command, cli) = match preparsed {
        Some(parsed) => {
            #[cfg(feature = "testkit")]
            work_log::record_hot_command(&parsed.1);
            parsed
        }
        None => {
            let cmd = help::customize(<Cli as CommandFactory>::command());
            let mut matches = try_parse_cli_matches_from(cmd, std::env::args_os())
                .unwrap_or_else(|err| err.exit());
            #[cfg(feature = "testkit")]
            work_log::record_command(&matches);
            let canonical = matches.subcommand_name().unwrap_or("start").to_owned();
            let cli = Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|err| err.exit());
            (canonical, cli)
        }
    };
    let mut globals = cli.global;
    if let Some(fd) = cli.host_relay_fd {
        install_forwarded_relay_fd(fd)?;
    } else if let Some(spec) = forward_spec(cli.subcommand.as_ref())
        && rimz::config::Isolation::process_in_mount_view()
    {
        use std::io::IsTerminal as _;

        globals.color.write_global();
        if let Some(refusal) = spec.refuse_terminal_stdin
            && std::io::stdin().is_terminal()
        {
            return Err(UsageError::new(refusal.to_owned()).into());
        }
        if !spec.wants_stdin && spec.warn_ignored_stdin {
            send::warn_ignored_stdin();
        }
        match rimz::sandbox::relay::forward_cli(
            std::env::args_os().collect(),
            spec.ignore_hangup,
            spec.wants_stdin,
        ) {
            Ok(0) => return Ok(()),
            Ok(code) => std::process::exit(code),
            Err(refusal) => {
                if let Some(command) = spec.detached_command {
                    record_detached_relay_refusal(&globals, command, &refusal.to_string());
                }
                return Err(refusal.into());
            }
        }
    }
    launch_interaction::install_answer_channel();
    globals.normalize()?;
    globals.color.write_global();
    rimz::observability::set_command_scope(scope_facts(
        &canonical_command,
        cli.subcommand.as_ref(),
    ));
    match cli.subcommand {
        Some(Subcmd::Workspace(args)) => workspace::run(args, &globals),
        Some(Subcmd::List(args)) => list::run(args, &globals),
        Some(Subcmd::Lsp(args)) => lsp::run(args, &globals),
        Some(Subcmd::Paths(args)) => paths::run(args, &globals),
        Some(Subcmd::Stats(args)) => stats::run(args, &globals),
        Some(Subcmd::Logins(args)) => accounts::run(args, &globals),
        Some(Subcmd::Packs(args)) => packs::run(args),
        Some(Subcmd::Budget(args)) => budget::run(args, &globals),
        Some(Subcmd::ListPets(args)) => list_pets::run(args, &globals),
        Some(Subcmd::ListThemes(args)) => list_themes::run(args, &globals),
        Some(Subcmd::Keys(args)) => keys::run(args, &globals),
        Some(Subcmd::Gc(args)) => gc::run(args, &globals),
        Some(Subcmd::Uninstall(args)) => uninstall::run(args, &globals),
        Some(Subcmd::Update(args)) => update::run(args, &globals),
        Some(Subcmd::Worktree(args)) => worktree::run(args, &globals),
        Some(Subcmd::Agents(args)) => agents_cmd::run(*args, &globals),
        Some(Subcmd::Subagents(args)) => subagents::run(*args, &globals),
        Some(Subcmd::Shell(args)) => wait::run_shell(*args, &globals),
        Some(Subcmd::Watch(args)) => wait::run_watch(*args, &globals),
        Some(Subcmd::Teams(args)) => teams::run(*args, &globals),
        Some(Subcmd::Asks(args)) => asks::run(args, &globals),
        Some(Subcmd::Answer(args)) => answer::run(args, &globals),
        Some(Subcmd::Submit(args)) => submit::run(args, &globals),
        Some(Subcmd::Loop(args)) => loop_cmd::run(args, &globals),
        Some(Subcmd::Workflow(args)) => workflow::run(args, &globals),
        Some(Subcmd::Reload(args)) => reload::run(args, &globals),
        Some(Subcmd::Reset(args)) => reset::run(args, &globals),
        Some(Subcmd::Pane(args)) => pane::run(args, &globals),
        Some(Subcmd::Palette(args)) => palette::run(args, &globals),
        Some(Subcmd::PricingRefresh(args)) => pricing_refresh::run(args),
        Some(Subcmd::Message(args)) => message::run(*args, &globals),
        Some(Subcmd::Notes(args)) => notes::run(args, &globals),
        Some(Subcmd::Sidebar(args)) => sidebar::run(args, &globals),
        Some(Subcmd::Tab(args)) => tab::run(args, &globals),
        Some(Subcmd::Statusline(args)) => statusline::run(args, &globals),
        Some(Subcmd::Mod(args)) => statusline::run_mod(args, &globals),
        Some(Subcmd::Mcp(args)) => mcp::run(args),
        Some(Subcmd::Hooks(args)) => hooks::run(args, &globals),
        Some(Subcmd::Codex(args)) => codex::run(args, &globals),
        Some(Subcmd::Daemon(args)) => daemon::run(args, &globals),
        Some(Subcmd::Config(args)) => config::run(args, &globals),
        Some(Subcmd::Middleware(args)) => middleware::run(args),
        Some(Subcmd::Coverage(args)) => coverage::run(args, &globals),
        Some(Subcmd::Trust(args)) => trust::run(args, &globals),
        Some(Subcmd::Transcript(args)) => transcript::run(args, &globals),
        Some(Subcmd::Doctor(args)) => doctor::run(args, &globals),
        Some(Subcmd::Events(args)) => events::run(args, &globals),
        Some(Subcmd::Setup(args)) => setup::run(args, &globals),
        Some(Subcmd::Ping) => doctor::ping(),
        Some(Subcmd::Start(args)) => room::start(args, &globals),
        Some(Subcmd::Attach(args)) => room::attach(args, &globals),
        Some(Subcmd::Sessions(args)) => sessions::run(args, &globals),
        Some(Subcmd::Remote(args)) => remote::run(args, &globals),
        Some(Subcmd::Web(args)) => web::run(args, &globals),
        None => room::start(
            StartArgs {
                path: PathBuf::from("."),
                attach: cli.attach,
                no_resume: cli.no_resume,
                refresh_ms: cli.refresh_ms,
                account: Vec::new(),
            },
            &globals,
        ),
    }
}

/// Refuse a retired top-level command before clap parses, with the hint that replaced it.
fn reject_removed_top_level_tokens() -> Result<()> {
    reject_removed_top_level_tokens_from(std::env::args_os().skip(1))
}

/// Refuse a retired top-level command (`autoping`, `run`, `event`, `feed`, `channel`)
/// before clap parses, with the hint that replaced it. A name listed here never reaches a
/// handler, so a new command that reuses one must remove its arm, which drops the hint users
/// of the old command were given.
fn reject_removed_top_level_tokens_from<I>(args: I) -> Result<()>
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if matches!(
            arg.to_str(),
            Some("--mux" | "--root" | "--color" | "--refresh-ms" | "--host-relay-fd")
        ) {
            let _ = args.next();
            continue;
        }
        if arg.to_str().is_some_and(|arg| {
            arg.starts_with("--mux=")
                || arg.starts_with("--root=")
                || arg.starts_with("--color=")
                || arg.starts_with("--refresh-ms=")
                || arg.starts_with("--host-relay-fd=")
        }) {
            continue;
        }
        match arg.to_str() {
            Some("autoping") => {
                anyhow::bail!("`rimz autoping` has moved to `rimz loop`; use `rimz loop --help`")
            }
            Some("run") => anyhow::bail!(
                "`rimz run` has moved to `rimz agents <spec> <prompt> -p`; use `rimz agents show|wait|stop <ref>` for run records"
            ),
            Some("event") => anyhow::bail!(
                "`rimz event` has been removed; use `rimz message`, `rimz agents -p`, or pane primitives for automation"
            ),
            Some("feed") => anyhow::bail!(
                "`rimz feed` has been removed; blocking agent prompts now surface as Waiting state in the agent pane"
            ),
            Some("channel") => anyhow::bail!(
                "`rimz channel` has been removed; channels are implicit: launch into one with `rimz agents <spec> --channel <name>`, and see lanes with `rimz agents list --all` and `rimz worktree list`"
            ),
            _ => {}
        }
        if !arg.to_string_lossy().starts_with('-') {
            return Ok(());
        }
    }
    Ok(())
}

/// Record testkit process work on return, including command failures.
#[cfg(feature = "testkit")]
pub fn record_work_on_exit() -> impl Drop {
    work_log::start()
}

/// Low-cardinality Sentry scope facts for the resolved command: the command
/// label every event in this process inherits, plus the agent kind and session
/// when the command serves exactly one. The label is the command verb only,
/// never argument values, so it stays a stable Sentry facet.
fn scope_facts<'a>(
    canonical_command: &'a str,
    sub: Option<&'a Subcmd>,
) -> rimz::observability::ScopeFacts<'a> {
    let (command, session, agent) = match sub {
        Some(Subcmd::Remote(args)) => (args.command_label(), None, None),
        Some(Subcmd::Sidebar(args)) => (args.command_label(), None, None),
        Some(Subcmd::Hooks(args)) => {
            let (command, agent) = args.scope();
            (command, None, agent)
        }
        Some(Subcmd::Codex(args)) => {
            let (command, session) = args.scope();
            (command, session, Some("codex"))
        }
        Some(Subcmd::Agents(args)) => args.scope(),
        _ => (canonical_command, None, None),
    };
    rimz::observability::ScopeFacts {
        command,
        session,
        agent,
    }
}

#[cfg(test)]
use rimz::launcher::context::current_channel_with;
use rimz::launcher::context::{CurrentChannel, current_channel};

/// Resolve a ref to exactly one agent (`show`/`focus`/`wait`/`stop`,
/// `message clear`/`list`). `@all` or a fan-out kind is an explicit ambiguity.
pub(crate) fn resolve_agent_one<'a>(
    store: &rimz::Store,
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &rimz::address::AddressContext,
) -> Result<&'a AgentState> {
    resolve_hint(
        raw,
        resolve_agent_one_unhinted(Some(store), snapshot, raw, worktree_flag, current_channel),
    )
}

fn resolve_agent_one_unhinted<'a>(
    store: Option<&rimz::Store>,
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &rimz::address::AddressContext,
) -> Result<&'a AgentState> {
    if raw == "@me" {
        let store = store.ok_or_else(rimz::launcher::context::me_unidentified)?;
        return rimz::launcher::context::resolve_me(store, snapshot);
    }
    if rimz::address::is_leader(raw) {
        let project_root = snapshot.project_root.clone().or_else(|| {
            store.and_then(|store| {
                rimz::workspace::record::read(&store.paths().workspace_record)
                    .ok()
                    .map(|record| record.project_root)
            })
        });
        let machine = machine_config();
        return Ok(rimz::address::resolve_leader(
            snapshot,
            raw,
            worktree_flag,
            current_channel,
            |cohort| {
                rimz::config::effective::load_team_leader_seat(
                    &machine,
                    project_root.as_deref(),
                    cohort.team(),
                    cohort
                        .members
                        .iter()
                        .map(|member| member.profile.as_deref()),
                )
            },
        )?);
    }
    let matches = rimz::address::resolve_many(snapshot, raw, worktree_flag, current_channel)?;
    if let [agent] = matches.as_slice() {
        return Ok(agent);
    }
    Err(render::AmbiguousAgents::new(raw, &matches, snapshot, current_channel, false).into())
}

fn resolution_missed(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<rimz::address::TargetErr>(),
        Some(
            rimz::address::TargetErr::NoMatch { .. }
                | rimz::address::TargetErr::NoMatchInChannel { .. }
                | rimz::address::TargetErr::PaneUnbound { .. }
        )
    )
}

/// Resolve an ask id or agent ref while preserving each caller's ask scope: the agent, and for
/// an `ask_` target the stored id of the newest open ask it names.
///
/// `asks show` folds the awaiting state into ask-id lookup; `answer` may target
/// a stale agent and reports a matched-but-stale ask as "not asking" instead.
pub(crate) fn resolve_open_ask<'a>(
    store: &rimz::Store,
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    current_channel: &rimz::address::AddressContext,
) -> Result<Option<(&'a AgentState, Option<AskId>)>> {
    if raw.starts_with("ask_") {
        let token = AskToken::parse(raw)?;
        return Ok(find_open_ask(snapshot, &token));
    }
    resolve_agent_one(store, snapshot, raw, None, current_channel).map(|agent| Some((agent, None)))
}

fn ask_pane_owner<'a>(
    agent: &'a AgentState,
    agents: &'a [AgentState],
) -> Option<(&'a AgentState, Option<String>)> {
    if !agent.is_provider_subagent() {
        return Some((agent, None));
    }
    let parent_kind = agent.parent_agent_kind.as_ref().unwrap_or(&agent.kind);
    let parent =
        rimz::store::snapshot::find_agent(agents, parent_kind, agent.parent_agent_id.as_ref()?)?;
    let name = agent
        .name
        .as_deref()
        .filter(|name| agent.name_explicit && !name.is_empty())
        .or(agent.task.as_deref().filter(|task| !task.is_empty()))
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            let short = agent.agent_id.split('-').next().unwrap_or(&agent.agent_id);
            let short = short.get(..8).unwrap_or(short);
            if short.is_empty() {
                "subagent".to_owned()
            } else {
                format!("subagent {short}")
            }
        });
    Some((parent, Some(name)))
}

fn find_open_ask<'a>(
    snapshot: &'a SidebarSnapshot,
    token: &AskToken,
) -> Option<(&'a AgentState, Option<AskId>)> {
    let open = snapshot
        .agents
        .iter()
        .flat_map(|agent| agent.actionable_asks().map(move |(ask, _)| (agent, ask.id)))
        .collect::<Vec<_>>();
    let ask_id = token.newest(open.iter().map(|(_, id)| id))?;
    open.iter()
        .find(|(_, id)| id == ask_id)
        .map(|(agent, id)| (*agent, Some(id.clone())))
}

/// Turn a clean target miss into the launch-profile/command/layout hint when
/// the ref names launch config rather than a running agent.
fn map_resolve<T>(
    raw: &str,
    result: std::result::Result<T, rimz::address::TargetErr>,
) -> Result<T> {
    resolve_hint(raw, result.map_err(Into::into))
}

fn resolve_hint<T>(raw: &str, result: Result<T>) -> Result<T> {
    if let Err(error) = &result
        && matches!(
            error.downcast_ref::<rimz::address::TargetErr>(),
            Some(rimz::address::TargetErr::NoMatch { .. })
        )
        && let Some(hint) = launch_ref_hint(raw)?
    {
        anyhow::bail!("{hint}; run `rimz agents list` to see live agents");
    }
    result
}

fn launch_ref_hint(raw: &str) -> Result<Option<String>> {
    if raw.contains(':') {
        return Ok(None);
    }
    let without_channel = raw.split('#').next().unwrap_or(raw);
    let selector = without_channel.strip_prefix('@').unwrap_or(without_channel);
    let config = machine_config();
    if config.agents.profiles.0.contains_key(selector) {
        return Ok(Some(format!(
            "`{selector}` is a launch profile, not a running agent"
        )));
    }
    if config.agents.commands.0.contains_key(selector) {
        return Ok(Some(format!(
            "`{selector}` is a launch command, not a running agent"
        )));
    }
    if config.agents.teams.0.contains_key(selector) {
        return Ok(Some(format!(
            "`{selector}` is a launch team, not a running agent"
        )));
    }
    Ok(None)
}

#[derive(Debug, Parser)]
#[command(
    author,
    version = rimz::build_id::VERSION,
    bin_name = "rimz",
    about = "One room per project for agents, scripts, and humans."
)]
pub(super) struct Cli {
    #[command(flatten)]
    global: GlobalFlags,

    #[command(next_help_heading = "Launch options (bare `rimz` / start / attach)")]
    #[command(flatten)]
    attach: AttachFlags,

    /// Come up empty: skip recovering prior agents when the session is reborn.
    #[arg(long)]
    no_resume: bool,
    /// Override the sidebar render cadence for this launch.
    #[arg(long)]
    refresh_ms: Option<u16>,

    /// Private socket fd carrying `ForwardedInit` and verify callbacks from
    /// `agents host-relay`. Hidden and stripped from rendered command hints.
    #[arg(long, hide = true)]
    host_relay_fd: Option<i32>,

    #[command(subcommand)]
    subcommand: Option<Subcmd>,
}

/// Flags accepted at every level. Shared so per-command code stays terse.
#[derive(Debug, Args, Clone)]
pub struct GlobalFlags {
    /// Override multiplexer backend selection.
    #[arg(
        long,
        value_parser = parse_mux,
        global = true,
        help_heading = "Global options",
        add = clap_complete::ArgValueCandidates::new(complete::mux_names)
    )]
    pub mux: Option<MuxName>,
    /// Select the Zellij backend (shorthand for `--mux zellij`).
    #[arg(long, global = true, help_heading = "Global options")]
    pub zellij: bool,
    /// Select the tmux backend (shorthand for `--mux tmux`).
    #[arg(long, global = true, help_heading = "Global options")]
    pub tmux: bool,
    /// Override project-root resolution (monorepo escape hatch).
    #[arg(long, global = true, help_heading = "Global options")]
    pub root: Option<PathBuf>,
    /// When to colorize human output: `auto` (default), `always`, or `never`.
    /// `auto` follows the terminal and the `NO_COLOR`/`CLICOLOR` environment.
    #[arg(long, value_enum, default_value_t = ColorWhen::Auto, global = true, help_heading = "Global options")]
    pub color: ColorWhen,
}

impl GlobalFlags {
    /// Name of the first global flag set on the command line (`--color` counts when not `auto`).
    fn first_set_flag(&self) -> Option<&'static str> {
        [
            (self.mux.is_some(), "--mux"),
            (self.zellij, "--zellij"),
            (self.tmux, "--tmux"),
            (self.root.is_some(), "--root"),
            (self.color != ColorWhen::Auto, "--color"),
        ]
        .into_iter()
        .find_map(|(set, flag)| set.then_some(flag))
    }

    /// Fold the `--zellij`/`--tmux` shorthands into `mux`. They are aliases for
    /// `--mux zellij`/`--mux tmux`; giving more than one backend selector fails
    /// fast at the CLI boundary.
    fn normalize(&mut self) -> Result<()> {
        let selectors = self.mux.is_some() as u8 + self.zellij as u8 + self.tmux as u8;
        if selectors > 1 {
            anyhow::bail!("choose one of --mux, --zellij, --tmux");
        }
        if self.zellij {
            self.mux = Some(MuxName::Zellij);
        } else if self.tmux {
            self.mux = Some(MuxName::Tmux);
        }
        if let Some(root) = &mut self.root {
            *root = rimz::sandbox::map_caller_path(root);
        }
        Ok(())
    }
}

/// Forwarding metadata for CLI commands that must execute on the host when
/// invoked from inside a mount view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ForwardSpec {
    ignore_hangup: bool,
    wants_stdin: bool,
    warn_ignored_stdin: bool,
    refuse_terminal_stdin: Option<&'static str>,
    detached_command: Option<&'static str>,
}

impl ForwardSpec {
    const fn standard() -> Self {
        Self {
            ignore_hangup: false,
            wants_stdin: false,
            warn_ignored_stdin: false,
            refuse_terminal_stdin: None,
            detached_command: None,
        }
    }

    const fn ignore_hangup() -> Self {
        Self {
            ignore_hangup: true,
            wants_stdin: false,
            warn_ignored_stdin: false,
            refuse_terminal_stdin: None,
            detached_command: None,
        }
    }

    const fn detached(command: &'static str) -> Self {
        Self {
            ignore_hangup: false,
            wants_stdin: false,
            warn_ignored_stdin: false,
            refuse_terminal_stdin: None,
            detached_command: Some(command),
        }
    }
}

fn forward_spec(sub: Option<&Subcmd>) -> Option<ForwardSpec> {
    match sub {
        Some(Subcmd::Agents(args)) => args.forward_spec(),
        Some(Subcmd::Teams(args)) => args.forward_spec(),
        Some(Subcmd::Subagents(args)) => args.forward_spec(),
        Some(Subcmd::Message(args)) => args.forward_spec(),
        Some(Subcmd::Workflow(args)) => args.forward_spec(),
        Some(Subcmd::Loop(args)) => args.forward_spec(),
        Some(Subcmd::Packs(args)) => args.forward_spec(),
        _ => None,
    }
}

/// Typed parse failure for the retired `--agent` launch override flag,
/// matched by `check_forwarded_cli_argv` so the host launch relay surfaces
/// clap's refusal instead of `"not forwarded"`.
#[derive(Clone, Copy, Debug)]
struct RetiredAgentFlagErr;

impl std::fmt::Display for RetiredAgentFlagErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "`--agent` was replaced by `--harness` with `--model` (a fresh harness needs a model)",
        )
    }
}

impl std::error::Error for RetiredAgentFlagErr {}

/// Clap value parser for the hidden retired `--agent` flag on launch/resume/molt commands.
fn parse_retired_agent_flag(_raw: &str) -> std::result::Result<String, RetiredAgentFlagErr> {
    Err(RetiredAgentFlagErr)
}

/// Hidden retired `--agent` flag flattened into every `--harness` CLI arg struct so passing the
/// old flag refuses at parse time with exit `2`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Args)]
pub(in crate::cli) struct RetiredAgentFlagArg {
    /// Retired; use `--harness` with `--model` (a fresh harness needs a model).
    #[arg(
        long = "agent",
        id = "agent",
        value_name = "AGENT",
        hide = true,
        num_args = 0..=1,
        default_missing_value = "",
        value_parser = parse_retired_agent_flag
    )]
    _agent: Option<String>,
}

#[cfg(any(target_os = "linux", test))]
fn surfaced_relay_parse_error(err: &clap::Error) -> Option<String> {
    use std::error::Error as _;

    let source = err.source()?;
    if source.is::<RetiredAgentFlagErr>() || source.is::<rimz::agents::UnknownHarnessErr>() {
        let rendered = err.render().to_string();
        let trimmed = rendered.trim_end();
        Some(
            trimmed
                .strip_prefix("error: ")
                .unwrap_or(trimmed)
                .to_owned(),
        )
    } else {
        None
    }
}

/// Validate a forwarded CLI `argv` on the host side against the closed Contract 6
/// forward table before `agents host-relay` spawns anything. Returns whether the
/// command survives caller pane hangup (`ignore_hangup`).
#[cfg(any(target_os = "linux", test))]
pub(in crate::cli) fn check_forwarded_cli_argv(
    argv: &[OsString],
) -> std::result::Result<bool, String> {
    let fallback_label = || {
        let tokens: Vec<String> = argv
            .iter()
            .skip(1)
            .filter_map(|arg| arg.to_str())
            .filter(|arg| !arg.starts_with('-'))
            .take(2)
            .map(str::to_owned)
            .collect();
        if tokens.is_empty() {
            "rimz".to_owned()
        } else {
            format!("rimz {}", tokens.join(" "))
        }
    };
    if argv.is_empty() {
        return Err("`rimz` is not forwarded by the host launch relay".to_owned());
    }
    let parse_iter = std::iter::once(std::ffi::OsStr::new("rimz"))
        .chain(argv.iter().skip(1).map(OsString::as_os_str));
    let mut matches = <Cli as CommandFactory>::command()
        .try_get_matches_from(parse_iter)
        .map_err(|err| {
            surfaced_relay_parse_error(&err).unwrap_or_else(|| {
                format!(
                    "`{}` is not forwarded by the host launch relay",
                    fallback_label()
                )
            })
        })?;
    let label = match matches.subcommand() {
        Some((top, sub)) => match sub.subcommand_name() {
            Some(nested) => format!("rimz {top} {nested}"),
            None => format!("rimz {top}"),
        },
        None => "rimz".to_owned(),
    };
    let cli = Cli::from_arg_matches_mut(&mut matches).map_err(|err| {
        surfaced_relay_parse_error(&err)
            .unwrap_or_else(|| format!("`{label}` is not forwarded by the host launch relay"))
    })?;
    if cli.host_relay_fd.is_some() {
        return Err("`--host-relay-fd` is not allowed in a forwarded CLI request".to_owned());
    }
    forward_spec(cli.subcommand.as_ref())
        .map(|spec| spec.ignore_hangup)
        .ok_or_else(|| format!("`{label}` is not forwarded by the host launch relay"))
}

fn record_detached_relay_refusal(globals: &GlobalFlags, command: &str, reason: &str) {
    let Ok(workspace) = rimz::WorkspaceResolver::resolve_participant(".", globals.root.clone())
    else {
        return;
    };
    let diag =
        rimz::diag::DiagSink::for_workspace(workspace.workspace_id, workspace.session_name, None);
    diag.emit(rimz::diag::record::DiagEvent::HostRelayRefused {
        command: command.to_owned(),
        reason: reason.to_owned(),
    });
}

fn install_forwarded_relay_fd(fd: i32) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = fd;
        anyhow::bail!("host relay forwarding is unavailable on this platform");
    }
    #[cfg(target_os = "linux")]
    {
        use std::io::{BufRead as _, BufReader};
        use std::os::unix::net::UnixStream;

        let owned = rimz::child_process::adopt_inherited_fd(fd)
            .inspect_err(|_| {
                let _ = nix::unistd::close(fd);
            })
            .context("adopting forwarded host-relay session fd")?;
        let stream = UnixStream::from(owned);
        let mut reader = BufReader::new(
            stream
                .try_clone()
                .context("cloning forwarded host-relay session stream")?,
        );
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .context("reading forwarded host-relay session init")?;
        let init: rimz::sandbox::relay::ForwardedInit = serde_json::from_str(line.trim())
            .context("decoding forwarded host-relay session init")?;
        rimz::sandbox::install_forwarded_session(rimz::sandbox::ForwardedSession::with_verify(
            init.caller_view,
            init.view_cwd,
            stream,
        ));
        Ok(())
    }
}

/// `--color` choice, mapped onto the global `colorchoice` that `render::out`
/// consults when it auto-detects whether to emit ANSI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ColorWhen {
    #[default]
    Auto,
    Always,
    Never,
}

impl ColorWhen {
    fn write_global(self) {
        let choice = match self {
            ColorWhen::Auto => colorchoice::ColorChoice::Auto,
            ColorWhen::Always => colorchoice::ColorChoice::Always,
            ColorWhen::Never => colorchoice::ColorChoice::Never,
        };
        choice.write_global();
    }
}

#[derive(Debug, Subcommand)]
enum Subcmd {
    /// Navigate code through shared language servers.
    Lsp(lsp::LspArgs),
    /// Open a directory's room and attach; first run offers hooks.
    ///
    /// The first run on a machine asks which multiplexer to use when both are installed,
    /// offers reporting hooks, and opens the room on defaults; `rimz setup` changes the rest.
    Start(StartArgs),
    /// Enter a room by name; no first-run questions.
    ///
    /// Omit the name to use the cwd's workspace.
    Attach(AttachArgs),
    /// Full-screen picker: live rooms, their agents, and who needs you.
    Sessions(sessions::SessionsArgs),
    /// Manage and connect to SSH remote rooms.
    Remote(remote::RemoteArgs),
    /// Open a room (Zellij or tmux) in the browser.
    #[command(
        after_help = "A room on another host opens with `rimz remote connect <alias> --web`."
    )]
    Web(web::WebArgs),
    /// Workspace identity helpers.
    Workspace(workspace::WorkspaceArgs),
    /// List rooms: running, or stopped within 24h.
    ///
    /// `--all` lists every room.
    #[command(visible_alias = "ls")]
    List(list::ListArgs),
    /// Show where RimZ keeps this project's files.
    Paths(paths::PathsArgs),
    /// Spend, token activity, and agent and subagent breakdowns.
    ///
    /// Includes model and agent breakdowns.
    Stats(stats::StatsArgs),
    /// List, select, declare, and remove provider accounts.
    ///
    /// A named account is a separate provider home a room launches into.
    #[command(name = "accounts")]
    Logins(accounts::AccountsArgs),
    /// Install, inspect, and select linked definition and skill packs.
    Packs(packs::PacksArgs),
    /// Inspect or change room and provider-account dollar caps.
    Budget(budget::BudgetArgs),
    /// Preview the bundled provider-dashboard pets.
    ///
    /// Renders the pets as pane-local cell art.
    ListPets(list_pets::ListPetsArgs),
    /// List the bundled sidebar theme names.
    ListThemes(list_themes::ListThemesArgs),
    /// Show the resolved room keymap by mode.
    Keys(keys::KeysArgs),
    /// Remove stale runtime liveness hints.
    Gc(gc::GcArgs),
    /// Remove RimZ from this machine.
    ///
    /// Removes hooks, rooms, and runtime footprint. Use --state, --config, or
    /// --all to purge durable state and config.
    Uninstall(uninstall::UninstallArgs),
    /// Update RimZ to the latest release, then its unpinned packs.
    Update(update::UpdateArgs),
    /// Create, enter, merge, sweep, and remove RimZ-owned git worktrees.
    Worktree(worktree::WorktreeArgs),
    /// See and drive the room's agents; launch new ones.
    Agents(Box<agents_cmd::AgentsArgs>),
    /// Launch and drive supervised child agents.
    Subagents(Box<subagents::SubagentsArgs>),
    /// Run a command outside your turn and get its outcome as a message.
    Shell(Box<wait::ShellCommand>),
    /// Wake yourself once a condition reads true.
    Watch(Box<wait::WatchCommand>),
    /// Discover, inspect, install, launch, and resume named teams.
    Teams(Box<teams::TeamsArgs>),
    /// Inspect the prompts agents currently have open.
    Asks(asks::AsksArgs),
    /// Answer one current prompt in its agent pane.
    Answer(answer::AnswerArgs),
    /// Hand in the answer your launch's `schema` asked for.
    Submit(submit::SubmitArgs),
    /// Run commands on a schedule or a condition.
    ///
    /// A clock or condition task fires from its room's sidebar host, or from the loop timer when
    /// no room is open.
    #[command(name = "loop")]
    Loop(loop_cmd::LoopArgs),
    /// Run, inspect, and validate durable workflows.
    Workflow(workflow::WorkflowArgs),
    /// Reload running sidebars in place.
    ///
    /// Picks up a freshly-installed build.
    Reload(reload::ReloadArgs),
    /// Force a clean rebirth of this workspace's room.
    ///
    /// Destroys a stuck or resurrected Zellij session and sweeps its orphaned
    /// processes.
    Reset(reset::ResetArgs),
    /// Read and drive the room's panes directly.
    #[command(
        after_help = "To prompt an agent use `rimz message`; to read its conversation, `rimz transcript`."
    )]
    Pane(pane::PaneArgs),
    /// Search live cards and commands, here or in a popup.
    Palette(palette::PaletteArgs),
    /// Pricing snapshot projection helper. Contributor automation calls this.
    #[command(hide = true)]
    PricingRefresh(pricing_refresh::PricingRefreshArgs),
    #[command(visible_alias = "msg")]
    Message(Box<message::MessageArgs>),
    /// Navigate sidebar cards, filter the fleet, and recover the column.
    Sidebar(sidebar::SidebarArgs),
    /// Show the dashboard, daemons, or a numbered terminal tab.
    Tab(tab::TabArgs),
    /// Statusline datasource. The installed `statusLine` command calls this;
    /// humans do not.
    #[command(hide = true)]
    Statusline(statusline::StatuslineArgs),
    /// Mod datasource. The mod RimZ installs for Claude calls this; humans do
    /// not.
    #[command(hide = true)]
    Mod(statusline::ModArgs),
    /// RimZ's MCP server for agent launches
    Mcp(mcp::McpArgs),
    /// Install or uninstall agent hooks.
    ///
    /// Internal hook entrypoints live here too.
    Hooks(hooks::HooksArgs),
    /// Codex helper API. The Codex hook calls these; humans usually do not.
    #[command(hide = true)]
    Codex(codex::CodexArgs),
    /// Background-view helper API. The dashboard and rimzd panes call this; humans do not.
    #[command(hide = true)]
    Daemon(daemon::DaemonArgs),
    /// Inspect and edit the per-machine config.
    Config(config::ConfigArgs),
    /// Refresh the data sources launch middleware reads.
    Middleware(middleware::MiddlewareArgs),
    /// Adapter support levels, area progress, and coverage grids.
    Coverage(coverage::CoverageArgs),
    /// Manage per-item project trust grants.
    Trust(trust::TrustArgs),
    /// Inspect agent or channel conversation transcripts.
    Transcript(transcript::TranscriptArgs),
    /// Save and list Markdown notes in the home-wide note store.
    Notes(notes::NotesArgs),
    /// List signals, follow durable events, or emit a signal.
    Events(events::EventsArgs),
    /// Environment and backend report.
    Doctor(doctor::DoctorArgs),
    /// Set up this machine: config, reporting hooks, and settings.
    Setup(setup::SetupArgs),
    /// Machine-readable liveness check (prints `ok`).
    Ping,
}

#[derive(Debug, Args)]
pub struct StartArgs {
    #[command(flatten)]
    attach: AttachFlags,
    /// Path to use as the workspace cwd.
    #[arg(default_value = ".")]
    pub path: PathBuf,
    /// Come up empty: skip recovering prior agents when the session is reborn.
    #[arg(long)]
    pub no_resume: bool,
    /// Override the sidebar render cadence for this launch.
    #[arg(long)]
    pub refresh_ms: Option<u16>,
    /// Launch this provider's agents under a named account (repeatable).
    /// For a running room, use `rimz accounts use` instead.
    #[arg(long, value_name = "KIND@NAME", value_parser = accounts::parse_account_flag)]
    pub account: Vec<accounts::AccountFlag>,
}

#[derive(Debug, Args, Default)]
#[group(required = false, multiple = false)]
pub struct AttachFlags {
    /// Enter the room after opening it, where RimZ would otherwise only print the attach command.
    #[arg(long)]
    attach: bool,
    /// Open the room, then print the attach command instead of entering it.
    #[arg(long)]
    no_attach: bool,
    /// Alias for `--no-attach`.
    #[arg(long)]
    print: bool,
}

impl AttachFlags {
    pub(crate) fn mode(&self) -> room::AttachMode {
        if self.attach {
            room::AttachMode::Attach
        } else if self.no_attach || self.print {
            room::AttachMode::Print
        } else {
            room::AttachMode::Auto
        }
    }
}

#[derive(Debug, Args)]
pub struct AttachArgs {
    #[command(flatten)]
    attach: AttachFlags,
    /// Workspace session name (omit to use the cwd's workspace).
    #[arg(
        value_name = "SESSION",
        add = clap_complete::ArgValueCandidates::new(complete::sessions)
    )]
    workspace: Option<String>,
    /// Come up empty: skip recovering prior agents when the session is reborn.
    #[arg(long)]
    pub no_resume: bool,
    /// Override the sidebar render cadence for this launch.
    #[arg(long)]
    pub refresh_ms: Option<u16>,
}

fn parse_mux(value: &str) -> std::result::Result<MuxName, String> {
    value.parse::<MuxName>().map_err(|err| err.to_string())
}

/// The JSON object a `flag` names: inline when the value starts with `{`, else read from the file
/// the value names. A value it cannot read is a usage error.
pub(super) fn json_object_arg(
    flag: &str,
    raw: &str,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let (text, source) = if raw.trim_start().starts_with('{') {
        (raw.to_owned(), String::new())
    } else {
        let host = rimz::sandbox::map_caller_path(std::path::Path::new(raw));
        let text = std::fs::read_to_string(&host)
            .map_err(|error| UsageError::new(format!("{flag} `{raw}` cannot be read: {error}")))?;
        (text, format!(" `{raw}`"))
    };
    Ok(serde_json::from_str(&text).map_err(|error| {
        UsageError::new(format!("{flag}{source} is not a JSON object: {error}"))
    })?)
}

fn parse_task_label(value: &str) -> std::result::Result<String, &'static str> {
    rimz::harness::schedule::arm::task_label(value)
}

pub(crate) fn confirm(prompt: &str) -> Result<bool> {
    confirm_with_default(prompt, false)
}

pub(crate) fn confirm_with_default(prompt: &str, default_yes: bool) -> Result<bool> {
    let mut stderr = std::io::stderr().lock();
    let suffix = if default_yes { "[Y/n]" } else { "[y/N]" };
    write!(stderr, "{prompt} {suffix} ")?;
    stderr.flush()?;
    drop(stderr);
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let answer = answer.trim();
    if answer.is_empty() {
        return Ok(default_yes);
    }
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

fn parse_choice(answer: &str, choices: &[&str], default: usize) -> Option<usize> {
    let answer = answer.trim();
    if answer.is_empty() {
        return Some(default);
    }
    if let Some(index) = choices
        .iter()
        .position(|choice| choice.eq_ignore_ascii_case(answer))
    {
        return Some(index);
    }
    let answer = answer.to_ascii_lowercase();
    let mut matches = choices
        .iter()
        .enumerate()
        .filter(|(_, choice)| choice.to_ascii_lowercase().starts_with(&answer));
    let (index, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(index)
}

fn choose(prompt: &str, choices: &[&str], default: usize) -> Result<Option<usize>> {
    let mut stderr = std::io::stderr().lock();
    write!(
        stderr,
        "{prompt} ({}) [{}]: ",
        choices.join("/"),
        choices[default]
    )?;
    stderr.flush()?;
    drop(stderr);
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer)? == 0 {
        return Ok(None);
    }
    Ok(parse_choice(&answer, choices, default))
}

/// The standing at the caller's position, and whether the caller runs inside
/// the room there, where `rimz accounts use` can move it.
pub(crate) fn position_standing(
    globals: &GlobalFlags,
    config: &rimz::config::MachineConfig,
) -> Result<(rimz::room::AccountStanding, bool)> {
    let position = rimz::WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
    let standing = rimz::room::AccountStanding::at(&position.project_root, config)?;
    let in_room = pinned_room_root()
        .is_some_and(|pin| pin.canonicalize().ok() == position.project_root.canonicalize().ok());
    Ok((standing, in_room))
}

fn confirm_cross_repo_worktree_with(
    workspace: &rimz::ResolvedWorkspace,
    is_terminal: bool,
    confirm: impl FnOnce(&str) -> Result<bool>,
    mut write_stderr: impl FnMut(&str) -> std::io::Result<()>,
) -> Result<bool> {
    let Some(cwd_root) = workspace.cwd_project_root.as_deref() else {
        return Ok(true);
    };
    if cwd_root == workspace.project_root {
        return Ok(true);
    }

    let (details, question) =
        rimz::launcher::checkout::cross_repo_prompt(&workspace.project_root, cwd_root);
    write_stderr(&format!(
        "rimz: {} the room root and current Git root differ",
        render::paint(render::palette::warn().bold(), "warning:")
    ))?;
    write_stderr(&details)?;

    if !is_terminal {
        use rimz::launcher::Interaction;
        return rimz::launcher::Unattended.cross_repo(workspace);
    }
    if !confirm(question)? {
        write_stderr("Launch aborted; nothing changed.")?;
        return Ok(false);
    }
    Ok(true)
}

pub(crate) fn machine_config() -> std::sync::Arc<rimz::config::MachineConfig> {
    rimz::config::MachineConfig::load_lenient()
}

/// The machine's routine-command policy as managed hook installs take it.
pub(crate) fn hook_install_options() -> rimz::agents::HookInstallOptions {
    rimz::agents::HookInstallOptions {
        allow_routine_rimz: machine_config().agents.allow_routine_rimz,
    }
}

fn require_worktree_config(config: &rimz::config::MachineConfig) -> Result<()> {
    config.require_readable_core("create a worktree")?;
    Ok(())
}

fn write_config_notices(
    config: &rimz::config::MachineConfig,
    stderr: &mut impl Write,
) -> std::io::Result<()> {
    for (path, error) in &config.notices.unreadable_files {
        writeln!(
            stderr,
            "rimz: warning: {error}; using built-in defaults for this file; correct {}; `rimz config get` shows the strict error",
            path.display(),
        )?;
    }
    for notice in &config.notices.unknown_keys {
        writeln!(stderr, "rimz: {notice}")?;
    }
    for notice in config.notices.key_bindings.values() {
        writeln!(stderr, "rimz: {notice}")?;
    }
    for warning in &config.notices.definition_warnings {
        writeln!(stderr, "rimz: warning: {warning}")?;
    }
    for warning in config.notices.skipped_loop_tasks.values() {
        writeln!(stderr, "rimz: {warning}")?;
    }
    Ok(())
}

pub(crate) fn report_unknown_config_keys(config: &rimz::config::MachineConfig) -> Result<()> {
    write_config_notices(config, &mut std::io::stderr().lock())?;
    Ok(())
}

pub(crate) fn report_definition_errors(config: &rimz::config::MachineConfig) -> Result<()> {
    let mut err = render::err();
    for error in &config.notices.definition_errors {
        writeln!(err, "rimz: {error}")?;
    }
    Ok(())
}

pub(crate) fn report_project_definition_errors(
    effective: &rimz::config::effective::LaunchAgents,
) -> Result<()> {
    let mut err = render::err();
    for error in effective.project_definition_errors() {
        writeln!(err, "rimz: {error}")?;
    }
    for error in effective.repo_workflow_definition_errors() {
        writeln!(err, "rimz: {error}")?;
    }
    Ok(())
}

pub(crate) fn open_existing_store(workspace: &rimz::ResolvedWorkspace) -> Result<Option<Store>> {
    let paths =
        StatePaths::for_project_root(&workspace.project_root).context("preparing store paths")?;
    open_existing_store_at(paths)
}

pub(crate) fn open_existing_store_at(paths: StatePaths) -> Result<Option<Store>> {
    if rimz::workspace::record::read(&paths.workspace_record).is_err() {
        return Ok(None);
    }
    let runtime = RuntimePaths::for_state(&paths).context("preparing runtime paths")?;
    Ok(Store::open_existing(paths, runtime))
}

fn no_room(location: impl std::fmt::Display) -> String {
    rimz::workspace::WorkspaceErr::NoRoom {
        location: location.to_string(),
    }
    .to_string()
}

fn require_existing_store(workspace: &rimz::ResolvedWorkspace) -> Result<Store> {
    open_existing_store(workspace)?
        .with_context(|| no_room(format_args!("at {}", workspace.project_root.display())))
}

pub(crate) fn runtime_paths_for(workspace_id: WorkspaceId) -> Result<RuntimePaths> {
    let runtime = RuntimePaths::for_workspace(workspace_id).context("preparing runtime paths")?;
    runtime
        .ensure_runtime_dirs()
        .context("preparing runtime dirs")?;
    Ok(runtime)
}

/// The work pane behind `sidebar` in `listing`, by the room's one rule
/// ([`rimz::pane::work_pane_behind`]) over the per-tab memory of the room's
/// published pane frame. An absent or unreadable frame remembers nothing.
fn sidebar_work_pane<'a>(
    listing: &'a [rimz::pane::PaneRef],
    sidebar: &rimz::ids::PaneId,
    runtime: &RuntimePaths,
    session_name: &str,
) -> Option<&'a rimz::pane::PaneRef> {
    let frame = rimz::sidebar::cache::read_snapshot_cache(&runtime.pane_frame_path(), session_name);
    let remembered: Vec<_> = frame.iter().flat_map(|frame| frame.work_panes()).collect();
    let panes: Vec<_> = listing
        .iter()
        .map(|pane| {
            (
                &pane.pane_id,
                pane.view_id.as_deref(),
                pane.is_rimz_sidebar(),
            )
        })
        .collect();
    let work_pane = rimz::pane::work_pane_behind(&panes, sidebar, &remembered)?;
    listing.iter().find(|pane| pane.pane_id == *work_pane)
}

/// The agent roster the sidebar shows: the cached rollup with the daemon-mode
/// reap applied, so paneless Codex ghosts the app-server no longer holds drop
/// exactly as `rimz agents list` and the sidebar drop them. Best-effort and
/// fail-safe — an absent daemon-reap cache keeps every session
/// (see `SidebarSnapshot::reap_runtime`).
pub(crate) fn alive_snapshot(store: &Store, session: &str) -> Result<SidebarSnapshot> {
    let base = store.snapshot_cached().context("reading agent snapshot")?;
    Ok(rimz::sidebar::consumer::cached_alive_snapshot(
        base,
        store.runtime_paths(),
        session,
    ))
}

/// Inputs for recording one reset-credit redemption attempt in both the
/// per-home assist log and the account-shared quota ledger.
struct RedeemAttempt<'a> {
    runtime: &'a RuntimePaths,
    login: &'a rimz::ids::LoginKey,
    resolved_login: Option<&'a rimz::agents::ProviderLogin>,
    ambient: &'a std::collections::BTreeMap<String, String>,
    request_id: uuid::Uuid,
    trigger: rimz::agents::spending::quota::RedeemTrigger,
    report: &'a rimz::harness::auto_redeem::RedeemReport,
    usage: Option<(
        rimz::agents::AccountUsageIdentity,
        rimz::agents::AccountUsageSnapshot,
        u64,
    )>,
    error: Option<String>,
}

/// Publish any post-reset usage snapshot and append the matching assist-log
/// and quota-ledger records from one set of attempt facts.
fn record_redeem_attempt(attempt: RedeemAttempt<'_>) {
    let login_env = attempt
        .resolved_login
        .map(|resolved| resolved.env(attempt.ambient));
    let resolved = attempt.resolved_login.zip(login_env.as_ref());
    let after = attempt
        .usage
        .as_ref()
        .and_then(|(_, snapshot, _)| snapshot.rate_limits.as_ref())
        .map(|limits| limits.windows.clone());
    if let Some((identity, snapshot, read_at_ms)) = attempt.usage {
        rimz::sidebar::refresh::publish_account_usage_snapshot(
            attempt.runtime,
            attempt.login,
            resolved,
            identity,
            snapshot,
            read_at_ms,
        );
    }
    let outcome = if attempt.error.is_none() {
        attempt
            .report
            .outcome
            .map(|outcome| outcome.as_str().to_owned())
    } else {
        None
    };
    let request_id_str = attempt.request_id.to_string();
    rimz::harness::assist_log::append(&rimz::harness::assist_log::AssistRecord {
        at: jiff::Timestamp::now(),
        assist: rimz::harness::assist_log::Assist::AutoRedeem {
            kind: attempt.login.kind.to_string(),
            login: Some(attempt.login.name.clone()),
            reason: attempt.report.reason,
            request_id: request_id_str.clone(),
            credits: attempt.report.credits,
            soonest_expiry: attempt.report.soonest_expiry,
            natural_reset: attempt.report.natural_reset,
            outcome: outcome.clone(),
            windows_reset: attempt.report.windows_reset,
            window_resets: attempt.report.window_resets.clone(),
            error: attempt.error.clone(),
        },
    });
    let Some(identity) = resolved.and_then(|(login, env)| {
        rimz::agents::spending::quota::identity_for_login(
            login,
            &rimz::agents::ProviderAccountScope::KindWide,
            env,
            &attempt.runtime.spending_history,
        )
    }) else {
        tracing::warn!(
            login = %attempt.login,
            tags.operation = "quota_ledger.redeem_identity",
            "quota ledger skipped redeem: credential home could not be resolved",
        );
        let _ = writeln!(
            std::io::stderr().lock(),
            "rimz: warning: could not resolve credential home for quota ledger redeem record"
        );
        return;
    };
    let record = rimz::agents::spending::quota::QuotaRedeem {
        at: attempt.report.attempted_at,
        provider: identity.provider,
        home: identity.home,
        request_id: request_id_str,
        trigger: attempt.trigger,
        reason: attempt.report.reason.as_str().to_owned(),
        credits: attempt.report.credits,
        outcome,
        windows_reset: attempt.report.windows_reset,
        window_resets: attempt
            .report
            .window_resets
            .iter()
            .map(|entry| rimz::agents::spending::quota::QuotaWindowReset {
                duration_mins: entry.duration_mins,
                resets_at: entry.resets_at,
            })
            .collect(),
        soonest_expiry: attempt.report.soonest_expiry,
        natural_reset: attempt.report.natural_reset,
        error: attempt.error,
        before: attempt.report.before.clone(),
        after,
    };
    if let Err(err) =
        rimz::agents::spending::quota::record_redeem(&attempt.runtime.spending_history, record)
    {
        tracing::warn!(
            login = %attempt.login,
            tags.operation = "quota_ledger.redeem_write",
            error = &err as &dyn std::error::Error,
            "quota ledger redeem write failed",
        );
        let _ = writeln!(
            std::io::stderr().lock(),
            "rimz: warning: failed to record quota redeem in ledger: {err}"
        );
    }
}

// The shipped flag surface, pinned as a snapshot. `help.rs` already guards the
// visible subcommand list; this covers the flags under each one.
#[cfg(test)]
#[path = "surface_tests.rs"]
mod surface_tests;

#[cfg(test)]
mod tests;
