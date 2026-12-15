use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use rimz::agents::{AgentLifecycleObservation, AskKind, LifecycleSignal};
use rimz::ids::PaneId;
use rimz::mux::{
    ClientFocusOptions, MuxBackend, SplitDirection, SplitPaneOptions, SplitPlacement, SplitTarget,
};
use rimz::store::event::EventEnvelope;
use rimz::store::snapshot::SidebarSnapshot;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::common::{CommandTimeoutExt, Env};

pub(super) struct PopupChildGuard(pub(super) Option<Child>);

impl PopupChildGuard {
    pub(super) fn wait_success(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match child.try_wait().expect("poll popup opener child") {
                Some(status) => {
                    assert!(
                        status.success(),
                        "palette popup opener exited unsuccessfully: {status}"
                    );
                    return;
                }
                None if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("timed out waiting for tmux palette popup opener to exit");
                }
            }
        }
    }
}

impl Drop for PopupChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PopupBox {
    pub(super) x0: usize,
    pub(super) y0: usize,
    pub(super) x1: usize,
    pub(super) y1: usize,
}

fn claude_sleep_link(dir: &Path) -> PathBuf {
    let claude = dir.join("claude");
    if !claude.exists() {
        let found = Command::new("sh")
            .args(["-c", "command -v sleep"])
            .output()
            .expect("locate sleep");
        let sleep = PathBuf::from(String::from_utf8(found.stdout).expect("sleep path").trim());
        std::os::unix::fs::symlink(sleep, &claude).expect("link claude to sleep");
    }
    claude
}

pub(super) fn open_card_panes(
    env: &Env,
    backend: &dyn MuxBackend,
    session: &str,
    initial_pane: &PaneId,
) -> Vec<PaneId> {
    let claude = claude_sleep_link(&env.rimz_home());
    let mut panes: Vec<PaneId> = Vec::with_capacity(3);
    let splits = [
        (0usize, SplitDirection::Down),
        (0usize, SplitDirection::Right),
        (1usize, SplitDirection::Right),
    ];
    for (anchor_slot, direction) in splits {
        let anchor = if anchor_slot == 0 {
            initial_pane.clone()
        } else {
            panes[anchor_slot - 1].clone()
        };
        let pane_id = backend
            .split_pane(SplitPaneOptions {
                target: SplitTarget::SessionPane {
                    session_name: session.to_owned(),
                    pane_id: anchor,
                },
                cwd: Some(env.project_root.to_string_lossy().into_owned()),
                command: Some(vec![
                    claude.to_string_lossy().into_owned(),
                    "600".to_owned(),
                ]),
                placement: SplitPlacement::Directional(direction),
                focus: false,
                ..Default::default()
            })
            .expect("split card pane")
            .expect("split_pane returned pane id");
        panes.push(pane_id);
    }
    if focused_pane(backend, session) != *initial_pane {
        backend
            .focus_pane(initial_pane, Some(session))
            .expect("restore initial pane focus");
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if focused_pane(backend, session) == *initial_pane {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "initial pane {initial_pane} never regained focus; got {}",
            focused_pane(backend, session)
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    panes
}

pub(super) fn seed_popup_cards(
    env: &Env,
    runtime: &rimz::RuntimePaths,
    session: &str,
    panes: &[PaneId],
    command: &dyn Fn() -> Command,
) {
    assert_eq!(panes.len(), 3, "expected three panes for popup cards");
    let store = rimz::Store::open(env.state_path_for(&env.project_root), runtime.clone()).unwrap();
    let specs = [
        ("popup-card-0", true),
        ("popup-card-1", false),
        ("popup-card-2", false),
    ];
    for (slot, ((label, needs_you), pane_id)) in specs.into_iter().zip(panes).enumerate() {
        let id = format!("popup-agent-{slot:02}");
        let mut obs =
            AgentLifecycleObservation::new(Some(id.clone().into()), LifecycleSignal::Registered);
        obs.agent_name = Some(label.to_owned());
        obs.task = Some(label.to_owned());
        obs.pane_id = Some(pane_id.clone());
        obs.worktree_path = Some(env.project_root.to_string_lossy().into_owned());
        obs.worktree_branch = Some("main".to_owned());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                session,
                "claude",
                "SessionStart",
                &obs,
            ))
            .unwrap();
        obs.signal = LifecycleSignal::TurnStarted { turn_id: None };
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                session,
                "claude",
                "UserPromptSubmit",
                &obs,
            ))
            .unwrap();
        if needs_you {
            obs.signal = LifecycleSignal::AwaitingInput {
                kind: AskKind::Permission,
                ask_id: None,
                detail: Some("popup-ask-0".to_owned()),
                extra_questions: 0,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            };
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    env.workspace_id.clone(),
                    session,
                    "claude",
                    "PermissionRequest",
                    &obs,
                ))
                .unwrap();
        }
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let output = command()
            .args(["sidebar", "snapshot", "--json"])
            .bounded_output()
            .unwrap();
        if output.status.success() {
            let snapshot: SidebarSnapshot = serde_json::from_slice(&output.stdout).unwrap();
            let published = ["popup-agent-00", "popup-agent-01", "popup-agent-02"]
                .iter()
                .all(|id| snapshot.rows().any(|row| row.id == *id));
            if published {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "seeded popup cards never reached published sidebar snapshot"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) trait PopupClient {
    fn screen(&self) -> String;
    fn send(&mut self, bytes: &[u8]);
}

pub(super) fn check_palette_popup_mouse(
    backend: &dyn MuxBackend,
    session: &str,
    card_panes: &[PaneId],
    popup_child: &mut PopupChildGuard,
    client: &mut impl PopupClient,
) {
    assert_eq!(card_panes.len(), 3);
    wait_popup(
        client,
        |popup| {
            popup.contains("[Agents]")
                && popup.contains("NEEDS YOU")
                && popup.contains("@popup-card-0")
                && popup.contains("@popup-card-1")
                && popup.contains("@popup-card-2")
        },
        "palette popup renders all three seeded cards",
    );

    let ordered = discover_card_order(&client.screen());
    assert_eq!(
        ordered.len(),
        3,
        "expected three selectable cards inside popup:\n{}",
        popup_text(&client.screen()).unwrap_or_default()
    );

    let first = &ordered[0];
    let second = &ordered[1];
    let third = &ordered[2];
    let want_pane = &card_panes[third.pane_index];

    let (x2, y2) = find_popup_list_cell(&client.screen(), third.needle)
        .unwrap_or_else(|| panic!("missing {} in popup", third.needle));
    send_sgr_left(client, x2, y2);
    wait_popup(
        client,
        |popup| selected_row(popup).is_some_and(|row| row.contains(third.needle)),
        "single left press selects third card without running it",
    );
    assert!(
        popup_box(&client.screen()).is_some(),
        "single press must leave the palette popup open"
    );
    assert_ne!(
        focused_pane(backend, session),
        *want_pane,
        "single press must not focus the target pane"
    );

    let (x0, y0) = find_popup_list_cell(&client.screen(), first.needle)
        .unwrap_or_else(|| panic!("missing {} in popup", first.needle));
    send_sgr_left(client, x0, y0);
    wait_popup(
        client,
        |popup| selected_row(popup).is_some_and(|row| row.contains(first.needle)),
        "click selects first card before wheel check",
    );

    send_sgr_wheel_down(client, x0, y0);
    wait_popup(
        client,
        |popup| selected_row(popup).is_some_and(|row| row.contains(second.needle)),
        "one wheel-down SGR report moves selection down one row skipping group header",
    );

    send_sgr_wheel_down(client, x0, y0);
    wait_popup(
        client,
        |popup| selected_row(popup).is_some_and(|row| row.contains(third.needle)),
        "second wheel-down SGR report moves selection to third row",
    );

    send_sgr_wheel_up(client, x0, y0);
    wait_popup(
        client,
        |popup| selected_row(popup).is_some_and(|row| row.contains(second.needle)),
        "one wheel-up SGR report moves selection back up one row",
    );

    let (x2, y2) = find_popup_list_cell(&client.screen(), third.needle)
        .unwrap_or_else(|| panic!("missing {} for right click", third.needle));
    send_sgr_right(client, x2, y2);
    let expected_crumb = format!("{} › actions", third.label);
    wait_popup(
        client,
        |popup| popup.contains(&expected_crumb) && popup.contains("Go to pane"),
        "right press opens ACTIONS on clicked row as Tab does",
    );

    let (bc_x, bc_y) = find_popup_row_cell(&client.screen(), 1, "› actions")
        .unwrap_or_else(|| panic!("missing actions breadcrumb:\n{}", client.screen()));
    send_sgr_left(client, bc_x.saturating_sub(3), bc_y);
    wait_popup(
        client,
        |popup| !popup.contains("› actions") && popup.contains(third.needle),
        "breadcrumb click returns from ACTIONS to Agents list",
    );

    let (x0, y0) = find_popup_list_cell(&client.screen(), first.needle)
        .unwrap_or_else(|| panic!("missing {} before slow pair check", first.needle));
    send_sgr_left(client, x0, y0);
    wait_popup(
        client,
        |popup| selected_row(popup).is_some_and(|row| row.contains(first.needle)),
        "reset selection to first card before slow pair check",
    );

    let (x2, y2) = find_popup_list_cell(&client.screen(), third.needle)
        .unwrap_or_else(|| panic!("missing {} for slow pair check", third.needle));
    send_sgr_left(client, x2, y2);
    wait_popup(
        client,
        |popup| selected_row(popup).is_some_and(|row| row.contains(third.needle)),
        "first press of slow pair selects third card",
    );
    std::thread::sleep(Duration::from_millis(650));
    send_sgr_left(client, x2, y2);
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        popup_box(&client.screen()).is_some(),
        "two presses further than 500 ms apart must not run or close the palette"
    );
    assert_ne!(
        focused_pane(backend, session),
        *want_pane,
        "slow double-click must not switch focus"
    );

    std::thread::sleep(Duration::from_millis(350));
    let (x2, y2) = find_popup_list_cell(&client.screen(), third.needle)
        .unwrap_or_else(|| panic!("missing {} for fast double-click", third.needle));
    send_sgr_left(client, x2, y2);
    std::thread::sleep(Duration::from_millis(90));
    send_sgr_left(client, x2, y2);

    popup_child.wait_success();
    wait_popup_hidden(
        client,
        "palette popup stayed visible after fast double-click",
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if focused_pane(backend, session) == *want_pane {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "double-click on {} did not focus {want_pane}; current focus: {}",
            third.needle,
            focused_pane(backend, session)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct OrderedCard {
    needle: &'static str,
    label: &'static str,
    pane_index: usize,
}

fn discover_card_order(screen: &str) -> Vec<OrderedCard> {
    let candidates = [
        ("@popup-card-0", "popup-card-0", 0),
        ("@popup-card-1", "popup-card-1", 1),
        ("@popup-card-2", "popup-card-2", 2),
    ];
    let mut found = Vec::new();
    let Some(lines) = popup_lines(screen) else {
        return found;
    };
    for line in lines.iter().skip(2) {
        let left = line.split('│').next().unwrap_or(line);
        for &(needle, label, pane_index) in &candidates {
            if left.contains(needle) && !found.iter().any(|c: &OrderedCard| c.needle == needle) {
                found.push(OrderedCard {
                    needle,
                    label,
                    pane_index,
                });
            }
        }
    }
    found
}

pub(super) fn send_sgr_left(client: &mut impl PopupClient, x1: usize, y1: usize) {
    let seq = format!("\x1b[<0;{x1};{y1}M\x1b[<0;{x1};{y1}m");
    client.send(seq.as_bytes());
}

fn send_sgr_right(client: &mut impl PopupClient, x1: usize, y1: usize) {
    let seq = format!("\x1b[<2;{x1};{y1}M\x1b[<2;{x1};{y1}m");
    client.send(seq.as_bytes());
}

fn send_sgr_wheel_up(client: &mut impl PopupClient, x1: usize, y1: usize) {
    let seq = format!("\x1b[<64;{x1};{y1}M");
    client.send(seq.as_bytes());
}

fn send_sgr_wheel_down(client: &mut impl PopupClient, x1: usize, y1: usize) {
    let seq = format!("\x1b[<65;{x1};{y1}M");
    client.send(seq.as_bytes());
}

pub(super) fn focused_pane(backend: &dyn MuxBackend, session: &str) -> PaneId {
    backend
        .client_view(ClientFocusOptions {
            session_name: Some(session.to_owned()),
            ..Default::default()
        })
        .expect("client_view")
        .clients[0]
        .pane_id
        .clone()
}

fn slice_columns(line: &str, x0: usize, x1: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for ch in line.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col >= x0 && col <= x1 {
            out.push(ch);
        }
        col += w;
        if col > x1 {
            break;
        }
    }
    out
}

fn char_at_col(line: &str, target_col: usize) -> Option<char> {
    let mut col = 0usize;
    for ch in line.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col == target_col {
            return Some(ch);
        }
        col += w;
        if col > target_col {
            return None;
        }
    }
    None
}

pub(super) fn popup_box(screen: &str) -> Option<PopupBox> {
    let lines: Vec<&str> = screen.lines().collect();
    let mut found = None;
    for (y, line) in lines.iter().enumerate() {
        if line.contains("+ New") && line.contains("> Commands") && line.contains("? Keys") {
            let agents_byte = line.find("Agents")?;
            let keys_byte = line.find("? Keys")?;
            let agents_col = UnicodeWidthStr::width(&line[..agents_byte]);
            let keys_end_col = UnicodeWidthStr::width(&line[..keys_byte]) + 6;
            let mut x0 = agents_col.saturating_sub(2);
            let mut col = 0usize;
            for ch in line.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                if col < agents_col && ch == '│' {
                    x0 = col + 1;
                }
                col += w;
            }
            let mut x1 = UnicodeWidthStr::width(*line).saturating_sub(1);
            let mut col = 0usize;
            for ch in line.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                if col >= keys_end_col && ch == '│' {
                    x1 = col.saturating_sub(1);
                    break;
                }
                col += w;
            }
            found = Some((x0, y, x1));
            break;
        }
    }
    let (x0, y0, x1) = found?;
    let border_x = x0.checked_sub(1);
    let mut y1 = y0;
    for (y, line) in lines.iter().enumerate().skip(y0 + 1) {
        let ch = border_x.and_then(|bx| char_at_col(line, bx));
        if matches!(ch, Some('└' | '╰' | '┗')) {
            y1 = y.saturating_sub(1);
            break;
        }
        y1 = y;
    }
    Some(PopupBox { x0, y0, x1, y1 })
}

fn popup_lines(screen: &str) -> Option<Vec<String>> {
    let b = popup_box(screen)?;
    let lines: Vec<&str> = screen.lines().collect();
    let mut out = Vec::with_capacity(b.y1.saturating_sub(b.y0) + 1);
    for line in lines.iter().take(b.y1 + 1).skip(b.y0) {
        out.push(slice_columns(line, b.x0, b.x1));
    }
    Some(out)
}

pub(super) fn popup_text(screen: &str) -> Option<String> {
    Some(popup_lines(screen)?.join("\n"))
}

pub(super) fn selected_row(popup: &str) -> Option<&str> {
    popup.lines().find_map(|line| {
        let idx = line.find('▶')?;
        let rest = &line[idx..];
        Some(rest.split('│').next().unwrap_or(rest).trim())
    })
}

fn find_popup_list_cell(screen: &str, needle: &str) -> Option<(usize, usize)> {
    let b = popup_box(screen)?;
    let lines = popup_lines(screen)?;
    for (ry, line) in lines.iter().enumerate().skip(2) {
        let left = line.split('│').next().unwrap_or(line);
        if let Some(byte_idx) = left.find(needle) {
            let col_offset = UnicodeWidthStr::width(&left[..byte_idx]);
            return Some((b.x0 + col_offset + 1, b.y0 + ry + 1));
        }
    }
    None
}

fn find_popup_row_cell(screen: &str, rel_y: usize, needle: &str) -> Option<(usize, usize)> {
    let b = popup_box(screen)?;
    let lines = popup_lines(screen)?;
    let line = lines.get(rel_y)?;
    let byte_idx = line.find(needle)?;
    let col_offset = UnicodeWidthStr::width(&line[..byte_idx]);
    Some((b.x0 + col_offset + 1, b.y0 + rel_y + 1))
}

#[track_caller]
pub(super) fn wait_popup(
    client: &impl PopupClient,
    pred: impl Fn(&str) -> bool,
    label: &str,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let full = client.screen();
        if let Some(popup) = popup_text(&full)
            && pred(&popup)
        {
            return popup;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}\npopup:\n{}\nfull screen:\n{full}",
            popup_text(&full).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[track_caller]
pub(super) fn wait_popup_hidden(client: &impl PopupClient, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let full = client.screen();
        if popup_box(&full).is_none() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}:\n{full}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub(super) fn outside_popup_cell(screen: &str, cols: usize, rows: usize) -> (usize, usize) {
    let b = popup_box(screen).expect("popup visible before outside click");
    let frame_x0 = b.x0.saturating_sub(1);
    let frame_y0 = b.y0.saturating_sub(1);
    let frame_x1 = b.x1 + 1;
    let frame_y1 = b.y1 + 1;
    for &(x0, y0) in &[
        (cols.saturating_sub(3), 2),
        (cols.saturating_sub(3), rows.saturating_sub(3)),
        (2, 2),
        (2, rows.saturating_sub(3)),
    ] {
        if x0 < frame_x0 || x0 > frame_x1 || y0 < frame_y0 || y0 > frame_y1 {
            return (x0 + 1, y0 + 1);
        }
    }
    panic!("no cell outside popup box {b:?} in {cols}x{rows}");
}

pub(super) fn live_palette_pids(session: &str) -> Vec<u32> {
    rimz::proc::list_processes()
        .into_iter()
        .filter(|proc| {
            let Some(argv) = rimz::proc::argv(proc.pid) else {
                return false;
            };
            let args: Vec<_> = argv
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let is_rimz = args
                .first()
                .and_then(|arg| Path::new(arg).file_name())
                .and_then(|name| name.to_str())
                == Some("rimz");
            let is_palette_child = args.get(1).map(String::as_str) == Some("palette");
            let is_popup_wrapper = args.iter().any(|arg| arg == "--popup");
            let matches_session = args
                .windows(2)
                .any(|pair| pair[0] == "--session-name" && pair[1] == session);
            is_rimz && is_palette_child && !is_popup_wrapper && matches_session
        })
        .map(|proc| proc.pid)
        .collect()
}

#[track_caller]
pub(super) fn wait_single_palette_pid(session: &str) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let pids = live_palette_pids(session);
        if pids.len() == 1 {
            return pids[0];
        }
        assert!(
            Instant::now() < deadline,
            "expected one live palette process for {session}; found {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}
