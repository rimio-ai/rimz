use divan::Bencher;
use divan::counter::BytesCount;
#[cfg(not(rimz_jemalloc))]
use std::alloc::System as InnerAllocator;
use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::io::Write as _;
use tempfile::TempDir;
#[cfg(rimz_jemalloc)]
use tikv_jemallocator::Jemalloc as InnerAllocator;

#[global_allocator]
static ALLOC: divan::AllocProfiler<CountingAllocator> =
    divan::AllocProfiler::new(CountingAllocator);

struct CountingAllocator;

thread_local! {
    static ALLOCATIONS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

fn record_allocation(bytes: usize) {
    let _ = ALLOCATIONS.try_with(|counts| {
        let (allocations, allocated_bytes) = counts.get();
        counts.set((allocations + 1, allocated_bytes + bytes));
    });
}

// Benchmark-only instrumentation: forward each allocation unchanged to the inner allocator.
#[expect(
    unsafe_code,
    reason = "GlobalAlloc requires unsafe delegation; only the fleet bench links this wrapper"
)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { InnerAllocator.alloc(layout) };
        if !ptr.is_null() {
            record_allocation(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { InnerAllocator.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_allocation(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { InnerAllocator.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let ptr = unsafe { InnerAllocator.realloc(ptr, layout, size) };
        if !ptr.is_null() {
            record_allocation(size);
        }
        ptr
    }
}

fn counted(run: impl FnOnce()) -> (usize, usize) {
    let before = ALLOCATIONS.get();
    run();
    let after = ALLOCATIONS.get();
    (after.0 - before.0, after.1 - before.1)
}

const EVENTS_PER_AGENT: usize = 50;

fn main() {
    divan::main();
}

struct ProduceFixture {
    _tempdir: TempDir,
    paths: rimz::StatePaths,
    runtime: rimz::RuntimePaths,
    cursor: rimz::sidebar::consumer::RollupCursor,
    producer: rimz::sidebar::produce::SnapshotProducer,
    store_bytes: u64,
}

impl ProduceFixture {
    fn cold(fleet: usize) -> Self {
        let (tempdir, paths, runtime) = workspace();
        rimz::testkit::fleet::seed_fleet_store(&paths, fleet, fleet * EVENTS_PER_AGENT)
            .expect("seed fleet");
        let store_bytes = std::fs::metadata(&paths.events_log)
            .expect("log metadata")
            .len();
        rimz::testkit::fleet::publish_fresh_produce_inputs(&runtime, fleet)
            .expect("publish produce inputs");
        let producer = rimz::sidebar::produce::SnapshotProducer::seeded(
            &runtime,
            rimz::testkit::fleet::SESSION_NAME,
        );
        Self {
            _tempdir: tempdir,
            paths,
            runtime,
            cursor: rimz::sidebar::consumer::RollupCursor::new(),
            producer,
            store_bytes,
        }
    }

    fn warm(fleet: usize) -> Self {
        let (tempdir, paths, runtime) = workspace();
        rimz::testkit::fleet::seed_fleet_store(&paths, fleet, fleet * EVENTS_PER_AGENT)
            .expect("seed fleet");
        rimz::testkit::fleet::publish_fresh_produce_inputs(&runtime, fleet)
            .expect("publish produce inputs");
        let mut cursor = rimz::sidebar::consumer::RollupCursor::new();
        let mut producer = rimz::sidebar::produce::SnapshotProducer::seeded(
            &runtime,
            rimz::testkit::fleet::SESSION_NAME,
        );
        rimz::sidebar::produce::produce_snapshot(
            &mut cursor,
            &paths,
            &runtime,
            &rimz::testkit::fleet::produce_options(),
            &mut producer,
        )
        .expect("cold produce");

        let log_len = std::fs::metadata(&paths.events_log)
            .expect("log metadata")
            .len();
        rimz::store::event_log::append(
            &paths.events_log,
            &rimz::testkit::fleet::registered_lifecycle(&paths.workspace_id, 0),
        )
        .expect("append delta");
        let store_bytes = std::fs::metadata(&paths.events_log)
            .expect("log metadata")
            .len()
            - log_len;
        rimz::testkit::fleet::publish_fresh_produce_inputs(&runtime, fleet)
            .expect("publish produce inputs");
        producer.adopt_published_frame(&runtime, rimz::testkit::fleet::SESSION_NAME);
        Self {
            _tempdir: tempdir,
            paths,
            runtime,
            cursor,
            producer,
            store_bytes,
        }
    }
}

fn workspace() -> (TempDir, rimz::StatePaths, rimz::RuntimePaths) {
    let tempdir = TempDir::new().expect("tempdir");
    let state_root = tempdir.path().join("state");
    let runtime_root = tempdir.path().join("runtime");
    let workspace_id = rimz::WorkspaceId::from_project_root(tempdir.path());
    let paths = rimz::StatePaths::under(workspace_id.clone(), &state_root).expect("paths");
    paths.ensure_dirs().expect("state dirs");
    let runtime = rimz::RuntimePaths::under(workspace_id, &runtime_root).expect("runtime");
    std::fs::create_dir_all(&runtime.root).expect("runtime root");
    std::fs::create_dir_all(&runtime.shared_root).expect("shared runtime root");
    (tempdir, paths, runtime)
}

#[divan::bench(args = [20, 50, 100], sample_count = 10, sample_size = 1, skip_ext_time)]
fn produce_cold(bencher: Bencher, fleet: usize) {
    bencher
        .with_inputs(move || ProduceFixture::cold(fleet))
        .input_counter(|fixture| BytesCount::new(fixture.store_bytes))
        .bench_local_values(|mut fixture| {
            divan::black_box(
                rimz::sidebar::produce::produce_snapshot(
                    &mut fixture.cursor,
                    &fixture.paths,
                    &fixture.runtime,
                    &rimz::testkit::fleet::produce_options(),
                    &mut fixture.producer,
                )
                .expect("cold produce"),
            );
        });
}

mod publish {
    use super::*;
    use rimz::sidebar::enrich::{FoldOpts, WorkspaceSnapshot, enrich_workspace, project_local};
    use rimz::testkit::fleet::{ScaleRoom, seed_scale_room};

    struct Fixture {
        tempdir: TempDir,
        paths: rimz::StatePaths,
        runtime: rimz::RuntimePaths,
        base: rimz::store::snapshot::SidebarSnapshot,
        frame: rimz::sidebar::frame::PaneFrame,
        own_panes: Vec<rimz::PaneId>,
    }

    impl Fixture {
        fn new(panes: usize) -> Self {
            Self::with_orphans(panes, 0)
        }

        fn with_orphans(panes: usize, orphan_contexts: usize) -> Self {
            let (tempdir, paths, runtime) = workspace();
            let (agents, ended_sessions) = match panes {
                24 => (51, 4_600),
                100 => (200, 5_000),
                _ => unreachable!("benchmark dimensions are fixed"),
            };
            let (frame, base) = in_pinned_env(tempdir.path(), || {
                let frame = seed_scale_room(
                    &paths,
                    &runtime,
                    ScaleRoom {
                        agents,
                        panes,
                        ended_sessions,
                        orphan_contexts,
                    },
                )
                .expect("scale room");
                let store = rimz::Store::open(paths.clone(), runtime.clone()).expect("store");
                let base = store.snapshot().expect("snapshot");
                (frame, base)
            });
            Self {
                tempdir,
                paths,
                runtime,
                base,
                frame,
                own_panes: (0..panes)
                    .map(|index| {
                        rimz::PaneId::from_parts(rimz::MuxName::Zellij, format!("sidebar_{index}"))
                    })
                    .collect(),
            }
        }

        fn in_pinned_env<T>(&self, run: impl FnOnce() -> T) -> T {
            in_pinned_env(self.tempdir.path(), run)
        }

        fn fold(&self) -> WorkspaceSnapshot {
            enrich_workspace(
                self.base.clone(),
                Some(&self.frame),
                &self.paths,
                &self.runtime,
                None,
                FoldOpts {
                    producing: false,
                    fresh_roots: None,
                    config: None,
                    lanes: None,
                    agent_projection: Default::default(),
                },
                &rimz::diag::DiagSink::disabled(),
            )
        }

        fn project(&self, workspace: &WorkspaceSnapshot, exclude_agent: bool) {
            let snapshots: Vec<_> = self
                .own_panes
                .iter()
                .map(|own| {
                    let excluded = if exclude_agent {
                        &self.frame.tabs[0].panes[0].pane_id
                    } else {
                        own
                    };
                    project_local(workspace.clone(), Some(&self.frame), Some(excluded))
                })
                .collect();
            divan::black_box(snapshots);
        }
    }

    #[divan::bench(args = [0, 3_000], sample_count = 10, sample_size = 1, skip_ext_time)]
    fn scale_with_orphans(bencher: Bencher, orphans: usize) {
        const MAX_PUBLISH_BYTES: usize = 8_700_000;
        let mut counts = (0, 0);
        bencher
            .with_inputs(|| {
                let fixture = Fixture::with_orphans(100, orphans);
                fixture.in_pinned_env(|| fixture.fold());
                fixture
            })
            .bench_local_refs(|fixture| {
                counts = fixture.in_pinned_env(|| {
                    counted(|| {
                        let workspace = fixture.fold();
                        fixture.project(&workspace, false);
                    })
                });
                assert!(
                    counts.1 <= MAX_PUBLISH_BYTES,
                    "200-agent/100-subscriber publication requested {} bytes; ceiling {MAX_PUBLISH_BYTES} bytes",
                    counts.1,
                );
            });
        writeln!(
            std::io::stderr(),
            "publish orphans={orphans}: allocations={} bytes={}",
            counts.0,
            counts.1
        )
        .expect("benchmark counts");
    }

    #[divan::bench(args = [24, 100], sample_count = 10, sample_size = 1, skip_ext_time)]
    fn fold_and_project(bencher: Bencher, panes: usize) {
        bencher
            .with_inputs(|| {
                let fixture = Fixture::new(panes);
                fixture.in_pinned_env(|| fixture.fold());
                fixture
            })
            .bench_local_refs(|fixture| {
                fixture.in_pinned_env(|| {
                    let workspace = fixture.fold();
                    fixture.project(&workspace, false);
                });
            });
    }

    #[divan::bench(args = [24, 100], sample_count = 10, sample_size = 1, skip_ext_time)]
    fn exclude_agent(bencher: Bencher, panes: usize) {
        bencher
            .with_inputs(|| {
                let fixture = Fixture::new(panes);
                fixture.in_pinned_env(|| fixture.fold());
                fixture
            })
            .bench_local_refs(|fixture| {
                fixture.in_pinned_env(|| {
                    let workspace = fixture.fold();
                    fixture.project(&workspace, true);
                });
            });
    }

    #[divan::bench(args = [24, 100], sample_count = 10, sample_size = 1, skip_ext_time)]
    fn local_only(bencher: Bencher, panes: usize) {
        bencher
            .with_inputs(|| {
                let fixture = Fixture::new(panes);
                let workspace = fixture.in_pinned_env(|| fixture.fold());
                (fixture, workspace)
            })
            .bench_local_refs(|(fixture, workspace)| {
                fixture.in_pinned_env(|| fixture.project(workspace, false));
            });
    }

    #[divan::bench(args = [24, 100], sample_count = 10, sample_size = 1, skip_ext_time)]
    fn local_fixed_room(bencher: Bencher, subscribers: usize) {
        bencher
            .with_inputs(|| {
                let mut fixture = Fixture::new(100);
                fixture.own_panes.truncate(subscribers);
                let workspace = fixture.in_pinned_env(|| fixture.fold());
                (fixture, workspace)
            })
            .bench_local_refs(|(fixture, workspace)| {
                fixture.in_pinned_env(|| fixture.project(workspace, false));
            });
    }
}

#[divan::bench(args = [0, 3_000], sample_count = 10, sample_size = 1, skip_ext_time)]
fn idle_cycle(bencher: Bencher, orphans: usize) {
    bench_idle_cycle(bencher, orphans, true);
}

#[divan::bench(args = [0, 3_000], sample_count = 10, sample_size = 1, skip_ext_time)]
fn idle_cycle_worker(bencher: Bencher, orphans: usize) {
    bench_idle_cycle(bencher, orphans, false);
}

fn in_pinned_env<T>(root: &std::path::Path, run: impl FnOnce() -> T) -> T {
    let env = [
        ("HOME", "home"),
        ("RIMZ_HOME", "rimz"),
        ("TMPDIR", "tmp"),
        ("XDG_CONFIG_HOME", "xdg/config"),
        ("XDG_STATE_HOME", "xdg/state"),
        ("XDG_DATA_HOME", "xdg/data"),
        ("XDG_CACHE_HOME", "xdg/cache"),
        ("RIMZ_TEST_PRESSURE_ROOT", "pressure"),
    ]
    .into_iter()
    .map(|(key, dir)| {
        (
            key.to_owned(),
            root.join(dir).to_string_lossy().into_owned(),
        )
    })
    .collect();
    rimz::utils::env::with_frame(env, root.to_path_buf(), run)
}

#[divan::bench(sample_count = 10, sample_size = 1, skip_ext_time)]
fn idle_cycle_hidden_fanout(bencher: Bencher) {
    const MAX_ALLOCATIONS: usize = 27_000;
    let mut counts = (0, 0);
    bencher
        .with_inputs(|| {
            let (tempdir, paths, runtime) = workspace();
            let cycle = in_pinned_env(tempdir.path(), || {
                let frame = rimz::testkit::fleet::seed_scale_room(
                    &paths,
                    &runtime,
                    rimz::testkit::fleet::ScaleRoom {
                        agents: 50,
                        panes: 57,
                        ended_sessions: 0,
                        orphan_contexts: 0,
                    },
                )
                .expect("scale room");
                let frame = idle_client_frame(frame);
                let mut cycle =
                    rimz::sidebar_pane::app::IdleCycleFixture::new(paths, runtime, frame, 57);
                cycle.enable_renderer_apply();
                cycle.run_cycle();
                cycle.paint_fanout();
                cycle
            });
            (tempdir, cycle)
        })
        .bench_local_refs(|(tempdir, cycle)| {
            counts = in_pinned_env(tempdir.path(), || counted(|| cycle.run_content_cycle()));
            assert!(
                counts.0 <= MAX_ALLOCATIONS,
                "50-agent/57-subscriber hidden fanout requested {} allocations; ceiling {MAX_ALLOCATIONS}",
                counts.0,
            );
        });
    writeln!(
        std::io::stderr(),
        "idle_cycle_hidden_fanout: allocations={} bytes={}",
        counts.0,
        counts.1
    )
    .expect("benchmark counts");
}

fn idle_client_frame(frame: rimz::sidebar::frame::PaneFrame) -> rimz::sidebar::frame::PaneFrame {
    let mut panes = frame.to_pane_refs();
    let mut sidebars = Vec::new();
    for (index, pane) in panes.iter_mut().enumerate() {
        pane.view_id = Some(format!("tab_{index}"));
        let mut sidebar = pane.clone();
        sidebar.pane_id =
            rimz::PaneId::from_parts(rimz::MuxName::Zellij, format!("sidebar_{index}"));
        sidebar.command = Some("rimz-sidebar".to_owned());
        sidebars.push(sidebar);
    }
    let viewed = sidebars[0].pane_id.clone();
    panes.extend(sidebars);
    let mut frame =
        rimz::sidebar::frame::assemble_frame(panes, frame.produced_at_ms, &frame.session_name);
    frame.viewed_panes = vec![viewed.clone()];
    frame.client_views = vec![rimz::pane::ClientPaneView {
        client_id: rimz::ids::MuxClientId::Zellij(1),
        pane_id: viewed,
    }];
    frame
}

#[cfg(target_os = "linux")]
#[divan::bench(sample_count = 1, sample_size = 1, skip_ext_time)]
fn concurrent_hidden_fanout(bencher: Bencher) {
    bench_concurrent_fanout(
        bencher,
        200,
        100,
        "concurrent_hidden_fanout",
        rimz::sidebar_pane::app::IdleCycleFixture::run_concurrent,
    );
}

#[cfg(target_os = "linux")]
#[divan::bench(sample_count = 1, sample_size = 1, skip_ext_time)]
fn concurrent_structural_fanout(bencher: Bencher) {
    bench_concurrent_fanout(
        bencher,
        50,
        81,
        "concurrent_structural_fanout",
        rimz::sidebar_pane::app::IdleCycleFixture::run_concurrent_structural,
    );
}

#[cfg(target_os = "linux")]
fn bench_concurrent_fanout(
    bencher: Bencher,
    agents: usize,
    subscribers: usize,
    label: &str,
    run: fn(
        rimz::sidebar_pane::app::IdleCycleFixture,
        usize,
    ) -> rimz::sidebar_pane::app::ConcurrentFanout,
) {
    bencher
        .with_inputs(|| {
            let (tempdir, paths, runtime) = workspace();
            let frame = rimz::testkit::fleet::seed_scale_room(
                &paths,
                &runtime,
                rimz::testkit::fleet::ScaleRoom {
                    agents,
                    panes: subscribers,
                    ended_sessions: 0,
                    orphan_contexts: 0,
                },
            )
            .expect("scale room");
            let cycle = rimz::sidebar_pane::app::IdleCycleFixture::new(
                paths,
                runtime,
                idle_client_frame(frame),
                subscribers,
            );
            (tempdir, Some(cycle))
        })
        .bench_local_refs(|(_, cycle)| {
            let report = run(cycle.take().expect("single sample"), 100);
            let hidden_cpu: u64 = report.hidden.iter().map(|thread| thread.cpu_us).sum();
            let hidden_locks: u64 = report.hidden.iter().map(|thread| thread.views_locks).sum();
            let events: u64 = report.hidden.iter().map(|thread| thread.events_takes).sum();
            let hidden_paints: usize = report.hidden.iter().map(|thread| thread.paints).sum();
            let hidden_pub_wakes: u64 = report
                .hidden
                .iter()
                .map(|thread| thread.publication_wakes)
                .sum();
            let hidden_backstops: u64 = report.hidden.iter().map(|thread| thread.backstops).sum();
            let window_secs = report.window.as_secs_f64();
            let hidden_panes = report.hidden.len() as f64;
            let paint_label = if report.last_mirror_latency.is_some() {
                "watched_paint_ms"
            } else {
                "paint_ms"
            };
            let latency = fanout_latency(paint_label, report.paint_latency);
            let mirrors = report
                .last_mirror_latency
                .map(|latency| format!(" {}", fanout_latency("last_mirror_ms", latency)))
                .unwrap_or_default();
            let lateness = fanout_latency("paint_late_ms", report.paint_lateness);
            let publications = report.publications as f64;
            writeln!(
                std::io::stderr(),
                concat!(
                    "{}: publications={} window_s={:.3} ",
                    "attach_cpu_us_per_publication={:.1} hidden_cpu_us_per_publication={:.1} ",
                    "watched_cpu_us_per_publication={:.1} publisher_cpu_us_per_publication={:.1} ",
                    "hidden_pub_wakes_per_pane_s={:.3} hidden_backstops_per_pane_s={:.3} ",
                    "hidden_pub_wakes={} hidden_backstops={} ",
                    "{}{} {} ",
                    "reveal_ms={:.3} views_locks_hidden={} ",
                    "views_locks_total={} events_takes_hidden={} hidden_paints={}",
                ),
                label,
                report.publications,
                window_secs,
                (hidden_cpu + report.watched.cpu_us) as f64 / publications,
                hidden_cpu as f64 / publications,
                report.watched.cpu_us as f64 / publications,
                report.publisher_cpu_us as f64 / publications,
                hidden_pub_wakes as f64 / (hidden_panes * window_secs),
                hidden_backstops as f64 / (hidden_panes * window_secs),
                hidden_pub_wakes,
                hidden_backstops,
                latency,
                mirrors,
                lateness,
                report.reveal_latency.as_secs_f64() * 1000.0,
                hidden_locks,
                report.total_views_locks,
                events,
                hidden_paints,
            )
            .expect("concurrent fanout figures");
        });
}

#[cfg(target_os = "linux")]
fn fanout_latency(label: &str, mut values: Vec<std::time::Duration>) -> String {
    values.sort_unstable();
    if values.is_empty() {
        return format!("{label}_p50=absent {label}_p99=absent {label}_max=absent");
    }
    format!(
        "{label}_p50={:.3} {label}_p99={:.3} {label}_max={:.3}",
        values[values.len().div_ceil(2) - 1].as_secs_f64() * 1000.0,
        values[(values.len() * 99).div_ceil(100) - 1].as_secs_f64() * 1000.0,
        values.last().unwrap().as_secs_f64() * 1000.0,
    )
}

fn bench_idle_cycle(bencher: Bencher, orphans: usize, apply: bool) {
    let mut counts = (0, 0);
    let mut durations = Vec::new();
    bencher
        .with_inputs(|| {
            let (tempdir, paths, runtime) = workspace();
            let cycle = in_pinned_env(tempdir.path(), || {
                let frame = rimz::testkit::fleet::seed_scale_room(
                    &paths,
                    &runtime,
                    rimz::testkit::fleet::ScaleRoom {
                        agents: 200,
                        panes: 100,
                        ended_sessions: 5_000,
                        orphan_contexts: orphans,
                    },
                )
                .expect("scale room");
                let frame = idle_client_frame(frame);
                let mut cycle =
                    rimz::sidebar_pane::app::IdleCycleFixture::new(paths, runtime, frame, 100);
                if apply {
                    cycle.enable_renderer_apply();
                }
                cycle.run_cycle();
                cycle
            });
            (tempdir, cycle)
        })
        .bench_local_refs(|(tempdir, cycle)| {
            let elapsed = in_pinned_env(tempdir.path(), || {
                let started = std::time::Instant::now();
                counts = counted(|| {
                    cycle.run_cycle();
                });
                started.elapsed()
            });
            durations.push(elapsed);
        });
    if apply && orphans == 3_000 {
        const MAX_IDLE_CYCLE: std::time::Duration = std::time::Duration::from_millis(33);
        durations.sort_unstable();
        let median = durations[durations.len() / 2];
        assert!(
            median <= MAX_IDLE_CYCLE,
            "200-agent/100-subscriber idle cycle with 3000 orphans took {median:?} (median); ceiling {MAX_IDLE_CYCLE:?}",
        );
        writeln!(
            std::io::stderr(),
            "idle_cycle median={median:?} ceiling={MAX_IDLE_CYCLE:?}",
        )
        .expect("benchmark timing");
    }
    writeln!(
        std::io::stderr(),
        "idle_cycle apply={apply} orphans={orphans}: allocations={} bytes={}",
        counts.0,
        counts.1
    )
    .expect("benchmark counts");
}

#[divan::bench(args = [20, 50, 100], sample_count = 10, sample_size = 1, skip_ext_time)]
fn produce_warm(bencher: Bencher, fleet: usize) {
    bencher
        .with_inputs(move || ProduceFixture::warm(fleet))
        .input_counter(|fixture| BytesCount::new(fixture.store_bytes))
        .bench_local_values(|mut fixture| {
            divan::black_box(
                rimz::sidebar::produce::produce_snapshot(
                    &mut fixture.cursor,
                    &fixture.paths,
                    &fixture.runtime,
                    &rimz::testkit::fleet::produce_options(),
                    &mut fixture.producer,
                )
                .expect("warm produce"),
            );
        });
}

mod hibernate_producer {
    use super::*;
    use rimz::config::MachineConfig;
    use rimz::harness::cache_keepalive::SeatPolicy;
    use rimz::harness::hibernate::{Admission, testkit as hibernate_testkit};
    use rimz::ids::{MuxName, PaneId};
    use rimz::pane::{PaneRef, RuntimeOwner, RuntimeOwnerKind};
    use rimz::store::snapshot::{PaneAgent, SidebarSnapshot};

    const FLEET_SIZE: usize = 200;
    const BUILD_ID: &str = "bench-build";

    struct Fixture {
        _tempdir: TempDir,
        paths: rimz::StatePaths,
        runtime: rimz::RuntimePaths,
        config: MachineConfig,
        keep_warm: SeatPolicy,
        snapshot: SidebarSnapshot,
    }

    impl Fixture {
        fn new(due: usize, latched: bool) -> Self {
            assert!(
                due <= FLEET_SIZE,
                "due count {due} exceeds fleet size {FLEET_SIZE}"
            );
            let (tempdir, paths, runtime) = workspace();
            hibernate_testkit::publish_admission(
                &Admission {
                    available: true,
                    reason: None,
                    unload_available: true,
                    unload_reason: None,
                },
                &runtime,
            )
            .expect("publish admission");
            let config = MachineConfig::default();
            let keep_warm = SeatPolicy::default();
            let now = jiff::Timestamp::now();
            let due_rested = now - std::time::Duration::from_secs(45 * 60);
            let fresh_rested = now - std::time::Duration::from_secs(5 * 60);

            let pane_pid = |idx: usize| 1_000 + idx as u32;
            let mut agents = Vec::with_capacity(FLEET_SIZE);
            let mut panes = Vec::with_capacity(FLEET_SIZE);
            for idx in 0..FLEET_SIZE {
                let rested = if idx < due { due_rested } else { fresh_rested };
                let pane_id = PaneId::from_parts(MuxName::Tmux, format!("%{}", idx + 1));
                let pid = pane_pid(idx);
                let mut agent =
                    rimz::testkit::agent_state("claude", &format!("fleet-{idx}"), rested);
                agent.name = Some(format!("agent-{idx}"));
                agent.turn_ended_at = Some(rested);
                agent.epoch = 1;
                agent.runtime_owner = Some(RuntimeOwner::new(
                    RuntimeOwnerKind::Agent,
                    format!("owner-{idx}"),
                    5_000 + idx as u32,
                    Some(format!("owner-{idx}")),
                ));
                let mut pane_ref = PaneRef::from_id(pane_id.clone());
                pane_ref.pane_pid = Some(pid);
                pane_ref.pane_process_start = Some(rested);
                agent.pane = Some(pane_ref);
                panes.push(PaneAgent {
                    checkout: None,
                    root_lane: false,
                    lane: None,
                    kind: agent.kind.clone(),
                    kind_ordinal: None,
                    name: agent.name.clone(),
                    name_explicit: false,
                    profile: agent.profile.clone(),
                    role: None,
                    channel: None,
                    agent_id: Some(agent.agent_id.clone()),
                    pane_id,
                    pane_pid: Some(pid),
                    worktree_path: None,
                    worktree_branch: None,
                });
                agents.push(agent);
            }
            if latched {
                hibernate_testkit::seed_structural_swap_verdicts(
                    &runtime,
                    (0..due).map(|idx| (&agents[idx], &panes[idx].pane_id, pane_pid(idx))),
                    Some(BUILD_ID),
                    now,
                );
            }
            let mut snapshot =
                SidebarSnapshot::build_with_agents(paths.workspace_id.clone(), agents, now);
            *std::sync::Arc::make_mut(&mut snapshot.agent_panes) = panes;
            Self {
                _tempdir: tempdir,
                paths,
                runtime,
                config,
                keep_warm,
                snapshot,
            }
        }

        fn run_pass(&self) -> usize {
            let mut spawns = 0usize;
            hibernate_testkit::hibernate_idle_agents(
                &self.snapshot,
                &self.paths,
                &self.runtime,
                &self.config,
                &self.keep_warm,
                Some(BUILD_ID),
                |_| {
                    spawns += 1;
                    true
                },
                |_| {},
            );
            spawns
        }
    }

    #[divan::bench(args = [10, 200], sample_count = 20, sample_size = 1, skip_ext_time)]
    fn first_pass(bencher: Bencher, due: usize) {
        bencher
            .with_inputs(move || Fixture::new(due, false))
            .bench_local_refs(|fixture| {
                let spawns = fixture.run_pass();
                assert_eq!(
                    spawns, 1,
                    "first pass with {due} due must spawn one batch helper"
                );
            });
    }

    #[divan::bench(args = [10, 200], sample_count = 20, sample_size = 1, skip_ext_time)]
    fn latched_steady_state(bencher: Bencher, due: usize) {
        bencher
            .with_inputs(move || Fixture::new(due, true))
            .bench_local_refs(|fixture| {
                let spawns = fixture.run_pass();
                assert_eq!(
                    spawns, 0,
                    "latched pass with {due} structural verdicts must spawn zero helpers"
                );
            });
    }
}

mod refresh_tick {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use rimz::agents::account::{
        AccountUsageKey, AccountsCache, ProviderRecord, RateLimitCacheEntry, RateLimitsCache,
        RecordedLogin, read_rate_limits_cache,
    };
    use rimz::agents::context::{ProviderAccountScope, WindowSource};
    use rimz::agents::spending::{
        ChartSpend, ProviderSpendingCache, SpendScope, Spending, WorkspaceSpendingCache,
        local_day_index, local_day_start_secs, read_provider_spending_cache,
        read_workspace_spending_cache, utc_month_start_secs, write_provider_spending_cache,
        write_workspace_spending_cache,
    };
    use rimz::agents::{AgentAccount, AgentRateLimits, RateLimitWindow};
    use rimz::config::MachineConfig;
    use rimz::harness::cache_keepalive::{SeatPolicy, SeatPolicyMemo};
    use rimz::ids::{AgentKind, LoginKey, MuxName};
    use rimz::sidebar::enrich::{FoldOpts, WorkspaceSnapshot, enrich_workspace, project_local};
    use rimz::sidebar::produce::refresh_producer_caches;
    use rimz::sidebar::refresh::ProducerRefreshState;
    use rimz::testkit::fleet::{ScaleRoom, seed_scale_room};
    use rimz::testkit::host_pass::{Counter, thread_counters};

    const AGENTS: usize = 163;
    const PANES: usize = 80;

    fn in_offline_pinned_env<T>(root: &std::path::Path, run: impl FnOnce() -> T) -> T {
        let mut env: BTreeMap<String, String> = [
            ("HOME", "home"),
            ("RIMZ_HOME", "rimz"),
            ("TMPDIR", "tmp"),
            ("XDG_CONFIG_HOME", "xdg/config"),
            ("XDG_STATE_HOME", "xdg/state"),
            ("XDG_DATA_HOME", "xdg/data"),
            ("XDG_CACHE_HOME", "xdg/cache"),
            ("RIMZ_TEST_PRESSURE_ROOT", "pressure"),
        ]
        .into_iter()
        .map(|(key, dir)| {
            (
                key.to_owned(),
                root.join(dir).to_string_lossy().into_owned(),
            )
        })
        .collect();
        env.insert("RIMZ_OAUTH_USAGE_OFFLINE".to_owned(), "1".to_owned());
        rimz::utils::env::with_frame(env, root.to_path_buf(), run)
    }

    struct WarmPassFixture {
        tempdir: TempDir,
        paths: rimz::StatePaths,
        runtime: rimz::RuntimePaths,
        frame: rimz::sidebar::frame::PaneFrame,
        workspace: WorkspaceSnapshot,
        project_root: Option<PathBuf>,
        worktree_roots: Vec<PathBuf>,
        worktree_home: Option<PathBuf>,
        refresh_state: ProducerRefreshState,
        last_message_sweep: Option<(jiff::Timestamp, jiff::Timestamp)>,
    }

    impl WarmPassFixture {
        fn new() -> Self {
            let (tempdir, paths, runtime) = workspace();
            let (
                frame,
                workspace,
                project_root,
                worktree_roots,
                worktree_home,
                refresh_state,
                last_message_sweep,
            ) = in_offline_pinned_env(tempdir.path(), || {
                let frame = seed_scale_room(
                    &paths,
                    &runtime,
                    ScaleRoom {
                        agents: AGENTS,
                        panes: PANES,
                        ended_sessions: 0,
                        orphan_contexts: 0,
                    },
                )
                .expect("scale room");
                let now = jiff::Timestamp::now();
                let now_ms = rimz::utils::time::unix_now_ms();
                seed_logged_in_accounts(&runtime, now_ms);
                seed_rate_limits(&runtime, now, now_ms);
                seed_pr_state(&runtime, &frame, now_ms);
                seed_spending(&runtime, None, &[], None, now_ms);
                let store = rimz::Store::open(paths.clone(), runtime.clone()).expect("store");
                let base = store.snapshot().expect("snapshot");
                let workspace = enrich_workspace(
                    base,
                    Some(&frame),
                    &paths,
                    &runtime,
                    Some(&store),
                    FoldOpts {
                        producing: false,
                        fresh_roots: None,
                        config: None,
                        lanes: None,
                        agent_projection: Default::default(),
                    },
                    &rimz::diag::DiagSink::disabled(),
                );
                let projected = project_local(workspace.clone(), Some(&frame), None);
                let project_root = projected.project_root.clone();
                let worktree_roots = projected.worktree_roots.clone();
                let worktree_home = projected.worktree_home.clone();
                seed_spending(
                    &runtime,
                    project_root.as_deref(),
                    &worktree_roots,
                    worktree_home.as_deref(),
                    rimz::utils::time::unix_now_ms(),
                );
                let mut refresh_state = ProducerRefreshState::default();
                let mut last_message_sweep = None;
                refresh_producer_caches(
                    workspace.clone(),
                    Some(&frame),
                    &paths,
                    &runtime,
                    &rimz::diag::DiagSink::disabled(),
                    &mut refresh_state,
                )
                .expect("warm-up refresh");
                refresh_state.wait_for_pr_refresh();
                let pr_state_bytes = std::fs::read(runtime.lane_path("pr-state.json"))
                    .expect("read post-warm pr-state.json");
                let pr_state: serde_json::Value =
                    serde_json::from_slice(&pr_state_bytes).expect("parse post-warm pr-state.json");
                assert_eq!(
                    pr_state["states"].as_object().map(serde_json::Map::len),
                    Some(PANES),
                    "warm-up must keep seeded PR states"
                );
                assert_eq!(
                    pr_state["branch_ci"].as_object().map(serde_json::Map::len),
                    Some(PANES),
                    "warm-up must keep seeded branch CI"
                );
                assert_eq!(
                    pr_state["path_repos"].as_object().map(serde_json::Map::len),
                    Some(PANES),
                    "warm-up must keep seeded path repos"
                );
                let zoned = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
                rimz::sidebar_pane::app::fire_timers(
                    &runtime,
                    MuxName::Zellij,
                    &zoned,
                    &mut last_message_sweep,
                );
                (
                    frame,
                    workspace,
                    project_root,
                    worktree_roots,
                    worktree_home,
                    refresh_state,
                    last_message_sweep,
                )
            });
            Self {
                tempdir,
                paths,
                runtime,
                frame,
                workspace,
                project_root,
                worktree_roots,
                worktree_home,
                refresh_state,
                last_message_sweep,
            }
        }
    }

    fn seed_logged_in_accounts(runtime: &rimz::RuntimePaths, now_ms: u64) {
        let mut logins = BTreeMap::new();
        for kind in rimz::agents::known_kinds() {
            let login_key = LoginKey::default_for(AgentKind::new_unchecked(kind));
            let record = if kind == "claude" {
                ProviderRecord {
                    probed_at_ms: now_ms,
                    ok: true,
                    account: Some(AgentAccount {
                        plan: Some("max_5x".to_owned()),
                        account_id: Some("acct-bench".to_owned()),
                        metered: Some(true),
                        version: Some("2.0.0".to_owned()),
                        ..Default::default()
                    }),
                    login: Some(RecordedLogin::LoggedIn),
                    login_at_ms: Some(now_ms),
                    ..Default::default()
                }
            } else {
                ProviderRecord {
                    probed_at_ms: now_ms,
                    ok: true,
                    account: Some(AgentAccount {
                        version: Some("2.0.0".to_owned()),
                        ..Default::default()
                    }),
                    login: Some(RecordedLogin::LoggedOut),
                    login_at_ms: Some(now_ms),
                    ..Default::default()
                }
            };
            logins.insert(login_key, record);
        }
        let cache = AccountsCache { logins };
        std::fs::write(
            runtime.shared_accounts_path(),
            serde_json::to_vec(&cache).expect("accounts json"),
        )
        .expect("write accounts cache");
    }

    fn seed_rate_limits(runtime: &rimz::RuntimePaths, now: jiff::Timestamp, now_ms: u64) {
        let resets_at = now
            .checked_add(jiff::SignedDuration::from_secs(2 * 3600))
            .expect("future reset");
        let login = LoginKey::default_for(AgentKind::new_unchecked("claude"));
        let key = AccountUsageKey::new(login, ProviderAccountScope::KindWide);
        let mut entries = BTreeMap::new();
        entries.insert(
            key,
            RateLimitCacheEntry {
                scope: ProviderAccountScope::KindWide,
                account_key: Some("acct-bench".to_owned()),
                limits: AgentRateLimits {
                    windows: vec![RateLimitWindow {
                        used_percentage: Some(42),
                        resets_at: Some(resets_at),
                        duration_mins: Some(300),
                        observed_at: Some(now),
                        source: WindowSource::Authoritative,
                        ..Default::default()
                    }],
                },
                ..Default::default()
            },
        );
        let cache = RateLimitsCache {
            version: RateLimitsCache::default().version,
            refreshed_at_ms: now_ms,
            entries,
        };
        let path = RateLimitsCache::shared_path(runtime);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("rate limits parent");
        }
        std::fs::write(&path, serde_json::to_vec(&cache).expect("rate limits json"))
            .expect("write rate limits");
        assert_eq!(read_rate_limits_cache(&path).entries.len(), 1);
    }

    fn seed_pr_state(
        runtime: &rimz::RuntimePaths,
        frame: &rimz::sidebar::frame::PaneFrame,
        now_ms: u64,
    ) {
        let mut path_repos = serde_json::Map::new();
        let mut branch_ci = serde_json::Map::new();
        let mut states = serde_json::Map::new();
        for (index, pane) in frame.to_pane_refs().into_iter().enumerate() {
            let cwd = pane.cwd.unwrap_or_else(|| format!("/tmp/bench-wt-{index}"));
            path_repos.insert(cwd.clone(), serde_json::json!("org/repo"));
            branch_ci.insert(cwd.clone(), serde_json::json!("passing"));
            let pr = serde_json::json!({
                "number": 1000 + index,
                "url": format!("https://example.test/org/repo/pull/{}", 1000 + index),
                "state": "open",
                "ci": "passing",
                "ci_sha": format!("{index:040x}"),
                "open": {
                    "head": format!("{index:040x}"),
                    "mergeability": {
                        "state": "mergeable",
                        "head": format!("{index:040x}")
                    }
                }
            });
            states.insert(cwd, pr);
        }
        let payload = serde_json::json!({
            "states": states,
            "branch_ci": branch_ci,
            "branches": {},
            "repos": { "org/repo": { "ok": true, "refreshed_at_ms": now_ms } },
            "path_repos": path_repos,
        });
        let path = runtime.lane_path("pr-state.json");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("pr state parent");
        }
        std::fs::write(&path, serde_json::to_vec(&payload).expect("pr state json"))
            .expect("write pr state");
    }

    fn seed_spending(
        runtime: &rimz::RuntimePaths,
        project_root: Option<&std::path::Path>,
        worktree_roots: &[PathBuf],
        worktree_home: Option<&std::path::Path>,
        now_ms: u64,
    ) {
        let now_secs = now_ms / 1000;
        let day_cutoff_secs = local_day_start_secs(now_secs, None).expect("local day start");
        let month_cutoff_secs = utc_month_start_secs(now_secs).expect("utc month start");
        let today = local_day_index(now_secs, Some("UTC")).expect("utc day index");
        let provider_path = runtime.shared_provider_spending_path();
        assert!(
            write_provider_spending_cache(
                &provider_path,
                &ProviderSpendingCache {
                    refreshed_at_ms: now_ms,
                    day_cutoff_secs,
                    month_cutoff_secs,
                    timezone: "UTC".into(),
                    chart: ChartSpend {
                        today,
                        ..Default::default()
                    },
                    spending: Spending::default(),
                    ..Default::default()
                },
            ),
            "write provider spending cache"
        );
        assert!(
            read_provider_spending_cache(&provider_path).is_fresh(now_ms),
            "seeded provider spending cache must be fresh"
        );
        let scope = SpendScope::for_workspace(project_root, worktree_roots, worktree_home);
        if !scope.is_empty() {
            let scope_hash = scope.hash();
            let ws_path = runtime.workspace_spending_path(&scope_hash);
            write_workspace_spending_cache(
                &ws_path,
                &WorkspaceSpendingCache {
                    refreshed_at_ms: now_ms,
                    scope_hash: scope_hash.clone(),
                    day_cutoff_secs,
                    ..Default::default()
                },
            );
            assert!(
                read_workspace_spending_cache(&ws_path).is_fresh(now_ms, &scope_hash),
                "seeded workspace spending cache must be fresh"
            );
        }
    }

    #[divan::bench(sample_count = 10, sample_size = 1, skip_ext_time)]
    fn warm_pass(bencher: Bencher) {
        let mut allocs = (0usize, 0usize);
        let mut rate_limit_publishes = 0u64;
        let mut ci_source_decodes = 0u64;
        let mut seat_policy_loads = 0u64;
        let mut apply_machine_config = 0u64;
        bencher
            .with_inputs(WarmPassFixture::new)
            .bench_local_refs(|fixture| {
                let now_ms = rimz::utils::time::unix_now_ms();
                if !read_provider_spending_cache(&fixture.runtime.shared_provider_spending_path())
                    .is_fresh(now_ms)
                {
                    seed_spending(
                        &fixture.runtime,
                        fixture.project_root.as_deref(),
                        &fixture.worktree_roots,
                        fixture.worktree_home.as_deref(),
                        now_ms,
                    );
                }
                let counters = thread_counters();
                let workspace = fixture.workspace.clone();
                let zoned = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
                let before_rl = counters.get(Counter::RateLimitPublish);
                let before_sp = counters.get(Counter::SeatPolicyLoad);
                let before_amc = counters.get(Counter::ApplyMachineConfig);
                let mut before_ci = 0usize;
                let mut after_ci = 0usize;
                allocs = in_offline_pinned_env(fixture.tempdir.path(), || {
                    counted(|| {
                        refresh_producer_caches(
                            workspace,
                            Some(&fixture.frame),
                            &fixture.paths,
                            &fixture.runtime,
                            &rimz::diag::DiagSink::disabled(),
                            &mut fixture.refresh_state,
                        )
                        .expect("warm refresh");
                        before_ci = rimz::testkit::lane_cache_read_counts().1;
                        rimz::sidebar_pane::app::fire_timers(
                            &fixture.runtime,
                            MuxName::Zellij,
                            &zoned,
                            &mut fixture.last_message_sweep,
                        );
                        after_ci = rimz::testkit::lane_cache_read_counts().1;
                    })
                });
                rate_limit_publishes = counters.get(Counter::RateLimitPublish) - before_rl;
                ci_source_decodes = (after_ci - before_ci) as u64;
                seat_policy_loads = counters.get(Counter::SeatPolicyLoad) - before_sp;
                apply_machine_config = counters.get(Counter::ApplyMachineConfig) - before_amc;
            });
        writeln!(
            std::io::stderr(),
            "refresh_tick warm_pass: agents={AGENTS} panes={PANES} allocations={} bytes={} rate_limit_publishes={rate_limit_publishes} ci_source_decodes={ci_source_decodes} seat_policy_loads={seat_policy_loads} apply_machine_config={apply_machine_config}",
            allocs.0,
            allocs.1
        )
        .expect("refresh_tick figures");
    }

    struct SeatPolicyFixture {
        tempdir: TempDir,
        config: std::sync::Arc<MachineConfig>,
        project_root: Option<PathBuf>,
        profiles: usize,
        subagents: usize,
        teams: usize,
    }

    impl SeatPolicyFixture {
        fn new(kind: &str) -> Self {
            let tempdir = TempDir::new().expect("tempdir");
            let rimz_home = tempdir.path().join("rimz");
            let project_root = tempdir.path().join("project");
            std::fs::create_dir_all(&rimz_home).expect("rimz home");
            std::fs::create_dir_all(&project_root).expect("project root");
            if kind != "bench_default" {
                seed_real_shaped_definitions(&rimz_home);
            }
            if kind == "real_shaped_trusted_repo" {
                let repo_rimz = project_root.join(".rimz");
                std::fs::create_dir_all(&repo_rimz).expect("repo rimz");
                std::fs::write(
                    repo_rimz.join("config.toml"),
                    "[tasks.check]\nkind = \"shell\"\nargs = [\"true\"]\ntimeout = \"5m\"\ncron = \"0 * * * *\"\n",
                )
                .expect("write repo config");
            }
            let config = in_offline_pinned_env(tempdir.path(), || {
                if kind == "real_shaped_trusted_repo" {
                    rimz::trust::grant(&project_root).expect("grant trust");
                }
                MachineConfig::load_lenient()
            });
            assert!(
                config.notices.definition_errors.is_empty(),
                "fixture definition errors: {:?}",
                config.notices.definition_errors
            );
            assert!(
                config.notices.failed_definitions.is_empty(),
                "fixture failed definitions: {:?}",
                config.notices.failed_definitions
            );
            let profiles = config.agents.profiles.0.len();
            let subagents = config.subagents.profiles.0.len();
            let teams = config.agents.teams.0.len();
            Self {
                tempdir,
                config,
                project_root: Some(project_root),
                profiles,
                subagents,
                teams,
            }
        }
    }

    fn seed_real_shaped_definitions(rimz_home: &std::path::Path) {
        let traits_dir = rimz_home.join("traits");
        let agents_dir = rimz_home.join("agents");
        let subagents_dir = rimz_home.join("subagents");
        let teams_dir = rimz_home.join("teams");
        for dir in [&traits_dir, &agents_dir, &subagents_dir, &teams_dir] {
            std::fs::create_dir_all(dir).expect("definition dir");
        }
        let trait_body = "T".repeat(1_800);
        for index in 0..16 {
            std::fs::write(
                traits_dir.join(format!("trait-{index}.md")),
                format!("Trait {index}.\n\n{trait_body}\n"),
            )
            .expect("write trait");
        }
        std::fs::write(
            agents_dir.join("claude.md"),
            "---\ndescription: Foundation.\n---\nBase.\n",
        )
        .expect("write claude foundation");
        let agent_body = "A".repeat(4_800);
        for index in 0..47 {
            let trait_name = format!("trait-{}", index % 16);
            std::fs::write(
                agents_dir.join(format!("agent-{index}.md")),
                format!(
                    "---\ndescription: Bench agent {index}.\nharness: claude\ntools: [Bash]\ntraits: [{trait_name}]\n---\nAgent {index} ${{traits}}\n\n{agent_body}\n"
                ),
            )
            .expect("write agent");
        }
        let subagent_body = "S".repeat(3_600);
        for index in 0..19 {
            std::fs::write(
                subagents_dir.join(format!("subagent-{index}.md")),
                format!(
                    "---\ndescription: Bench subagent {index}.\nharness: claude\ntools: [Bash]\n---\nSubagent {index}.\n\n{subagent_body}\n"
                ),
            )
            .expect("write subagent");
        }
        let team_body = "M".repeat(6_000);
        for index in 0..10 {
            let base = (index * 4) % 47;
            let content = format!(
                "---\ndescription: Bench team {index}.\nleader: lead\nstages: [Plan, Implement, Review, Verify]\nroles:\n  - profile: agent-{}\n    role: lead\n    owns: [Plan]\n  - profile: agent-{}\n    role: worker\n    owns: [Implement]\n  - profile: agent-{}\n    role: reviewer\n    owns: [Review]\n  - profile: agent-{}\n    role: verifier\n    owns: [Verify]\n---\nTeam {index}.\n\n{team_body}\n",
                base,
                (base + 1) % 47,
                (base + 2) % 47,
                (base + 3) % 47,
            );
            std::fs::write(teams_dir.join(format!("team-{index}.md")), content)
                .expect("write team");
        }
    }

    #[divan::bench(
        args = ["bench_default", "real_shaped_no_repo", "real_shaped_trusted_repo"],
        sample_count = 10,
        sample_size = 1,
        skip_ext_time
    )]
    fn seat_policy_load(bencher: Bencher, kind: &str) {
        let mut allocs = (0usize, 0usize);
        let mut shape = (0usize, 0usize, 0usize);
        bencher
            .with_inputs(|| SeatPolicyFixture::new(kind))
            .bench_local_refs(|fixture| {
                shape = (fixture.profiles, fixture.subagents, fixture.teams);
                allocs = in_offline_pinned_env(fixture.tempdir.path(), || {
                    counted(|| {
                        divan::black_box(SeatPolicy::load(
                            &fixture.config,
                            fixture.project_root.as_deref(),
                        ));
                    })
                });
            });
        writeln!(
            std::io::stderr(),
            "seat_policy_load fixture={kind}: profiles={} subagents={} teams={} allocations={} bytes={}",
            shape.0,
            shape.1,
            shape.2,
            allocs.0,
            allocs.1
        )
        .expect("seat_policy_load figures");
    }

    #[divan::bench(
        args = ["bench_default", "real_shaped_no_repo", "real_shaped_trusted_repo"],
        sample_count = 10,
        sample_size = 1,
        skip_ext_time
    )]
    fn seat_policy_load_warm(bencher: Bencher, kind: &str) {
        let mut allocs = (0usize, 0usize);
        let mut shape = (0usize, 0usize, 0usize);
        let mut seat_policy_loads = 0u64;
        bencher
            .with_inputs(|| {
                let fixture = SeatPolicyFixture::new(kind);
                let mut memo = SeatPolicyMemo::default();
                in_offline_pinned_env(fixture.tempdir.path(), || {
                    divan::black_box(memo.load(&fixture.config, fixture.project_root.as_deref()));
                });
                (fixture, memo)
            })
            .bench_local_refs(|(fixture, memo)| {
                shape = (fixture.profiles, fixture.subagents, fixture.teams);
                let counters = thread_counters();
                let before_sp = counters.get(Counter::SeatPolicyLoad);
                allocs = in_offline_pinned_env(fixture.tempdir.path(), || {
                    counted(|| {
                        divan::black_box(
                            memo.load(&fixture.config, fixture.project_root.as_deref()),
                        );
                    })
                });
                seat_policy_loads = counters.get(Counter::SeatPolicyLoad) - before_sp;
                assert_eq!(seat_policy_loads, 0, "warm seat policy load must hit memo");
            });
        writeln!(
            std::io::stderr(),
            "seat_policy_load_warm fixture={kind}: profiles={} subagents={} teams={} allocations={} bytes={} seat_policy_loads={seat_policy_loads}",
            shape.0,
            shape.1,
            shape.2,
            allocs.0,
            allocs.1
        )
        .expect("seat_policy_load_warm figures");
    }
}
