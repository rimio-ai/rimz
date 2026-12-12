use std::path::PathBuf;

use super::*;
use crate::ids::WorkspaceId;

fn proc(pid: u32, ppid: u32, uid: u32, cmdline: &str) -> ProcInfo {
    ProcInfo {
        pid,
        ppid,
        real_uid: uid,
        cmdline: cmdline.to_owned(),
    }
}

const SESSION: &str = "rimz-home-user-workspace-project-rimz-rimz";
const WS: &str = "ws_f89e49906df0621ad2765112";

fn session_target(server_socket_name: Option<&str>) -> SweepTarget<'_> {
    SweepTarget {
        workspace_id: WS,
        session_name: SESSION,
        server_socket_name,
    }
}

#[test]
fn sweep_selects_only_scoped_orphans() {
    let me = 1000;
    let procs = vec![
        proc(
            10,
            1,
            me,
            &format!("zellij --server /run/user/1000/zellij/contract_version_1/{SESSION}"),
        ),
        proc(
            11,
            1,
            me,
            &format!(
                "rimz sidebar serve --workspace-id {WS} --mux zellij --session-name {SESSION}"
            ),
        ),
        proc(
            12,
            1,
            me,
            &format!("rimz codex app-server serve --workspace-id {WS} --session-name {SESSION}"),
        ),
        proc(
            13,
            1,
            me,
            &format!("rimz sidebar serve --server --workspace-id {WS} --session-name {SESSION}"),
        ),
        proc(
            20,
            1,
            0,
            &format!("zellij --server /run/user/0/zellij/contract_version_1/{SESSION}"),
        ),
        proc(
            21,
            1,
            me,
            "zellij --server /run/user/1000/zellij/contract_version_1/rimz-other-room",
        ),
        proc(22, 1, me, "zsh"),
        proc(23, 1, me, "claude --worktree main"),
        proc(24, 1, me, "tmux -L unrelated start-server"),
    ];
    let protected = HashSet::new();
    assert_eq!(
        select_sweep_targets(
            &procs,
            me,
            session_target(None),
            &protected,
            SweepScope::Teardown,
            |_| None
        ),
        vec![
            (10, RequiredDomainCheck::Mux(MuxName::Zellij)),
            (11, RequiredDomainCheck::World),
            (12, RequiredDomainCheck::World),
            (13, RequiredDomainCheck::World),
        ],
    );

    assert_eq!(
        select_sweep_targets(
            &procs,
            me,
            session_target(None),
            &protected,
            SweepScope::LivenessProbe,
            |_| None
        ),
        vec![
            (11, RequiredDomainCheck::World),
            (12, RequiredDomainCheck::World),
            (13, RequiredDomainCheck::World),
        ],
    );
}

#[test]
fn sweep_ignores_non_zellij_server_processes_naming_session() {
    for unrelated in [
        format!("node lsp --server /run/user/1000/{SESSION}"),
        format!("python3 -m http.server --server {SESSION}"),
        format!("zellij --server-mode /run/user/1000/zellij/{SESSION}"),
        format!("/usr/local/bin/rimz sidebar serve --mux /opt/zellij --server /tmp/{SESSION}"),
    ] {
        assert_eq!(
            classify_sweep_target(&unrelated, SESSION, None, WS, SweepScope::Teardown),
            None,
            "non-zellij server process must not be swept: {unrelated}"
        );
    }

    for zellij in [
        format!("/usr/local/bin/zellij --server /run/user/1000/zellij/{SESSION}"),
        format!("/Users/Alice Smith/.local/bin/zellij --server /var/folders/x/zellij/{SESSION}"),
    ] {
        assert_eq!(
            classify_sweep_target(&zellij, SESSION, None, WS, SweepScope::Teardown),
            Some(RequiredDomainCheck::Mux(MuxName::Zellij)),
            "zellij server must be swept on teardown: {zellij}"
        );
        assert_eq!(
            classify_sweep_target(&zellij, SESSION, None, WS, SweepScope::LivenessProbe),
            None,
            "zellij server must not be swept during liveness probe: {zellij}"
        );
    }
}

#[test]
fn sweep_excludes_self_and_ancestors() {
    let me = 1000;
    let procs = vec![
        proc(1, 0, me, "init"),
        proc(100, 1, me, "zsh"),
        proc(101, 100, me, "rimz reset"),
        proc(102, 101, me, "rimz reset"),
        proc(
            10,
            1,
            me,
            &format!("zellij --server /run/user/1000/zellij/contract_version_1/{SESSION}"),
        ),
    ];
    let protected = protected_pids(&procs, 102);
    assert!(protected.contains(&102));
    assert!(protected.contains(&101));
    assert!(protected.contains(&100));
    assert!(protected.contains(&1));
    let got = select_sweep_targets(
        &procs,
        me,
        session_target(None),
        &protected,
        SweepScope::Teardown,
        |_| None,
    );
    assert_eq!(got, vec![(10, RequiredDomainCheck::Mux(MuxName::Zellij))]);
}

#[test]
fn temp_unit_holders_match_only_by_unit_identity() {
    let me = 1000;
    let canonical_unit = (64, 7);
    let detached_unit = (64, 8);
    let units = HashSet::from([canonical_unit, detached_unit]);
    let procs = vec![
        proc(1, 0, me, "init"),
        proc(100, 1, me, "zsh"),
        proc(101, 100, me, "rimz reset --hard"),
        proc(10, 1, me, "sh -c writer"),
        proc(11, 1, me, "node dev-server"),
        proc(20, 1, me + 1, "sh -c writer"),
        proc(21, 1, me, "cargo build"),
        proc(22, 1, me, "sh -c hidden"),
    ];
    let tmp_identity = |pid| match pid {
        10 | 20 | 100 | 101 => Some(canonical_unit),
        11 => Some(detached_unit),
        21 => Some((64, 2)),
        _ => None,
    };
    let holders = select_temp_unit_holders(
        procs.clone(),
        me,
        &protected_pids(&procs, 101),
        &units,
        tmp_identity,
    );
    assert_eq!(
        holders.iter().map(|proc| proc.pid).collect::<Vec<_>>(),
        [10, 11]
    );
}

#[test]
fn teardown_sweeps_pinned_hook_writers_but_reload_spares_them() {
    let procs = vec![
        proc(10, 1, 1000, "/build/rimz hooks feed --source claude"),
        proc(11, 1, 1000, "rimz hooks feed --source claude"),
        proc(12, 1, 1000, "rimz hooks feed --source claude"),
        proc(13, 1, 1000, "echo rimz hooks feed --source claude"),
        proc(14, 1, 2000, "rimz hooks feed --source claude"),
        proc(15, 1, 1000, "rimz hooks feed --source claude"),
        proc(16, 1, 1000, "claude --worktree main"),
    ];
    let hook_identity = |pid| {
        let pin = match pid {
            11 => "ws-other",
            12 => return None,
            _ => WS,
        };
        let process = procs.iter().find(|process| process.pid == pid).unwrap();
        Some((
            process.cmdline.split_whitespace().map(Into::into).collect(),
            pin.to_owned(),
        ))
    };
    let protected = HashSet::from([15]);
    assert_eq!(
        select_sweep_targets(
            &procs,
            1000,
            session_target(None),
            &protected,
            SweepScope::Teardown,
            hook_identity
        ),
        vec![(10, RequiredDomainCheck::World)],
        "a room's hook writer can outlive its mux without naming the session in argv",
    );
    assert!(
        select_sweep_targets(
            &procs,
            1000,
            session_target(None),
            &protected,
            SweepScope::LivenessProbe,
            hook_identity
        )
        .is_empty(),
        "reload must not kill hooks on a possibly mistaken dead-session probe",
    );
}

#[cfg(unix)]
#[test]
fn teardown_sweeps_pinned_hook_drainers_and_apply_children() {
    let procs = vec![
        proc(10, 1, 1000, "/build/rimz hooks drain --project-root /work"),
        proc(11, 1, 1000, "/build/rimz hooks apply"),
    ];
    let identity = |pid| {
        let process = procs.iter().find(|process| process.pid == pid).unwrap();
        Some((
            process.cmdline.split_whitespace().map(Into::into).collect(),
            WS.into(),
        ))
    };
    assert_eq!(
        select_sweep_targets(
            &procs,
            1000,
            session_target(None),
            &HashSet::new(),
            SweepScope::Teardown,
            identity
        ),
        vec![
            (10, RequiredDomainCheck::World),
            (11, RequiredDomainCheck::World)
        ]
    );
    assert!(
        select_sweep_targets(
            &procs,
            1000,
            session_target(None),
            &HashSet::new(),
            SweepScope::LivenessProbe,
            identity
        )
        .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn is_stats_refresh_matches_only_the_held_or_standalone_dashboard() {
    assert!(is_stats_refresh("/usr/bin/rimz stats --refresh --hold"));
    assert!(is_stats_refresh("rimz stats --refresh"));
    assert!(is_stats_refresh("/tmp/RimZ Dev/rimz stats --refresh"));
    assert!(is_stats_refresh(
        "rimz --config /tmp/config.toml stats --refresh"
    ));
    assert!(!is_stats_refresh("/usr/bin/rimz stats"));
    assert!(!is_stats_refresh("/usr/bin/rimz stats --json"));
    assert!(!is_stats_refresh("cargo test -- stats --refresh"));
    assert!(!is_stats_refresh("rimz reload"));
    assert!(!is_stats_refresh(
        "rimz daemon content --workspace-id ws_0123456789abcdef01234567"
    ));
    assert!(!is_stats_refresh(
        "rimz sidebar serve --workspace ws --session rimz-x"
    ));
}

#[test]
fn stats_reload_skips_only_children_of_following_content_supervisors() {
    let procs = vec![
        proc(
            10,
            1,
            1000,
            "rimz daemon content --workspace-id ws_0123456789abcdef01234567",
        ),
        proc(11, 10, 1000, "rimz stats --refresh --hold"),
        proc(20, 1, 1000, "rimz daemon content"),
        proc(21, 20, 1000, "rimz stats --refresh --hold"),
        proc(30, 1, 1000, "rimz stats --refresh"),
        proc(
            40,
            1,
            1000,
            "/state/builds/current/rimz daemon content --workspace-id ws_0123456789abcdef01234567",
        ),
        proc(41, 40, 1000, "rimz stats --refresh --hold"),
    ];
    let selected: Vec<_> = procs
        .iter()
        .filter(|proc| stats_reload_candidate(proc, &procs))
        .map(|proc| proc.pid)
        .collect();
    assert_eq!(selected, vec![21, 30]);
}

#[test]
fn sweep_and_sidebar_matching_do_not_cross_session_prefixes() {
    for name in ["repo-abcdef", "other-repo-abcd", "repo-abcd-suffix"] {
        let server = format!("zellij --server /run/zellij/contract_version_1/{name}");
        let sidebar = format!("rimz sidebar serve --workspace-id {WS} --session-name {name}");
        assert_eq!(
            classify_sweep_target(&server, "repo-abcd", None, WS, SweepScope::Teardown),
            None
        );
        assert_eq!(
            classify_sweep_target(&sidebar, "repo-abcd", None, WS, SweepScope::Teardown),
            None
        );
        assert!(!is_sidebar_serve(&sidebar, WS, "repo-abcd"));
    }
    for suffix in ["", " ", "/", "\t"] {
        let server = format!("zellij --server /run/zellij/repo-abcd{suffix}");
        assert_eq!(
            classify_sweep_target(&server, "repo-abcd", None, WS, SweepScope::Teardown),
            Some(RequiredDomainCheck::Mux(MuxName::Zellij))
        );
    }
}

#[test]
fn teardown_sweep_recognizes_046_id_server_without_widening_liveness_probe() {
    let server = "zellij --server /run/user/1000/zellij/contract_version_1/ee17a3f16811";
    let other = "zellij --server /run/user/1000/zellij/contract_version_1/deadbeef1234";
    let procs = vec![proc(10, 1, 1000, server), proc(11, 1, 1000, other)];
    let target = session_target(Some("ee17a3f16811"));
    let none = HashSet::new();
    assert_eq!(
        select_sweep_targets(&procs, 1000, target, &none, SweepScope::Teardown, |_| None),
        vec![(10, RequiredDomainCheck::Mux(MuxName::Zellij))]
    );
    assert!(
        select_sweep_targets(
            &procs,
            1000,
            target,
            &none,
            SweepScope::LivenessProbe,
            |_| None
        )
        .is_empty(),
        "liveness probe must still spare the 0.46 server"
    );
}

#[test]
fn the_room_host_is_swept_at_teardown_and_is_never_a_serve_process() {
    let session = "sidebar-observer-abcd";
    let host = format!(
        "/usr/bin/rimz sidebar host --mux zellij --workspace-id {WS} --session-name {session}"
    );

    assert_eq!(
        classify_sweep_target(&host, session, None, WS, SweepScope::Teardown),
        Some(RequiredDomainCheck::World),
        "teardown kills the host with the room's other daemons"
    );
    assert!(
        !is_sidebar_serve(&host, WS, session),
        "the host is no pane's serve process: nothing attributes it to a pane or counts it as one"
    );
    let serve = format!(
        "/usr/bin/rimz sidebar serve --mux zellij --workspace-id {WS} --session-name {session}"
    );
    assert!(is_sidebar_serve(&serve, WS, session));
}

#[test]
fn is_sidebar_serve_matches_only_the_scoped_renderer_pair() {
    let wrapper =
        format!("rimz sidebar serve --mux zellij --workspace-id {WS} --session-name {SESSION}");
    let renderer = format!(
        "rimz sidebar serve --workspace-id {WS} --mux zellij --session-name {SESSION} --tick-seconds 1"
    );
    assert!(is_sidebar_serve(&wrapper, WS, SESSION));
    assert!(is_sidebar_serve(&renderer, WS, SESSION));

    let app_server =
        format!("rimz codex app-server serve --workspace-id {WS} --session-name {SESSION}");
    let mux_server = format!("zellij --server /run/user/1000/zellij/contract_version_1/{SESSION}");
    assert!(
        !is_sidebar_serve(&app_server, WS, SESSION),
        "app-server is not a sidebar"
    );
    assert!(
        !is_sidebar_serve(&mux_server, WS, SESSION),
        "the mux server is never reaped"
    );

    let other_session = "rimz sidebar serve --workspace-id ws_other --session-name rimz-other";
    assert!(!is_sidebar_serve(other_session, WS, SESSION));
}

#[test]
fn sidebar_serve_args_match_recovery_process_detection() {
    let root = PathBuf::from("/tmp/rimz-recovery-serve");
    let opts = crate::mux::SidebarPaneOptions {
        runtime: crate::disk::paths::RuntimePaths::under(
            WorkspaceId::from_project_root(&root),
            tempfile::tempdir().expect("runtime root").path(),
        )
        .expect("runtime paths"),
        session_name: SESSION.to_owned(),
        workspace_id: WorkspaceId::from_project_root(&root),
        project_root: root.clone(),
        extra_env: Default::default(),
        cwd: root,
        target: crate::mux::SidebarTarget {
            share: crate::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(72).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: PathBuf::from("/usr/bin/rimz"),
        pristine_birth: false,
        config: crate::config::MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms: Some(75),
    };

    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let mut cmdline = vec![opts.rimz_bin.to_string_lossy().into_owned()];
        cmdline.extend(crate::mux::sidebar_serve_args(mux, &opts));
        assert!(
            is_sidebar_serve(
                &cmdline.join(" "),
                opts.workspace_id.as_str(),
                &opts.session_name,
            ),
            "{mux} serve argv should be detected as sidebar chrome",
        );
    }
}
