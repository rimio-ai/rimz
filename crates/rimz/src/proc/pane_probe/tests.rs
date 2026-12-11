use super::*;

use std::cell::RefCell;
use std::collections::BTreeMap;

#[test]
fn elevation_wrapper_gate_matches_supported_entrypoints() {
    for (command, expected) in [
        ("sudo su", true),
        ("/usr/bin/doas claude", true),
        ("su -", true),
        ("claude", false),
        ("zsh", false),
    ] {
        assert_eq!(command_starts_with_elevation_wrapper(command), expected);
    }
}

#[test]
fn elevated_agent_scan_requires_wrapper_and_foreign_uid() {
    const CLAUDE_NODE: &str = "node /opt/node_modules/@anthropic-ai/claude-code/cli.js";
    let cases = [
        (
            chain([
                (10, "zsh"),
                (20, "sudo su"),
                (21, "-bash"),
                (22, CLAUDE_NODE),
            ])
            .uids([21, 22], 0)
            .comm(22, "node"),
            Some(("claude", 0)),
        ),
        (
            chain([(10, "zsh"), (20, "sudo su"), (21, "-bash"), (22, "")])
                .uids([21, 22], 0)
                .comm(22, "claude"),
            Some(("claude", 0)),
        ),
        (
            chain([(10, "zsh"), (20, "sudo -u root claude")]).uids([20], 0),
            Some(("claude", 0)),
        ),
        (chain([(10, "zsh"), (20, "sudo su"), (21, "claude")]), None),
        (chain([(10, "zsh"), (20, "claude")]).uids([20], 0), None),
    ];

    for (fixture, expected) in cases {
        let actual = fixture.elevated_agent(10, 1_000);
        assert_eq!(
            actual
                .as_ref()
                .map(|agent| (agent.kind.as_str(), agent.uid)),
            expected
        );
    }
}

#[test]
fn requested_agent_process_finds_exact_supported_cli() {
    let start = timestamp("2026-06-30T11:18:03Z");
    let cwd = PathBuf::from("/home/marvin/.local/share/chezmoi");
    let cases = [
        (
            "codex",
            chain([
                (10, "zsh"),
                (20, "chezmoi cd"),
                (30, "/bin/zsh"),
                (40, "codex"),
            ])
            .live(40, start, Some(&cwd)),
            Some((40, start, Some(cwd.clone()))),
        ),
        (
            "qwen",
            chain([(10, "qwen")]).live(10, start, None),
            Some((10, start, None)),
        ),
        (
            "codex",
            chain([(10, "zsh"), (20, "codex"), (30, "make")]).branch(10, [20, 30]),
            None,
        ),
    ];

    for (kind, fixture, expected) in cases {
        let actual = fixture
            .in_pane_agent(kind, 10)
            .map(|process| (process.pid, process.started_at, process.cwd));
        assert_eq!(actual, expected);
    }
}

#[test]
fn hosted_agent_process_finds_outermost_qwen_cli() {
    let start = timestamp("2026-07-01T10:00:00Z");
    let cwd = PathBuf::from("/repo/qwen");
    let qwen = "node --expose-gc /home/u/.local/lib/qwen-code/lib/cli.js";
    let fixture = chain([(10, "zsh"), (20, qwen), (30, qwen)])
        .live(20, start, Some(&cwd))
        .live(30, start, None);

    let found = fixture.hosted_agent(10).expect("outer Qwen CLI");
    assert_eq!(found.kind.as_str(), "qwen");
    assert_eq!(
        (found.pid, found.started_at, found.cwd),
        (20, start, Some(cwd))
    );
}

#[test]
fn hosted_agent_pid_is_the_cli_the_chain_reaches() {
    let start = timestamp("2026-07-01T10:00:00Z");
    let cases = [
        (
            chain([
                (10, "zsh"),
                (20, "bwrap --unshare-pid"),
                (30, "/bin/sh"),
                (40, "codex"),
            ])
            .live(40, start, None),
            40,
        ),
        (chain([(10, "codex")]).live(10, start, None), 10),
    ];

    for (fixture, expected) in cases {
        let found = fixture.hosted_agent(10).expect("hosted CLI");
        assert_eq!(found.pid, expected);
    }
}

#[test]
fn agent_wrapper_root_is_the_hosted_cli_whatever_its_children() {
    let start = timestamp("2026-07-01T10:00:00Z");
    let duty = "/home/me/.cargo/bin/rimz agents supervise-duty --request /tmp/req";
    let launches = [
        (
            "codex",
            "codex",
            concat!(
                "/home/me/.cargo/bin/rimz agents exec codex --worktree-path /repo/wt ",
                "--request-file /runtime/exec.json"
            ),
            concat!(
                "/home/me/.cargo/bin/rimz agents exec codex --worktree-path /repo/wt ",
                "--request-file /runtime/exec.json --supervise /tmp/rimz/unit/supervise.json"
            ),
        ),
        // The kind token is not among antigravity's program names (`agy`).
        (
            "antigravity",
            "agy --model gemini-4",
            concat!(
                "/home/me/.cargo/bin/rimz agents exec antigravity --worktree-path /repo/wt ",
                "--request-file /runtime/exec.json"
            ),
            concat!(
                "/home/me/.cargo/bin/rimz agents exec antigravity --worktree-path /repo/wt ",
                "--request-file /runtime/exec.json --supervise /tmp/rimz/unit/supervise.json"
            ),
        ),
    ];

    for (kind, cli, launch, parked) in launches {
        let cases = [
            // No provider below the wrapper: only the wrapper itself can say not absent.
            chain([(10, launch), (30, duty)]),
            chain([(10, launch), (20, cli), (30, duty)]).branch(10, [20, 30]),
            chain([(10, parked), (20, cli), (30, duty)]).branch(10, [20, 30]),
            chain([
                (10, launch),
                (20, "bwrap --unshare-pid -- codex"),
                (30, "/home/me/.cargo/bin/rimz hooks drain"),
                (40, "zombie"),
            ])
            .branch(10, [20, 30, 40])
            .unreadable(40),
        ];

        for fixture in cases {
            let fixture = fixture.live(10, start, None);
            assert!(!fixture.hosted_absent(kind, 10), "{kind}");
            let hosted = fixture.hosted_agent(10).expect("wrapper reads as its kind");
            assert_eq!(
                (hosted.kind.as_str(), hosted.pid, hosted.started_at),
                (kind, 10, start)
            );
            let in_pane = fixture
                .in_pane_agent(kind, 10)
                .expect("wrapper is its kind");
            assert_eq!((in_pane.pid, in_pane.started_at), (10, start));
        }
    }
}

/// The root `AGENTS.md` invariant: a provider's official launch is always
/// recognized. Each declared program name, run by hand with terminal stdio,
/// reads as its agent (an ambiguous name only once the caller owns the kind),
/// and so does RimZ's wrapper around it.
#[test]
fn every_official_launch_reads_as_its_agent() {
    let start = timestamp("2026-11-23T06:00:00Z");
    for definition in crate::agents::all_definitions() {
        let spec = definition.spec();
        for &program in spec.bin_names {
            let ambiguous = spec.ambiguous_bin_identity(program).is_some();
            let classified = if ambiguous {
                crate::agents::registry::command_may_be_agent_kind(program, spec.kind)
            } else {
                crate::agents::registry::command_agent_kind(program) == Some(spec.kind)
            };
            assert!(classified, "{program} launches {}", spec.kind);
            let fixture = chain([(10, "zsh"), (20, program)])
                .live(20, start, None)
                .stdio(20, StdioTerminal::Terminal);
            let in_pane = fixture.in_pane_agent(spec.kind, 10);
            assert_eq!(in_pane.map(|agent| agent.pid), Some(20), "{program}");
            if !ambiguous {
                let hosted = fixture.hosted_agent(10);
                assert_eq!(
                    hosted.map(|agent| (agent.kind.as_str().to_owned(), agent.pid)),
                    Some((spec.kind.to_owned(), 20)),
                    "{program}"
                );
            }
            let wrapper: &'static str = String::leak(format!(
                "/usr/bin/rimz agents exec {} --request-file /runtime/exec.json",
                spec.kind
            ));
            let fixture = chain([(10, wrapper), (20, program)]).live(10, start, None);
            let hosted = fixture.hosted_agent(10);
            assert_eq!(
                hosted.map(|agent| (agent.kind.as_str().to_owned(), agent.pid)),
                Some((spec.kind.to_owned(), 10)),
                "{wrapper}"
            );
        }
    }
}

#[test]
fn claude_2_1_341_versioned_child_resolves_when_parent_is_off_terminal() {
    const BWRAP: &str =
        "bwrap --unshare-pid -- claude --resume 98a5f2b1-0000-4000-8000-000000000001";
    const PARENT: &str = "claude --resume 98a5f2b1-0000-4000-8000-000000000001";
    const CHILD: &str = "/home/u/.local/share/claude/versions/2.1.341 --resume 98a5f2b1-0000-4000-8000-000000000001";
    const VERSION_PROBE: &str = "/home/u/.local/share/claude/versions/2.1.341 --version";
    const MCP: &str = "/home/u/.cargo/bin/rimz mcp serve --workspace /repo";

    let parent_start = timestamp("2026-12-10T10:00:00Z");
    let child_start = timestamp("2026-12-10T10:00:08Z");
    let cwd = PathBuf::from("/home/u/workspace/rimz");

    let cases = [
        (
            "bwrap root with off-terminal parent yields versioned child",
            BWRAP,
            StdioTerminal::NotTerminal,
            StdioTerminal::Terminal,
            (
                Some((30, child_start, Some(cwd.clone()))),
                Some(("claude".to_owned(), 30, child_start, Some(cwd.clone()))),
                false,
            ),
        ),
        (
            "shell root with off-terminal parent yields versioned child",
            "zsh",
            StdioTerminal::NotTerminal,
            StdioTerminal::Terminal,
            (
                Some((30, child_start, Some(cwd.clone()))),
                Some(("claude".to_owned(), 30, child_start, Some(cwd.clone()))),
                false,
            ),
        ),
        (
            "bwrap root with on-terminal parent keeps outermost parent",
            BWRAP,
            StdioTerminal::Terminal,
            StdioTerminal::Terminal,
            (
                Some((20, parent_start, Some(cwd.clone()))),
                Some(("claude".to_owned(), 20, parent_start, Some(cwd.clone()))),
                false,
            ),
        ),
        (
            "bwrap root with unreadable parent stdio keeps outermost parent",
            BWRAP,
            StdioTerminal::Unreadable,
            StdioTerminal::Terminal,
            (
                Some((20, parent_start, Some(cwd.clone()))),
                Some(("claude".to_owned(), 20, parent_start, Some(cwd.clone()))),
                false,
            ),
        ),
        (
            "shell root with on-terminal parent keeps outermost parent",
            "zsh",
            StdioTerminal::Terminal,
            StdioTerminal::Terminal,
            (
                Some((20, parent_start, Some(cwd.clone()))),
                Some(("claude".to_owned(), 20, parent_start, Some(cwd.clone()))),
                false,
            ),
        ),
        (
            "shell root with unreadable parent stdio keeps outermost parent",
            "zsh",
            StdioTerminal::Unreadable,
            StdioTerminal::Terminal,
            (
                Some((20, parent_start, Some(cwd.clone()))),
                Some(("claude".to_owned(), 20, parent_start, Some(cwd.clone()))),
                false,
            ),
        ),
        (
            "bwrap root with off-terminal parent and off-terminal versioned child abstains",
            BWRAP,
            StdioTerminal::NotTerminal,
            StdioTerminal::NotTerminal,
            (None, None, true),
        ),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|&(label, root, parent_stdio, child_stdio, _)| {
            let fixture = chain([(10, root), (20, PARENT), (30, CHILD), (40, MCP)])
                .live(20, parent_start, Some(&cwd))
                .live(30, child_start, Some(&cwd))
                .stdio(20, parent_stdio)
                .stdio(30, child_stdio);
            let in_pane = fixture
                .in_pane_agent("claude", 10)
                .map(|process| (process.pid, process.started_at, process.cwd));
            let hosted = fixture.hosted_agent(10).map(|process| {
                (
                    process.kind.as_str().to_owned(),
                    process.pid,
                    process.started_at,
                    process.cwd,
                )
            });
            let absent = fixture.hosted_absent("claude", 10);
            (label, (in_pane, hosted, absent))
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, _, _, expected)| (*label, expected.clone()))
        .collect();
    assert_eq!(actual, expected);

    let piped_probe = chain([(10, "zsh"), (20, "rimz hooks install"), (30, VERSION_PROBE)])
        .live(30, child_start, Some(&cwd))
        .stdio(30, StdioTerminal::NotTerminal);
    assert_eq!(piped_probe.in_pane_agent("claude", 10), None);
    assert_eq!(piped_probe.hosted_agent(10), None);
    assert!(piped_probe.hosted_absent("claude", 10));
    assert_eq!(*piped_probe.stdio_asked.borrow(), [30, 30, 30]);
}

#[test]
fn hosted_agent_process_requires_complete_live_proof() {
    let start = timestamp("2026-07-01T10:00:00Z");
    let cases = [
        chain([(10, "zsh"), (20, "qwen"), (30, "make")]).branch(10, [20, 30]),
        chain([(10, "zsh"), (20, "qwen")]).unreadable(20),
        ProcFixture::depth_bound(),
        chain([(10, "codex app-server")]).live(10, start, None),
        chain([(10, "qwen")]),
        chain([(10, ""), (20, "codex")]).live(20, start, None),
        chain([(10, "zsh"), (20, " "), (30, "codex")]).live(30, start, None),
    ];

    for fixture in cases {
        assert_eq!(fixture.hosted_agent(10), None);
    }
}

#[test]
fn hosted_agent_absence_is_a_three_state_proof() {
    let start = timestamp("2026-06-30T11:18:03Z");
    let cases = [
        (
            "codex",
            chain([(10, "zsh"), (20, "chezmoi cd"), (30, "/bin/zsh")]),
            (false, true),
        ),
        (
            "codex",
            chain([(10, "zsh"), (20, "chezmoi cd"), (30, "codex")]).live(30, start, None),
            (true, false),
        ),
        (
            "codex",
            chain([(10, "zsh"), (20, "codex"), (30, "make")]).branch(10, [20, 30]),
            (false, false),
        ),
        (
            "codex",
            chain([(10, "zsh"), (20, "codex")]).unreadable(20),
            (false, false),
        ),
        ("codex", ProcFixture::depth_bound(), (false, false)),
        (
            "codex",
            chain([(10, ""), (20, "codex")]).live(20, start, None),
            (false, false),
        ),
        ("codex", chain([(10, ""), (20, "/bin/zsh")]), (false, false)),
        ("unknown", chain([(10, "unknown")]), (false, false)),
    ];

    for (kind, fixture, expected) in cases {
        let actual = (
            fixture.in_pane_agent(kind, 10).is_some(),
            fixture.hosted_absent(kind, 10),
        );
        assert_eq!(actual, expected);
    }
}

#[test]
fn hosted_agent_is_a_cli_whose_stdio_is_not_proven_off_the_terminal() {
    let start = timestamp("2026-11-22T06:00:00Z");
    let probes = [
        ("kimi", "kimi --version"),
        ("qoder", "node /usr/local/bin/qodercli --version"),
    ];
    let outcomes = [
        (StdioTerminal::Terminal, true),
        (StdioTerminal::Unreadable, true),
        (StdioTerminal::NotTerminal, false),
    ];
    for (kind, probe) in probes {
        for (stdio, hosted) in outcomes {
            let fixture = chain([(10, "zsh"), (20, "rimz hooks install"), (30, probe)])
                .live(30, start, None)
                .stdio(30, stdio);
            let case = format!("{probe} with {stdio:?} stdio");
            let found = fixture.hosted_agent(10);
            assert_eq!(
                found
                    .as_ref()
                    .map(|process| (process.kind.as_str(), process.pid)),
                hosted.then_some((kind, 30)),
                "{case}"
            );
            assert_eq!(
                fixture.in_pane_agent(kind, 10).map(|process| process.pid),
                hosted.then_some(30),
                "{case}"
            );
            assert_eq!(fixture.hosted_absent(kind, 10), !hosted, "{case}");
            assert_eq!(*fixture.stdio_asked.borrow(), [30, 30, 30], "{case}");
        }
    }
}

#[test]
fn cwd_scan_drops_processes_proven_off_the_terminal() {
    const PARENT: &str = "claude --resume 98a5f2b1-0000-4000-8000-000000000001";
    const CHILD: &str = "/home/u/.local/share/claude/versions/2.1.341 --resume 98a5f2b1-0000-4000-8000-000000000001";

    let parent_start = timestamp("2026-12-10T10:00:00Z");
    let child_start = timestamp("2026-12-10T10:00:08Z");
    let other_start = timestamp("2026-12-10T10:00:12Z");
    let cwd = PathBuf::from("/repo");
    let other_cwd = PathBuf::from("/other");

    let cases = [
        (
            "off-terminal parent plus on-terminal child yields only child",
            StdioTerminal::NotTerminal,
            StdioTerminal::Terminal,
            vec![child_start],
        ),
        (
            "unreadable parent stdio keeps both starts",
            StdioTerminal::Unreadable,
            StdioTerminal::Terminal,
            vec![parent_start, child_start],
        ),
        (
            "both on terminal keeps both starts",
            StdioTerminal::Terminal,
            StdioTerminal::Terminal,
            vec![parent_start, child_start],
        ),
        (
            "both off terminal yields nothing",
            StdioTerminal::NotTerminal,
            StdioTerminal::NotTerminal,
            vec![],
        ),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|&(label, parent_stdio, child_stdio, _)| {
            let fixture = chain([(10, "zsh"), (20, PARENT), (30, CHILD), (40, PARENT)])
                .live(10, parent_start, Some(&cwd))
                .live(20, parent_start, Some(&cwd))
                .live(30, child_start, Some(&cwd))
                .live(40, other_start, Some(&other_cwd))
                .stdio(20, parent_stdio)
                .stdio(30, child_stdio)
                .stdio(40, StdioTerminal::Terminal);
            let starts = fixture.in_pane_starts("claude", "/repo");
            let asked = fixture.stdio_asked.borrow().clone();
            (label, starts, asked)
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, _, starts)| (*label, starts.clone(), vec![20, 30]))
        .collect();
    assert_eq!(actual, expected);
}

fn timestamp(value: &str) -> jiff::Timestamp {
    value.parse().unwrap()
}

fn chain<const N: usize>(nodes: [(u32, &'static str); N]) -> ProcFixture {
    ProcFixture::chain(nodes)
}

#[derive(Default)]
struct ProcNode {
    uid: u32,
    comm: Option<&'static str>,
    cmdline: Option<&'static str>,
    children: Vec<u32>,
    started_at: Option<jiff::Timestamp>,
    cwd: Option<PathBuf>,
    stdio: Option<StdioTerminal>,
}

struct ProcFixture {
    nodes: BTreeMap<u32, ProcNode>,
    stdio_asked: RefCell<Vec<u32>>,
}

impl ProcFixture {
    fn chain(nodes: impl IntoIterator<Item = (u32, &'static str)>) -> Self {
        let entries = nodes.into_iter().collect::<Vec<_>>();
        let mut nodes = entries
            .iter()
            .map(|&(pid, command)| {
                (
                    pid,
                    ProcNode {
                        uid: 1_000,
                        cmdline: Some(command),
                        ..ProcNode::default()
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for pair in entries.windows(2) {
            nodes.get_mut(&pair[0].0).unwrap().children.push(pair[1].0);
        }
        Self {
            nodes,
            stdio_asked: RefCell::default(),
        }
    }

    fn depth_bound() -> Self {
        Self::chain((10..=19).map(|pid| (pid, if pid == 19 { "qwen" } else { "zsh" }))).live(
            19,
            timestamp("2026-07-01T10:00:00Z"),
            None,
        )
    }

    fn uids(mut self, pids: impl IntoIterator<Item = u32>, uid: u32) -> Self {
        for pid in pids {
            self.nodes.get_mut(&pid).unwrap().uid = uid;
        }
        self
    }

    fn comm(mut self, pid: u32, comm: &'static str) -> Self {
        self.nodes.get_mut(&pid).unwrap().comm = Some(comm);
        self
    }

    fn unreadable(mut self, pid: u32) -> Self {
        self.nodes.get_mut(&pid).unwrap().cmdline = None;
        self
    }

    fn stdio(mut self, pid: u32, stdio: StdioTerminal) -> Self {
        self.nodes.get_mut(&pid).unwrap().stdio = Some(stdio);
        self
    }

    fn branch(mut self, pid: u32, children: impl IntoIterator<Item = u32>) -> Self {
        self.nodes.get_mut(&pid).unwrap().children = children.into_iter().collect();
        self
    }

    fn live(mut self, pid: u32, started_at: jiff::Timestamp, cwd: Option<&Path>) -> Self {
        let node = self.nodes.get_mut(&pid).unwrap();
        node.started_at = Some(started_at);
        node.cwd = cwd.map(Path::to_path_buf);
        self
    }

    fn cmdline(&self, pid: u32) -> Option<String> {
        self.nodes.get(&pid)?.cmdline.map(str::to_owned)
    }

    fn children(&self, pid: u32) -> Vec<u32> {
        self.nodes
            .get(&pid)
            .map_or_else(Vec::new, |node| node.children.clone())
    }

    fn stdio_terminal(&self, pid: u32) -> StdioTerminal {
        self.stdio_asked.borrow_mut().push(pid);
        self.nodes
            .get(&pid)
            .and_then(|node| node.stdio)
            .unwrap_or(StdioTerminal::Terminal)
    }

    fn in_pane_agent(&self, kind: &str, root: u32) -> Option<InPaneAgentProcess> {
        in_pane_agent_process_for_root_with(
            kind,
            root,
            &|pid| self.cmdline(pid),
            &|pid| self.children(pid),
            &|pid| self.nodes.get(&pid)?.started_at,
            &|pid| self.nodes.get(&pid)?.cwd.clone(),
            &|pid| self.stdio_terminal(pid),
        )
    }

    fn hosted_agent(&self, root: u32) -> Option<HostedAgentProcess> {
        hosted_agent_process_for_root_with(
            root,
            &|pid| self.cmdline(pid),
            &|pid| self.children(pid),
            &|pid| self.nodes.get(&pid)?.started_at,
            &|pid| self.nodes.get(&pid)?.cwd.clone(),
            &|pid| self.stdio_terminal(pid),
        )
    }

    fn hosted_absent(&self, kind: &str, root: u32) -> bool {
        hosted_agent_absent_under_root_with(
            kind,
            root,
            &|pid| self.cmdline(pid),
            &|pid| self.children(pid),
            &|pid| self.stdio_terminal(pid),
        )
    }

    fn elevated_agent(&self, root: u32, own_uid: u32) -> Option<ElevatedAgent> {
        elevated_in_pane_agent_with(
            root,
            own_uid,
            &|pid| self.children(pid),
            &|pid| self.cmdline(pid),
            &|pid| self.nodes.get(&pid)?.comm.map(str::to_owned),
            &|pid| self.nodes.get(&pid).map(|node| node.uid),
        )
    }

    fn in_pane_starts(&self, kind: &str, pane_cwd: &str) -> Vec<jiff::Timestamp> {
        in_pane_agent_starts_with(
            kind,
            pane_cwd,
            &|| {
                self.nodes
                    .iter()
                    .filter_map(|(&pid, node)| {
                        Some(crate::proc::ProcInfo {
                            pid,
                            ppid: 0,
                            real_uid: node.uid,
                            cmdline: node.cmdline?.to_owned(),
                        })
                    })
                    .collect()
            },
            &|pid| self.nodes.get(&pid)?.cwd.clone(),
            &|pid| self.nodes.get(&pid)?.started_at,
            &|pid| self.stdio_terminal(pid),
        )
    }
}
