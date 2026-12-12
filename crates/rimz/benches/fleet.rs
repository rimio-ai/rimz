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
