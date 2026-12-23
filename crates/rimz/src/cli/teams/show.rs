use std::io::Write;

use anyhow::{Context, Result, bail};
use unicode_width::UnicodeWidthStr;

use super::super::{GlobalFlags, render};
use super::list::{
    CohortState, LiveInstance, LiveMember, PrReport, SignalFire, TeamReport, ci_style, stage_label,
};
use rimz::harness::schedule::run_log::LoopRunResult;
use rimz::store::snapshot::{WorktreeCi, WorktreePrState};

pub(super) fn run(
    name: Option<&str>,
    lane: Option<&str>,
    json: bool,
    globals: &GlobalFlags,
) -> Result<()> {
    let machine = rimz::config::MachineConfig::load().context("loading machine config")?;
    let (reports, effective) = super::list::load_catalog(globals, lane, &machine)?;
    let block_unavailable = |name: &str| -> Result<()> {
        effective.block_unavailable_team(name, &machine.agents.commands)?;
        Ok(())
    };
    let selected = select_reports(&reports, name, block_unavailable)?;
    let lane = match lane {
        Some(lane) if rimz::address::LaneSelector::parse(Some(lane)).is_trunk() => {
            Some(rimz::ids::LaneName::TRUNK)
        }
        lane => lane,
    };
    if let (Some(name), Some(lane)) = (name, lane)
        && selected[0].instances.is_empty()
    {
        let (all, _) = super::list::load_catalog(globals, None, &machine)?;
        let report = select_reports(&all, Some(name), block_unavailable)?[0];
        return Err(missing_cohort(report, lane));
    }
    if json {
        return if name.is_some() {
            render::json_pretty(&selected[0])
        } else {
            render::json_pretty(&selected)
        };
    }
    let mut out = render::out();
    if selected.is_empty() {
        writeln!(
            out,
            "{}",
            render::paint(
                render::palette::muted(),
                &format!("no live team in #{}", lane.unwrap_or_default())
            )
        )?;
    }
    let now = jiff::Timestamp::now();
    for (index, report) in selected.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        write_report(&mut out, report, lane, now)?;
    }
    Ok(())
}

fn select_reports<'a>(
    reports: &'a [TeamReport],
    name: Option<&str>,
    block_unavailable: impl Fn(&str) -> Result<()>,
) -> Result<Vec<&'a TeamReport>> {
    let Some(name) = name else {
        return Ok(reports
            .iter()
            .filter(|report| !report.instances.is_empty())
            .collect());
    };
    let Some(report) = reports
        .iter()
        .find(|report| report.name == name && report.defined)
    else {
        block_unavailable(name)?;
        let valid = reports
            .iter()
            .filter(|report| report.defined)
            .map(|report| report.name.as_str())
            .collect::<Vec<_>>();
        if valid.is_empty() {
            bail!(
                "unknown team `{name}`; no teams are configured (install one with `rimz packs install crew`)"
            );
        }
        bail!(
            "unknown team `{name}`; configured teams: {}",
            valid.join(", ")
        );
    };
    Ok(vec![report])
}

fn missing_cohort(report: &TeamReport, lane: &str) -> anyhow::Error {
    let team = &report.name;
    // An in-place team at trunk runs in the named lane of the team.
    let resume_lane = if lane == rimz::ids::LaneName::TRUNK {
        rimz::harness::lanes::team_lane(team).into()
    } else {
        lane.to_owned()
    };
    let lanes = report
        .instances
        .iter()
        .map(|instance| format!("#{}", instance.channel))
        .collect::<Vec<_>>()
        .join(", ");
    if lanes.is_empty() {
        let target = format!("{team}#{resume_lane}");
        let resume = super::super::usage::shell_command(["rimz", "teams", "resume", &target]);
        anyhow::anyhow!("{team} has no live cohort in #{lane}; resume: {resume}")
    } else {
        anyhow::anyhow!("{team} has no live cohort in #{lane}; live cohorts: {lanes}")
    }
}

fn write_report(
    w: &mut impl Write,
    report: &TeamReport,
    lane: Option<&str>,
    now: jiff::Timestamp,
) -> Result<()> {
    if lane.is_none() {
        write_spec(w, report)?;
        return write_cohort_table(w, report, now);
    }
    for instance in &report.instances {
        write_lane(w, &report.roles, instance, now)?;
        writeln!(w)?;
    }
    write_spec(w, report)
}

fn write_spec(w: &mut impl Write, report: &TeamReport) -> Result<()> {
    writeln!(
        w,
        "{}",
        render::paint(render::palette::header().bold(), &report.name)
    )?;
    let mut definition = render::KeyVals::new().indent(2);
    definition.push(
        "source",
        render::cell(
            report
                .source
                .as_deref()
                .map(render::home_relative)
                .unwrap_or_else(|| "-".to_owned()),
        )
        .dash(),
    );
    definition.push(
        "layout",
        render::cell(report.layout.as_deref().unwrap_or("-")).dash(),
    );
    if let Some(error) = &report.error {
        definition.push(
            "error",
            render::cell(render::one_line(error)).fg(render::palette::alarm()),
        );
    }
    definition.render(w)?;
    if !report.roles.is_empty() {
        writeln!(w)?;
    }

    render::Roster::new(
        report
            .roles
            .iter()
            .map(|role| render::RosterRow {
                handle: role.role.clone(),
                kind: role.kind.clone().unwrap_or_else(|| "-".to_owned()),
                login: None,
                model: role.model.clone(),
                tier_note: role
                    .model
                    .as_ref()
                    .and(role.tier)
                    .map(|tier| crate::cli::profile_report::tier_note(tier, role.tier_fallback)),
                leader: report.leader.as_deref() == Some(role.role.as_str()),
                already_live: false,
                tier: None,
            })
            .collect(),
    )
    .signal_width(render::terminal_columns(120))
    .signals(
        report
            .roles
            .iter()
            .flat_map(|role| {
                role.signals.iter().map(|signal| render::RosterSignal {
                    signal: signal.signal.clone(),
                    matches: signal.matches.clone(),
                    role: role.role.clone(),
                })
            })
            .collect(),
    )
    .indent(2)
    .render(w)?;
    for role in &report.roles {
        if let Some(policy) = &role.keep_warm {
            let handle = render::paint(
                render::palette::identity(role.kind.as_deref().unwrap_or("")),
                &format!("@{}", role.role),
            );
            writeln!(
                w,
                "  {handle} keep-warm: max {}; while {}",
                policy
                    .max
                    .map_or_else(|| "—".to_owned(), |max| max.to_string()),
                policy.while_clause.as_deref().unwrap_or("—")
            )?;
        }
    }
    if report.consensus.is_some()
        || report.roles.iter().any(|role| {
            role.system_prompt_file.is_some() || !role.append_system_prompt_files.is_empty()
        })
    {
        writeln!(
            w,
            "  {}",
            render::paint(
                render::palette::muted(),
                &format!("(prompt stack: rimz teams show {} --json)", report.name)
            )
        )?;
    }
    Ok(())
}

fn write_cohort_table(w: &mut impl Write, report: &TeamReport, now: jiff::Timestamp) -> Result<()> {
    if report.instances.is_empty() {
        return Ok(());
    }
    writeln!(w)?;
    let mut table = render::Table::new(["LANE", "STAGE", "PR", "STATUS"])
        .indent(2)
        .max_width(render::terminal_columns(120));
    for instance in &report.instances {
        let pr = instance.pr.as_ref();
        table.row([
            render::cell(format!("#{}", instance.channel)).fg(render::palette::meta()),
            render::cell(stage_with_age(instance, now).unwrap_or_else(|| "-".to_owned())).dash(),
            render::cell(pr.map_or_else(
                || "-".to_owned(),
                |pr| {
                    pr_facts(pr)
                        .into_iter()
                        .map(|(fact, _)| fact)
                        .collect::<Vec<_>>()
                        .join(" · ")
                },
            ))
            .fg(pr
                .and_then(|pr| pr.ci)
                .map_or_else(render::palette::accent, ci_style))
            .dash(),
            render::cell(state_with_age(instance.state, instance.idle_since, now))
                .fg(state_style(instance.state)),
        ]);
    }
    table.render(w)?;
    Ok(())
}

pub(super) fn stage_with_age(instance: &LiveInstance, now: jiff::Timestamp) -> Option<String> {
    let stage = instance.stage.as_ref()?;
    let label = stage_label(stage);
    Some(match stage.since {
        Some(since) => format!("{label} for {}", render::age_short(since, now)),
        None => label,
    })
}

pub(super) fn state_with_age(
    state: CohortState,
    idle_since: Option<jiff::Timestamp>,
    now: jiff::Timestamp,
) -> String {
    match idle_since.filter(|_| state != CohortState::Working) {
        Some(at) => {
            format!("{} {}", state.as_str(), render::age_short(at, now))
        }
        None => state.as_str().to_owned(),
    }
}

fn state_style(state: CohortState) -> anstyle::Style {
    match state {
        CohortState::Working => render::palette::accent(),
        CohortState::Blocked => render::palette::alarm(),
        CohortState::Paused => render::palette::warn(),
        CohortState::Done => render::palette::good(),
        CohortState::Sleeping | CohortState::Idle => render::palette::muted(),
    }
}

/// `#n`, PR state, and CI verdict as far as cached, each with its tone; the URL stays with the lane
/// view.
fn pr_facts(pr: &PrReport) -> Vec<(String, anstyle::Style)> {
    let mut facts = Vec::new();
    if let Some(number) = pr.number {
        facts.push((format!("#{number}"), anstyle::Style::new()));
    }
    if let Some(state) = pr.state {
        facts.push(match state {
            WorktreePrState::Open => ("open".to_owned(), render::palette::accent()),
            WorktreePrState::Merged => ("merged".to_owned(), render::palette::good()),
            WorktreePrState::Closed => ("closed".to_owned(), render::palette::muted()),
        });
    }
    if let Some(ci) = pr.ci {
        let label = match ci {
            WorktreeCi::Passing => "passing",
            WorktreeCi::Pending => "pending",
            WorktreeCi::Failing => "failing",
        };
        facts.push((format!("ci {label}"), ci_style(ci)));
    }
    facts
}

/// `  signals: `, the indent and key the `signals` block renders before each line.
const SIGNALS_PREFIX_WIDTH: usize = 11;

fn write_lane(
    w: &mut impl Write,
    roles: &[super::list::RoleReport],
    instance: &LiveInstance,
    now: jiff::Timestamp,
) -> Result<()> {
    write!(
        w,
        "{}",
        render::paint(
            render::palette::header().bold(),
            &instance.instance.to_string()
        )
    )?;
    writeln!(
        w,
        " · {}",
        render::paint(
            state_style(instance.state),
            &state_with_age(instance.state, instance.idle_since, now)
        )
    )?;

    let mut progress = render::KeyVals::new().indent(2);
    progress.push(
        "stage",
        match stage_with_age(instance, now) {
            Some(stage) => render::cell(stage),
            None => render::cell("none").fg(render::palette::muted()),
        },
    );
    if !instance.stages.is_empty() {
        let current = instance.stage.as_ref().map(|stage| stage.name.as_str());
        progress.push(
            "pipeline",
            render::cell(rimz::harness::team_stage::stage_strip(
                &instance.stages,
                current,
            )),
        );
    }
    let pr = instance
        .pr
        .iter()
        .flat_map(|report| {
            pr_facts(report)
                .into_iter()
                .map(|(fact, style)| render::paint(style, &fact))
                .chain(report.url.clone())
        })
        .collect::<Vec<_>>();
    progress.push(
        "pr",
        render::cell(if pr.is_empty() {
            "none".to_owned()
        } else {
            pr.join(" · ")
        }),
    );
    progress.render(w)?;

    writeln!(w)?;
    member_table(roles, instance, now, render::terminal_columns(120)).render(w)?;

    let signals = instance
        .members
        .iter()
        .flat_map(|member| member.signals.iter().map(move |signal| (member, signal)))
        .collect::<Vec<_>>();
    if !signals.is_empty() {
        writeln!(w)?;
        let width = render::terminal_columns(120);
        let mut armed = render::KeyVals::new().indent(2);
        armed.push_lines(
            "signals",
            signals.into_iter().map(|(member, signal)| {
                let (fire, style) = signal_fire(signal.fired.as_ref(), signal.heard.as_ref(), now);
                let lead = format!(
                    "{} → {} · ",
                    signal.selector,
                    rimz::address::handle_with_name(&member.handle, member.name.as_deref())
                );
                let room =
                    width.saturating_sub(SIGNALS_PREFIX_WIDTH + lead.width() + fire.width() + 3);
                vec![
                    render::cell(lead),
                    render::cell(fire).fg(style),
                    render::cell(" · "),
                    render::cell(render::clip_to_width(&signal.name, room))
                        .fg(render::palette::muted()),
                ]
            }),
        );
        armed.render(w)?;
    }

    writeln!(w)?;
    let mut facts = render::KeyVals::new().indent(2);
    let mut checkout = instance
        .worktree
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "-".to_owned());
    if let Some(branch) = &instance.branch
        && instance.worktree.as_ref().and_then(|path| path.file_name())
            != Some(std::ffi::OsStr::new(branch))
    {
        checkout.push_str(&format!(" · branch {branch}"));
    }
    facts.push("worktree", render::cell(checkout).dash());
    facts.push(
        "isolation",
        render::cell(format!(
            "{} · shared {}",
            instance.isolation,
            render::home_relative(&instance.shared_dir.display().to_string())
        )),
    );
    if !instance.memory.is_empty() {
        let names = instance
            .memory
            .iter()
            .map(|file| {
                instance
                    .worktree
                    .as_ref()
                    .and_then(|worktree| file.path.strip_prefix(worktree).ok())
                    .unwrap_or(&file.path)
                    .display()
                    .to_string()
            })
            .collect::<Vec<_>>();
        let name_width = names.iter().map(|name| name.width()).max().unwrap_or(0);
        let lines_width = instance
            .memory
            .iter()
            .map(|file| file.lines.to_string().len())
            .max()
            .unwrap_or(0);
        facts.push_lines(
            "memory",
            instance.memory.iter().zip(&names).map(|(file, name)| {
                let age = file
                    .modified_at
                    .map(|time| render::rel_age(time, now))
                    .unwrap_or_else(|| "-".to_owned());
                vec![render::cell(format!(
                    "{name}{:pad$}  {:>lines_width$} lines · {age}",
                    "",
                    file.lines,
                    pad = name_width - name.width(),
                ))]
            }),
        );
    }
    facts.render(w)?;
    Ok(())
}

fn signal_fire(
    fired: Option<&SignalFire>,
    heard: Option<&rimz::harness::schedule::run_log::HeardSignal>,
    now: jiff::Timestamp,
) -> (String, anstyle::Style) {
    let Some(fired) = fired else {
        if let Some(heard) = heard {
            return (
                format!("heard {} {}", heard.signal, render::rel_age(heard.at, now)),
                render::palette::muted(),
            );
        }
        return ("never fired".to_owned(), render::palette::muted());
    };
    let (label, style) = match fired.result {
        LoopRunResult::Delivered => ("fired", render::palette::good()),
        LoopRunResult::TargetGone | LoopRunResult::Errored | LoopRunResult::StartFailed => {
            (fired.result.label(), render::palette::alarm())
        }
        other => (other.label(), render::palette::muted()),
    };
    let mut text = format!("{label} {}", render::rel_age(fired.at, now));
    if fired.runs > 1 {
        text.push_str(&format!(" ×{}", fired.runs));
    }
    (text, style)
}

/// The lane's member table, one row per live member and per declared role with none.
fn member_table(
    roles: &[super::list::RoleReport],
    instance: &LiveInstance,
    now: jiff::Timestamp,
    max_width: usize,
) -> render::Table {
    let mut live =
        render::Table::new(["MEMBER", "NAME", "STATUS", "AGE", "ACTIVITY", "CTX", "COST"])
            .indent(2)
            .right(&[3, 5, 6])
            .max_width(max_width);
    for role in roles.iter().filter(|role| role.declared) {
        let mut members = instance
            .members
            .iter()
            .filter(|member| member.role.as_deref() == Some(role.role.as_str()))
            .peekable();
        if members.peek().is_none() {
            live.row([
                render::cell(format!("@{}", role.role)).fg(role
                    .kind
                    .as_deref()
                    .map_or_else(render::palette::accent, render::palette::identity)),
                render::cell("-").dash(),
                render::cell("not live").fg(render::palette::warn()),
                render::cell("-").dash(),
                render::cell("-").dash(),
                render::cell("-").dash(),
                render::cell("-").dash(),
            ]);
        }
        for member in members {
            live.row(member_cells(member, now));
        }
    }
    for member in instance.members.iter().filter(|member| {
        !roles
            .iter()
            .any(|role| role.declared && member.role.as_deref() == Some(role.role.as_str()))
    }) {
        live.row(member_cells(member, now));
    }
    live
}

fn member_cells(member: &LiveMember, now: jiff::Timestamp) -> [render::Cell; 7] {
    [
        render::cell(member.handle.as_str()).fg(render::palette::identity(&member.kind)),
        render::cell(rimz::address::name_column(
            &member.handle,
            member.name.as_deref(),
        ))
        .dash(),
        render::cell(member.status.as_str()).fg(render::status::agent(member.status, member.phase)),
        render::cell(render::age_short(member.idle_since, now)).fg(render::palette::muted()),
        render::cell(member.activity.as_deref().unwrap_or("-")).dash(),
        render::cell(
            member
                .context_display_pct
                .map(|pct| format!("{pct}%"))
                .unwrap_or_else(|| "-".to_owned()),
        )
        .dash(),
        render::cell(
            member
                .cost_usd
                .map(|cost| format!("${cost:.2}"))
                .unwrap_or_else(|| "-".to_owned()),
        )
        .dash()
        .fg(render::palette::money()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::teams::list::{LiveInstance, RoleReport, TeamReport};
    use rimz::agents::{AgentStatus, TurnPhase};
    use rimz::config::Isolation;
    use std::collections::BTreeMap;

    fn report(instances: Vec<LiveInstance>) -> TeamReport {
        TeamReport {
            name: "forge".to_owned(),
            defined: true,
            source: Some("/tmp/.agents/teams/forge/team.toml".to_owned()),
            layout: Some("planner,coder+reviewer".to_owned()),
            leader: Some("planner".to_owned()),
            roles: vec![RoleReport {
                keep_warm: None,
                declared: true,
                tier: None,
                tier_fallback: None,
                signals: vec![super::super::list::DeclaredSignal {
                    signal: "ci.failed".to_owned(),
                    matches: BTreeMap::new(),
                    prompt: Some("Fix CI".to_owned()),
                }],
                role: "planner".to_owned(),
                profile: "claude".to_owned(),
                kind: Some("claude".to_owned()),
                model: Some("fable".to_owned()),
                effort: Some("high".to_owned()),
                fast: false,
                mode: Some("auto".to_owned()),
                system_prompt_file: Some("planner.md".into()),
                append_system_prompt_files: Vec::new(),
            }],
            consensus: Some("builtin".to_owned()),
            append_system_prompt_files: vec!["pipeline.md".into()],
            valid: true,
            error: None,
            instances,
        }
    }

    #[test]
    fn keep_warm_fields_show_in_the_roster_and_json() {
        let mut report = report(Vec::new());
        report.roles[0].keep_warm = Some(rimz::config::KeepWarmFields {
            max: Some(rimz::config::KeepWarm::For(std::time::Duration::from_secs(
                21600,
            ))),
            while_clause: Some("team.stage!=Done".into()),
        });
        let human = rendered(&report, None);
        assert!(
            human.contains("keep-warm: max 6h; while team.stage!=Done"),
            "{human}"
        );
        assert_eq!(
            serde_json::to_value(&report).unwrap()["roles"][0]["keep_warm"],
            serde_json::json!({"max": "6h", "while": "team.stage!=Done"})
        );
        insta::assert_snapshot!(human);
    }

    #[test]
    fn tier_roster_marks_fallback_beside_model() {
        let mut report = report(Vec::new());
        report.roles[0].tier = Some(rimz::config::tiers::ModelTier::Principal);
        report.roles[0].tier_fallback = Some(true);
        let mut output = Vec::new();
        write_spec(&mut output, &report).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("Fable (principal, fallback)"));
    }

    fn live_instance() -> LiveInstance {
        LiveInstance {
            instance: "forge#feat-x".parse().unwrap(),
            channel: "feat-x".to_owned(),
            state: CohortState::Working,
            status_counts: BTreeMap::from([("running".to_owned(), 1)]),
            last_activity_at: Some(jiff::Timestamp::UNIX_EPOCH),
            idle_since: Some(jiff::Timestamp::UNIX_EPOCH),
            worktree: Some("/repo/worktrees/feat-x".into()),
            branch: Some("feat-x".to_owned()),
            isolation: Isolation::Host,
            shared_dir: "/state/room/shared".into(),
            stages: vec!["Explore".into(), "Plan".into(), "Implement".into()],
            stage: Some(super::super::list::StageReport {
                name: "Plan (delta)".into(),
                owner: Some("planner".into()),
                owner_live: Some(true),
                since: Some(jiff::Timestamp::UNIX_EPOCH),
            }),
            pr: None,
            memory: Vec::new(),
            members: vec![LiveMember {
                needs_you: None,
                role: Some("planner".to_owned()),
                signals: vec![super::super::list::LiveSignal {
                    name: "team-forge-feat-x-planner-ci-failed".to_owned(),
                    selector: "ci.failed".to_owned(),
                    matches: BTreeMap::from([("path".to_owned(), "/repo/feat-x".to_owned())]),
                    heard: None,
                    fired: Some(super::super::list::SignalFire {
                        at: jiff::Timestamp::from_second(60).unwrap(),
                        result: LoopRunResult::Delivered,
                        runs: 2,
                    }),
                }],
                handle: "@planner".to_owned(),
                name: None,
                kind: "claude".to_owned(),
                status: AgentStatus::Running,
                phase: TurnPhase::Reasoning,
                activity: Some("reading show.rs".into()),
                last_activity_at: jiff::Timestamp::UNIX_EPOCH,
                idle_since: jiff::Timestamp::UNIX_EPOCH,
                context_fill_pct: Some(42.0),
                context_display_pct: Some(42),
                cost_usd: Some(0.25),
            }],
        }
    }

    fn rendered(report: &TeamReport, lane: Option<&str>) -> String {
        let mut output = anstream::StripStream::new(Vec::new());
        write_report(
            &mut output,
            report,
            lane,
            jiff::Timestamp::from_second(120).unwrap(),
        )
        .unwrap();
        String::from_utf8(output.into_inner()).unwrap()
    }

    fn stage_value(output: &str) -> &str {
        output
            .lines()
            .nth(1)
            .and_then(|line| line.trim_start().strip_prefix("stage:"))
            .map_or("", str::trim_start)
    }

    #[test]
    fn human_show_brackets_the_board_stage_and_uses_idle_age() {
        let mut instance = live_instance();
        instance.idle_since = Some(jiff::Timestamp::from_second(60).unwrap());
        instance.members[0].idle_since = jiff::Timestamp::from_second(60).unwrap();
        instance.pr = Some(super::super::list::PrReport {
            number: Some(412),
            state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Passing),
            url: Some("https://example.com/pull/412".into()),
        });
        instance.memory = vec![super::super::list::MemoryReport {
            path: "/repo/worktrees/feat-x/blackboard.md".into(),
            lines: 41,
            modified_at: Some(jiff::Timestamp::UNIX_EPOCH),
        }];
        let output = rendered(&report(vec![instance.clone()]), Some("feat-x"));
        assert!(output.starts_with("forge#feat-x · working\n"));
        assert_eq!(stage_value(&output), "Plan (delta) (@planner) for 2m");
        assert!(output.contains("Explore → Plan → Implement → Done"));
        assert!(output.contains(
            "ci.failed → @planner · fired 1m ago ×2 · team-forge-feat-x-planner-ci-failed"
        ));
        let mut named = instance.clone();
        named.members[0].name = Some("round-binder".into());
        let named = rendered(&report(vec![named]), Some("feat-x"));
        assert!(
            named.contains("ci.failed → @planner (@round-binder) · fired 1m ago"),
            "{named}"
        );
        assert!(output.contains("ci passing"));
        assert!(output.contains("blackboard.md"));
        assert_eq!(output.matches("/repo/worktrees/feat-x").count(), 1);
        assert!(output.contains("isolation: host · shared /state/room/shared"));
        assert!(output.contains("41 lines · 2m ago"));
        assert!(output.lines().any(|line| {
            line.split_whitespace()
                .take(4)
                .eq(["@planner", "-", "running", "1m"])
        }));
        instance.state = CohortState::Idle;
        let stageless = LiveInstance {
            stage: None,
            ..instance.clone()
        };
        let output = rendered(&report(vec![stageless]), Some("feat-x"));
        assert!(output.starts_with("forge#feat-x · idle 1m\n"));
        assert_eq!(stage_value(&output), "none");
        instance.stage.as_mut().unwrap().name = "Done".into();
        assert!(
            rendered(&report(vec![instance]), Some("feat-x"))
                .contains("Explore → Plan → Implement → [Done]")
        );
    }

    #[test]
    fn json_show_includes_declared_and_live_signals() {
        let json = serde_json::to_value(report(vec![live_instance()])).unwrap();
        assert_eq!(json["instances"][0]["stage"]["owner_live"], true);
        assert_eq!(
            json["roles"][0]["signals"],
            serde_json::json!([{
                "signal": "ci.failed", "match": {}, "prompt": "Fix CI"
            }])
        );
        let member = &json["instances"][0]["members"][0];
        assert_eq!(json["instances"][0]["isolation"], "host");
        assert_eq!(json["instances"][0]["shared_dir"], "/state/room/shared");
        assert_eq!(json["instances"][0]["state"], "working");
        assert_eq!(
            json["instances"][0]["stage"]["since"],
            "1970-01-01T00:00:00Z"
        );
        assert_eq!(member["role"], "planner");
        assert_eq!(
            member["signals"],
            serde_json::json!([{
                "name": "team-forge-feat-x-planner-ci-failed",
                "selector": "ci.failed", "matches": {"path": "/repo/feat-x"},
                "fired": {"at": "1970-01-01T00:01:00Z", "result": "delivered", "runs": 2}
            }])
        );
    }

    #[test]
    fn human_show_lane_form_leads_with_status() {
        insta::assert_snapshot!(rendered(&report(vec![live_instance()]), Some("feat-x")));
    }

    #[test]
    fn human_show_names_a_member_in_its_own_column_where_it_differs() {
        for (name, cell) in [("round-binder", "@round-binder"), ("planner", "-")] {
            let mut report = report(vec![live_instance()]);
            report.instances[0].members[0].name = Some(name.into());
            let text = rendered(&report, Some("feat-x"));
            let under = |header| crate::cli::render::cell_under(&text, header, "@planner");
            assert_eq!(under("MEMBER"), "@planner", "{text}");
            assert_eq!(under("NAME"), cell, "{text}");
            assert!(
                !text
                    .lines()
                    .any(|line| line.trim_start().starts_with("@planner (@")),
                "{text}"
            );
        }
    }

    #[test]
    fn member_table_keeps_name_under_a_cap_narrower_than_the_table() {
        let mut report = report(vec![live_instance()]);
        report.instances[0].members[0].name = Some("round-binder".into());
        let render_at = |cap| {
            let mut output = anstream::StripStream::new(Vec::new());
            member_table(
                &report.roles,
                &report.instances[0],
                jiff::Timestamp::from_second(120).unwrap(),
                cap,
            )
            .render(&mut output)
            .unwrap();
            String::from_utf8(output.into_inner()).unwrap()
        };
        let headers = |text: &str| {
            text.lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let fit = render_at(200)
            .lines()
            .map(|line| line.width())
            .max()
            .unwrap();

        for cap in [fit, fit - 1, 40] {
            let text = render_at(cap);
            assert_eq!(headers(&text)[1], "NAME", "{text}");
            assert!(text.contains("@round-binder"), "{text}");
        }
    }

    #[test]
    fn human_show_includes_absent_declared_roles() {
        let mut report = report(vec![live_instance()]);
        let mut absent = report.roles[0].clone();
        absent.role = "coder".into();
        report.roles.push(absent);
        let text = rendered(&report, Some("feat-x"));
        assert!(
            text.lines().any(|line| line
                .split_whitespace()
                .eq(["@coder", "-", "not", "live", "-", "-", "-", "-"])),
            "{text}"
        );
        insta::assert_snapshot!(text);
    }

    #[test]
    fn roleless_seats_do_not_become_absent_roles() {
        let mut report = report(vec![live_instance()]);
        report.roles[0].declared = false;
        report.instances[0].members[0].role = None;
        report.instances[0].stage = None;
        let text = rendered(&report, Some("feat-x"));
        assert!(!text.contains("not live"), "{text}");
        assert!(
            text.lines().any(|line| line
                .split_whitespace()
                .take(3)
                .eq(["@planner", "-", "running"])),
            "{text}"
        );
    }

    #[test]
    fn human_show_team_form_lists_cohorts() {
        let mut idle = live_instance();
        idle.channel = "feat-y".to_owned();
        idle.state = CohortState::Idle;
        idle.stage = None;
        idle.pr = Some(super::super::list::PrReport {
            number: Some(412),
            state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Failing),
            url: Some("https://example.com/pull/412".into()),
        });
        insta::assert_snapshot!(rendered(&report(vec![live_instance(), idle]), None));
    }

    #[test]
    fn human_show_without_live_instance() {
        let error = missing_cohort(&report(Vec::new()), "ended-lane");
        assert_eq!(
            error.to_string(),
            "forge has no live cohort in #ended-lane; resume: rimz teams resume 'forge#ended-lane'"
        );
        let mut in_place = report(Vec::new());
        in_place.name = "ops v2".to_owned();
        assert_eq!(
            missing_cohort(&in_place, "root").to_string(),
            "ops v2 has no live cohort in #root; resume: rimz teams resume 'ops v2#ops-v2'"
        );
        assert_eq!(
            missing_cohort(&in_place, "main").to_string(),
            "ops v2 has no live cohort in #main; resume: rimz teams resume 'ops v2#main'"
        );
    }

    #[test]
    fn human_show_empty_roster_has_no_extra_separator() {
        for instances in [Vec::new(), vec![live_instance()]] {
            let mut report = report(instances);
            report.roles.clear();
            for lane in [None, Some("feat-x")] {
                let output = rendered(&report, lane);
                assert!(!output.contains("\n\n\n"));
                assert!(!output.ends_with("\n\n"));
            }
        }
    }

    #[test]
    fn human_show_omits_trailing_hints() {
        let mut second = live_instance();
        second.channel = "feat-y".to_owned();
        for instances in [vec![], vec![live_instance()], vec![live_instance(), second]] {
            for lane in [None, Some("feat-x")] {
                let output = rendered(&report(instances.clone()), lane);
                for hint in ["Reach:", "Focus:", "Launch:", "Resume:"] {
                    assert!(!output.contains(hint));
                }
                assert!(!output.ends_with("\n\n"));
            }
        }
    }

    #[test]
    fn human_show_elides_only_the_matching_branch() {
        let mut instance = live_instance();
        assert!(
            !rendered(&report(vec![instance.clone()]), Some("feat-x")).contains("branch feat-x")
        );
        instance.worktree = Some("/repo/worktrees/another".into());
        assert!(
            rendered(&report(vec![instance.clone()]), Some("feat-x")).contains("branch feat-x")
        );
        instance.worktree = None;
        assert!(rendered(&report(vec![instance]), Some("feat-x")).contains("branch feat-x"));
    }

    #[test]
    fn human_show_names_the_room_shared_dir_in_both_isolations() {
        for isolation in [Isolation::Scoped, Isolation::Host] {
            let mut instance = live_instance();
            instance.isolation = isolation;
            let output = rendered(&report(vec![instance]), Some("feat-x"));
            assert!(output.contains(&format!(
                "isolation: {isolation} · shared /state/room/shared"
            )));
        }
    }

    #[test]
    fn human_show_aligns_memory_columns_by_display_width() {
        let mut instance = live_instance();
        instance.memory = ["blackboard.md", "笔记.md", "é.md"]
            .into_iter()
            .map(|name| super::super::list::MemoryReport {
                path: instance.worktree.as_ref().unwrap().join(name),
                lines: 41,
                modified_at: None,
            })
            .collect();
        let output = rendered(&report(vec![instance]), Some("feat-x"));
        let columns = output
            .lines()
            .filter_map(|line| {
                line.split_once("41 lines")
                    .map(|(prefix, _)| prefix.width())
            })
            .collect::<Vec<_>>();
        assert_eq!(columns.len(), 3);
        assert!(columns.iter().all(|column| *column == columns[0]));
    }

    #[test]
    fn lane_selection_includes_every_live_team_even_without_a_definition() {
        let mut orphan = report(vec![live_instance()]);
        orphan.name = "orphan".into();
        orphan.defined = false;
        let reports = vec![report(vec![live_instance()]), report(vec![]), orphan];
        let selected = select_reports(&reports, None, |_| Ok(())).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|report| report.name.as_str())
                .collect::<Vec<_>>(),
            ["forge", "orphan"]
        );
        let none = |_: &str| Ok(());
        assert_eq!(
            select_reports(&reports, Some("forge"), none).unwrap().len(),
            1
        );
        assert!(select_reports(&reports, Some("orphan"), none).is_err());
        assert!(select_reports(&reports, Some("missing"), none).is_err());
        assert!(
            select_reports(&[report(vec![])], None, none)
                .unwrap()
                .is_empty()
        );
        let failed = |name: &str| {
            if name == "orphan" {
                bail!("orphan failed");
            }
            Ok(())
        };
        assert_eq!(
            select_reports(&reports, Some("orphan"), failed)
                .unwrap_err()
                .to_string(),
            "orphan failed"
        );
    }

    #[test]
    fn human_show_prints_the_display_percent_beside_a_fractional_fill() {
        let mut instance = live_instance();
        instance.members[0].context_fill_pct = Some(58_000.0 / 200_000.0 * 100.0);
        instance.members[0].context_display_pct = Some(29);
        let text = rendered(&report(vec![instance]), Some("feat-x"));
        assert_eq!(
            crate::cli::render::cell_under(&text, "CTX", "@planner"),
            "29%",
            "{text}"
        );
    }
}
