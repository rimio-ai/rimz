use super::*;

#[test]
fn socket_inode_parser_accepts_only_numeric_socket_targets() {
    assert_eq!(socket_inode("socket:[12345]"), Some(12345));
    assert!(socket_inode("pipe:[12345]").is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn production_memo_shares_primitive_and_composite_reads() {
    use crate::testkit::host_pass::{Counter::*, thread_counters};

    let counts = thread_counters();
    counts.reset();
    with_read_memo(|| {
        let pid = std::process::id();
        for _ in 0..2 {
            assert!(stat_metrics(pid).is_some());
            assert!(process_start(pid).is_some());
            assert!(process_start_token(pid).is_some());
            assert!(cmdline(pid).is_some());
            assert!(argv(pid).is_some());
            assert!(comm(pid).is_some());
            assert!(cwd(pid).is_some());
            assert!(io_bytes(pid).is_some());
            assert!(write_bytes(pid).is_some());
            assert!(real_uid(pid).is_some());
            assert!(comm_and_ppid(pid).is_some());
            hosted_agent_process_for_root(pid);
            in_pane_agent_start_for_root("codex", pid);
            hosted_agent_absent_under_root("codex", pid);
            elevated_in_pane_agent(pid);
            stdio_terminal(pid);
        }
    });
    for kind in [
        ProcStat,
        ProcBootStat,
        ProcCmdline,
        ProcComm,
        ProcCwd,
        ProcIo,
        ProcStatus,
        ProcStdio,
    ] {
        assert_eq!(counts.get(kind), 1, "one open per production: {kind:?}");
    }
    assert_eq!(counts.get(ProcTaskDir), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn stdio_terminal_reads_a_live_childs_descriptors() {
    use std::process::{Command, Stdio};

    let pty = nix::pty::openpty(None, None).unwrap();
    let _master = pty.master;
    let tty = std::fs::File::from(pty.slave);
    let on_tty = || Stdio::from(tty.try_clone().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let to_file = || Stdio::from(std::fs::File::create(dir.path().join("out")).unwrap());
    let cases = [
        (on_tty(), on_tty(), StdioTerminal::Terminal),
        (on_tty(), to_file(), StdioTerminal::Terminal),
        (Stdio::piped(), to_file(), StdioTerminal::NotTerminal),
        (on_tty(), Stdio::piped(), StdioTerminal::NotTerminal),
        (Stdio::null(), on_tty(), StdioTerminal::NotTerminal),
        (Stdio::null(), Stdio::null(), StdioTerminal::NotTerminal),
        (Stdio::piped(), Stdio::piped(), StdioTerminal::NotTerminal),
    ];
    for (index, (stdin, stdout, expected)) in cases.into_iter().enumerate() {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(stdin)
            .stdout(stdout)
            .spawn()
            .unwrap();
        let actual = stdio_terminal(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(actual, expected, "case {index}");
    }
    assert_eq!(stdio_terminal(u32::MAX), StdioTerminal::Unreadable);
}

#[cfg(target_os = "linux")]
#[test]
fn production_memo_retains_failed_reads_only_within_its_scope() {
    use crate::testkit::host_pass::{Counter::*, thread_counters};

    let counts = thread_counters();
    counts.reset();
    for pass in 1..=2 {
        with_read_memo(|| {
            for _ in 0..2 {
                assert!(stat_metrics(u32::MAX).is_none());
                assert!(process_start(u32::MAX).is_none());
                assert!(cmdline(u32::MAX).is_none());
                assert!(comm(u32::MAX).is_none());
                assert!(cwd(u32::MAX).is_none());
                assert!(children(u32::MAX).is_empty());
            }
        });
        for kind in [ProcStat, ProcCmdline, ProcComm, ProcCwd, ProcTaskDir] {
            assert_eq!(counts.get(kind), pass, "fresh scope: {kind:?}");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn host_proc_counters_measure_open_attempts_including_composite_readers() {
    use crate::testkit::host_pass::{Counter::*, thread_counters};
    let counts = thread_counters();
    let kinds = [
        ProcStat,
        ProcCmdline,
        ProcComm,
        ProcChildren,
        ProcTaskDir,
        ProcCwd,
        ProcIo,
        ProcStatus,
        ProcBootStat,
    ];
    type ProcProbe = fn(u32) -> bool;
    let probes: [(ProcProbe, [u64; 9]); 12] = [
        (|pid| comm(pid).is_some(), [0, 0, 1, 0, 0, 0, 0, 0, 0]),
        (|pid| cmdline(pid).is_some(), [0, 1, 0, 0, 0, 0, 0, 0, 0]),
        (|pid| argv(pid).is_some(), [0, 1, 0, 0, 0, 0, 0, 0, 0]),
        (|pid| cwd(pid).is_some(), [0, 0, 0, 0, 0, 1, 0, 0, 0]),
        (|pid| io_bytes(pid).is_some(), [0, 0, 0, 0, 0, 0, 1, 0, 0]),
        (
            |pid| write_bytes(pid).is_some(),
            [0, 0, 0, 0, 0, 0, 1, 0, 0],
        ),
        (
            |pid| comm_and_ppid(pid).is_some(),
            [0, 0, 0, 0, 0, 0, 0, 1, 0],
        ),
        (|pid| real_uid(pid).is_some(), [0, 0, 0, 0, 0, 0, 0, 1, 0]),
        (
            |pid| stat_metrics(pid).is_some(),
            [1, 0, 0, 0, 0, 0, 0, 0, 0],
        ),
        (
            |pid| process_start_token(pid).is_some(),
            [1, 0, 0, 0, 0, 0, 0, 0, 0],
        ),
        (
            |pid| process_start(pid).is_some(),
            [1, 0, 0, 0, 0, 0, 0, 0, 1],
        ),
        (|pid| read_proc(pid).is_some(), [0, 1, 0, 0, 0, 0, 0, 1, 0]),
    ];
    for (probe, expected) in probes {
        counts.reset();
        assert!(probe(std::process::id()));
        assert_eq!(kinds.map(|kind| counts.get(kind)), expected);
    }
    counts.reset();
    children(std::process::id());
    assert!(counts.get(ProcChildren) > 0);
    assert_eq!(counts.get(ProcTaskDir), 1);
    assert_eq!(counts.get(ProcStat), 1);
    counts.reset();
    process_start(u32::MAX);
    assert_eq!(
        kinds.map(|kind| counts.get(kind)),
        [1, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    counts.reset();
    parse_children("1 2");
    assert_eq!(kinds.map(|kind| counts.get(kind)), [0; 9]);
}

#[test]
fn path_copies_collapse_same_files_exclude_the_hit_and_keep_path_order() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let dirs =
        ["first", "linked", "hardlinked", "second", "third"].map(|name| root.path().join(name));
    for dir in [&dirs[0], &dirs[3], &dirs[4]] {
        std::fs::create_dir(dir).unwrap();
        let shell = dir.join("bash");
        std::fs::write(&shell, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    symlink(&dirs[0], &dirs[1]).unwrap();
    std::fs::create_dir(&dirs[2]).unwrap();
    std::fs::hard_link(dirs[0].join("bash"), dirs[2].join("bash")).unwrap();
    let path = std::env::join_paths(&dirs).unwrap();
    let copies = [None, Some(dirs[0].join("bash")), Some(dirs[2].join("bash"))].map(|exclude| {
        path_copies_with(
            std::ffi::OsStr::new("bash"),
            Some(&path),
            Some(root.path()),
            exclude.as_deref(),
        )
    });
    let expected = |indices: &[usize]| {
        indices
            .iter()
            .map(|index| {
                let path = dirs[*index].join("bash");
                (path.clone(), path.canonicalize().unwrap())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        copies,
        [expected(&[0, 3, 4]), expected(&[3, 4]), expected(&[3, 4])]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn input_tty_path_decodes_pts_and_rejects_non_pts() {
    let stat = |major, minor| {
        let device = u32::try_from(nix::sys::stat::makedev(major, minor)).unwrap();
        format!(
            "123 (provider (worker)) S 1 2 3 {} -1 0",
            i32::from_ne_bytes(device.to_ne_bytes())
        )
    };
    for (major, minor, index) in [
        (136, 42, 42),
        (137, 7, 263),
        (143, 255, 2047),
        (136, 600_000, 600_000),
    ] {
        assert_eq!(
            parse_input_tty_path(&stat(major, minor)),
            Some(PathBuf::from(format!("/dev/pts/{index}")))
        );
    }
    for line in [
        stat(0, 0),
        stat(4, 1),
        stat(128, 1),
        stat(144, 0),
        "bad stat".into(),
        "1 (sh) S 1 2 3 nope".into(),
    ] {
        assert_eq!(parse_input_tty_path(&line), None);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn tree_peak_reads_high_water_and_rejects_missing_key() {
    assert_eq!(
        super::parse_tree_memory("VmHWM:\t    1800 kB\nVmSwap: 400 kB\n"),
        Some(super::TreeMemory {
            rss_kb: 0,
            peak_rss_kb: 1800,
            swap_kb: 400
        })
    );
    assert_eq!(
        super::parse_tree_memory("VmHWM: 100 kB\n"),
        Some(super::TreeMemory {
            rss_kb: 0,
            peak_rss_kb: 100,
            swap_kb: 0
        })
    );
    assert_eq!(
        super::parse_tree_memory("VmRSS: 100 kB\nVmSwap: 20 kB\n"),
        None
    );
}

#[cfg(target_os = "linux")]
#[test]
fn tree_peak_sums_descendants_and_skips_unreadable_children() {
    let children = |pid| match pid {
        1 => vec![2, 3],
        2 => vec![1, 4],
        _ => vec![],
    };
    let memory = |pid| {
        let status = match pid {
            1 => "VmHWM: 100 kB\nVmSwap: 20 kB\n",
            4 => "VmHWM: 300 kB\nVmSwap: 40 kB\n",
            _ => "VmSwap: 1000 kB\n",
        };
        super::parse_tree_memory(status)
    };
    assert_eq!(
        super::tree_memory_kb_with(1, &memory, &children),
        Some(super::TreeMemory {
            rss_kb: 0,
            peak_rss_kb: 400,
            swap_kb: 60
        })
    );
    assert_eq!(super::tree_memory_kb_with(2, &memory, &children), None);
}

#[cfg(target_os = "linux")]
#[test]
fn tree_memory_reads_and_sums_rss_with_peak_and_swap() {
    let children = |pid| match pid {
        1 => vec![2],
        _ => vec![],
    };
    let memory = |pid| {
        let status = match pid {
            1 => "VmHWM: 1800 kB\nVmRSS: 1200 kB\nVmSwap: 400 kB\n",
            _ => "VmHWM: 500 kB\nVmRSS: 300 kB\nVmSwap: 100 kB\n",
        };
        super::parse_tree_memory(status)
    };
    assert_eq!(
        super::tree_memory_kb_with(1, &memory, &children),
        Some(super::TreeMemory {
            rss_kb: 1500,
            peak_rss_kb: 2300,
            swap_kb: 500,
        })
    );
}

#[test]
fn resolve_existing_or_replacement_strips_deleted_suffix_when_replacement_exists() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("rimz");
    std::fs::write(&real, b"x").unwrap();
    let deleted = PathBuf::from(format!("{} (deleted)", real.display()));

    assert_eq!(
        resolve_existing_or_replacement(&deleted),
        Some(real.clone())
    );
    assert_eq!(resolve_existing_or_replacement(&real), Some(real));
}

#[test]
fn resolve_existing_or_replacement_returns_none_when_no_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("rimz");
    let deleted = PathBuf::from(format!("{} (deleted)", missing.display()));

    assert_eq!(resolve_existing_or_replacement(&deleted), None);
    assert_eq!(resolve_existing_or_replacement(&missing), None);
}

#[test]
fn launchable_shell_rejects_missing_and_disabled_shells() {
    assert!(!launchable_shell(Path::new("/definitely/not/a/shell")));
    assert!(!launchable_shell(Path::new("/usr/sbin/nologin")));
    assert!(!launchable_shell(Path::new("/bin/false")));
}

#[test]
fn user_shell_prefers_stamped_user_shell_over_agent_shell() {
    let dir = tempfile::tempdir().unwrap();
    let user = dir.path().join("zsh");
    let agent = dir.path().join("bash");
    std::fs::write(&user, b"").unwrap();
    std::fs::write(&agent, b"").unwrap();

    assert_eq!(
        user_shell_from(Some(user.clone()), Some(agent.clone())),
        Some(user)
    );
    assert_eq!(
        user_shell_from(None, Some(agent.clone())),
        Some(agent.clone())
    );
    assert_eq!(
        user_shell_from(Some(dir.path().join("missing")), Some(agent)),
        None
    );
}

#[test]
fn shell_pane_name_uses_configured_shell_basename() {
    let shell = user_shell_program();
    let expected = Path::new(&shell)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("shell basename");
    assert_eq!(shell_pane_name(), expected);
}

#[cfg(target_os = "linux")]
mod procfs {
    use super::super::*;

    #[test]
    fn output_tail_caps_bytes_and_preserves_lossy_boundary_behavior() {
        assert_eq!(tail_output(b"abcdef", 4), "cdef");
        assert_eq!(tail_output("éabc".as_bytes(), 4), "�abc");
        assert_eq!(tail_output(b"abc", 0), "");
        assert_eq!(tail_output(b"abc", 8), "abc");
    }

    #[test]
    fn parse_comm_trims_trailing_newline() {
        assert_eq!(parse_comm("zsh\n").as_deref(), Some("zsh"));
        assert_eq!(parse_comm("bash").as_deref(), Some("bash"));
    }

    #[test]
    fn parse_comm_rejects_blank() {
        assert_eq!(parse_comm("\n"), None);
        assert_eq!(parse_comm("   "), None);
    }

    #[test]
    fn parse_environ_reads_a_present_key() {
        let blob = b"PATH=/usr/bin\0ZELLIJ_PANE_ID=3\0TERM=xterm\0";
        assert_eq!(parse_environ(blob, "ZELLIJ_PANE_ID").as_deref(), Some("3"));
        assert_eq!(parse_environ(blob, "PATH").as_deref(), Some("/usr/bin"));
    }

    #[test]
    fn parse_environ_missing_key_is_none() {
        let blob = b"PATH=/usr/bin\0TERM=xterm\0";
        assert_eq!(parse_environ(blob, "ZELLIJ_PANE_ID"), None);
        assert_eq!(parse_environ(b"ZELLIJ_PANE_ID\0", "ZELLIJ_PANE_ID"), None);
    }

    #[test]
    fn parse_environ_pairs_preserves_empty_and_equals_values() {
        assert_eq!(
            parse_environ_pairs(b"EMPTY=\0TOKEN=left=right\0BARE\0"),
            vec![
                ("EMPTY".to_owned(), String::new()),
                ("TOKEN".to_owned(), "left=right".to_owned()),
            ]
        );
    }

    #[test]
    fn rimz_exe_resolution_keeps_existing_path() {
        let path = Path::new("/opt/rimz/bin/rimz");
        let resolved = resolve_existing_or_replacement_with(path, |candidate| candidate == path);

        assert_eq!(resolved.as_deref(), Some(path));
    }

    #[test]
    fn rimz_exe_resolution_strips_deleted_suffix_when_replacement_exists() {
        let real = Path::new("/opt/rimz/bin/rimz");
        let deleted = PathBuf::from(format!("{} (deleted)", real.display()));
        let resolved =
            resolve_existing_or_replacement_with(&deleted, |candidate| candidate == real);

        assert_eq!(resolved.as_deref(), Some(real));
    }

    #[test]
    fn rimz_exe_resolution_returns_none_when_deleted_and_replacement_missing() {
        let deleted = Path::new("/opt/rimz/bin/rimz (deleted)");

        assert!(resolve_existing_or_replacement_with(deleted, |_| false).is_none());
    }

    #[test]
    fn parse_status_identity_reads_ppid_and_real_uid() {
        let status = "\
Name:\tclaude
State:\tS (sleeping)
PPid:\t42
Uid:\t0\t0\t0\t0
";
        assert_eq!(parse_status_identity(status), Some((42, 0)));
    }

    #[test]
    fn parse_argv_preserves_argument_boundaries() {
        use std::ffi::OsStr;

        let parse = |raw: &[u8]| {
            parse_argv(raw).map(|args| {
                args.into_iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
        };
        let args = parse_argv(b"droid\0exec\0--input-format\0stream-jsonrpc\0").unwrap();
        assert_eq!(
            args.iter()
                .map(std::ffi::OsString::as_os_str)
                .collect::<Vec<_>>(),
            [
                OsStr::new("droid"),
                OsStr::new("exec"),
                OsStr::new("--input-format"),
                OsStr::new("stream-jsonrpc"),
            ]
        );
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"a"), Some(vec!["a".to_owned()]));
        assert_eq!(parse(b"\0"), Some(vec![String::new()]));
        assert_eq!(
            parse(b"a\0\0b\0"),
            Some(vec!["a".to_owned(), String::new(), "b".to_owned()])
        );
        assert_eq!(parse(b"a\0\0"), Some(vec!["a".to_owned(), String::new()]));
    }

    #[test]
    fn parse_status_name_ppid_reads_name_and_parent() {
        let status = "\
Name:\tcodex
State:\tS (sleeping)
PPid:\t42
Uid:\t1000\t1000\t1000\t1000
";
        assert_eq!(
            parse_status_name_ppid(status),
            Some(("codex".to_owned(), 42))
        );
    }

    #[test]
    fn parse_status_identity_rejects_missing_fields() {
        assert_eq!(parse_status_identity("PPid:\t42\n"), None);
        assert_eq!(
            parse_status_identity("Uid:\t1000\t1000\t1000\t1000\n"),
            None
        );
    }

    #[test]
    fn parse_starttime_ticks_reads_field_22() {
        let stat = "1234 (codex) S 1 1234 1234 0 -1 0 0 0 0 0 1 2 3 4 20 0 5 0 646245020 …";
        assert_eq!(parse_starttime_ticks(stat), Some(646_245_020));
    }

    #[test]
    fn parse_starttime_ticks_handles_comm_with_spaces_and_parens() {
        let stat = "1234 (codex (1) :)) S 1 1234 1234 0 -1 0 0 0 0 0 1 2 3 4 20 0 5 0 777 0";
        assert_eq!(parse_starttime_ticks(stat), Some(777));
    }

    #[test]
    fn parse_starttime_ticks_rejects_malformed() {
        assert_eq!(parse_starttime_ticks("no parens here"), None);
        assert_eq!(parse_starttime_ticks("1 (sh) S 1 2 3"), None);
    }

    #[test]
    fn parse_stat_metrics_reads_cpu_rss_and_start_from_one_line() {
        let stat =
            "1234 (codex) S 1 1234 1234 0 -1 0 0 0 0 0 42 17 0 0 20 0 1 0 646245020 9000000 2048 …";
        assert_eq!(
            parse_stat_metrics(stat, 4),
            Some(StatMetrics {
                state: 'S',
                num_threads: 1,
                cpu_ticks: 59,
                child_cpu_ticks: 0,
                rss_kb: 8192,
                start_ticks: 646_245_020,
            })
        );
    }

    #[test]
    fn parse_stat_metrics_reads_single_and_multithreaded_counts() {
        for num_threads in [1, 64] {
            let stat =
                format!("1 (agent) S 1 1 1 0 -1 0 0 0 0 0 10 5 0 0 20 0 {num_threads} 0 100 500 3");
            assert_eq!(
                parse_stat_metrics(&stat, 4).unwrap().num_threads,
                num_threads
            );
        }
    }

    #[test]
    fn parse_stat_metrics_handles_comm_with_spaces_and_parens() {
        let stat = "1 (rust (1) :)) S 1 1 1 0 -1 0 0 0 0 0 10 5 0 0 20 0 1 0 100 500 3 0";
        let metrics = parse_stat_metrics(stat, 4).expect("stat metrics");
        assert_eq!(
            metrics,
            StatMetrics {
                state: 'S',
                num_threads: 1,
                cpu_ticks: 15,
                child_cpu_ticks: 0,
                rss_kb: 12,
                start_ticks: 100,
            }
        );
        assert_eq!(
            stat_metrics_liveness(metrics, Some("100"), Some("4026531836")),
            ProcessLiveness::Live
        );
        assert_eq!(
            stat_metrics_liveness(metrics, Some("ns:4026531836:100"), Some("4026531836")),
            ProcessLiveness::Live
        );
        assert_eq!(
            process_liveness_in(
                Some("4026531836"),
                false,
                1,
                Some("ns:4026532983:100"),
                || Some(metrics),
                |_, _, _| false,
            ),
            ProcessLiveness::ForeignNamespace
        );
        assert_eq!(
            stat_metrics_liveness(metrics, Some("101"), Some("4026531836")),
            ProcessLiveness::Dead
        );
    }

    #[test]
    fn process_start_liveness_rejects_zombie_and_dead_states() {
        let stat = |state| {
            format!("1 (rust (1) :)) {state} 1 1 1 0 -1 0 0 0 0 0 10 5 0 0 20 0 1 0 100 500 3 0")
        };

        let running = parse_stat_metrics(&stat('S'), 4).expect("running stat");
        let zombie = parse_stat_metrics(&stat('Z'), 4).expect("zombie stat");
        let dead = parse_stat_metrics(&stat('X'), 4).expect("dead stat");
        assert_eq!(
            stat_metrics_liveness(running, None, Some("4026531836")),
            ProcessLiveness::Live
        );
        let frozen = parse_stat_metrics(&stat('D'), 4).expect("frozen stat");
        assert_eq!(
            stat_metrics_liveness(frozen, Some("100"), Some("4026531836")),
            ProcessLiveness::Live
        );
        assert_eq!(
            stat_metrics_liveness(zombie, Some("100"), Some("4026531836")),
            ProcessLiveness::Dead
        );
        assert_eq!(
            stat_metrics_liveness(dead, Some("100"), Some("4026531836")),
            ProcessLiveness::Dead
        );
        assert_eq!(
            process_liveness_in(
                Some("4026531836"),
                false,
                1,
                Some("ns:4026532983:100"),
                || Some(zombie),
                |_, _, _| false,
            ),
            ProcessLiveness::ForeignNamespace
        );
    }

    #[test]
    fn parse_stat_metrics_reads_waited_child_cpu() {
        let stat = "1234 (cargo) S 1 1234 1234 0 -1 0 0 0 0 0 42 17 300 25 20 0 1 0 646245020 9000000 2048 …";

        assert_eq!(
            parse_stat_metrics(stat, 4).map(|metrics| metrics.child_cpu_ticks),
            Some(325)
        );
    }

    #[test]
    fn parse_stat_metrics_rejects_truncated_lines() {
        let stat = "1 (sh) S 1 1 1 0 -1 0 0 0 0 0 10 5 0 0 20 0 1 0 100";
        assert_eq!(parse_stat_metrics(stat, 4), None);
        assert_eq!(parse_stat_metrics("no parens here", 4), None);
    }

    #[test]
    fn parse_children_reads_the_space_separated_pid_list() {
        assert_eq!(parse_children("123 456 789 "), vec![123, 456, 789]);
        assert_eq!(parse_children(""), Vec::<u32>::new());
        assert_eq!(parse_children("12 x 34"), vec![12, 34]);
    }

    #[test]
    fn parse_io_bytes_sums_rchar_and_wchar() {
        let io = "rchar: 1000\nwchar: 500\nsyscr: 12\nsyscw: 8\nread_bytes: 0\nwrite_bytes: 512\n";
        assert_eq!(parse_io_bytes(io), Some(1500));
    }

    #[test]
    fn parse_write_bytes_reads_wchar_only() {
        let io =
            "rchar: 1000\nwchar: 500\nsyscr: 12\nsyscw: 9000\nread_bytes: 0\nwrite_bytes: 8192\n";
        assert_eq!(parse_write_bytes(io), Some(500));
    }

    #[test]
    fn parse_io_bytes_rejects_incomplete() {
        let io = "rchar: 1000\n";
        assert_eq!(parse_io_bytes(io), None);
    }

    #[test]
    fn tree_totals_walks_descendants_and_dedupes_cycles() {
        let stat = |pid| {
            Some(StatMetrics {
                state: 'S',
                num_threads: 1,
                cpu_ticks: u64::from(pid),
                child_cpu_ticks: 10,
                rss_kb: u64::from(pid * 100),
                start_ticks: 1,
            })
        };
        let children = |pid| match pid {
            1 => vec![2, 3],
            2 => vec![3],
            _ => Vec::new(),
        };
        let io = |pid| Some(u64::from(pid * 1_000));

        assert_eq!(
            tree_totals_with(1, &stat, &children, &io),
            Some(TreeTotals {
                cpu_ticks: 36,
                rss_kb: 600,
                io_bytes: Some(6_000),
                process_count: 3,
            })
        );
    }

    #[test]
    fn tree_totals_returns_none_when_root_is_missing() {
        let stat = |_pid| None;
        let children = |_pid| Vec::new();
        let io = |_pid| Some(0);

        assert_eq!(tree_totals_with(1, &stat, &children, &io), None);
    }

    #[test]
    fn tree_totals_missing_child_io_makes_tree_io_unknown() {
        let stat = |pid| {
            Some(StatMetrics {
                state: 'S',
                num_threads: 1,
                cpu_ticks: u64::from(pid),
                child_cpu_ticks: 0,
                rss_kb: 1,
                start_ticks: 1,
            })
        };
        let children = |pid| if pid == 1 { vec![2] } else { Vec::new() };
        let io = |pid| (pid == 1).then_some(10);

        assert_eq!(
            tree_totals_with(1, &stat, &children, &io).map(|totals| totals.io_bytes),
            Some(None)
        );
    }

    #[test]
    fn root_path_identity_reads_a_path_through_the_process_root() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let metadata = std::fs::metadata(dir.path()).unwrap();
        let me = std::process::id();
        assert_eq!(
            root_path_identity(me, dir.path()),
            Some((metadata.dev(), metadata.ino()))
        );
        assert_eq!(root_path_identity(me, &dir.path().join("absent")), None);
        assert_eq!(root_path_identity(me, Path::new("relative")), None);
        assert_eq!(root_path_identity(u32::MAX, dir.path()), None);
    }

    #[test]
    fn parse_btime_reads_the_btime_line() {
        let stat = "cpu  1 2 3\nintr 99\nbtime 1773993132\nprocesses 42\n";
        assert_eq!(parse_btime(stat), Some(1_773_993_132));
        assert_eq!(parse_btime("cpu 1 2 3\nprocesses 42\n"), None);
    }
}

#[test]
fn whole_parent_chain_is_nearest_first_without_the_pid_or_init() {
    let parents = std::collections::HashMap::from([(40, 30), (30, 20), (20, 1)]);
    assert_eq!(
        whole_parent_chain(40, |pid| parents.get(&pid).copied()),
        [30, 20]
    );
    let namespaced = std::collections::HashMap::from([(40, 30), (30, 0)]);
    assert_eq!(
        whole_parent_chain(40, |pid| namespaced.get(&pid).copied()),
        [30]
    );
}

#[test]
fn a_walk_that_is_not_whole_records_no_chain() {
    let broken = std::collections::HashMap::from([(40, 30), (30, 20)]);
    assert!(
        whole_parent_chain(40, |pid| broken.get(&pid).copied()).is_empty(),
        "a failed read mid-walk"
    );
    assert!(whole_parent_chain(40, |_| None).is_empty(), "a gone pid");
    let looped = std::collections::HashMap::from([(40, 30), (30, 20), (20, 30)]);
    assert!(
        whole_parent_chain(40, |pid| looped.get(&pid).copied()).is_empty(),
        "a repeat"
    );
    assert!(
        whole_parent_chain(10_000, |pid| Some(pid - 1)).is_empty(),
        "the depth cap"
    );
}

#[test]
fn ancestor_pids_stops_on_cycles_and_self_pid() {
    let normal = std::collections::HashMap::from([(50, 20), (20, 1)]);
    assert_eq!(
        ancestor_pids_from(100, 50, |pid| normal.get(&pid).copied()),
        [50, 20]
    );

    let broken = std::collections::HashMap::from([(50, 20)]);
    assert_eq!(
        ancestor_pids_from(100, 50, |pid| broken.get(&pid).copied()),
        [50, 20]
    );
    assert_eq!(ancestor_pids_from(100, 1, |_| Some(50)), Vec::<u32>::new());
    assert_eq!(ancestor_pids_from(100, 0, |_| Some(50)), Vec::<u32>::new());

    let self_loop = std::collections::HashMap::from([(50, 50)]);
    assert_eq!(
        ancestor_pids_from(100, 50, |pid| self_loop.get(&pid).copied()),
        [50],
        "self-loop in parent map must not repeat pid"
    );

    let two_cycle = std::collections::HashMap::from([(50, 20), (20, 50)]);
    assert_eq!(
        ancestor_pids_from(100, 50, |pid| two_cycle.get(&pid).copied()),
        [50, 20],
        "two-node cycle must stop before repeating visited pid"
    );

    let back_to_self = std::collections::HashMap::from([(50, 100), (100, 50)]);
    assert_eq!(
        ancestor_pids_from(100, 50, |pid| back_to_self.get(&pid).copied()),
        [50],
        "cycle back to self_pid must not include self_pid"
    );
    assert_eq!(
        ancestor_pids_from(100, 100, |_| Some(50)),
        Vec::<u32>::new(),
        "initial_parent equal to self_pid must return empty"
    );

    let deep = ancestor_pids_from(10_000, 9_999, |pid| Some(pid - 1));
    assert_eq!(deep.len(), 32);
}

#[cfg(target_os = "linux")]
#[test]
fn a_spawned_child_reads_a_chain_through_the_test_process() {
    let mut child = std::process::Command::new("sleep")
        .arg("613")
        .spawn()
        .unwrap();
    let chain = whole_ancestor_pids(child.id());
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(chain.first(), Some(&std::process::id()));
    assert!(!chain.contains(&1) && !chain.contains(&child.id()));
    assert!(
        whole_ancestor_pids(child.id()).is_empty(),
        "a reaped child has no parent to read"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn running_exe_paths_includes_current_executable() {
    let current = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    let exes = running_exe_paths().expect("running_exe_paths returned None on Linux/macOS");
    assert!(
        exes.iter().any(|path| path == &current),
        "running_exe_paths did not include current executable {} (count={})",
        current.display(),
        exes.len(),
    );
}

#[test]
fn sample_subtree_counts_live_descendants_tracks_stopped_and_picks_deepest() {
    let stats = std::collections::HashMap::from([
        (
            10,
            StatMetrics {
                state: 'S',
                num_threads: 1,
                cpu_ticks: 500,
                child_cpu_ticks: 100,
                rss_kb: 0,
                start_ticks: 1000,
            },
        ),
        (
            20,
            StatMetrics {
                state: 'T',
                num_threads: 1,
                cpu_ticks: 15,
                child_cpu_ticks: 5,
                rss_kb: 0,
                start_ticks: 1010,
            },
        ),
        (
            30,
            StatMetrics {
                state: 't',
                num_threads: 1,
                cpu_ticks: 30,
                child_cpu_ticks: 0,
                rss_kb: 0,
                start_ticks: 1020,
            },
        ),
        (
            31,
            StatMetrics {
                state: 'T',
                num_threads: 1,
                cpu_ticks: 40,
                child_cpu_ticks: 0,
                rss_kb: 0,
                start_ticks: 1025,
            },
        ),
        (
            40,
            StatMetrics {
                state: 'Z',
                num_threads: 1,
                cpu_ticks: 7,
                child_cpu_ticks: 0,
                rss_kb: 0,
                start_ticks: 1030,
            },
        ),
    ]);
    let edges = std::collections::HashMap::from([
        (10, vec![20]),
        (20, vec![30, 31, 40]),
        (30, vec![]),
        (31, vec![]),
        (40, vec![]),
    ]);
    let cmds = std::collections::HashMap::from([
        (20, "sh -c build".to_owned()),
        (30, "cargo test".to_owned()),
        (31, "cargo nextest run".to_owned()),
    ]);
    let sample = sample_subtree_with(
        10,
        &|pid| stats.get(&pid).copied(),
        &|pid| edges.get(&pid).cloned().unwrap_or_default(),
        &|pid| cmds.get(&pid).cloned(),
    )
    .expect("root exists");
    assert_eq!(sample.cpu_ticks, 100 + 20 + 30 + 40 + 7);
    assert_eq!(sample.live_count, 3);
    assert!(sample.all_stopped);
    assert_eq!(
        sample.deepest,
        Some(ProcessSnapshot {
            pid: 31,
            command: "cargo nextest run".to_owned(),
        })
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn sample_subtrees_reads_a_spawned_child_tree() {
    use std::os::unix::process::CommandExt as _;

    let mut child = std::process::Command::new("sh")
        .args(["-c", "sleep 30"])
        .process_group(0)
        .spawn()
        .unwrap();
    let child_pid = child.id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut found = None;
    while std::time::Instant::now() < deadline {
        if let Some(map) = sample_subtrees(&[std::process::id()])
            && let Some(sample) = map.get(&std::process::id())
            && sample
                .deepest
                .as_ref()
                .is_some_and(|deepest| deepest.command.contains("sleep"))
        {
            found = Some(sample.clone());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let _ = nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(i32::try_from(child_pid).unwrap()),
        nix::sys::signal::Signal::SIGKILL,
    );
    let _ = child.wait();
    let sample = found.expect("sample_subtrees did not observe spawned sleep child");
    assert!(sample.live_count >= 1, "{sample:?}");
    assert!(!sample.all_stopped, "{sample:?}");
}

#[test]
fn start_tokens_compatible_matches_bare_and_same_ns_and_rejects_foreign_ns() {
    let cases = [
        ("bare match", "100", "100", true),
        ("bare mismatch", "100", "101", false),
        ("bare vs tagged match", "100", "ns:4026531836:100", true),
        ("tagged vs bare match", "ns:4026531836:100", "100", true),
        ("bare vs tagged mismatch", "100", "ns:4026531836:101", false),
        (
            "same-ns tagged match",
            "ns:4026531836:100",
            "ns:4026531836:100",
            true,
        ),
        (
            "same-ns tagged mismatch",
            "ns:4026531836:100",
            "ns:4026531836:101",
            false,
        ),
        (
            "cross-ns same ticks",
            "ns:4026531836:100",
            "ns:4026532983:100",
            false,
        ),
        (
            "cross-ns diff ticks",
            "ns:4026531836:100",
            "ns:4026532983:101",
            false,
        ),
        ("macos match", "start:1700000000", "start:1700000000", true),
        (
            "macos mismatch",
            "start:1700000000",
            "start:1700000001",
            false,
        ),
        ("linux vs macos", "ns:4026531836:100", "start:100", false),
        ("malformed empty ns", "ns::100", "100", false),
        ("malformed non-digit ns", "ns:abc:100", "100", false),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, a, b, _)| (*label, start_tokens_compatible(a, b)))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, _, ok)| (*label, *ok))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn token_in_namespace_distinguishes_current_bare_and_foreign() {
    let cases = [
        ("same ns", "ns:4026531836:100", Some("4026531836"), true),
        ("foreign ns", "ns:4026532983:100", Some("4026531836"), false),
        ("bare on linux", "100", Some("4026531836"), true),
        ("macos token", "start:1700000000", None, true),
        ("linux tagged off linux", "ns:4026531836:100", None, false),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, token, cur, _)| (*label, token_in_namespace(token, *cur)))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, _, ok)| (*label, *ok))
        .collect();
    assert_eq!(actual, expected);
}

#[cfg(target_os = "linux")]
#[test]
fn process_start_token_tags_linux_pid_namespace_and_liveness_detects_foreign_ns() {
    let ns = pid_namespace_id().expect("Linux PID namespace inode");
    assert!(
        !ns.is_empty() && ns.bytes().all(|b| b.is_ascii_digit()),
        "{ns}"
    );

    let pid = std::process::id();
    let token = process_start_token(pid).expect("own start token");
    let prefix = format!("ns:{ns}:");
    let bare_ticks = token
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("expected `{prefix}<ticks>`, got `{token}`"));
    let ticks: u64 = bare_ticks
        .parse()
        .unwrap_or_else(|err| panic!("expected numeric ticks in `{token}`: {err}"));
    assert!(token_in_current_namespace(&token));

    let foreign_ns = ns.parse::<u64>().unwrap().wrapping_add(1);
    let foreign_token = format!("ns:{foreign_ns}:{ticks}");
    assert!(!token_in_current_namespace(&foreign_token));

    let wrong_same_ns = format!("ns:{ns}:{}", ticks.wrapping_add(1));
    assert_eq!(
        [
            process_liveness(pid, Some(&token)),
            process_liveness(pid, Some(bare_ticks)),
            process_liveness(pid, Some(&wrong_same_ns)),
            process_liveness(pid, Some(&foreign_token)),
            process_liveness(u32::MAX, Some(&foreign_token)),
            process_liveness(u32::MAX, None),
        ],
        [
            ProcessLiveness::Live,
            ProcessLiveness::Live,
            ProcessLiveness::Dead,
            ProcessLiveness::ForeignNamespace,
            ProcessLiveness::ForeignNamespace,
            ProcessLiveness::Dead,
        ]
    );
}

#[test]
fn kill_owned_group_refuses_foreign_token_without_env_fallback() {
    let mut fallback_called = false;
    let auth = kill_owned_group_allows(
        Some("4026531836"),
        Some("ns:4026532983:100"),
        || None,
        || {
            fallback_called = true;
            true
        },
    );
    assert_eq!(auth, GroupKillAuth::Denied);
    assert!(
        !fallback_called,
        "foreign-namespace token must never fall through to env-group fallback"
    );

    assert_eq!(
        kill_owned_group_allows(
            Some("4026531836"),
            Some("100"),
            || Some("ns:4026531836:100".to_owned()),
            || panic!("token present must not call env fallback"),
        ),
        GroupKillAuth::LeaderAndGroup,
    );
    assert_eq!(
        kill_owned_group_allows(
            Some("4026531836"),
            Some("ns:4026531836:100"),
            || None,
            || true,
        ),
        GroupKillAuth::GroupOnly,
    );
}

#[test]
fn kill_owned_group_skips_leader_fallback_after_env_only_auth() {
    let mut group_killed = None;
    let mut leader_killed = None;
    kill_owned_group_with(
        4242,
        GroupKillAuth::GroupOnly,
        |pid| {
            group_killed = Some(pid.as_raw());
            Err(nix::errno::Errno::ESRCH)
        },
        |pid| {
            leader_killed = Some(pid.as_raw());
            Ok(())
        },
    );
    assert_eq!(group_killed, Some(4242));
    assert_eq!(
        leader_killed, None,
        "env-only group auth must not fall back to kill(pid) after ESRCH"
    );

    let mut leader_killed = None;
    kill_owned_group_with(
        4242,
        GroupKillAuth::LeaderAndGroup,
        |_| Err(nix::errno::Errno::ESRCH),
        |pid| {
            leader_killed = Some(pid.as_raw());
            Ok(())
        },
    );
    assert_eq!(
        leader_killed,
        Some(4242),
        "verified leader start token must fall back to kill(pid) on ESRCH"
    );

    let mut leader_killed = None;
    kill_owned_group_with(
        4242,
        GroupKillAuth::LeaderAndGroup,
        |_| Ok(()),
        |pid| {
            leader_killed = Some(pid.as_raw());
            Ok(())
        },
    );
    assert_eq!(leader_killed, None);

    kill_owned_group_with(
        4242,
        GroupKillAuth::Denied,
        |_| panic!("denied auth must not signal group"),
        |_| panic!("denied auth must not signal leader"),
    );
}

#[cfg(target_os = "linux")]
#[test]
fn foreign_namespace_token_resolves_dead_under_host_authority_and_live_child_ns_stays_foreign() {
    let current_ns = pid_namespace_id().expect("Linux PID namespace inode");
    let pid = std::process::id();
    let own_token = process_start_token(pid).expect("own start token");
    let bare_ticks = own_token
        .strip_prefix(&format!("ns:{current_ns}:"))
        .expect("tagged Linux start token");
    let retired_ns = current_ns.parse::<u64>().unwrap().wrapping_add(77);
    let retired_token = format!("ns:{retired_ns}:{bare_ticks}");

    assert_eq!(
        with_host_pid_ns_authority(false, || process_liveness(pid, Some(&retired_token))),
        ProcessLiveness::ForeignNamespace,
    );
    assert_eq!(
        with_host_pid_ns_authority(true, || process_liveness(pid, Some(&retired_token))),
        ProcessLiveness::Dead,
    );

    let probe = std::process::Command::new("bwrap")
        .args([
            "--dev-bind",
            "/",
            "/",
            "--unshare-pid",
            "--proc",
            "/proc",
            "/bin/true",
        ])
        .status();
    if !matches!(probe, Ok(status) if status.success()) {
        return;
    }

    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let mut child = Command::new("bwrap")
        .args([
            "--dev-bind",
            "/",
            "/",
            "--die-with-parent",
            "--unshare-pid",
            "--proc",
            "/proc",
            "/bin/sh",
            "-c",
            "echo \"$$ $(readlink /proc/$$/ns/pid)\"; cat /proc/$$/stat; read _",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn bwrap child");
    let child_stdin = child.stdin.take().expect("bwrap stdin");
    let mut reader = BufReader::new(child.stdout.take().expect("bwrap stdout"));
    let mut header = String::new();
    let mut stat_line = String::new();
    reader.read_line(&mut header).expect("read child header");
    reader.read_line(&mut stat_line).expect("read child stat");
    let mut parts = header.split_whitespace();
    let inner_pid: u32 = parts
        .next()
        .expect("inner pid")
        .parse()
        .expect("numeric inner pid");
    let child_ns_link = parts.next().expect("child ns link");
    let child_ns = child_ns_link
        .trim()
        .strip_prefix("pid:[")
        .and_then(|s| s.strip_suffix(']'))
        .expect("parse child ns");
    assert_ne!(child_ns, current_ns, "bwrap must enter a new PID namespace");
    let ticks = parse_starttime_ticks(&stat_line).expect("parse child starttime ticks");
    let child_token = format!("ns:{child_ns}:{ticks}");

    let live_verdict =
        with_host_pid_ns_authority(true, || process_liveness(inner_pid, Some(&child_token)));
    drop(child_stdin);
    let _ = child.wait();

    assert_eq!(
        live_verdict,
        ProcessLiveness::ForeignNamespace,
        "live child-namespace process must read ForeignNamespace on host so host signalers never target inner_pid"
    );
    assert_eq!(
        with_host_pid_ns_authority(true, || process_liveness(inner_pid, Some(&child_token))),
        ProcessLiveness::Dead,
        "exited child-namespace process must read Dead on host immediately after exit"
    );
    assert_eq!(
        with_host_pid_ns_authority(false, || process_liveness(inner_pid, Some(&child_token))),
        ProcessLiveness::ForeignNamespace,
        "observer without host authority must still read ForeignNamespace"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn parse_nspid_innermost_and_process_liveness_in_skip_foreign_scan_in_steady_state() {
    assert_eq!(
        parse_nspid_innermost("Name:\tsleep\nNSpid:\t12345\t42\t1\nNSpgid:\t12345\t42\t1\n"),
        Some(1)
    );
    assert_eq!(parse_nspid_innermost("Name:\tsleep\nPid:\t12345\n"), None);

    let running = StatMetrics {
        state: 'S',
        num_threads: 1,
        cpu_ticks: 0,
        child_cpu_ticks: 0,
        rss_kb: 4,
        start_ticks: 100,
    };
    assert_eq!(
        process_liveness_in(
            Some("4026531836"),
            true,
            42,
            Some("ns:4026531836:100"),
            || Some(running),
            |_, _, _| panic!("same-ns token must never scan child namespaces"),
        ),
        ProcessLiveness::Live,
    );
    assert_eq!(
        process_liveness_in(
            Some("4026531836"),
            false,
            42,
            Some("ns:4026532983:100"),
            || panic!("foreign token must not read local /proc/<pid>/stat"),
            |_, _, _| panic!("private observer must not scan child namespaces"),
        ),
        ProcessLiveness::ForeignNamespace,
    );
    assert_eq!(
        process_liveness_in(
            Some("4026531836"),
            true,
            1,
            Some("ns:4026532983:100"),
            || panic!("foreign token must not read local /proc/<pid>/stat"),
            |ns, inner_pid, ticks| ns == "4026532983" && inner_pid == 1 && ticks == 100,
        ),
        ProcessLiveness::ForeignNamespace,
    );
    assert_eq!(
        process_liveness_in(
            Some("4026531836"),
            true,
            1,
            Some("ns:4026532983:100"),
            || panic!("foreign token must not read local /proc/<pid>/stat"),
            |_, _, _| false,
        ),
        ProcessLiveness::Dead,
    );
    assert_eq!(
        process_liveness_in(
            None,
            false,
            42,
            Some("ns:4026532983:100"),
            || panic!(
                "ns-tagged token with unknown current namespace must not read /proc/<pid>/stat"
            ),
            |_, _, _| panic!("unknown current namespace must not scan child namespaces"),
        ),
        ProcessLiveness::ForeignNamespace,
    );
    assert_eq!(
        process_liveness_in(
            None,
            true,
            42,
            Some("ns:4026532983:100"),
            || panic!(
                "ns-tagged token with unknown current namespace must not read /proc/<pid>/stat"
            ),
            |_, _, _| panic!("unknown current namespace must not scan child namespaces"),
        ),
        ProcessLiveness::ForeignNamespace,
    );
    assert_eq!(
        process_liveness_in(
            None,
            false,
            42,
            Some("100"),
            || Some(running),
            |_, _, _| panic!("bare token must not scan child namespaces"),
        ),
        ProcessLiveness::Live,
    );
}

#[test]
fn git_command_resolves_per_frame_path() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let dir_a = temp.path().join("bin-a");
    let dir_b = temp.path().join("bin-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let git_a = dir_a.join("git");
    let git_b = dir_b.join("git");
    for bin in [&git_a, &git_b] {
        std::fs::write(bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let first = crate::utils::env::with_frame(
        BTreeMap::from([("PATH".to_owned(), dir_a.display().to_string())]),
        temp.path().to_path_buf(),
        || {
            git_command_uncounted(temp.path())
                .get_program()
                .to_os_string()
        },
    );
    let second = crate::utils::env::with_frame(
        BTreeMap::from([("PATH".to_owned(), dir_b.display().to_string())]),
        temp.path().to_path_buf(),
        || {
            git_command_uncounted(temp.path())
                .get_program()
                .to_os_string()
        },
    );

    assert_eq!(PathBuf::from(first), git_a);
    assert_eq!(PathBuf::from(second), git_b);
}

#[cfg(target_os = "linux")]
#[test]
fn process_group_has_env_matches_live_group_member_only() {
    use std::os::unix::process::CommandExt as _;

    let key = "RIMZ_TEST_GROUP_MARKER";
    let value = format!("marker-{}", std::process::id());
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .env(key, &value)
        .process_group(0)
        .spawn()
        .expect("spawn sleeping process-group leader");
    let pid = child.id();

    let matched = process_group_has_env(pid, key, &value);
    let wrong_value = process_group_has_env(pid, key, "wrong-marker");
    let absent_group = process_group_has_env(i32::MAX as u32, key, &value);

    let _ = child.kill();
    let _ = child.wait();

    assert!(
        matched,
        "expected live group {pid} with {key}={value} to match"
    );
    assert!(
        !wrong_value,
        "expected live group {pid} not to match wrong value"
    );
    assert!(
        !absent_group,
        "expected absent group not to match {key}={value}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn exe_path_reports_deleted_flag_after_binary_unlink() {
    let dir = tempfile::tempdir().unwrap();
    let copy = std::fs::canonicalize(dir.path()).unwrap().join("sleep");
    let source = crate::utils::env::which("sleep").expect("locate sleep binary");
    std::fs::copy(&source, &copy).expect("copy sleep binary");

    let mut child = std::process::Command::new(&copy)
        .arg("30")
        .spawn()
        .expect("spawn copied sleep binary");
    let pid = child.id();

    let before = exe_path(pid);
    let remove_res = std::fs::remove_file(&copy);
    let after = exe_path(pid);

    let _ = child.kill();
    let _ = child.wait();

    remove_res.expect("unlink copied sleep binary");
    assert_eq!(before, Some((copy.clone(), false)));
    assert_eq!(after, Some((copy, true)));
}
