//! Room recovery presentation and live-session health checks.

use std::io::Write;

pub(super) fn report_previous_session_death(death: &rimz::store::event::LastDeathMarker) {
    let _ = writeln!(std::io::stderr().lock(), "{}", death_notice(death));
}

fn death_notice(death: &rimz::store::event::LastDeathMarker) -> String {
    let at = death.at.strftime("%Y-%m-%d %H:%M");
    match death.cause {
        rimz::store::event::SessionDeathCause::Reboot => {
            format!("rimz: machine rebooted since this room was last open ({at})")
        }
        rimz::store::event::SessionDeathCause::Crash => {
            format!("rimz: this room's previous session ended with agents still running ({at})")
        }
    }
}

fn resumed_notice(plan: &rimz::harness::resume::ResumePlan) -> Option<String> {
    if plan.tabs.is_empty() {
        return None;
    }
    let agents = plan
        .tabs
        .iter()
        .map(rimz::mux::ResumeTab::pane_count)
        .sum::<usize>();
    let labels = plan.labels().join(", ");
    Some(format!(
        "rimz: resumed {} agent{}: {labels}",
        agents,
        if agents == 1 { "" } else { "s" },
    ))
}

/// Report recovered and skipped prior agents to stderr so attach stdout stays clean.
pub(super) fn report_resume(plan: &rimz::harness::resume::ResumePlan) {
    if let Some(notice) = resumed_notice(plan) {
        let _ = writeln!(std::io::stderr(), "{notice}");
    }
    if !plan.skipped.is_empty() {
        let detail = plan
            .skipped
            .iter()
            .map(|skip| format!("{} ({})", skip.label, skip.reason.label()))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(std::io::stderr(), "rimz: not resumed: {detail}");
    }
    for line in warning_lines(&plan.warnings) {
        let _ = writeln!(std::io::stderr(), "{line}");
    }
}

fn warning_lines(warnings: &[String]) -> Vec<String> {
    let mut counted: Vec<(&str, usize)> = Vec::new();
    for warning in warnings {
        match counted
            .iter_mut()
            .find(|(seen, _)| *seen == warning.as_str())
        {
            Some((_, count)) => *count += 1,
            None => counted.push((warning, 1)),
        }
    }
    counted
        .into_iter()
        .map(|(warning, count)| match count {
            1 => format!("rimz: {warning}"),
            count => format!("rimz: {warning} ({count} times)"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rimz::ids::AgentKind;
    use rimz::store::event::{LastDeathMarker, SessionDeathAgent, SessionDeathCause};

    #[test]
    fn death_notice_matches_session_death_cause() {
        for (cause, expected) in [
            (
                SessionDeathCause::Crash,
                "rimz: this room's previous session ended with agents still running (1970-01-01 00:00)",
            ),
            (
                SessionDeathCause::Reboot,
                "rimz: machine rebooted since this room was last open (1970-01-01 00:00)",
            ),
        ] {
            let death = LastDeathMarker {
                cause,
                lost_agents: vec![SessionDeathAgent {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: "sess".into(),
                    name: None,
                }],
                at: jiff::Timestamp::UNIX_EPOCH,
                recovered: None,
            };
            assert_eq!(death_notice(&death), expected);
        }
    }

    #[test]
    fn warning_lines_print_each_distinct_warning_once_with_its_count() {
        let warnings = [
            "hooks missing",
            "tab failed",
            "hooks missing",
            "hooks missing",
        ]
        .map(String::from);
        assert_eq!(
            warning_lines(&warnings),
            ["rimz: hooks missing (3 times)", "rimz: tab failed"]
        );
    }

    #[test]
    fn resumed_notice_counts_all_panes_and_dedupes_repeated_labels() {
        let tab = |label: &str, panes: usize| rimz::mux::ResumeTab {
            label: label.to_owned(),
            cwd: std::path::PathBuf::from("/repo"),
            env: Default::default(),
            layout: rimz::mux::LayoutPanes {
                columns: vec![rimz::mux::LayoutColumn {
                    panes: (0..panes)
                        .map(|i| rimz::mux::PaneCmd {
                            argv: vec![format!("cmd-{i}")],
                            name: None,
                        })
                        .collect(),
                    stacked: false,
                }],
                focused_pane: 0,
            },
        };
        let plan = rimz::harness::resume::ResumePlan {
            tabs: vec![
                tab("coder", 1),
                tab("#auth", 2),
                tab("coder", 1),
                tab("#auth", 1),
            ],
            ..Default::default()
        };
        assert_eq!(
            resumed_notice(&plan).as_deref(),
            Some("rimz: resumed 5 agents: coder, #auth")
        );
    }
}
