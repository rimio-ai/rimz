use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rimz::agents::AgentState;
use rimz::ids::{MuxName, PaneId};
use rimz::mux::PaneListOptions;
use rimz::pane::PaneRef;
use rimz::pane::bandwidth::{
    PaneRate, PaneSample, SshConn, children_by_parent, parse_ss_counters, parse_tmux_client_pids,
    rates, sorted_rates, ssh_conns_for_client_pids, subtree_pids, total_bps, wire_rates,
    zellij_client_pids,
};
use rimz::proc::ProcInfo;
use rimz::store::snapshot::SidebarSnapshot;
use rimz::workspace::WorkspaceResolver;
use unicode_width::UnicodeWidthStr;

use crate::cli::GlobalFlags;
use crate::cli::render;

const DEFAULT_LABEL_WIDTH: usize = 56;
const UNAVAILABLE_NOTICE: &str =
    "rimz pane bandwidth needs Linux VFS write-rate counters on the host serving the room.";
const NO_PANE_PIDS_NOTICE: &str = "rimz pane bandwidth could not resolve any pane root process.";
const ZELLIJ_NO_PANE_PIDS_NOTICE: &str = concat!(
    "rimz pane bandwidth could not resolve any pane root process. ",
    "On Zellij, a pane resolves only while it runs a live, uniquely named foreground process; ",
    "idle look-alike shells are skipped."
);
const IO_UNREADABLE_NOTICE: &str = concat!(
    "rimz pane bandwidth resolved pane processes but could not read /proc/<pid>/io. ",
    "The room may be served by another user, or the kernel lacks CONFIG_TASK_IO_ACCOUNTING."
);
const REPORT_CAVEAT: &str = concat!(
    "per-pane rows are producer write-rate; muxes diff the focused tab and SSH compresses it, ",
    "so WIRE(ssh) is the actual TCP payload on this room's SSH socket, usually far below the ",
    "per-pane sum. WIRE is absent for local rooms."
);
const SSH_CONNECTION_ENV: &str = "SSH_CONNECTION";
const WIRE_TX_PANE: &str = "WIRE(ssh↑)";
const WIRE_RX_PANE: &str = "WIRE(ssh↓)";
const WIRE_TX_LABEL: &str = "ssh egress → client(s)";
const WIRE_RX_LABEL: &str = "ssh ingress ← client(s)";

struct PaneProfile {
    pane_id: PaneId,
    label: String,
    /// The NAME cell beside `label`.
    name: String,
    pids: Vec<u32>,
}

#[derive(serde::Serialize)]
struct BandwidthJson<'a> {
    available: bool,
    sample_secs: f64,
    total_bps: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    wire_tx_bps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wire_rx_bps: Option<u64>,
    panes: &'a [PaneRate],
    #[serde(skip_serializing_if = "Option::is_none")]
    caveat: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'static str>,
}

pub(super) fn run(secs: u64, json: bool, all: bool, globals: &GlobalFlags) -> Result<()> {
    if secs == 0 {
        bail!("--secs must be greater than 0");
    }

    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())
        .context("resolving the current room")?;
    let mux = rimz::mux::auto_detect_backend(globals.mux)?;
    if !host_write_rate_available() {
        return emit_unavailable(secs as f64, json, UNAVAILABLE_NOTICE);
    }
    let backend = rimz::mux::backend_for(mux);
    let mut panes = backend
        .list_panes(PaneListOptions {
            session_name: Some(workspace.session_name.clone()),
            ..Default::default()
        })?
        .panes;
    let proc_snapshot = rimz::proc::list_processes();
    if proc_snapshot.is_empty() {
        return emit_unavailable(secs as f64, json, UNAVAILABLE_NOTICE);
    }

    let children = children_by_parent(&proc_snapshot);
    if mux == MuxName::Zellij
        && let Some(mut resolver) = rimz::mux::zellij::ZellijPaneResolver::new(
            &proc_snapshot,
            &children,
            &workspace.session_name,
            backend
                .server_socket_name(&workspace.session_name)
                .as_deref(),
            rimz::proc::own_uid(),
        )
    {
        resolve_zellij_pane_pids(&mut panes, &mut resolver, &|pid| rimz::proc::cwd(pid));
    }

    let overlay = super::load_agent_overlay(&workspace, &panes);
    let profiles = pane_profiles(panes, &children, overlay.as_ref());
    if profiles.is_empty() {
        return emit_unavailable(secs as f64, json, no_pane_pids_notice(mux));
    }
    let conns = session_ssh_conns(mux, &workspace.session_name, &proc_snapshot);
    let (t0, t0_reads) = sample_panes(&profiles);
    let socket_t0 = socket_io(&conns);
    std::thread::sleep(Duration::from_secs(secs));
    let socket_t1 = socket_io(&conns);
    let (t1, t1_reads) = sample_panes(&profiles);
    if t0_reads == 0 && t1_reads == 0 {
        return emit_unavailable(secs as f64, json, IO_UNREADABLE_NOTICE);
    }

    let rows = sorted_rates(rates(&t0, &t1, secs as f64));
    let total = total_bps(&rows);
    let wire = wire_rates(socket_t0, socket_t1, secs as f64);
    if json {
        print_json(true, secs as f64, total, wire, &rows, None)
    } else {
        let names = profiles
            .into_iter()
            .map(|profile| (profile.pane_id, profile.name))
            .collect();
        let report = format_report(&rows, &names, total, wire, secs as f64, all);
        let mut out = render::out();
        out.write_all(report.as_bytes())
            .context("writing bandwidth report")
    }
}

fn resolve_zellij_pane_pids(
    panes: &mut [PaneRef],
    resolver: &mut rimz::mux::zellij::ZellijPaneResolver<'_>,
    proc_cwd: &dyn Fn(u32) -> Option<std::path::PathBuf>,
) {
    for pane in panes.iter() {
        if let Some(root) = pane.pane_pid {
            resolver.claim(root);
        }
    }
    for pane in panes {
        if pane.pane_pid.is_none()
            && let Some(command) = pane.command.as_deref()
        {
            pane.pane_pid = resolver.resolve(command, pane.cwd.as_deref(), proc_cwd);
        }
    }
}

fn pane_profiles(
    panes: Vec<PaneRef>,
    children: &HashMap<u32, Vec<u32>>,
    overlay: Option<&SidebarSnapshot>,
) -> Vec<PaneProfile> {
    let peers: Vec<_> = overlay.map(super::pane_handle_peers).unwrap_or_default();
    panes
        .into_iter()
        .filter_map(|pane| {
            let root = pane.pane_pid?;
            let agent = overlay.and_then(|snapshot| snapshot.agent_bound_to_pane(&pane));
            let label = pane_label(&pane, agent, &peers);
            let name = match agent.filter(|_| !pane.is_rimz_sidebar()) {
                Some(agent) => rimz::address::name_column(&label, agent.name.as_deref()),
                None => "-".to_owned(),
            };
            Some(PaneProfile {
                pane_id: pane.pane_id,
                name,
                label,
                pids: subtree_pids(children, root),
            })
        })
        .collect()
}

fn pane_label(pane: &PaneRef, agent: Option<&AgentState>, peers: &[&AgentState]) -> String {
    let sidebar = pane.is_rimz_sidebar();
    if !sidebar && let Some(agent) = agent {
        return rimz::address::agent_handle(agent, peers, true);
    }
    let command = if sidebar {
        Some("sidebar")
    } else {
        pane.command
            .as_deref()
            .or(pane.spawn_command.as_deref())
            .filter(|label| !label.trim().is_empty())
    };
    let view = pane
        .view_name
        .as_deref()
        .map(super::clean_tab_name)
        .filter(|label| !label.trim().is_empty());
    let label = match (view, command) {
        (Some(view), Some(command)) if view != command || sidebar => format!("{view} - {command}"),
        (_, Some(command)) => command.to_owned(),
        (Some(view), None) => view.to_owned(),
        (None, None) => "(unknown)".to_owned(),
    };
    truncate_label(&label, DEFAULT_LABEL_WIDTH)
}

fn truncate_label(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        return label.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let mut truncated: String = label.chars().take(keep).collect();
    truncated.push_str("...");
    truncated
}

fn sample_panes(profiles: &[PaneProfile]) -> (Vec<PaneSample>, usize) {
    let mut readable = 0;
    let samples = profiles
        .iter()
        .map(|pane| {
            let mut write_bytes = 0_u64;
            for pid in &pane.pids {
                if let Some(bytes) = rimz::proc::write_bytes(*pid) {
                    readable += 1;
                    write_bytes = write_bytes.saturating_add(bytes);
                }
            }
            PaneSample {
                pane_id: pane.pane_id.clone(),
                label: pane.label.clone(),
                write_bytes,
            }
        })
        .collect();
    (samples, readable)
}

fn session_ssh_conns(mux: MuxName, session: &str, procs: &[ProcInfo]) -> Vec<SshConn> {
    let pids = match mux {
        MuxName::Zellij => zellij_client_pids(procs, session, rimz::proc::own_uid()),
        MuxName::Tmux => tmux_client_pids(session),
    };
    ssh_conns_for_client_pids(&pids, &|pid| rimz::proc::env_var(pid, SSH_CONNECTION_ENV))
}

fn tmux_client_pids(session: &str) -> Vec<u32> {
    let Some(output) = rimz::mux::tmux::managed_cmd()
        .args(["list-clients", "-t", session, "-F", "#{client_pid}"])
        .run()
        .ok()
    else {
        return Vec::new();
    };
    parse_tmux_client_pids(&output.stdout)
}

fn socket_io(conns: &[SshConn]) -> Option<(u64, u64)> {
    if conns.is_empty() {
        return None;
    }

    let mut saw_counter = false;
    let mut tx = 0_u64;
    let mut rx = 0_u64;
    for conn in conns {
        let filter = format!(
            "src {} dst {}",
            conn.local.ss_filter_text(),
            conn.peer.ss_filter_text()
        );
        let output = Command::new("ss").args(["-tieHn", &filter]).output().ok()?;
        if !output.status.success() {
            return None;
        }
        if let Some((conn_tx, conn_rx)) =
            parse_ss_counters(&String::from_utf8_lossy(&output.stdout))
        {
            saw_counter = true;
            tx = tx.saturating_add(conn_tx);
            rx = rx.saturating_add(conn_rx);
        }
    }
    saw_counter.then_some((tx, rx))
}

fn fmt_bps(bps: u64) -> String {
    let kib = bps as f64 / 1_024.0;
    let mib = bps as f64 / 1_048_576.0;
    let gib = bps as f64 / 1_073_741_824.0;
    if mib >= 999.5 {
        format!("{gib:.0}G/s")
    } else if kib >= 999.5 {
        format!("{mib:.0}M/s")
    } else if bps >= 1_000 {
        format!("{kib:.0}k/s")
    } else {
        format!("{bps}B/s")
    }
}

fn format_report(
    rows: &[PaneRate],
    names: &HashMap<PaneId, String>,
    total: u64,
    wire: Option<(u64, u64)>,
    secs: f64,
    all: bool,
) -> String {
    let mut rows = sorted_rates(rows.to_vec());
    let count = rows.len();
    rows.retain(|row| all || row.bps > 0);
    let hidden = count - rows.len();
    let rate_text: Vec<String> = rows.iter().map(|row| fmt_bps(row.bps)).collect();
    let total_label = format!("{} sample", fmt_secs(secs));
    let mut wire_rows = Vec::new();
    if let Some((tx, rx)) = wire {
        wire_rows.push((WIRE_TX_PANE, WIRE_TX_LABEL, fmt_bps(tx)));
        wire_rows.push((WIRE_RX_PANE, WIRE_RX_LABEL, fmt_bps(rx)));
    }
    let pane_w = rows
        .iter()
        .map(|row| row.pane_id.as_str().width())
        .chain(wire_rows.iter().map(|(pane, _, _)| pane.width()))
        .max()
        .unwrap_or(0)
        .max("PANE".len())
        .max("TOTAL".len());
    let label_w = rows
        .iter()
        .map(|row| row.label.width())
        .chain(wire_rows.iter().map(|(_, label, _)| label.width()))
        .chain(std::iter::once(total_label.width()))
        .max()
        .unwrap_or(0)
        .max("LABEL".len());
    let name_of = |row: &PaneRate| names.get(&row.pane_id).map_or("-", String::as_str);
    let name_w = rows
        .iter()
        .map(|row| name_of(row).width())
        .max()
        .unwrap_or(0)
        .max("NAME".len());
    let rate_w = rate_text
        .iter()
        .map(|rate| rate.width())
        .chain(wire_rows.iter().map(|(_, _, rate)| rate.width()))
        .max()
        .unwrap_or(0)
        .max("WRITE/S".len())
        .max(fmt_bps(total).width());
    let widths = [pane_w, label_w, name_w, rate_w];

    let mut out = String::new();
    write_report_row(&mut out, ["PANE", "LABEL", "NAME", "WRITE/S"], widths);
    for (row, rate) in rows.iter().zip(&rate_text) {
        write_report_row(
            &mut out,
            [row.pane_id.as_str(), &row.label, name_of(row), rate],
            widths,
        );
    }
    for (pane, label, rate) in &wire_rows {
        write_report_row(&mut out, [pane, label, "", rate], widths);
    }
    write_report_row(
        &mut out,
        ["TOTAL", &total_label, "", &fmt_bps(total)],
        widths,
    );
    if hidden > 0 {
        let noun = if hidden == 1 { "pane" } else { "panes" };
        writeln!(
            &mut out,
            "{hidden} quiet {noun} not shown · --all lists them"
        )
        .expect("writing to String cannot fail");
    }
    if wire.is_some() {
        writeln!(&mut out).expect("writing to String cannot fail");
        writeln!(&mut out, "{REPORT_CAVEAT}").expect("writing to String cannot fail");
    }
    out
}

/// Pads by display width, as the widths are measured, so a wide or non-ASCII label
/// keeps the columns after it aligned; `format!` padding would count characters.
fn write_report_row(
    out: &mut String,
    [pane, label, name, rate]: [&str; 4],
    [pane_w, label_w, name_w, rate_w]: [usize; 4],
) {
    let gap = |text: &str, width: usize| " ".repeat(width.saturating_sub(text.width()));
    writeln!(
        out,
        "{pane}{}  {label}{}  {name}{}  {}{rate}",
        gap(pane, pane_w),
        gap(label, label_w),
        gap(name, name_w),
        gap(rate, rate_w),
    )
    .expect("writing to String cannot fail");
}

fn fmt_secs(secs: f64) -> String {
    let mut text = format!("{secs:.2}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    format!("{text}s")
}

fn emit_unavailable(secs: f64, json: bool, notice: &'static str) -> Result<()> {
    let rows = Vec::new();
    if json {
        return print_json(false, secs, 0, None, &rows, Some(notice));
    }
    let mut out = render::out();
    writeln!(out, "{notice}").context("writing bandwidth notice")
}

fn no_pane_pids_notice(mux: MuxName) -> &'static str {
    match mux {
        MuxName::Zellij => ZELLIJ_NO_PANE_PIDS_NOTICE,
        MuxName::Tmux => NO_PANE_PIDS_NOTICE,
    }
}

fn host_write_rate_available() -> bool {
    cfg!(target_os = "linux")
}

fn print_json(
    available: bool,
    sample_secs: f64,
    total_bps: u64,
    wire: Option<(u64, u64)>,
    panes: &[PaneRate],
    message: Option<&'static str>,
) -> Result<()> {
    let rendered = render_json(available, sample_secs, total_bps, wire, panes, message)?;
    #[expect(clippy::print_stdout, reason = "json emitter")]
    {
        println!("{rendered}");
    }
    Ok(())
}

fn render_json(
    available: bool,
    sample_secs: f64,
    total_bps: u64,
    wire: Option<(u64, u64)>,
    panes: &[PaneRate],
    message: Option<&'static str>,
) -> Result<String> {
    Ok(serde_json::to_string_pretty(&BandwidthJson {
        available,
        sample_secs,
        total_bps,
        wire_tx_bps: wire.map(|(tx, _)| tx),
        wire_rx_bps: wire.map(|(_, rx)| rx),
        panes,
        caveat: wire.map(|_| REPORT_CAVEAT),
        message,
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane_rate(pane: &str, label: &str, bps: u64) -> PaneRate {
        PaneRate {
            pane_id: PaneId::parse(pane).expect("valid pane id"),
            label: label.to_owned(),
            bps,
        }
    }

    #[test]
    fn no_pane_pids_notice_matches_backend_resolution_path() {
        assert_eq!(
            no_pane_pids_notice(MuxName::Zellij),
            ZELLIJ_NO_PANE_PIDS_NOTICE
        );
        assert_eq!(no_pane_pids_notice(MuxName::Tmux), NO_PANE_PIDS_NOTICE);
        assert!(!no_pane_pids_notice(MuxName::Tmux).contains("Zellij"));
    }

    #[test]
    fn write_rate_availability_tracks_linux_vfs_counter() {
        assert_eq!(host_write_rate_available(), cfg!(target_os = "linux"));
    }

    #[test]
    fn fmt_bps_matches_sidebar_io_shape() {
        assert_eq!(fmt_bps(999), "999B/s");
        assert_eq!(fmt_bps(1_000), "1k/s");
        assert_eq!(fmt_bps(999 * 1024), "999k/s");
        assert_eq!(fmt_bps(1_024 * 1_024), "1M/s");
        assert_eq!(fmt_bps(1_024 * 1_024 * 1_024), "1G/s");
    }

    #[test]
    fn format_report_sorts_descending_hides_quiet_rows_and_omits_local_caveat() {
        let rows = [
            pane_rate("tmux:%2", "sidebar", 12),
            pane_rate("tmux:%1", "btop", 40_000),
            pane_rate("tmux:%3", "quiet", 0),
        ];
        let report = format_report(&rows, &HashMap::new(), 40_012, None, 5.0, false);

        let header = report.lines().next().expect("header");
        assert!(header.contains("PANE"));
        assert!(header.contains("LABEL"));
        assert!(header.contains("WRITE/S"));
        assert!(report.find("tmux:%1  btop").unwrap() < report.find("tmux:%2  sidebar").unwrap());
        assert!(report.contains("TOTAL    5s sample"));
        assert!(!report.contains(REPORT_CAVEAT));
        assert!(!report.contains("tmux:%3"));
        assert!(report.contains("1 quiet pane not shown · --all lists them"));
        let report = format_report(&rows, &HashMap::new(), 40_012, None, 5.0, true);
        assert!(report.contains("tmux:%3"));
        assert!(!report.contains("not shown"));
    }

    #[test]
    fn format_report_names_a_differing_agent_name_in_its_own_column() {
        let rows = [
            pane_rate("tmux:%1", "@coder#auth", 40_000),
            pane_rate("tmux:%2", "@sol#auth", 20_000),
            pane_rate("tmux:%3", "btop", 12),
        ];
        let names = HashMap::from([
            (
                PaneId::parse("tmux:%1").unwrap(),
                "@round-binder".to_owned(),
            ),
            (PaneId::parse("tmux:%2").unwrap(), "-".to_owned()),
        ]);
        let report = format_report(&rows, &names, 60_012, None, 5.0, false);
        let under = |header, key| crate::cli::render::cell_under(&report, header, key);
        assert_eq!(under("LABEL", "tmux:%1"), "@coder#auth", "{report}");
        assert_eq!(under("NAME", "tmux:%1"), "@round-binder", "{report}");
        assert_eq!(under("NAME", "tmux:%2"), "-", "{report}");
        assert_eq!(under("NAME", "tmux:%3"), "-", "{report}");
        let ends = report.lines().take(5).map(|line| line.chars().count());
        assert!(
            ends.collect::<std::collections::BTreeSet<_>>().len() == 1,
            "WRITE/S is right-aligned under its header: {report}"
        );
    }

    #[test]
    fn format_report_aligns_columns_after_a_wide_label() {
        let rows = [
            pane_rate("tmux:%1", "build 日本語", 40_000),
            pane_rate("tmux:%2", "café", 20_000),
            pane_rate("tmux:%3", "btop", 12),
        ];
        let report = format_report(&rows, &HashMap::new(), 60_012, None, 5.0, false);
        let ends = report
            .lines()
            .take(5)
            .map(unicode_width::UnicodeWidthStr::width);
        assert!(
            ends.collect::<std::collections::BTreeSet<_>>().len() == 1,
            "WRITE/S is right-aligned under its header: {report}"
        );
    }

    #[test]
    fn format_report_includes_wire_rows_before_total() {
        let rows = [pane_rate("tmux:%1", "codex", 40_000)];
        let report = format_report(
            &rows,
            &HashMap::new(),
            40_000,
            Some((8_192, 1_024)),
            5.0,
            false,
        );

        assert!(report.contains(WIRE_TX_PANE));
        assert!(report.contains(WIRE_TX_LABEL));
        assert!(report.contains(WIRE_RX_PANE));
        assert!(report.contains(WIRE_RX_LABEL));
        assert!(report.find(WIRE_TX_PANE).unwrap() < report.find("TOTAL").unwrap());
        assert!(report.contains(REPORT_CAVEAT));
    }

    #[test]
    fn render_json_carries_wire_fields_when_present() {
        let rows = [pane_rate("tmux:%1", "codex", 40_000)];
        let rendered = render_json(true, 5.0, 40_000, Some((8_192, 1_024)), &rows, None).unwrap();
        let value: serde_json::Value = serde_json::from_str(&rendered).unwrap();

        assert_eq!(value["wire_tx_bps"], 8_192);
        assert_eq!(value["wire_rx_bps"], 1_024);
        assert_eq!(value["caveat"], REPORT_CAVEAT);

        let rendered = render_json(true, 5.0, 40_000, None, &rows, None).unwrap();
        let value: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        assert!(value.get("wire_tx_bps").is_none());
        assert!(value.get("wire_rx_bps").is_none());
        assert!(value.get("caveat").is_none());
        assert_eq!(value["panes"].as_array().unwrap().len(), rows.len());
    }

    #[test]
    fn pane_labels_use_agent_handles_and_clean_sidebar_and_process_tabs() {
        let mut pane = PaneRef::from_id(PaneId::parse("tmux:%1").unwrap());
        pane.view_name = Some("brainstormer ?".to_owned());
        pane.command = Some("rimz".to_owned());
        let mut agent = rimz::testkit::agent_state("codex", "sess-1", jiff::Timestamp::now());
        agent.worktree_branch = Some("auth".to_owned());
        agent.worktree_path = Some("/repo/auth".to_owned());
        rimz::testkit::set_own_lane(&mut agent);
        agent.role = Some("coder".to_owned());
        assert_eq!(pane_label(&pane, Some(&agent), &[&agent]), "@coder#auth");
        pane.command = Some(rimz::pane::SIDEBAR_CHROME_TITLE.to_owned());
        assert_eq!(
            pane_label(&pane, Some(&agent), &[&agent]),
            "brainstormer - sidebar"
        );
        pane.command = Some("zsh".to_owned());
        assert_eq!(pane_label(&pane, None, &[]), "brainstormer - zsh");
    }

    #[test]
    fn pane_profiles_root_and_launched_child_handles_round_trip() {
        let (snapshot, panes) = super::super::tests::root_and_launched_child_panes();
        let children = HashMap::from([(101, vec![201]), (102, vec![202]), (103, vec![203])]);
        let profiles = pane_profiles(panes.clone(), &children, Some(&snapshot));
        assert_eq!(profiles.len(), panes.len());
        let context = rimz::address::AddressContext {
            channel: Some("root".parse().unwrap()),
            origin: rimz::address::ChannelOrigin::Explicit,
        };
        for ((profile, pane), expected) in
            profiles
                .iter()
                .zip(&panes)
                .zip(["@codex-1#root", "@codex-2#root", "@codex-3#root"])
        {
            assert_eq!(profile.pane_id, pane.pane_id);
            assert_eq!(profile.label, expected);
            assert_eq!(
                rimz::address::resolve_one(&snapshot, &profile.label, None, &context)
                    .expect("handle resolves uniquely")
                    .agent_id,
                snapshot
                    .agent_bound_to_pane(pane)
                    .expect("pane bound")
                    .agent_id
            );
        }
    }

    #[test]
    fn truncate_label_keeps_table_compact() {
        assert_eq!(truncate_label("short", 10), "short");
        assert_eq!(truncate_label("abcdefghijklmnopqrstuvwxyz", 8), "abcde...");
    }

    #[test]
    fn resolve_zellij_pane_pids_preclaims_existing_pane_pids() {
        let procs = vec![
            ProcInfo {
                pid: 10,
                ppid: 1,
                real_uid: 1000,
                cmdline: "zellij --server /run/user/1000/zellij/contract_version_1/room".to_owned(),
            },
            ProcInfo {
                pid: 100,
                ppid: 10,
                real_uid: 1000,
                cmdline: "zsh".to_owned(),
            },
            ProcInfo {
                pid: 101,
                ppid: 100,
                real_uid: 1000,
                cmdline: "claude".to_owned(),
            },
            ProcInfo {
                pid: 200,
                ppid: 10,
                real_uid: 1000,
                cmdline: "zsh".to_owned(),
            },
            ProcInfo {
                pid: 201,
                ppid: 200,
                real_uid: 1000,
                cmdline: "claude".to_owned(),
            },
        ];
        let children = children_by_parent(&procs);
        let mut resolver =
            rimz::mux::zellij::ZellijPaneResolver::new(&procs, &children, "room", None, Some(1000))
                .expect("resolver");
        let mut pane_a = PaneRef::from_id(PaneId::parse("zellij:terminal_1").unwrap());
        pane_a.command = Some("claude".to_owned());
        pane_a.cwd = Some("/work".to_owned());
        let mut pane_b = PaneRef::from_id(PaneId::parse("zellij:terminal_2").unwrap());
        pane_b.command = Some("claude".to_owned());
        pane_b.cwd = Some("/work".to_owned());
        pane_b.pane_pid = Some(100);
        let mut panes = [pane_a.clone(), pane_b.clone()];
        resolve_zellij_pane_pids(&mut panes, &mut resolver, &|_| {
            Some(std::path::PathBuf::from("/work"))
        });
        assert_eq!(panes[0].pane_pid, Some(200));
        assert_eq!(panes[1].pane_pid, Some(100));

        let single_procs = procs[..3].to_vec();
        let single_children = children_by_parent(&single_procs);
        let mut single_resolver = rimz::mux::zellij::ZellijPaneResolver::new(
            &single_procs,
            &single_children,
            "room",
            None,
            Some(1000),
        )
        .expect("single resolver");
        let mut single_panes = [pane_a, pane_b];
        resolve_zellij_pane_pids(&mut single_panes, &mut single_resolver, &|_| {
            Some(std::path::PathBuf::from("/work"))
        });
        assert_eq!(single_panes[0].pane_pid, None);
        assert_eq!(single_panes[1].pane_pid, Some(100));
    }
}
