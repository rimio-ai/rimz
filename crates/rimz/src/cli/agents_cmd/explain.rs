//! Read-only launch inspection through the real launch compiler.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;

use rimz::agents::capabilities::SystemTextChannel;
use rimz::agents::{PermissionMode, PresetArgMatcher, PresetField};
use rimz::config::effective::ProfileScope;
use rimz::config::{Isolation, SkillName};
use rimz::harness::budget::BudgetSpec;
use rimz::harness::launch::{self, ExecAction, ExecIdentity, ExecRequest};
use rimz::harness::launch_plan::{self, LaunchPlan, LaunchPlanInputs};
use rimz::harness::team_prompt::{self, BUILT_IN_CONSENSUS, Consensus};
use rimz::mcp::catalog::{Capability, LoadMode, SERVER_NAME, Tool, render_listing, tools_for};
use rimz::mcp::launch_env;
use rimz::mcp::wording::Wording;
use rimz::sandbox::{EnvPin, Mount, SkippedSkill};

use super::{LaunchOverrideArgs, launch_resolve};
use crate::cli::render::Table;
use crate::cli::{self, GlobalFlags, render};

#[derive(Debug, Args)]
pub(super) struct ExplainArgs {
    /// Profile, team role, or agent address.
    #[arg(value_name = "PROFILE|@HANDLE")]
    target: String,
    #[command(flatten)]
    overrides: LaunchOverrideArgs,
    /// Cap the member's spend for the session or local day.
    #[arg(long, value_name = "AMOUNT[/day]")]
    budget: Option<BudgetSpec>,
    /// Emit the launch plan as JSON.
    #[arg(long, conflicts_with = "prompt")]
    json: bool,
    /// Print only the composed system prompt and RimZ reminder.
    #[arg(long)]
    prompt: bool,
    /// Print only the MCP servers, tools, and load modes the launch gets, then the full text of
    /// RimZ's tools.
    #[arg(long, conflicts_with_all = ["json", "prompt"])]
    mcps: bool,
    /// Explain PROFILE from subagents/, as `rimz agents --subagent-profile` launches it.
    #[arg(long)]
    subagent_profile: bool,
    /// Override fields of the middleware context `ctx` and its lazy facts: a JSON object, inline
    /// (`{...}`) or a file path.
    #[arg(long, value_name = "JSON|PATH")]
    context: Option<String>,
}

pub(super) fn run(args: ExplainArgs, globals: &GlobalFlags) -> Result<()> {
    let mut warnings = Vec::new();
    let mut accepted_trace = None;
    let result = explain(&args, globals, &mut warnings, &mut accepted_trace);
    if result.is_err() && accepted_trace.is_some() {
        emit_explain_failure(&args, &warnings, accepted_trace.as_ref())?;
    }
    result
}

fn explain(
    args: &ExplainArgs,
    globals: &GlobalFlags,
    warnings: &mut Vec<String>,
    accepted_trace: &mut Option<rimz::harness::middleware::EvalTrace>,
) -> Result<()> {
    validate_target_overrides(args)?;
    let context = args
        .context
        .as_deref()
        .map(|raw| cli::json_object_arg("--context", raw))
        .transpose()?;
    let workspace =
        rimz::workspace::WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
    let store = cli::open_existing_store(&workspace)?;
    let snapshot = store
        .as_ref()
        .map(rimz::Store::snapshot_cached)
        .transpose()?;
    let machine = cli::machine_config();
    if !args.target.starts_with('@') {
        machine.require_readable_core_for_launch()?;
    }
    cli::report_unknown_config_keys(&machine)?;
    let effective = rimz::config::effective::load(&machine, &workspace.project_root)?;
    let state = rimz::StatePaths::for_project_root(&workspace.project_root)?;
    let runtime = rimz::RuntimePaths::for_state(&state)?;
    let channel = cli::current_channel(&workspace, store.as_ref());
    let (request, cwd, action_note, system_prompt_digest, scope, tuning) = if args
        .target
        .starts_with('@')
    {
        let store = store.as_ref().with_context(|| {
            cli::no_room(format_args!("at {}", workspace.project_root.display()))
        })?;
        let snapshot = snapshot
            .as_ref()
            .expect("an existing store supplied the snapshot");
        let (agent, _) = super::resolve_live_or_audit(
            store,
            &workspace,
            &runtime,
            snapshot,
            &args.target,
            &channel.address_context(),
        )?;
        let scope = ProfileScope::for_launch(agent.profile_scope, agent.is_launched_child());
        let (resolved_scope, profiles) = scope.resolve_launch(
            agent.profile.as_deref(),
            &effective.profiles,
            &effective.subagent_profiles,
        );
        let fallback = (resolved_scope == ProfileScope::Subagents).then_some(&effective.profiles);
        let teams = effective.teams_for_agent(&agent, snapshot.agents.iter());
        let posture =
            rimz::launcher::swap::member_posture(&agent, profiles, fallback, teams, &machine.tiers);
        if let Some(reason) = &posture.degraded {
            warnings.push(format!("{reason}; showing bare {} posture", agent.kind));
        }
        let cwd = agent
            .worktree_path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.worktree_root.clone());
        let (action, provider_login, note) =
            rimz::launcher::relaunch::relaunch_action(&agent, None, &machine.accounts, &cwd)?;
        let login = provider_login.stamp();
        (
            rimz::launcher::swap::relaunch_request(&agent, &posture, action, login, None),
            cwd,
            note.map(str::to_owned),
            agent.system_prompt_digest.clone(),
            scope,
            posture.launch.tuning.clone(),
        )
    } else {
        warnings.extend(
            rimz::config::project_key_notices(&workspace.project_root)
                .into_iter()
                .map(|notice| notice.to_string()),
        );
        let embedded = rimz::harness::plan::EmbeddedAdmission::Inspect;
        let scope = if args.subagent_profile {
            ProfileScope::Subagents
        } else {
            ProfileScope::Agents
        };
        let (seat, knobs) =
            launch_resolve::fresh_seat_and_knobs(Some(args.target.clone()), &args.overrides, None)?;
        let projection = store
            .as_ref()
            .map(|store| store.runtime_projection(rimz::RuntimeScope::Audit))
            .transpose()?;
        let agents = projection
            .as_ref()
            .map_or(&[][..], |projection| &projection.agents[..]);
        let explained =
            match rimz::launcher::explain_layout_launch(rimz::launcher::ExplainLaunchRequest {
                workspace: &workspace,
                runtime: &runtime,
                state: &state,
                snapshot: snapshot.as_ref(),
                machine: &machine,
                effective: &effective,
                seat: &seat,
                knobs: &knobs,
                scope,
                budget: args.budget,
                lane: channel.as_deref().filter(|_| !args.subagent_profile),
                embedded,
                agents,
                context: context.as_ref(),
                now: jiff::Timestamp::now(),
            }) {
                Ok(explained) => explained,
                Err(rimz::launcher::ExplainLaunchError::InvalidContext(message)) => {
                    return Err(cli::UsageError::new(message).into());
                }
                Err(rimz::launcher::ExplainLaunchError::Failed {
                    error,
                    warnings: fail_warnings,
                    trace,
                }) => {
                    warnings.extend(fail_warnings.iter().map(ToString::to_string));
                    emit_explain_failure(args, warnings, trace.as_deref())?;
                    return Err(map_explain_launch_error(error));
                }
            };
        warnings.extend(explained.warnings.iter().map(ToString::to_string));
        *accepted_trace = explained.trace;
        let cell = single_agent_cell(&explained.layout, &args.target, "explain describes")?;
        // Explain launches nothing, so a refusal the real launch would raise
        // is reported and the plan renders without ancestry.
        let ancestry = match projection.as_ref().and_then(|projection| {
            rimz::harness::ancestry::resolve_caller(&projection.agents).map(|caller| {
                rimz::harness::ancestry::resolve_launch_caller(&projection.agents, &caller)
                    .and_then(|caller| {
                        rimz::harness::ancestry::resolve_launch_ancestry(
                            Some(caller),
                            false,
                            machine.agents.max_chain_length,
                        )
                    })
            })
        }) {
            Some(Ok(ancestry)) => ancestry,
            Some(Err(refusal)) => {
                warnings.push(format!(
                    "a real launch from here would be refused ({refusal}); the plan below assumes no launch ancestry"
                ));
                None
            }
            None => None,
        };
        let caller = rimz::harness::ancestry::resolve_calling_agent(agents).ok();
        let lane = rimz::harness::lanes::decide(&rimz::harness::lanes::LaneRequest {
            project_root: &workspace.project_root,
            target: &workspace.worktree_root,
            typed: None,
            team: explained.team_name.as_deref(),
            joins_cohort: explained.inferred_lane.is_some(),
            caller: rimz::launcher::context::caller_lane(&workspace.project_root, caller, false),
            agents,
        })?;
        let identities = rimz::harness::plan::launch_identity_requests(
            &explained.layout,
            None,
            None,
            explained.team_name.as_deref(),
            Some(&lane),
            None,
            None,
            ancestry.as_ref(),
        )?;
        let mut params = identities
            .into_iter()
            .next()
            .expect("one cell yields one identity request")
            .launch;
        if args.subagent_profile {
            params.profile_scope = Some(scope);
        }
        params.login = explained.login.stamp();
        let tuning = cell.tuning.clone();
        let request = ExecRequest::fresh(
            cell,
            ExecIdentity {
                row_key: None,
                resume_model_override: false,
                name: None,
                name_explicit: false,
                launch_id: None,
                params,
            },
            None,
            false,
        );
        (
            request,
            workspace.worktree_root.clone(),
            None,
            None,
            scope,
            tuning,
        )
    };
    rimz::agents::find_definition(request.kind.as_str())
        .ok_or_else(|| anyhow::anyhow!("unknown agent kind `{}`", request.kind))?;
    let isolation = Isolation::resolve(
        request.identity.params.isolation,
        request.isolation_default,
        machine.agents.isolation,
    );
    let bwrap =
        rimz::sandbox::preflight_launch(isolation, &request.kind, request.skills.is_some())?;
    let ambient_env = rimz::agents::ambient_env();
    // As in the exec wrapper, only a child reads durable rows, and a failed read
    // becomes the plan's warning instead of failing the preview.
    let audit_rows = match store.as_ref() {
        Some(store) if request.identity.params.parent_agent_id.is_some() => {
            store.audit_rows().map_err(|err| format!("{err:#}"))
        }
        _ => Ok(rimz::store::runtime::AuditRows::default()),
    };
    let plan = launch_plan::compile(LaunchPlanInputs {
        recorded_system_prompt_digest: system_prompt_digest.as_deref(),
        request: &request,
        cwd: &cwd,
        project_root: &workspace.project_root,
        rimz_bin: &rimz::proc::rimz_exe(),
        runtime: &runtime,
        state: &state,
        effective: Some(&effective),
        machine: &machine,
        accounts: &machine.accounts,
        isolation,
        bwrap: bwrap.as_deref(),
        agents: audit_rows.as_ref().map_err(String::as_str),
        ambient_env: &ambient_env,
        agent_shell: machine.agents.shell.as_deref(),
        host_mnt_ns: None,
        host_relay: None,
    })?;
    warnings.extend(plan.warnings.iter().map(ToString::to_string));
    let report = ExplainReport::new(
        args,
        &plan,
        scope,
        &effective,
        &tuning,
        bwrap.as_deref(),
        warnings,
        action_note,
        accepted_trace.as_ref(),
    )?;
    for warning in &report.warnings {
        writeln!(render::err(), "rimz: {warning}")?;
    }
    if args.json {
        return render::json_pretty(&report);
    }
    if args.mcps {
        return render::finish(write_mcps(
            &plan,
            machine.agents.rimz_mcp_server,
            &mut render::out(),
        ));
    }
    if args.prompt {
        write_prompt(&report.prompt, &mut render::out())?;
        if let Some(notice) = undelivered_reminder_notice(&report.prompt, report.kind.as_str()) {
            writeln!(render::err(), "rimz: {notice}")?;
        }
        return Ok(());
    }
    render_explain(&report)
}

/// What a launch hands its provider for MCP: RimZ's server and the load mode
/// of each of its tools (Pi's own exposure on Pi), the user's servers it
/// keeps, each load mark the adapter did not apply beside the line it
/// concerns, and the provider arguments that carry them, all read from the
/// compiled plan; then the instructions and each tool's description and
/// schema, as the server sends them.
fn write_mcps(plan: &LaunchPlan, server_on: bool, w: &mut impl Write) -> std::io::Result<()> {
    let kind = plan.request.kind.as_str();
    let adapter = rimz::agents::find_definition(kind).expect("compiled agent has an adapter");
    let mut servers = render::KeyVals::new().indent(2);
    if !adapter.takes_mcp_servers() {
        servers.push(
            "rimz",
            render::cell(format!(
                "{kind} takes no MCP servers from a launch; it loads its own as configured"
            )),
        );
        writeln!(w, "MCP servers")?;
        return servers.render(w);
    }
    let process = plan.process();
    let rides_agent_file = adapter.rides_agent_file();
    let inline_config = (kind == "opencode").then(|| opencode_mcp_members(&process.env));
    let arguments = if let Some(members) = &inline_config {
        members
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect()
    } else if rides_agent_file {
        agent_file_mcp_lines(plan)
    } else {
        mcp_arguments(&process.provider_argv)
    };
    let served = &plan.mcp_capabilities[..];
    let launch_env_keys: Vec<&str> = if adapter.serves_mcp_from_launch_env() {
        [launch_env::ENV_SERVE, launch_env::ENV_CWD]
            .into_iter()
            .chain(
                adapter
                    .mcp_launch_env(None, None, None)
                    .into_iter()
                    .map(|(key, _)| key),
            )
            .collect()
    } else if inline_config.is_some() {
        vec![OPENCODE_TOOL_LOADS]
    } else {
        Vec::new()
    };
    let launch_env: Vec<(&str, &str)> = launch_env_keys
        .iter()
        .filter_map(|key| Some((*key, process.env.get(*key)?.as_str())))
        .collect();
    // A resume writes no agent file: the conversation keeps the servers it started with, except
    // a server the provider starts from its own config, which follows each launch's env.
    let resumes = rides_agent_file && !matches!(plan.request.action, ExecAction::Launch { .. });
    let kept = "kept from the conversation's start: a resume writes no agent file";
    let rimz_line = if let Some((flag, value)) = &plan.mcp_switched_off {
        format!("off: {flag} {value}").trim_end().to_owned()
    } else if let Some(stale) = &plan.mcp_stale {
        format!("not handed over: {stale}")
    } else if !served.is_empty() {
        let names: Vec<_> = served.iter().map(|c| c.name()).collect();
        match adapter.mcp_server_name() {
            SERVER_NAME => format!("serves {}", names.join(", ")),
            name => format!("serves {} as `{name}`", names.join(", ")),
        }
    } else if resumes && !adapter.serves_mcp_from_launch_env() {
        kept.to_owned()
    } else if !server_on {
        "off: [agents] rimz-mcp-server = false".to_owned()
    } else if rides_agent_file && plan.agent_file.is_none() && !adapter.serves_mcp_from_launch_env()
    {
        "not handed over: this launch writes no agent file".to_owned()
    } else {
        format!(
            "not handed over: {}",
            if plan.request.rimz_capabilities.is_some() {
                "its capabilities name no RimZ capability with MCP tools"
            } else {
                "the mcps list names no RimZ capability"
            }
        )
    };
    // A capability's mark shows on its tools' rows, and any other mark of RimZ's on this line (a
    // mark on `rimz` also on each row that reads it).
    let unapplied = &process.unapplied_marks;
    let rimz_marks = unapplied.iter().filter(|mark| {
        mark.user_server().is_none()
            && mark
                .capability()
                .is_none_or(|capability| !served.contains(&capability))
    });
    servers.push("rimz", render::cell(with_marks(rimz_line, rimz_marks)));
    let user_line = if resumes {
        kept.to_owned()
    } else if inline_config.is_some() {
        opencode_user_servers(&process.env)
    } else {
        user_servers(plan, &arguments, rides_agent_file)
    };
    let user_marks = unapplied.iter().filter(|mark| mark.user_server().is_some());
    servers.push(
        "your servers",
        render::cell(with_marks(user_line, user_marks)),
    );
    writeln!(w, "MCP servers")?;
    servers.render(w)?;
    if !plan.hidden_skills.is_empty() {
        writeln!(w, "\nHidden skills")?;
        for skill in &plan.hidden_skills {
            writeln!(
                w,
                "  {skill}: the launch serves its MCP tools, so the model is not offered the skill"
            )?;
        }
    }
    let wording = Wording::read_home();
    let tools: Vec<_> = tools_for(served).collect();
    if !served.is_empty() {
        let mut table = Table::new(["CAPABILITY", "TOOL", "TOKENS", "LOAD"]).right(&[2]);
        let mut total = 0;
        for tool in &tools {
            let size = tool.tokens(&wording);
            total += size;
            let load = if inline_config.is_some() {
                opencode_load(&arguments, &launch_env, tool.name)
            } else {
                adapter
                    .mcp_tool_load(&process.env, tool.name)
                    .unwrap_or_else(|| load_mode(&arguments, &launch_env, tool.capability))
            };
            let mut marks: Vec<_> = unapplied
                .iter()
                .filter(|mark| tool.capability.is_some() && mark.capability() == tool.capability)
                .collect();
            // A tool with no mark of its own shows the mark on `rimz` whose mode its load reads.
            if marks.is_empty() {
                marks.extend(
                    unapplied
                        .iter()
                        .filter(|mark| mark.server_mode().is_some_and(|mode| mode.name() == load)),
                );
            }
            table.row([
                render::cell(tool.group_name()),
                render::cell(tool.name),
                render::cell(format!("~{size}")),
                render::cell(with_marks(load.to_owned(), marks.into_iter())),
            ]);
        }
        writeln!(w, "\nTools")?;
        table.render(w)?;
        writeln!(w, "total: ~{total} tokens in {} tools", tools.len())?;
    }
    if !arguments.is_empty() {
        let heading = if inline_config.is_some() {
            "Inline config (OPENCODE_CONFIG_CONTENT)"
        } else if rides_agent_file {
            "Agent file"
        } else {
            "Provider arguments"
        };
        writeln!(w, "\n{heading}")?;
        for (flag, value) in &arguments {
            writeln!(w, "  {flag} {value}")?;
        }
    }
    if !launch_env.is_empty() {
        writeln!(w, "\nLaunch environment")?;
        for (key, value) in &launch_env {
            writeln!(w, "  {key}={value}")?;
        }
    }
    let pointers: &[&str] = match kind {
        "claude" => &[
            "claude mcp list: the servers Claude connects for the account and project",
            "/context in the session: what fills Claude's context, its MCP tools included",
        ],
        "codex" => &[
            "CODEX_ROLLOUT_TRACE_ROOT=<dir> on a launch: Codex writes each request's tool \
             declarations there",
        ],
        "pi" => &["/mcp in the Pi session: the rimz server and each tool's exposure"],
        "grok" => &[
            "grok mcp list: the servers Grok configures",
            "/mcp in the Grok session: the rimz server and its tools",
        ],
        _ => &[],
    };
    writeln!(w, "\nCheck it")?;
    writeln!(w, "  rimz mcp tools: every RimZ tool and its size")?;
    for pointer in pointers {
        writeln!(w, "  {pointer}")?;
    }
    if served.is_empty() {
        return Ok(());
    }
    let modes: Vec<_> = served
        .iter()
        .filter_map(|&capability| {
            LoadMode::from_name(load_mode(&arguments, &launch_env, Some(capability)))
                .map(|mode| (capability, mode))
        })
        .collect();
    let server_wide = LoadMode::from_name(load_mode(&arguments, &launch_env, None));
    let load = |tool: &Tool| {
        if inline_config.is_some() {
            return opencode_load(&arguments, &launch_env, tool.name);
        }
        if let Some(load) = adapter.mcp_tool_load(&process.env, tool.name) {
            return load;
        }
        modes
            .iter()
            .find(|(capability, _)| Some(*capability) == tool.capability)
            .map(|(_, mode)| *mode)
            .or(server_wide)
            .map_or("default", LoadMode::name)
    };
    writeln!(w, "\nServed text")?;
    writeln!(
        w,
        "  what RimZ's server puts in context, word for word; rimz cannot see the tools of your \
         own MCP servers\n"
    )?;
    write!(
        w,
        "{}",
        render_listing(&tools, served, &modes, load, &wording)
    )
}

/// `line`, then each mark the launch does not apply that concerns it, and why.
fn with_marks<'a>(
    line: String,
    marks: impl Iterator<Item = &'a rimz::agents::capabilities::UnappliedMark>,
) -> String {
    marks.fold(line, |line, mark| format!("{line}; {mark}"))
}

/// The user's servers a launch keeps, read from what the adapter wrote: the
/// name-only items an agent file lists beside `inheritMcp: false`, and on a kind
/// whose prompt rides an agent file nothing else; a Claude allowlist in its
/// settings (a file or the inline `--settings`), or the servers a Codex `-c`
/// override switches off.
fn user_servers(plan: &LaunchPlan, arguments: &[(&str, &str)], rides_agent_file: bool) -> String {
    if arguments.contains(&("inheritMcp:", "false")) {
        let items = arguments
            .iter()
            .find(|(key, _)| *key == "mcpServers:")
            .and_then(|(_, value)| serde_json::from_str::<Vec<serde_json::Value>>(value).ok())
            .unwrap_or_default();
        let names: Vec<_> = items
            .iter()
            .filter_map(|item| item["name"].as_str())
            .filter(|name| *name != SERVER_NAME)
            .collect();
        let names = if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        };
        return format!("only {names} (inheritMcp: false)");
    }
    if rides_agent_file {
        return "every server the account and project configure".to_owned();
    }
    let process = plan.process();
    let inline = process
        .provider_argv
        .windows(2)
        .rev()
        .find(|pair| pair[0] == "--settings")
        .and_then(|pair| serde_json::from_str::<serde_json::Value>(&pair[1]).ok());
    if let Some(allowed) = process
        .settings()
        .or(inline.as_ref())
        .and_then(|settings| settings.get("allowedMcpServers"))
        .and_then(serde_json::Value::as_array)
    {
        let names: Vec<_> = allowed
            .iter()
            .filter_map(|entry| entry["serverName"].as_str())
            .filter(|name| *name != SERVER_NAME)
            .collect();
        let names = if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        };
        return format!("only {names} (allowedMcpServers)");
    }
    // Codex applies the last `mcp_servers=` table it is given.
    let table = mcp_arguments(&process.provider_argv)
        .into_iter()
        .filter(|(_, value)| value.starts_with("mcp_servers="))
        .filter_map(|(_, value)| toml::from_str::<toml::Table>(value).ok())
        .filter_map(|table| table.get("mcp_servers")?.as_table().cloned())
        .next_back()
        .unwrap_or_default();
    let switched_off: Vec<_> = table
        .iter()
        .filter(|(_, entry)| entry.get("enabled").and_then(toml::Value::as_bool) == Some(false))
        .map(|(name, _)| name.as_str())
        .collect();
    if switched_off.is_empty() {
        return "every server the account and project configure".to_owned();
    }
    format!("switched off: {}", switched_off.join(", "))
}

/// A capability's load mode as the launch passes it. On Claude, a
/// `--always` or `--deferred` flag naming it in the `rimz` server's
/// `--mcp-config` args, else that entry's `alwaysLoad`; on Antigravity, its
/// mark in the launch's `RIMZ_MCP_SERVE` (`launch_env`); on Codex, the
/// server's `omit_tools_from` override, where `["deferred"]` loads its tools
/// from the start and `[]` defers them; the last one passed wins, as in
/// Codex. `default` when neither is passed. With no `capability`, as for
/// `guide`, only the server-wide mode counts, which the launch env never sets.
fn load_mode(
    arguments: &[(&str, &str)],
    launch_env: &[(&str, &str)],
    capability: Option<Capability>,
) -> &'static str {
    if let Some((_, value)) = launch_env
        .iter()
        .find(|(key, _)| *key == launch_env::ENV_SERVE)
    {
        return launch_env::parse(value)
            .ok()
            .and_then(|served| {
                served
                    .into_iter()
                    .find(|(served, _)| Some(*served) == capability)?
                    .1
            })
            .map_or("default", LoadMode::name);
    }
    let omit_prefix = format!("mcp_servers.{SERVER_NAME}.omit_tools_from=");
    let mut load = None;
    for (flag, value) in arguments {
        if *flag == "--mcp-config" {
            let Ok(config) = serde_json::from_str::<serde_json::Value>(value) else {
                continue;
            };
            let Some(server) = config["mcpServers"].get(SERVER_NAME) else {
                continue;
            };
            let args: Vec<&str> = server["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect();
            let flagged = args
                .windows(2)
                .filter(|pair| capability.is_some_and(|capability| pair[1] == capability.name()))
                .find_map(|pair| pair[0].strip_prefix("--").and_then(LoadMode::from_name));
            let server_wide = server["alwaysLoad"].as_bool().map(|always| {
                if always {
                    LoadMode::Always
                } else {
                    LoadMode::Deferred
                }
            });
            load = flagged.or(server_wide).or(load);
        } else if let Some(omit) = value.strip_prefix(&omit_prefix) {
            let Ok(table) = toml::from_str::<toml::Table>(&format!("omit = {omit}")) else {
                continue;
            };
            let Some(surfaces) = table["omit"].as_array() else {
                continue;
            };
            let mode = if surfaces
                .iter()
                .any(|surface| surface.as_str() == Some("deferred"))
            {
                LoadMode::Always
            } else {
                LoadMode::Deferred
            };
            load = Some(mode);
        }
    }
    load.map_or("default", LoadMode::name)
}

/// The RimZ plugin's per-tool loads on an OpenCode launch.
const OPENCODE_TOOL_LOADS: &str = "RIMZ_LAUNCH_MCP_TOOLS";
const OPENCODE_MCP_MEMBERS: &str = "RIMZ_OPENCODE_MCP_CONFIG";

/// The MCP members an OpenCode launch writes into `OPENCODE_CONFIG_CONTENT`, as its
/// `RIMZ_OPENCODE_MCP_CONFIG` records them: RimZ's `rimz` record, then its `policies` and
/// `permissions` rules, each as compact JSON. An inherited inline value's own members never
/// print, since they may carry a server's secrets.
fn opencode_mcp_members(env: &BTreeMap<String, String>) -> Vec<(&'static str, String)> {
    let Some(written) = env
        .get(OPENCODE_MCP_MEMBERS)
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    else {
        return Vec::new();
    };
    [
        ("mcp.servers.rimz", written.get("server")),
        ("policies", written.get("policies")),
        ("permissions", written.get("permissions")),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key, value?.to_string())))
    .collect()
}

/// A RimZ tool's load on OpenCode: its entry in the plugin's per-tool loads, else `native`
/// where the `rimz` record sets `codemode: false`, else `default` (behind `execute`).
fn opencode_load(
    members: &[(&str, &str)],
    launch_env: &[(&str, &str)],
    tool: &str,
) -> &'static str {
    let listed = launch_env
        .iter()
        .find(|(key, _)| *key == OPENCODE_TOOL_LOADS)
        .and_then(|(_, raw)| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|loads| loads.get(tool)?.as_str().map(str::to_owned));
    match listed.as_deref() {
        Some("native") => return "native",
        Some("pinned") => return "pinned",
        Some("code") => return "code mode",
        _ => {}
    }
    let native = members
        .iter()
        .find(|(key, _)| *key == "mcp.servers.rimz")
        .and_then(|(_, raw)| serde_json::from_str::<serde_json::Value>(raw).ok())
        .is_some_and(|record| record["codemode"] == false);
    if native { "native" } else { "default" }
}

/// The user's servers an OpenCode launch keeps, read from the composed `OPENCODE_CONFIG_CONTENT`
/// policies: under an `mcp:*` deny, those a later policy allows and none after that denies again
/// (OpenCode applies the last match), else every one configured. A policy names a server as
/// `mcp.use` on its bare name or as `integration.use` on `mcp:<name>`, which OpenCode folds
/// into `mcp.use`.
fn opencode_user_servers(env: &BTreeMap<String, String>) -> String {
    let policies: Vec<serde_json::Value> = env
        .get("OPENCODE_CONFIG_CONTENT")
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|config| serde_json::from_value(config.get("policies")?.clone()).ok())
        .unwrap_or_default();
    fn server(policy: &serde_json::Value) -> Option<&str> {
        match policy["action"].as_str()? {
            "mcp.use" => policy["resource"].as_str(),
            "integration.use" => policy["resource"].as_str()?.strip_prefix("mcp:"),
            _ => None,
        }
    }
    let every = "every server the account and project configure".to_owned();
    let Some(deny) = policies
        .iter()
        .rposition(|policy| server(policy) == Some("*"))
    else {
        return every;
    };
    if policies[deny]["effect"] != "deny" {
        return every;
    }
    let mut names: Vec<&str> = Vec::new();
    for policy in &policies[deny + 1..] {
        let Some(name) = server(policy) else {
            continue;
        };
        let decided = policies
            .iter()
            .rfind(|policy| server(policy).is_some_and(|server| server == "*" || server == name));
        if policy["effect"] == "allow"
            && ![SERVER_NAME, "*"].contains(&name)
            && !names.contains(&name)
            && decided.is_some_and(|policy| policy["effect"] == "allow")
        {
            names.push(name);
        }
    }
    let names = if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    };
    format!("only {names} (policies)")
}

/// The MCP lines of a planned agent file's frontmatter, each split into its key and value.
fn agent_file_mcp_lines(plan: &LaunchPlan) -> Vec<(&str, &str)> {
    let Some(text) = plan
        .agent_file
        .as_ref()
        .and_then(|file| std::str::from_utf8(&file.bytes).ok())
    else {
        return Vec::new();
    };
    text.lines()
        .skip(1)
        .take_while(|line| *line != "---")
        .filter_map(|line| line.split_once(' '))
        .filter(|(key, _)| matches!(*key, "inheritMcp:" | "mcpServers:"))
        .collect()
}

/// The provider arguments that carry MCP servers, in argv order: Claude's
/// `--mcp-config` and Codex's `mcp_servers…` overrides, given as `-c <kv>`,
/// `--config <kv>`, or `--config=<kv>`.
fn mcp_arguments(argv: &[String]) -> Vec<(&str, &str)> {
    let mut arguments = Vec::new();
    for (index, arg) in argv.iter().enumerate() {
        let next = argv.get(index + 1).map(String::as_str);
        let (flag, value) = match (arg.as_str(), next) {
            ("--mcp-config", Some(value)) => (arg.as_str(), value),
            ("-c" | "--config", Some(value)) => (arg.as_str(), value),
            _ => match arg.strip_prefix("--config=") {
                Some(value) => ("--config", value),
                None => continue,
            },
        };
        if flag == "--mcp-config" || value.starts_with("mcp_servers") {
            arguments.push((flag, value));
        }
    }
    arguments
}

/// Require that a resolved layout holds exactly one cell and that cell is an agent cell.
pub(super) fn single_agent_cell<'a>(
    layout: &'a rimz::harness::spec::LayoutSpec,
    target: &str,
    action: &str,
) -> Result<&'a rimz::harness::spec::AgentCell> {
    let count = layout.agent_cells().count();
    let cell_count: usize = layout.columns.iter().map(|column| column.rows.len()).sum();
    if count != 1 || cell_count != 1 {
        bail!(
            "{action} one agent; `{target}` is a {cell_count}-cell layout — name a profile or <team>.<role>"
        );
    }
    Ok(layout
        .agent_cells()
        .next()
        .expect("count == 1 guaranteed one agent cell"))
}

fn validate_target_overrides(args: &ExplainArgs) -> Result<()> {
    if args.target.starts_with('@') && args.subagent_profile {
        bail!(
            "--subagent-profile applies to a profile name; `{}` explains the profile table its launch recorded; drop the flag",
            args.target
        );
    }
    if args.target.starts_with('@') && args.context.is_some() {
        bail!(
            "--context applies to fresh profile plans; `{}` replays its profile posture without running middleware",
            args.target
        );
    }
    if args.target.starts_with('@')
        && (args.overrides != LaunchOverrideArgs::default() || args.budget.is_some())
    {
        bail!(
            "overrides apply to profile plans; a seat replays its profile posture (edit the profile, or launch fresh with rimz agents <profile> …)"
        );
    }
    Ok(())
}

fn emit_explain_failure(
    args: &ExplainArgs,
    warnings: &[String],
    trace: Option<&rimz::harness::middleware::EvalTrace>,
) -> Result<()> {
    for warning in warnings {
        writeln!(render::err(), "rimz: {warning}")?;
    }
    if let Some(trace) = trace {
        if args.json {
            render::json_pretty(&ExplainFailureReport {
                target: &args.target,
                middleware: trace,
                warnings,
            })?;
        } else if args.prompt || args.mcps {
            write_middleware_trace(trace, false, &mut render::err())?;
        } else {
            write_middleware_trace(trace, false, &mut render::out())?;
        }
    }
    Ok(())
}

fn map_explain_launch_error(error: anyhow::Error) -> anyhow::Error {
    if let Some(rimz::launcher::MiddlewareError::Hold { reason, .. }) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<rimz::launcher::MiddlewareError>())
    {
        return cli::ExitCodeError {
            code: i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE),
            message: reason.clone(),
        }
        .into();
    }
    error
}

#[derive(Serialize)]
struct ExplainFailureReport<'a> {
    target: &'a str,
    middleware: &'a rimz::harness::middleware::EvalTrace,
    warnings: &'a [String],
}

#[derive(Serialize)]
struct ExplainReport<'a> {
    isolation: Isolation,
    isolation_source: String,
    target: &'a str,
    kind: &'a rimz::ids::AgentKind,
    action: &'static str,
    action_note: Option<String>,
    account: String,
    name: Option<&'a str>,
    launch_id: Option<&'a str>,
    cwd: &'a Path,
    profile: Option<ProfileReport<'a>>,
    overrides: Vec<String>,
    mode: Option<PermissionMode>,
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tier: Option<rimz::config::tiers::ModelTier>,
    #[serde(skip_serializing_if = "<[rimz::agents::TierSkip]>::is_empty")]
    tier_skipped: &'a [rimz::agents::TierSkip],
    #[serde(skip_serializing_if = "<[rimz::agents::TierUnbuildable]>::is_empty")]
    tier_unbuildable: &'a [rimz::agents::TierUnbuildable],
    #[serde(skip)]
    tier_stamp: Option<&'a rimz::agents::TierStamp>,
    effort: Option<&'a str>,
    effort_source: Option<String>,
    fast: Option<bool>,
    fast_source: Option<String>,
    code_mode: Option<bool>,
    code_mode_source: Option<String>,
    auto_compact: Option<u64>,
    auto_compact_source: Option<String>,
    budget: Option<&'a str>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    labels: &'a BTreeSet<String>,
    grant: GrantReport<'a>,
    skills: SkillsReport<'a>,
    program: &'a str,
    provider_argv: Vec<String>,
    argv: Vec<String>,
    env: BTreeMap<String, String>,
    unset: &'a BTreeSet<String>,
    redacted_keys: &'a BTreeSet<String>,
    prompt: PromptReport<'a>,
    sandbox: Option<SandboxReport<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skill_links: Option<&'a rimz::agents::skill_links::SkillLinkPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    middleware: Option<&'a rimz::harness::middleware::EvalTrace>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct ProfileReport<'a> {
    name: &'a str,
    chain: Vec<String>,
    role: Option<&'a str>,
    team: Option<&'a str>,
}
/// What the launch may do: its tools, each RimZ capability it has and how it reaches it, its
/// subagents allowlist, and its pre-approved rules.
#[derive(Serialize)]
struct GrantReport<'a> {
    /// The applied tools list, less what the kind's argv drops; `None` leaves the provider's
    /// own default.
    tools: Option<Vec<String>>,
    /// The reminder's capability lines, as `(name, how it reaches it)`.
    rimz_capabilities: Vec<RimzReach<'a>>,
    /// The profile's subagents allowlist, empty on a launch that cannot delegate; `None` leaves
    /// delegation unrestricted.
    subagents: Option<Vec<String>>,
    #[serde(skip)]
    cannot_delegate: bool,
    allowed_tools: Option<&'a [rimz::config::ToolRule]>,
}
#[derive(Serialize)]
struct RimzReach<'a> {
    name: &'a str,
    via: &'a str,
}
#[derive(Serialize)]
struct SkillsReport<'a> {
    callable: Option<Vec<SkillName>>,
    /// The rimz skills hidden because the launch registers their MCP tools.
    hidden: &'a [&'static str],
    #[serde(skip)]
    no_skill_tool: bool,
    #[serde(skip)]
    grant: bool,
    applied: bool,
    host: Option<&'a rimz::agents::skills::HostSkillPlan>,
}
#[derive(Serialize)]
struct PromptSource<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a Path>,
    /// Names text compiled into RimZ, which has no path.
    #[serde(skip_serializing_if = "Option::is_none")]
    builtin: Option<std::borrow::Cow<'static, str>>,
    bytes: u64,
    /// The on-disk inspection copy of built-in text, named in the human
    /// report only; nothing reads it back, so the JSON shape leaves it out.
    #[serde(skip)]
    copy: Option<std::path::PathBuf>,
}
#[derive(Serialize)]
struct PromptReport<'a> {
    sources: Vec<PromptSource<'a>>,
    composed: Option<&'a str>,
    channel: Option<String>,
    artifact: Option<&'a Path>,
    reminder: Option<&'a str>,
    reminder_channel: Option<String>,
    reminder_delivered: bool,
}
#[derive(Serialize)]
struct CopyReport<'a> {
    source: &'a Path,
    target: &'a Path,
}
#[derive(Serialize)]
struct SandboxReport<'a> {
    bwrap: &'a Path,
    mounts: &'a [Mount],
    pins: BTreeMap<String, EnvPin>,
    skipped: &'a [SkippedSkill],
    copies: Vec<CopyReport<'a>>,
}

impl<'a> ExplainReport<'a> {
    #[expect(
        clippy::too_many_arguments,
        reason = "report assembly keeps the compiled plan, effective tables, and rendered metadata explicit"
    )]
    fn new(
        args: &'a ExplainArgs,
        plan: &'a LaunchPlan,
        scope: ProfileScope,
        effective: &rimz::config::effective::LaunchAgents,
        tuning: &rimz::harness::spec::TuningSources,
        bwrap: Option<&'a Path>,
        warnings: &mut Vec<String>,
        action_note: Option<String>,
        middleware: Option<&'a rimz::harness::middleware::EvalTrace>,
    ) -> Result<Self> {
        let process = plan.process();
        let request = &plan.request;
        let params = &request.identity.params;
        let (resolved_scope, profiles) = scope.resolve_launch(
            params.profile.as_deref(),
            &effective.profiles,
            &effective.subagent_profiles,
        );
        let fallback = (resolved_scope == ProfileScope::Subagents).then_some(&effective.profiles);
        let override_target =
            rimz::harness::seat::normalized_preset_value(args.overrides.model.as_deref()).is_some()
                || args.overrides.harness.is_some()
                || params
                    .record
                    .as_ref()
                    .and_then(|record| record.harness.as_deref())
                    .is_some()
                || params.middleware.as_ref().is_some_and(|stamp| {
                    stamp
                        .changes
                        .iter()
                        .any(|change| matches!(change.field.as_str(), "model" | "harness"))
                });
        let adapter = rimz::agents::find_definition(request.kind.as_str())
            .expect("compiled agent has an adapter");
        // A source names the layer that supplied the planned value; a value the plan
        // dropped or leaves unset has none.
        let source = |source: &Option<rimz::harness::spec::TuningSource>, planned: bool| {
            source.as_ref().filter(|_| planned).map(ToString::to_string)
        };
        let middleware_set = |field: rimz::harness::middleware::RequestField| {
            middleware.is_some()
                && params.middleware.as_ref().is_some_and(|stamp| {
                    stamp
                        .changes
                        .iter()
                        .any(|change| change.field == field.wire_name() && change.after.is_some())
                })
        };
        let request_source =
            |field, tuning: &Option<rimz::harness::spec::TuningSource>, planned: bool| {
                if planned && middleware_set(field) {
                    return Some("middleware".to_owned());
                }
                source(tuning, planned)
            };
        let auto_compact = params
            .record
            .as_ref()
            .and_then(|record| record.auto_compact);
        let profile = params.profile.as_deref().map(|name| ProfileReport {
            name: rimz::config::public_profile_name(name),
            chain: rimz::harness::spec::explain_profile_chain(
                name,
                request.kind.as_str(),
                override_target,
                profiles,
                fallback,
            ),
            role: params.role.as_deref(),
            team: params.team.as_deref(),
        });
        let mut env = process.env.clone();
        let account_home = plan.login.home().map(|home| home.to_string_lossy());
        for (key, value) in &mut env {
            // The account home is RimZ's own override, not the project or
            // definition secret it shadows, so it stays readable even when the
            // key was declared in trusted project or definition env.
            if process.secret_keys.contains(key) && account_home.as_deref() != Some(value.as_str())
            {
                *value = launch::REDACTED_ENV_VALUE.to_owned();
            }
        }
        let prompt_sources = &plan.prompt.sources;
        let file_source = |path: &'a Path| -> Result<PromptSource<'a>> {
            Ok(PromptSource {
                path: Some(path),
                builtin: None,
                copy: None,
                bytes: std::fs::metadata(path)
                    .with_context(|| format!("reading prompt source {}", path.display()))?
                    .len(),
            })
        };
        let agents_home = rimz::disk::paths::agents_home();
        let reflect_copy = team_prompt::reflect_copy_path(&agents_home);
        let prompt_source = |source: &'a rimz::config::PromptSource| -> Result<PromptSource<'a>> {
            match source {
                rimz::config::PromptSource::File(path) => file_source(path),
                rimz::config::PromptSource::Text { origin, text } if *origin == reflect_copy => {
                    Ok(PromptSource {
                        path: None,
                        builtin: Some("consensus piece reflect".into()),
                        bytes: text.len() as u64,
                        copy: Some(origin.clone()).filter(|path| path.is_file()),
                    })
                }
                rimz::config::PromptSource::Text { text, .. }
                    if let Some(kind) = source.built_in_kind() =>
                {
                    Ok(PromptSource {
                        path: None,
                        builtin: Some(format!("harness base {kind}").into()),
                        bytes: text.len() as u64,
                        copy: None,
                    })
                }
                rimz::config::PromptSource::Text { origin, text } => Ok(PromptSource {
                    path: Some(origin),
                    builtin: None,
                    copy: None,
                    bytes: text.len() as u64,
                }),
            }
        };
        let mut sources = prompt_sources
            .system_prompt_file
            .iter()
            .chain(&prompt_sources.append_system_prompt_files)
            .map(prompt_source)
            .collect::<Result<Vec<_>>>()?;
        if let Some(team_prompt) = &prompt_sources.team_prompt {
            let Consensus::BuiltIn = team_prompt.consensus;
            sources.push(PromptSource {
                path: None,
                builtin: Some("team consensus".into()),
                bytes: BUILT_IN_CONSENSUS.len() as u64,
                copy: Some(team_prompt::consensus_copy_path(&agents_home))
                    .filter(|path| path.is_file()),
            });
            for path in &team_prompt.files {
                sources.push(prompt_source(path)?);
            }
        }
        let sandbox = plan.sandbox.as_ref().zip(bwrap).map(|(sandbox, bwrap)| {
            warnings.extend(sandbox.skipped.iter().map(ToString::to_string));
            let mut pins = sandbox.pins.clone();
            for (key, pin) in &mut pins {
                if process.secret_keys.contains(key) && matches!(pin, EnvPin::Set(_)) {
                    *pin = EnvPin::Set(launch::REDACTED_ENV_VALUE.to_owned());
                }
            }
            SandboxReport {
                bwrap,
                mounts: &sandbox.plan.mounts,
                pins,
                skipped: &sandbox.skipped,
                copies: sandbox
                    .copies
                    .iter()
                    .map(|copy| CopyReport {
                        source: &copy.source,
                        target: &copy.target,
                    })
                    .collect(),
            }
        });
        if let Some(links) = &plan.skill_links {
            warnings.extend(links.shadowed_report(links.shadowed()));
        }
        Ok(Self {
            // Compilation stamps every launch, including login-shell reentry.
            isolation: Isolation::ambient(&process.env).expect("compiled launch stamps isolation"),
            isolation_source: if params.isolation.is_some() && args.target.starts_with('@') {
                "recorded --isolation".to_owned()
            } else if params.isolation.is_some()
                && middleware_set(rimz::harness::middleware::RequestField::Isolation)
            {
                "middleware".to_owned()
            } else if params.isolation.is_some() {
                "--isolation".to_owned()
            } else if request.isolation_default.is_some() {
                format!(
                    "profile default {}",
                    params
                        .profile
                        .as_deref()
                        .map(rimz::config::public_profile_name)
                        .unwrap_or(request.kind.as_str())
                )
            } else {
                "machine policy".to_owned()
            },
            target: &args.target,
            kind: &request.kind,
            action: match request.action {
                ExecAction::Launch { .. } => "launch",
                ExecAction::Pick { .. } => "pick",
                ExecAction::Resume { .. } => "resume",
                ExecAction::Fork { .. } => "fork",
            },
            action_note: action_note.or_else(|| match &request.action {
                ExecAction::Resume { session_id, .. } => {
                    Some(format!("resumes session {session_id}"))
                }
                _ => None,
            }),
            account: plan.login.key().to_string(),
            name: request.identity.name.as_deref(),
            launch_id: request.identity.launch_id.as_deref(),
            cwd: &plan.cwd,
            profile,
            overrides: applied_overrides(
                args,
                &process.provider_argv,
                request.kind.as_str(),
                params.model.as_deref(),
                params.effort.as_deref(),
            ),
            mode: params.mode,
            model: params.model.as_deref(),
            tier: params.tier.as_ref().map(|stamp| stamp.tier),
            effort: params.effort.as_deref(),
            effort_source: request_source(
                rimz::harness::middleware::RequestField::Effort,
                &tuning.effort,
                params.effort.is_some(),
            ),
            fast: params.fast,
            fast_source: request_source(
                rimz::harness::middleware::RequestField::Fast,
                &tuning.fast,
                params.fast.is_some(),
            ),
            code_mode: params.code_mode,
            code_mode_source: source(&tuning.code_mode, params.code_mode.is_some()),
            auto_compact,
            auto_compact_source: source(&tuning.auto_compact, auto_compact.is_some()),
            tier_skipped: params
                .tier
                .as_ref()
                .map_or(&[], |stamp| stamp.skipped.as_slice()),
            tier_unbuildable: params
                .tier
                .as_ref()
                .map_or(&[], |stamp| stamp.unbuildable.as_slice()),
            tier_stamp: params.tier.as_deref(),
            budget: params.budget.as_deref(),
            labels: &params.labels,
            grant: GrantReport {
                tools: request
                    .tools
                    .as_deref()
                    .and_then(|tools| rimz::agents::applied_tools(request.kind.as_str(), tools)),
                rimz_capabilities: plan
                    .rimz_reach
                    .iter()
                    .map(|(name, via)| RimzReach { name, via })
                    .collect(),
                subagents: if request.cannot_delegate() {
                    Some(Vec::new())
                } else {
                    rimz::harness::subagent_policy::allowed_specs(
                        params.profile.as_deref(),
                        Some(request.kind.as_str()),
                        scope,
                        &effective.profiles,
                        &effective.subagent_profiles,
                    )
                    .map(|specs| {
                        specs
                            .into_iter()
                            .map(|spec| rimz::config::public_profile_name(&spec).to_owned())
                            .collect()
                    })
                },
                cannot_delegate: request.cannot_delegate(),
                allowed_tools: request.allowed_tools.as_deref(),
            },
            skills: SkillsReport {
                // A granted name the reminder gives no reach has no skill on disk to call.
                callable: request
                    .callable_skills(&plan.withheld_skills)
                    .map(|skills| {
                        skills
                            .into_iter()
                            .filter(|skill| {
                                let skill = skill.to_string();
                                request.rimz_capabilities.is_none()
                                    || rimz::mcp::catalog::Capability::from_name(&skill).is_none()
                                    || plan.rimz_reach.iter().any(|(name, _)| *name == skill)
                            })
                            .collect()
                    }),
                hidden: &plan.hidden_skills,
                no_skill_tool: request.no_skill_tool,
                grant: request.rimz_capabilities.is_some(),
                applied: bwrap.is_some(),
                host: process.host_skills.as_ref(),
            },
            program: &process.provider_program,
            provider_argv: launch::redact_env_tokens(&process.provider_argv, |key| {
                process.secret_keys.contains(key)
            }),
            argv: launch::redact_env_tokens(&process.argv, |key| process.secret_keys.contains(key)),
            env,
            unset: &process.unset,
            redacted_keys: &process.secret_keys,
            prompt: PromptReport {
                sources,
                composed: plan.prompt.composed.as_deref(),
                channel: adapter
                    .spec()
                    .launch
                    .preset_arg_matcher(PresetField::SystemPromptFile)
                    .map(channel_label),
                artifact: plan
                    .prompt
                    .artifact
                    .as_deref()
                    .or(plan.agent_file.as_ref().map(|file| file.path.as_path())),
                reminder: Some(process.reminder.as_str()),
                reminder_channel: plan.reminder_channel.as_ref().map(reminder_channel_label),
                reminder_delivered: plan.reminder_channel.is_some(),
            },
            sandbox,
            skill_links: plan.skill_links.as_ref(),
            middleware,
            warnings: std::mem::take(warnings),
        })
    }
}

/// The Grant section: the tools, each RimZ capability as the reminder words its reach, the
/// subagents allowlist, and the allowed-tools rules.
fn write_grant(grant: &GrantReport<'_>, output: &mut impl Write) -> std::io::Result<()> {
    let joined = |names: &mut dyn Iterator<Item = String>, empty: &str| {
        let names: Vec<_> = names.collect();
        if names.is_empty() {
            empty.to_owned()
        } else {
            names.join(", ")
        }
    };
    writeln!(output, "\nGrant")?;
    let mut rows = render::KeyVals::new().indent(2);
    rows.push(
        "tools",
        render::cell(grant.tools.as_deref().map_or_else(
            || "provider default (no tools list)".to_owned(),
            |tools| joined(&mut tools.iter().cloned(), "none"),
        )),
    );
    if grant.rimz_capabilities.is_empty() {
        rows.push("rimz", render::cell("no RimZ capability"));
    }
    for reach in &grant.rimz_capabilities {
        rows.push(reach.name, render::cell(reach.via));
    }
    rows.push(
        "subagents",
        render::cell(match grant.subagents.as_deref() {
            _ if grant.cannot_delegate => "none (cannot delegate)".to_owned(),
            None => "unrestricted".to_owned(),
            Some(names) => joined(&mut names.iter().cloned(), "none"),
        }),
    );
    rows.push(
        "allowed-tools",
        render::cell(joined(
            &mut grant
                .allowed_tools
                .unwrap_or_default()
                .iter()
                .map(ToString::to_string),
            "none",
        )),
    );
    rows.render(output)
}

fn with_base_mark(value: &str, source: Option<&str>) -> String {
    match source.filter(|source| {
        *source == "middleware"
            || source.starts_with("harness base")
            || source.starts_with("built-in harness base")
    }) {
        Some(source) => format!("{value} ({source})"),
        None => value.to_owned(),
    }
}

fn channel_label(matcher: PresetArgMatcher) -> String {
    match matcher {
        PresetArgMatcher::Flag(flags) | PresetArgMatcher::TextFlag(flags) => flags.join(" "),
        PresetArgMatcher::ConfigKey { flags, key } => format!("{} {key}", flags.join(" ")),
        PresetArgMatcher::EnvPathVar(key) => key,
        PresetArgMatcher::EnvConfigMember { var, member } => format!("{var} {member}"),
        PresetArgMatcher::AgentFile(flag) => format!("agent file selected by {flag}"),
    }
}

fn reminder_channel_label(channel: &SystemTextChannel) -> String {
    match channel {
        SystemTextChannel::TextFlag { flags } => flags.join(" "),
        SystemTextChannel::ConfigKey { flags, key } => format!("{} {key}", flags.join(" ")),
        SystemTextChannel::ExtensionEnv => "rimz extension".to_owned(),
        SystemTextChannel::AgentFile => "the launch's agent file".to_owned(),
    }
}

/// The `--prompt` notice for a reminder the launch renders but no channel carries.
fn undelivered_reminder_notice(prompt: &PromptReport<'_>, kind: &str) -> Option<String> {
    (prompt.reminder.is_some() && !prompt.reminder_delivered).then(|| {
        format!("this {kind} launch has no reminder channel; the reminder is not delivered")
    })
}

fn applied_overrides(
    args: &ExplainArgs,
    provider_argv: &[String],
    kind: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> Vec<String> {
    let mut flags = Vec::new();
    let overrides = &args.overrides;
    if let Some(account) = &overrides.account {
        flags.push(format!("--account {account}"));
    }
    if let Some(tier) = overrides.tier {
        flags.push(format!(
            "--tier {tier} → {kind} {} ({})",
            model.unwrap_or("-"),
            effort.unwrap_or("-")
        ));
    }
    if let Some(model) = &overrides.model {
        flags.push(format!("--model {model}"));
    }
    if let Some(harness) = overrides.harness {
        flags.push(format!("--harness {}", harness.name()));
    }
    if let Some(effort) = &overrides.effort {
        flags.push(format!("--effort {effort}"));
    }
    match overrides.fast_override() {
        Some(true) => flags.push("--fast".to_owned()),
        Some(false) => flags.push("--no-fast".to_owned()),
        None => {}
    }
    if overrides.ask {
        flags.push("--ask".to_owned());
    }
    if overrides.auto_approve {
        flags.push("--auto-approve".to_owned());
    }
    if overrides.yolo {
        flags.push("--yolo".to_owned());
    }
    if let Some(path) = &overrides.system_prompt_file {
        flags.push(format!("--system-prompt-file {}", path.display()));
    }
    for path in &overrides.append_system_prompt_files {
        flags.push(format!("--append-system-prompt-file {}", path.display()));
    }
    if let Some(budget) = args.budget {
        flags.push(format!("--budget {budget}"));
    }
    if !overrides.passthrough.is_empty() {
        let unchanged = provider_argv
            .windows(overrides.passthrough.len())
            .any(|window| window == overrides.passthrough.as_slice());
        let value = if unchanged {
            overrides.passthrough.join(" ")
        } else {
            "(see provider argv)".to_owned()
        };
        flags.push(format!("-- {value}"));
    }
    flags
}

fn write_prompt(prompt: &PromptReport<'_>, output: &mut impl Write) -> std::io::Result<()> {
    if let Some(composed) = prompt.composed {
        write!(output, "{composed}")?;
    }
    if let Some(reminder) = prompt.reminder {
        if prompt.composed.is_some() {
            write!(output, "\n\n")?;
        }
        write!(output, "{reminder}")?;
    }
    Ok(())
}

fn render_explain(report: &ExplainReport<'_>) -> Result<()> {
    write_explain(report, &mut render::out())
}

fn write_explain(report: &ExplainReport<'_>, output: &mut impl Write) -> Result<()> {
    writeln!(output, "Plan")?;
    let mut plan = render::KeyVals::new().indent(2);
    plan.push(
        "isolation",
        render::cell(format!(
            "{} ({})",
            report.isolation, report.isolation_source
        )),
    );
    plan.push(
        "target",
        render::cell(report.target).fg(render::palette::identity(report.kind.as_str())),
    );
    plan.push(
        "harness",
        render::cell(report.kind.to_string()).fg(render::palette::identity(report.kind.as_str())),
    );
    plan.push(
        "action",
        render::cell(report.action_note.as_deref().unwrap_or(report.action)),
    );
    plan.push(
        "name",
        render::cell(report.name.unwrap_or("(minted at launch)")),
    );
    plan.push(
        "launch id",
        render::cell(report.launch_id.unwrap_or("(minted at launch)")),
    );
    plan.push("cwd", render::cell(report.cwd.display().to_string()));
    plan.push("account", render::cell(&report.account));
    if let Some(profile) = &report.profile {
        let mut chain = profile.chain.clone();
        if let (Some(team), Some(role)) = (profile.team, profile.role) {
            let qualified_role = format!("{team}.{role}");
            if chain.first() != Some(&qualified_role) {
                chain.insert(0, qualified_role);
            }
        }
        plan.push("profile", render::cell(chain.join(" ← ")));
    }
    plan.push(
        "mode",
        render::cell(
            report
                .mode
                .map_or_else(|| "provider default".to_owned(), |mode| mode.to_string()),
        ),
    );
    plan.push(
        "model",
        render::cell(report.model.unwrap_or("provider default")),
    );
    plan.push(
        "effort",
        render::cell(report.effort.map_or_else(
            || "provider default".to_owned(),
            |effort| with_base_mark(effort, report.effort_source.as_deref()),
        )),
    );
    for (label, value, source) in [
        ("fast", report.fast, &report.fast_source),
        ("code-mode", report.code_mode, &report.code_mode_source),
    ] {
        let value = match value {
            Some(true) => "on",
            Some(false) => "off",
            None => "auto",
        };
        plan.push(
            label,
            render::cell(with_base_mark(value, source.as_deref())),
        );
    }
    if let Some(tokens) = report.auto_compact {
        plan.push(
            "auto-compact",
            render::cell(with_base_mark(
                &tokens.to_string(),
                report.auto_compact_source.as_deref(),
            )),
        );
    }
    if let Some(tier) = report.tier {
        plan.push(
            "tier",
            render::cell(format!(
                "{tier} → {}",
                report.model.unwrap_or("provider default")
            )),
        );
        if let Some(stamp) = report.tier_stamp {
            for pass in stamp.passes() {
                plan.push("skipped", render::cell(format!("{pass:#}")));
            }
        }
    }
    plan.push("budget", render::cell(report.budget.unwrap_or("no cap")));
    if !report.labels.is_empty() {
        plan.push("labels", render::cell(super::format_labels(report.labels)));
    }
    plan.push(
        "overrides",
        render::cell(if report.overrides.is_empty() {
            "none".to_owned()
        } else {
            report.overrides.join(", ")
        }),
    );
    plan.render(output)?;
    if let Some(trace) = report.middleware {
        write_middleware_trace(trace, true, output)?;
    }
    writeln!(output, "\nCommand")?;
    let mut command = render::KeyVals::new().indent(2);
    command.push("program", render::cell(report.program));
    command.push_lines(
        "provider argv",
        report
            .provider_argv
            .iter()
            .map(|arg| vec![render::cell(arg)]),
    );
    command.push_lines(
        "via login shell",
        report.argv.iter().map(|arg| vec![render::cell(arg)]),
    );
    command.render(output)?;
    writeln!(output, "\nEnvironment")?;
    for (key, value) in &report.env {
        writeln!(output, "  {key}={value}")?;
    }
    if !report.unset.is_empty() {
        writeln!(
            output,
            "  unset: {}",
            report.unset.iter().cloned().collect::<Vec<_>>().join(", ")
        )?;
    }
    write_grant(&report.grant, output)?;
    writeln!(output, "\nSkills")?;
    writeln!(
        output,
        "  callable: {}",
        if report.skills.no_skill_tool {
            "none (tools list has no Skill)".to_owned()
        } else {
            report.skills.callable.as_deref().map_or_else(
                || {
                    if report.skills.grant {
                        "native discovery, less the RimZ skills outside the grant".to_owned()
                    } else {
                        "native discovery".to_owned()
                    }
                },
                |skills| {
                    if skills.is_empty() {
                        "none (all manual)".to_owned()
                    } else {
                        skills
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                },
            )
        }
    )?;
    use rimz::agents::skills::HostSkillPlan;
    if report.skills.applied {
        writeln!(output, "  profile view: scoped view applied")?;
    } else {
        match report.skills.host {
            Some(HostSkillPlan::Applied {
                flag,
                effect,
                unlisted,
                ..
            }) => {
                writeln!(
                    output,
                    "  profile view: host switch applied ({flag}, {} skills {effect})",
                    unlisted.len()
                )?;
                writeln!(
                    output,
                    "  unlisted keys: {}",
                    serde_json::to_string(unlisted)?
                )?;
            }
            Some(HostSkillPlan::Unenforced) => writeln!(
                output,
                "  profile view: not enforced ({} has no per-launch skill switch)",
                report.kind
            )?,
            None => writeln!(output, "  profile view: native discovery (no list)")?,
        }
    }
    if let Some(links) = report.skill_links {
        writeln!(output, "\nSkill links")?;
        writeln!(output, "  root: {}", links.root().display())?;
        writeln!(output, "  library: {}", links.library().display())?;
        for action in links.actions() {
            match action {
                rimz::agents::skill_links::SkillLinkAction::Link { name, target } => {
                    writeln!(output, "  link: {name} → {}", target.display())?;
                }
                rimz::agents::skill_links::SkillLinkAction::Unlink { name } => {
                    writeln!(output, "  unlink: {name}")?;
                }
            }
        }
        if !links.shadowed().is_empty() {
            writeln!(output, "  shadowed: {}", links.shadowed().join(", "))?;
        }
    }
    writeln!(output, "\nSandbox")?;
    if let Some(sandbox) = &report.sandbox {
        writeln!(output, "  bwrap: {}", sandbox.bwrap.display())?;
        let mut mounts = render::Table::new(["type", "source", "target"]).indent(2);
        for mount in sandbox.mounts {
            let (kind, source, target) = match mount {
                Mount::Bind { source, target } => ("bind", Some(source), target),
                Mount::RoBind { source, target } | Mount::RoBindTry { source, target } => {
                    ("ro-bind", Some(source), target)
                }
                Mount::Tmpfs { target } => ("tmpfs", None, target),
                Mount::Symlink { target, path } => ("symlink", Some(target), path),
                Mount::RemountRo { target } => ("remount-ro", None, target),
            };
            mounts.row([
                render::cell(kind),
                render::cell(
                    source.map_or_else(|| "-".to_owned(), |path| path.display().to_string()),
                ),
                render::cell(target.display().to_string()),
            ]);
        }
        mounts.render(output)?;
        for (key, pin) in &sandbox.pins {
            match pin {
                EnvPin::Set(value) => writeln!(output, "  pin: {key}={value}")?,
                EnvPin::Unset => writeln!(output, "  pin: unset {key}")?,
            }
        }
        for copy in &sandbox.copies {
            writeln!(
                output,
                "  copy: {} → {}",
                copy.source.display(),
                copy.target.display()
            )?;
        }
    } else {
        writeln!(output, "  host isolation")?;
    }
    writeln!(output, "\nSystem prompt")?;
    for source in &report.prompt.sources {
        let label = source.path.map_or_else(
            || format!("built-in {}", source.builtin.as_deref().unwrap_or_default()),
            |path| path.display().to_string(),
        );
        match &source.copy {
            Some(copy) => writeln!(
                output,
                "  source: {label} ({} bytes; read-only copy at {})",
                source.bytes,
                copy.display()
            )?,
            None => writeln!(output, "  source: {label} ({} bytes)", source.bytes)?,
        }
    }
    if let Some(composed) = report.prompt.composed {
        writeln!(
            output,
            "── composed via {} ──\n{composed}",
            report.prompt.channel.as_deref().unwrap_or("provider")
        )?;
    }
    if let Some(reminder) = report.prompt.reminder {
        writeln!(
            output,
            "── <{}> via {} ──\n{reminder}",
            rimz::agents::RimzBlock::SystemReminder.tag(),
            report
                .prompt
                .reminder_channel
                .as_deref()
                .unwrap_or("no reminder channel on this launch (not delivered)")
        )?;
    }
    Ok(())
}

fn write_middleware_trace(
    trace: &rimz::harness::middleware::EvalTrace,
    leading_blank: bool,
    output: &mut impl Write,
) -> std::io::Result<()> {
    if leading_blank {
        writeln!(output)?;
    }
    writeln!(output, "Middleware")?;
    if trace.chain.is_empty() {
        writeln!(output, "  chain: none")?;
    } else {
        writeln!(output, "  chain:")?;
        for (idx, mw) in trace.chain.iter().enumerate() {
            writeln!(
                output,
                "    {}. {} ({})",
                idx + 1,
                mw.stem,
                mw.file.display()
            )?;
        }
    }
    if trace.next_calls.is_empty() {
        writeln!(output, "  next calls: none")?;
    } else {
        writeln!(output, "  next calls:")?;
        for call in &trace.next_calls {
            let parent = call
                .parent
                .map_or_else(String::new, |id| format!(" (in #{id})"));
            let request = serde_json::to_string(&call.request).unwrap_or_else(|_| "{}".to_owned());
            let branch = if call.returned {
                "returned"
            } else {
                "not returned"
            };
            writeln!(
                output,
                "    #{}{} {}: {} [{}]",
                call.id, parent, call.stem, request, branch
            )?;
            writeln!(output, "      -> {}", format_trace_outcome(&call.outcome))?;
        }
    }
    writeln!(output, "  result: {}", format_trace_outcome(&trace.result))?;
    if trace.logs.is_empty() {
        writeln!(output, "  logs: none")?;
    } else {
        writeln!(output, "  logs:")?;
        for entry in &trace.logs {
            let scope = entry
                .next_call
                .map_or_else(|| "outer".to_owned(), |id| format!("next #{id}"));
            let branch = if entry.returned {
                "returned"
            } else {
                "not returned"
            };
            writeln!(
                output,
                "    [{scope}, {branch}] {}: {}",
                entry.stem, entry.message
            )?;
        }
    }
    if trace.facts.is_empty() {
        writeln!(output, "  facts: none")?;
    } else {
        writeln!(output, "  facts:")?;
        for fact in &trace.facts {
            writeln!(output, "    {}", format_fact_key(fact))?;
        }
    }
    Ok(())
}

fn format_trace_outcome(outcome: &rimz::harness::middleware::TraceOutcome) -> String {
    use rimz::harness::middleware::TraceOutcome;
    match outcome {
        TraceOutcome::Plan { plan } => format_trace_plan(plan),
        TraceOutcome::Reject {
            stem,
            reason,
            fixes,
            ..
        } => {
            if fixes.is_empty() {
                format!("reject ({stem}): {reason}")
            } else {
                format!("reject ({stem}): {reason}; fixes: {}", fixes.join("; "))
            }
        }
        TraceOutcome::Hold {
            stem, reason, key, ..
        } => format!("hold ({stem}, key={key}): {reason}"),
        TraceOutcome::Refusal {
            message, changes, ..
        } => {
            if changes.is_empty() {
                format!("refusal: {message}")
            } else {
                let edits: Vec<String> = changes
                    .iter()
                    .map(|change| {
                        let fields: Vec<&str> = change
                            .fields
                            .iter()
                            .map(|field| field.wire_name())
                            .collect();
                        format!("{}: {}", change.stem, fields.join(", "))
                    })
                    .collect();
                format!("refusal: {message} [after {}]", edits.join("; "))
            }
        }
        TraceOutcome::Fault {
            stem,
            file,
            location,
            message,
        } => {
            let where_at = match location {
                Some(loc) => format!("{}:{}", loc.file, loc.line),
                None => file.display().to_string(),
            };
            match stem {
                Some(stem) => format!("fault ({stem}, {where_at}): {message}"),
                None => format!("fault ({where_at}): {message}"),
            }
        }
    }
}

fn format_trace_plan(plan: &rimz::harness::middleware::TracePlan) -> String {
    use rimz::harness::middleware::PlanReadiness;
    let fields = &plan.fields;
    let mut parts = vec![
        format!("harness: {}", fields.harness),
        format!("model: {}", fields.model.as_deref().unwrap_or("none")),
    ];
    if let Some(tier) = &fields.tier {
        parts.push(format!("tier: {tier}"));
    }
    parts.push(format!("account: {}", fields.account));
    parts.push(format!(
        "mode: {}",
        fields.mode.as_deref().unwrap_or("unset")
    ));
    parts.push(format!("isolation: {}", fields.isolation));
    if let Some(budget) = &fields.budget {
        parts.push(format!("budget: {budget}"));
    }
    let ready = match fields.readiness {
        PlanReadiness::Yes => "yes".to_owned(),
        PlanReadiness::No(reason) => format!("no ({})", reason.as_str()),
        PlanReadiness::Unknown(reason) => format!("unknown ({})", reason.as_str()),
    };
    parts.push(format!("ready: {ready}"));
    if !fields.passes.is_empty() {
        parts.push(format!("passes: {}", fields.passes.len()));
    }
    if !plan.notes.is_empty() {
        let notes = serde_json::to_string(&plan.notes).unwrap_or_else(|_| "[]".to_owned());
        parts.push(format!("notes: {notes}"));
    }
    if !plan.labels.is_empty() {
        let labels = serde_json::to_string(&plan.labels).unwrap_or_else(|_| "[]".to_owned());
        parts.push(format!("labels: {labels}"));
    }
    if !plan.limits.is_empty() {
        let limits = serde_json::to_string(&plan.limits).unwrap_or_else(|_| "[]".to_owned());
        parts.push(format!("limits: {limits}"));
    }
    format!("plan: {} ({})", fields.kind, parts.join(", "))
}

fn format_fact_key(fact: &rimz::harness::middleware::FactKey) -> String {
    use rimz::harness::middleware::FactKey;
    match fact {
        FactKey::Property(name) => format!("ctx.{name}"),
        FactKey::Reading {
            key,
            provider,
            account,
        } => match (provider.as_deref(), account.as_deref()) {
            (None, None) => format!("ctx.reading({key:?})"),
            (Some(provider), None) => format!("ctx.reading({key:?}, provider={provider:?})"),
            (None, Some(account)) => format!("ctx.reading({key:?}, account={account:?})"),
            (Some(provider), Some(account)) => {
                format!("ctx.reading({key:?}, provider={provider:?}, account={account:?})")
            }
        },
        FactKey::Count { key, per: None } => format!("ctx.count({key:?})"),
        FactKey::Count {
            key,
            per: Some(per),
        } => format!("ctx.count({key:?}, per={per:?})"),
        FactKey::Data { name, error } => {
            let access = if name.contains('-') {
                format!("ctx.data[{name:?}]")
            } else {
                format!("ctx.data.{name}")
            };
            match error {
                Some(error) => format!("{access} (error: {error})"),
                None => access,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct ParserArgs {
        #[command(flatten)]
        explain: ExplainArgs,
    }

    #[test]
    fn opencode_system_prompt_channel_names_the_env_and_member() {
        let channel = rimz::agents::find_definition("opencode")
            .unwrap()
            .spec()
            .launch
            .preset_arg_matcher(PresetField::SystemPromptFile)
            .map(channel_label);
        assert_eq!(
            channel.as_deref(),
            Some("OPENCODE_CONFIG_CONTENT agents.build.system")
        );
    }

    /// An Antigravity prompt rides the fresh launch's agent file, with the reminder in it;
    /// a launch with no prompt sources writes no file, so its reminder has no channel.
    #[test]
    fn antigravity_prompt_and_reminder_channels_name_the_agent_file() {
        let channel = rimz::agents::find_definition("antigravity")
            .unwrap()
            .spec()
            .launch
            .preset_arg_matcher(PresetField::SystemPromptFile)
            .map(channel_label);
        assert_eq!(channel.as_deref(), Some("agent file selected by --agent"));
        assert_eq!(
            reminder_channel_label(&SystemTextChannel::AgentFile),
            "the launch's agent file"
        );
        let mut prompt = PromptReport {
            sources: Vec::new(),
            composed: None,
            channel,
            artifact: None,
            reminder: Some("<system_reminder>\nmodel\n</system_reminder>"),
            reminder_channel: None,
            reminder_delivered: false,
        };
        assert_eq!(
            undelivered_reminder_notice(&prompt, "antigravity").as_deref(),
            Some("this antigravity launch has no reminder channel; the reminder is not delivered")
        );
        prompt.reminder_channel = Some(reminder_channel_label(&SystemTextChannel::AgentFile));
        prompt.reminder_delivered = true;
        assert_eq!(undelivered_reminder_notice(&prompt, "antigravity"), None);
    }

    #[test]
    fn explain_tier_override_names_its_resolution() {
        let args = ParserArgs::try_parse_from(["explain", "coder", "--tier", "principal"])
            .unwrap()
            .explain;
        assert_eq!(
            applied_overrides(&args, &[], "claude", Some("fable"), Some("high")),
            ["--tier principal → claude fable (high)"]
        );
    }

    #[test]
    fn explain_accepts_shared_overrides_without_resume_argument() {
        for target in ["coder", "forge.coder", "@coder"] {
            let args = ParserArgs::try_parse_from(["explain", target])
                .unwrap()
                .explain;
            assert_eq!(args.target, target);
            validate_target_overrides(&args).unwrap();
        }
        let args = ParserArgs::try_parse_from([
            "explain",
            "forge.coder",
            "--account",
            "rimio",
            "--model",
            "opus",
            "--yolo",
            "--json",
            "--",
            "--foo",
        ])
        .unwrap()
        .explain;
        assert!(args.json);
        assert_eq!(
            applied_overrides(&args, &["--foo".to_owned()], "claude", Some("opus"), None),
            ["--account rimio", "--model opus", "--yolo", "-- --foo"]
        );
        let aa_args = ParserArgs::try_parse_from(["explain", "claude", "--auto-approve"])
            .unwrap()
            .explain;
        assert_eq!(
            applied_overrides(&aa_args, &[], "claude", None, None),
            ["--auto-approve"]
        );
        for conflict in [
            ["--json", "--prompt"],
            ["--mcps", "--json"],
            ["--mcps", "--prompt"],
        ] {
            let error = ParserArgs::try_parse_from(["explain", "coder", conflict[0], conflict[1]])
                .err()
                .unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn seat_overrides_are_rejected_before_opening_the_room() {
        let args = ParserArgs::try_parse_from(["explain", "@coder", "--model", "opus"])
            .unwrap()
            .explain;
        insta::assert_snapshot!(validate_target_overrides(&args).unwrap_err().to_string(), @"overrides apply to profile plans; a seat replays its profile posture (edit the profile, or launch fresh with rimz agents <profile> …)");
    }

    #[test]
    fn seat_context_flag_is_rejected_before_opening_the_room() {
        let args = ParserArgs::try_parse_from(["explain", "@coder", "--context", "{}"])
            .unwrap()
            .explain;
        let err = validate_target_overrides(&args).unwrap_err().to_string();
        assert!(
            err.contains("--context"),
            "expected --context refusal, got: {err}"
        );
    }

    #[test]
    fn prompt_output_preserves_composed_bytes_and_reminder() {
        let prompt = PromptReport {
            sources: Vec::new(),
            composed: Some("base\n\nfragment\n"),
            channel: None,
            artifact: None,
            reminder: Some("<system_reminder>\nmodel\n</system_reminder>"),
            reminder_channel: None,
            reminder_delivered: false,
        };
        let mut bytes = Vec::new();
        write_prompt(&prompt, &mut bytes).unwrap();
        assert_eq!(
            bytes,
            b"base\n\nfragment\n\n\n<system_reminder>\nmodel\n</system_reminder>"
        );
    }

    #[test]
    fn format_trace_plan_includes_labels_only_when_non_empty() {
        let fields = rimz::harness::middleware::PlanFields {
            kind: "claude".to_owned(),
            harness: "claude".to_owned(),
            model: Some("sonnet".to_owned()),
            tier: None,
            account: "default".to_owned(),
            mode: Some("ask".to_owned()),
            isolation: "host".to_owned(),
            budget: None,
            readiness: rimz::harness::middleware::PlanReadiness::Yes,
            passes: Vec::new(),
            read_at: None,
        };
        let plain = rimz::harness::middleware::TracePlan {
            request: rimz::harness::seat::SeatRequest::for_profile("worker"),
            fields: fields.clone(),
            notes: Vec::new(),
            labels: BTreeSet::new(),
            limits: Vec::new(),
        };
        assert!(!format_trace_plan(&plain).contains("labels:"));
        assert!(!format_trace_plan(&plain).contains("limits:"));

        let labeled = rimz::harness::middleware::TracePlan {
            request: rimz::harness::seat::SeatRequest::for_profile("worker"),
            fields: fields.clone(),
            notes: Vec::new(),
            labels: ["heavy", "acct:work"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            limits: Vec::new(),
        };
        let rendered = format_trace_plan(&labeled);
        assert!(
            rendered.contains(r#"labels: ["acct:work","heavy"]"#),
            "expected labels in trace plan: {rendered}"
        );
        assert!(!rendered.contains("limits:"), "{rendered}");

        let limited = rimz::harness::middleware::TracePlan {
            request: rimz::harness::seat::SeatRequest::for_profile("worker"),
            fields,
            notes: Vec::new(),
            labels: ["acct:work", "heavy"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            limits: vec![
                rimz::harness::middleware::TraceLimit {
                    key: "acct:work".to_owned(),
                    max: 2,
                    per: None,
                },
                rimz::harness::middleware::TraceLimit {
                    key: "heavy".to_owned(),
                    max: 4,
                    per: None,
                },
                rimz::harness::middleware::TraceLimit {
                    key: "heavy".to_owned(),
                    max: 10,
                    per: Some("1h".to_owned()),
                },
            ],
        };
        let rendered_limited = format_trace_plan(&limited);
        assert!(
            rendered_limited.contains(
                r#"limits: [{"key":"acct:work","max":2},{"key":"heavy","max":4},{"key":"heavy","max":10,"per":"1h"}]"#
            ),
            "expected limits in trace plan: {rendered_limited}"
        );
    }

    #[test]
    fn explain_quotes_labels_so_commas_and_spaces_stay_distinct() {
        let kind = rimz::ids::AgentKind::new_unchecked("claude");
        let empty = BTreeSet::new();
        let render_with = |keys: &[&str]| {
            let labels: BTreeSet<String> = keys.iter().map(|key| (*key).to_owned()).collect();
            let report = ExplainReport {
                isolation: Isolation::Host,
                isolation_source: "machine policy".to_owned(),
                target: "worker",
                kind: &kind,
                action: "launch",
                action_note: None,
                account: "claude@default".to_owned(),
                name: None,
                launch_id: None,
                cwd: Path::new("/repo"),
                profile: None,
                overrides: Vec::new(),
                mode: None,
                model: None,
                tier: None,
                tier_skipped: &[],
                tier_unbuildable: &[],
                tier_stamp: None,
                effort: None,
                effort_source: None,
                fast: None,
                fast_source: None,
                code_mode: None,
                code_mode_source: None,
                auto_compact: None,
                auto_compact_source: None,
                budget: None,
                labels: &labels,
                grant: GrantReport {
                    tools: None,
                    rimz_capabilities: Vec::new(),
                    subagents: None,
                    cannot_delegate: false,
                    allowed_tools: None,
                },
                skills: SkillsReport {
                    callable: None,
                    hidden: &[],
                    no_skill_tool: false,
                    grant: false,
                    applied: false,
                    host: None,
                },
                program: "claude",
                provider_argv: Vec::new(),
                argv: Vec::new(),
                env: BTreeMap::new(),
                unset: &empty,
                redacted_keys: &empty,
                prompt: PromptReport {
                    sources: Vec::new(),
                    composed: None,
                    channel: None,
                    artifact: None,
                    reminder: None,
                    reminder_channel: None,
                    reminder_delivered: false,
                },
                sandbox: None,
                skill_links: None,
                middleware: None,
                warnings: Vec::new(),
            };
            let mut stream = anstream::StripStream::new(Vec::new());
            write_explain(&report, &mut stream).unwrap();
            String::from_utf8(stream.into_inner()).unwrap()
        };

        let combined = render_with(&["a, b"]);
        let separate = render_with(&["a", "b"]);
        let spaces = render_with(&["   "]);

        assert_ne!(combined, separate);
        assert!(combined.contains(r#""a, b""#), "{combined}");
        assert!(separate.contains(r#""a", "b""#), "{separate}");
        assert!(spaces.contains(r#""   ""#), "{spaces}");
    }

    #[test]
    fn format_fact_key_and_middleware_trace_render_count_and_data_facts() {
        use rimz::harness::middleware::{EvalTrace, FactKey, TraceOutcome};
        use std::path::PathBuf;

        assert_eq!(
            format_fact_key(&FactKey::Property("machine".to_owned())),
            "ctx.machine"
        );
        assert_eq!(
            format_fact_key(&FactKey::Reading {
                key: "window.5h.left".to_owned(),
                provider: Some("claude".to_owned()),
                account: Some("work".to_owned()),
            }),
            r#"ctx.reading("window.5h.left", provider="claude", account="work")"#
        );
        assert_eq!(
            format_fact_key(&FactKey::Count {
                key: "heavy".to_owned(),
                per: None,
            }),
            r#"ctx.count("heavy")"#
        );
        assert_eq!(
            format_fact_key(&FactKey::Count {
                key: "heavy".to_owned(),
                per: Some("1h".to_owned()),
            }),
            r#"ctx.count("heavy", per="1h")"#
        );
        assert_eq!(
            format_fact_key(&FactKey::Data {
                name: "billing".to_owned(),
                error: None,
            }),
            "ctx.data.billing"
        );
        assert_eq!(
            format_fact_key(&FactKey::Data {
                name: "foo-bar".to_owned(),
                error: Some("not refreshed yet".to_owned()),
            }),
            r#"ctx.data["foo-bar"] (error: not refreshed yet)"#
        );

        let trace = EvalTrace {
            chain: Vec::new(),
            next_calls: Vec::new(),
            result: TraceOutcome::Reject {
                stem: "gate".to_owned(),
                file: PathBuf::from("/mw/gate.js"),
                reason: "busy".to_owned(),
                fixes: Vec::new(),
            },
            logs: Vec::new(),
            facts: vec![
                FactKey::Property("machine".to_owned()),
                FactKey::Count {
                    key: "heavy".to_owned(),
                    per: None,
                },
                FactKey::Count {
                    key: "heavy".to_owned(),
                    per: Some("1h".to_owned()),
                },
                FactKey::Data {
                    name: "billing".to_owned(),
                    error: Some("exited with status 3".to_owned()),
                },
            ],
        };
        let mut out = Vec::new();
        write_middleware_trace(&trace, false, &mut out).unwrap();
        let rendered = String::from_utf8(out).unwrap();
        assert!(
            rendered.contains(
                "  facts:\n    ctx.machine\n    ctx.count(\"heavy\")\n    ctx.count(\"heavy\", per=\"1h\")\n    ctx.data.billing (error: exited with status 3)\n"
            ),
            "unexpected middleware trace render:\n{rendered}"
        );
    }
}
