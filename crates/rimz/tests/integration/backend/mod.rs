//! Live backend suites. The mux suites self-skip when their binary is absent,
//! and the browser suite self-skips without ttyd, Chromium, and its selected
//! mux; the shared `CommandSpec` engine suite needs only coreutils.

mod card_commands;
mod command;
mod popup_mouse;
mod restart_room;
mod shared_view;
mod single_backend_room;
mod tab_commands;
mod tmux;
mod web;
mod workflow;
mod zellij;

/// A resume tab whose panes, one column per entry of `rows`, each write their
/// pane identity (`RIMZ_WORKTREE_PATH`, then `RIMZ_CHANNEL`) to a marker file
/// in `cwd`, under the pane pin a reborn tab carries.
fn identity_marker_tab(
    cwd: &std::path::Path,
    channel: &str,
    rows: &[usize],
) -> rimz::mux::ResumeTab {
    let project_root = cwd.parent().expect("marker cwd has a parent");
    let env = rimz::workspace::pane_pin_env(
        &rimz::ids::WorkspaceId::from_project_root(project_root),
        project_root,
        cwd,
        Some(channel),
    );
    let mut marker = 0;
    let columns = rows
        .iter()
        .map(|&count| rimz::mux::LayoutColumn {
            panes: (0..count)
                .map(|_| {
                    marker += 1;
                    rimz::mux::PaneCmd {
                        argv: vec![
                            "sh".to_owned(),
                            "-c".to_owned(),
                            r#"printf "%s\n%s" "$RIMZ_WORKTREE_PATH" "$RIMZ_CHANNEL" > "$1"; exec sleep 60"#
                                .to_owned(),
                            "marker".to_owned(),
                            format!("marker-{marker}"),
                        ],
                        name: Some(format!("marker-{marker}").into()),
                    }
                })
                .collect(),
            stacked: false,
        })
        .collect();
    rimz::mux::ResumeTab {
        label: format!("#{channel}"),
        cwd: cwd.to_owned(),
        env,
        layout: rimz::mux::LayoutPanes {
            columns,
            focused_pane: 0,
        },
    }
}

/// A one-pane resume tab carrying an explicit tab `label` and pane title
/// `pane_name`, matching the shape of a flat-resumed trunk agent.
fn one_pane_resume_tab(
    cwd: &std::path::Path,
    label: &str,
    pane_name: &str,
) -> rimz::mux::ResumeTab {
    let project_root = cwd.parent().expect("resume cwd has a parent");
    let env = rimz::workspace::pane_pin_env(
        &rimz::ids::WorkspaceId::from_project_root(project_root),
        project_root,
        cwd,
        None,
    );
    rimz::mux::ResumeTab {
        label: label.to_owned(),
        cwd: cwd.to_owned(),
        env,
        layout: rimz::mux::LayoutPanes {
            columns: vec![rimz::mux::LayoutColumn {
                panes: vec![rimz::mux::PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: Some(pane_name.into()),
                }],
                stacked: false,
            }],
            focused_pane: 0,
        },
    }
}

/// Wait for every marker an [`identity_marker_tab`] pane writes, and assert
/// each carries the tab's cwd and channel.
fn assert_identity_markers(tab: &rimz::mux::ResumeTab, channel: &str) {
    let expected = format!("{}\n{channel}", tab.cwd.display());
    for marker in 1..=tab.pane_count() {
        let path = tab.cwd.join(format!("marker-{marker}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !std::fs::read_to_string(&path).is_ok_and(|text| !text.is_empty()) {
            assert!(
                std::time::Instant::now() < deadline,
                "missing {}",
                path.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            expected,
            "{}",
            path.display()
        );
    }
}

/// On-disk shape of `lanes/sidebar-width.json` (`mux::width_target::WidthTargetFile`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(in crate::backend) struct RoomWidthTargetFile {
    pub(in crate::backend) permille: rimz::mux::WidthPermille,
    #[serde(default)]
    pub(in crate::backend) pinned: bool,
}

pub(in crate::backend) fn read_room_width_target(
    runtime: &rimz::RuntimePaths,
) -> Option<RoomWidthTargetFile> {
    let bytes = std::fs::read(runtime.lane_path("sidebar-width.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[track_caller]
pub(in crate::backend) fn wait_for_room_width_target(
    runtime: &rimz::RuntimePaths,
    timeout: std::time::Duration,
    mut ready: impl FnMut(&RoomWidthTargetFile) -> bool,
    label: &str,
    evidence: impl FnOnce() -> String,
) -> RoomWidthTargetFile {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let current = read_room_width_target(runtime);
        if let Some(file) = current
            && ready(&file)
        {
            return file;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "timed out waiting for {label}; last sidebar-width.json: {current:?}\n{}",
                evidence(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

pub(in crate::backend) fn read_diag_events(
    state: &rimz::StatePaths,
    session: &str,
) -> Vec<rimz::diag::record::DiagEnvelope> {
    let diag = rimz::diag::DiagSink::under(
        state.root.clone(),
        state.workspace_id.clone(),
        session,
        None,
    );
    let Some(path) = diag.log_path() else {
        return Vec::new();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => panic!("read room diagnostics {}: {err}", path.display()),
    };
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .filter_map(|line| serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line).ok())
        .collect()
}

pub(in crate::backend) fn mouse_adopt_intents(
    events: &[rimz::diag::record::DiagEnvelope],
) -> Vec<(
    u16,
    Option<u16>,
    rimz::diag::record::SidebarWidthIntentVerdict,
)> {
    events
        .iter()
        .filter_map(|record| match record.event {
            rimz::diag::record::DiagEvent::SidebarWidthIntent {
                trigger: rimz::diag::record::SidebarWidthIntentTrigger::MouseAdopt,
                own_cols,
                target_cols,
                verdict,
                ..
            } => Some((own_cols, target_cols, verdict)),
            _ => None,
        })
        .collect()
}
