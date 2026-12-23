use super::*;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Barrier};

#[test]
fn request_rejects_relative_paths_and_normalizes_absolute_roots() {
    let runtime = RuntimePaths::under(
        WorkspaceId::from_project_root(Path::new("/tmp/project")),
        Path::new("/tmp/rimz-spending-service-test"),
    )
    .unwrap();
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/project"));
    let invalid = SpendingServiceRequest::workspace(
        workspace_id.clone(),
        Some(PathBuf::from("relative")),
        Vec::new(),
        None,
        HashMap::new(),
        HeadlineSpec::default(),
    )
    .with_namespace(namespace.clone());
    assert_eq!(
        invalid.validate(&namespace).unwrap_err().code,
        SpendingServiceErrorCode::InvalidPath
    );

    let valid = SpendingServiceRequest::workspace(
        workspace_id,
        Some(PathBuf::from("/tmp/a/../project")),
        vec![PathBuf::from("/tmp/project/./worktree")],
        None,
        HashMap::new(),
        HeadlineSpec::default(),
    )
    .with_namespace(namespace.clone())
    .validate(&namespace)
    .unwrap();
    assert_eq!(valid.project_root, Some(PathBuf::from("/tmp/project")));
    assert_eq!(
        valid.worktree_roots,
        vec![PathBuf::from("/tmp/project/worktree")]
    );

    let mut wrong_protocol =
        SpendingServiceRequest::global(HeadlineSpec::default()).with_namespace(namespace.clone());
    wrong_protocol.protocol_version += 1;
    assert_eq!(
        wrong_protocol.validate(&namespace).unwrap_err().code,
        SpendingServiceErrorCode::VersionMismatch
    );
    let mut wrong_cache =
        SpendingServiceRequest::global(HeadlineSpec::default()).with_namespace(namespace.clone());
    wrong_cache.cache_version += 1;
    assert_eq!(
        wrong_cache.validate(&namespace).unwrap_err().code,
        SpendingServiceErrorCode::VersionMismatch
    );
    let mut wrong_provider =
        SpendingServiceRequest::global(HeadlineSpec::default()).with_namespace(namespace.clone());
    wrong_provider.provider_version += 1;
    assert_eq!(
        wrong_provider.validate(&namespace).unwrap_err().code,
        SpendingServiceErrorCode::VersionMismatch
    );
    let mut wrong_workspace =
        SpendingServiceRequest::global(HeadlineSpec::default()).with_namespace(namespace.clone());
    wrong_workspace.workspace_version += 1;
    assert_eq!(
        wrong_workspace.validate(&namespace).unwrap_err().code,
        SpendingServiceErrorCode::VersionMismatch
    );
    let other_namespace = SpendingServiceNamespace::from_declarations(
        Path::new("/tmp/other-state/rimz/shared"),
        Vec::new(),
    );
    assert_eq!(
        SpendingServiceRequest::global(HeadlineSpec::default())
            .with_namespace(namespace.clone())
            .validate(&other_namespace)
            .unwrap_err()
            .code,
        SpendingServiceErrorCode::NamespaceMismatch
    );
    assert_eq!(
        SpendingServiceRequest::global(HeadlineSpec::default())
            .validate(&namespace)
            .unwrap_err()
            .code,
        SpendingServiceErrorCode::NamespaceMismatch
    );
}

#[test]
fn admit_connection_rejects_malformed_workspace_id_without_panicking() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let owner_runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    owner_runtime.ensure_dirs().unwrap();
    let namespace = SpendingServiceNamespace::for_runtime(&owner_runtime);

    for malformed in ["ws_12", "not-a-workspace", "ws_zzzzzzzzzzzzzzzzzzzzzzzz"] {
        let mut payload = serde_json::to_value(
            SpendingServiceRequest::global(HeadlineSpec::default())
                .with_namespace(namespace.clone()),
        )
        .unwrap();
        payload["workspace_id"] = serde_json::json!(malformed);

        let (sender, receiver) = mpsc::sync_channel(1);
        let busy = Arc::new(AtomicBool::new(false));
        let (mut client, server) = UnixStream::pair().unwrap();
        let line = format!("{}\n", serde_json::to_string(&payload).unwrap());
        let reply = std::thread::scope(|scope| {
            let client_handle = scope.spawn(move || {
                client.write_all(line.as_bytes()).unwrap();
                client.flush().unwrap();
                read_json_line::<SpendingServiceFrame>(&mut BufReader::new(client))
            });
            admit_connection(server, &owner_runtime, &namespace, &sender, &busy).unwrap();
            client_handle.join().unwrap()
        })
        .unwrap();
        let SpendingServiceFrame::Error(failure) = reply else {
            panic!("malformed workspace_id {malformed} must fail admission");
        };
        assert_eq!(failure.code, SpendingServiceErrorCode::InvalidRequest);
        assert!(receiver.try_recv().is_err());
        assert!(!busy.load(Ordering::Acquire));

        let request: SpendingServiceRequest = serde_json::from_value(payload).unwrap();
        assert_eq!(
            request.validate(&namespace).unwrap_err().code,
            SpendingServiceErrorCode::InvalidRequest,
            "validate must reject malformed workspace_id {malformed}"
        );
    }
}

#[test]
fn framed_protocol_round_trips_result() {
    let frame = SpendingServiceFrame::Complete(Box::default());
    let mut bytes = Vec::new();
    write_json_line(&mut bytes, &frame).unwrap();
    let decoded: SpendingServiceFrame =
        read_json_line(&mut BufReader::new(bytes.as_slice())).unwrap();
    assert!(matches!(decoded, SpendingServiceFrame::Complete(_)));
}

#[test]
fn write_json_line_buffers_large_frames() {
    #[derive(Default)]
    struct CountingWriter {
        bytes: Vec<u8>,
        writes: usize,
    }

    impl Write for CountingWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let message = "\\\"\n".repeat(WRITE_BUFFER_BYTES);
    let frame = SpendingServiceFrame::Error(SpendingServiceFailure::new(
        SpendingServiceErrorCode::Internal,
        message.clone(),
    ));
    let mut writer = CountingWriter::default();

    write_json_line(&mut writer, &frame).unwrap();

    let mut expected = serde_json::to_vec(&frame).unwrap();
    expected.push(b'\n');
    assert_eq!(writer.bytes, expected);
    assert!(writer.bytes.len() > WRITE_BUFFER_BYTES * 3);
    assert!(
        writer.writes <= writer.bytes.len() / WRITE_BUFFER_BYTES + 2,
        "{} writes for {} encoded bytes",
        writer.writes,
        writer.bytes.len()
    );
    let decoded: SpendingServiceFrame =
        read_json_line(&mut BufReader::new(writer.bytes.as_slice())).unwrap();
    let SpendingServiceFrame::Error(decoded) = decoded else {
        panic!("large error frame changed variants");
    };
    assert_eq!(decoded.code, SpendingServiceErrorCode::Internal);
    assert_eq!(decoded.message, message);
}

#[test]
fn namespace_tracks_sorted_canonical_source_declarations() {
    let copilot_a =
        super::super::SpendingSourceTree::new("/home/a/.copilot/session-state", "*/events.jsonl")
            .map(|tree| super::super::SpendingSource::group(vec![tree]))
            .unwrap()
            .fingerprint();
    let copilot_b =
        super::super::SpendingSourceTree::new("/home/b/.copilot/session-state", "*/events.jsonl")
            .map(|tree| super::super::SpendingSource::group(vec![tree]))
            .unwrap()
            .fingerprint();
    let grok_a =
        super::super::SpendingSourceTree::new("/home/a/.grok/agent-host/sessions", "*/usage.json")
            .map(|tree| super::super::SpendingSource::group(vec![tree]))
            .unwrap()
            .fingerprint();
    let grok_b =
        super::super::SpendingSourceTree::new("/home/b/.grok/agent-host/sessions", "*/usage.json")
            .map(|tree| super::super::SpendingSource::group(vec![tree]))
            .unwrap()
            .fingerprint();
    let plugin = super::super::SpendingSourceTree::new("/plugins/history", "**/*.jsonl")
        .map(|tree| super::super::SpendingSource::group(vec![tree]))
        .unwrap()
        .fingerprint();
    let base = SpendingServiceNamespace::from_declarations(
        Path::new("/state-a/rimz/shared"),
        vec![
            ("copilot@default".to_owned(), copilot_a.clone()),
            ("grok@default".to_owned(), grok_a.clone()),
            ("plugin@default".to_owned(), plugin.clone()),
        ],
    );
    let reordered = SpendingServiceNamespace::from_declarations(
        Path::new("/state-a/rimz/./shared"),
        vec![
            ("plugin@default".to_owned(), plugin.clone()),
            ("grok@default".to_owned(), grok_a.clone()),
            ("copilot@default".to_owned(), copilot_a.clone()),
        ],
    );
    let other_state = SpendingServiceNamespace::from_declarations(
        Path::new("/state-b/rimz/shared"),
        vec![
            ("copilot@default".to_owned(), copilot_a.clone()),
            ("grok@default".to_owned(), grok_a.clone()),
            ("plugin@default".to_owned(), plugin.clone()),
        ],
    );
    let other_copilot_root = SpendingServiceNamespace::from_declarations(
        Path::new("/state-a/rimz/shared"),
        vec![
            ("copilot@default".to_owned(), copilot_b),
            ("grok@default".to_owned(), grok_a.clone()),
            ("plugin@default".to_owned(), plugin.clone()),
        ],
    );
    let other_grok_root = SpendingServiceNamespace::from_declarations(
        Path::new("/state-a/rimz/shared"),
        vec![
            ("copilot@default".to_owned(), copilot_a.clone()),
            ("grok@default".to_owned(), grok_b),
            ("plugin@default".to_owned(), plugin.clone()),
        ],
    );
    let other_plugin = SpendingServiceNamespace::from_declarations(
        Path::new("/state-a/rimz/shared"),
        vec![
            ("copilot@default".to_owned(), copilot_a),
            ("grok@default".to_owned(), grok_a),
            ("plugin@default".to_owned(), [plugin, vec![1]].concat()),
        ],
    );

    assert_eq!(base, reordered);
    assert_ne!(base, other_state);
    assert_ne!(base, other_copilot_root);
    assert_ne!(base, other_grok_root);
    assert_ne!(base, other_plugin);
    let default = SpendingServiceNamespace::from_declarations(
        Path::new("/state-a/rimz/shared"),
        vec![("claude@default".to_owned(), vec![1])],
    );
    let named = SpendingServiceNamespace::from_declarations(
        Path::new("/state-a/rimz/shared"),
        vec![("claude@work".to_owned(), vec![1])],
    );
    assert_ne!(default, named);
}

fn spending_fixture() -> (
    tempfile::TempDir,
    RuntimePaths,
    SpendingServiceRequest,
    super::super::DiscoverSpendingFilesOverride,
) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace_id = WorkspaceId::from_project_root(&project);
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = super::super::unix_secs_now();
    let tod = now_secs % 86_400;
    std::fs::write(
        &transcript,
        format!(
            r#"{{"timestamp":"{}T{:02}:{:02}:{:02}.000Z","cwd":"{}","costUSD":2.5,"requestId":"req-service","message":{{"id":"msg-service","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#,
            super::super::utc_date(now_secs),
            tod / 3_600,
            (tod % 3_600) / 60,
            tod % 60,
            project.display()
        ),
    )
    .unwrap();
    let _discovery = super::super::override_discovered_spending_files_for_test(vec![
        super::super::SpendingFile {
            adapter: crate::agents::definition_by_kind("claude").unwrap(),
            login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                "claude",
            )),
            path: transcript.clone(),
        },
    ]);
    let request = SpendingServiceRequest::workspace(
        workspace_id,
        Some(project.clone()),
        Vec::new(),
        None,
        HashMap::from([(transcript, project.clone())]),
        HeadlineSpec::default(),
    );
    (dir, runtime, request, _discovery)
}

#[test]
fn framed_service_matches_direct_global_and_workspace_aggregation() {
    let (_dir, runtime, request, _discovery) = spending_fixture();

    let mut direct_walker = SpendingWalker::new();
    let mut ignore_progress = |_| {};
    let direct = super::super::engine::serve_request(
        &mut direct_walker,
        &runtime,
        &request,
        &mut ignore_progress,
    );
    std::fs::remove_file(runtime.shared_provider_spending_path()).unwrap();
    let scope = super::super::SpendScope::from_roots(request.project_root.as_deref(), &[]);
    std::fs::remove_file(runtime.workspace_spending_path(&scope.hash())).unwrap();

    let (sender, receiver) = mpsc::sync_channel(1);
    let busy = Arc::new(AtomicBool::new(false));
    let mut service_walker = SpendingWalker::new();
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let wire_request = request.clone().with_namespace(namespace.clone());
    let (client, server) = UnixStream::pair().unwrap();
    let actual = std::thread::scope(|scope| {
        let client = scope.spawn(|| transact(client, &wire_request));
        admit_connection(server, &runtime, &namespace, &sender, &busy).unwrap();
        let admitted = receiver.try_recv();
        assert!(admitted.is_ok(), "idle walker must receive stale work");
        let admitted = admitted.unwrap();
        assert!(
            busy.load(Ordering::Acquire),
            "admission must claim the walker"
        );
        fulfil_request(admitted, &mut service_walker).unwrap();
        assert!(
            !busy.load(Ordering::Acquire),
            "reply must release the walker"
        );
        client.join().unwrap()
    });
    assert!(actual.is_ok(), "admitted request must complete: {actual:?}");
    let actual = actual.unwrap();

    assert_eq!(actual.provider.spending, direct.provider.spending);
    assert_eq!(actual.provider.days, direct.provider.days);
    assert_eq!(actual.provider.chart, direct.provider.chart);
    assert_eq!(actual.workspace.tally, direct.workspace.tally);
    assert!((actual.workspace.tally.year.usd - 2.5).abs() < 1e-9);
}

#[test]
fn walk_panic_replies_internal_and_resets_walker() {
    let (_dir, runtime, request, _discovery) = spending_fixture();
    let mut walker = SpendingWalker::new();
    let busy = Arc::new(AtomicBool::new(false));
    let fulfil = |walker: &mut SpendingWalker| {
        assert!(!busy.swap(true, Ordering::AcqRel));
        let (client, server) = UnixStream::pair().unwrap();
        let _keep_peer_open_until_client_writes = server.try_clone().unwrap();
        std::thread::scope(|scope| {
            let client = scope.spawn(|| transact(client, &request));
            fulfil_request(
                AdmittedRequest {
                    stream: server,
                    runtime: runtime.clone(),
                    request: request.clone(),
                    _claim: WalkerClaim(Arc::clone(&busy)),
                },
                walker,
            )
            .unwrap();
            client.join().unwrap()
        })
    };
    super::super::panic_after_next_refresh_for_test();
    let error = fulfil(&mut walker).unwrap_err();
    assert!(matches!(
        error,
        SpendingServiceClientError::Service(SpendingServiceFailure {
            code: SpendingServiceErrorCode::Internal,
            ..
        })
    ));
    assert!(
        walker.cache.files.is_empty(),
        "panic must replace the walker"
    );
    assert!(walker.memo.is_none());
    assert!(
        !busy.load(Ordering::Acquire),
        "panic reply must release the walker"
    );
    std::fs::remove_file(runtime.shared_provider_spending_path()).unwrap();
    let next = fulfil(&mut walker)
        .unwrap_or_else(|error| panic!("reset walker must serve the next request: {error:?}"));
    assert!((next.workspace.tally.year.usd - 2.5).abs() < 1e-9);
    assert!(!busy.load(Ordering::Acquire));
}

#[cfg(target_os = "linux")]
#[test]
fn sequential_requests_reuse_service_and_walker_threads() {
    let (_dir, runtime, service_request, _discovery) = spending_fixture();
    let threads = || {
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .map(|task| task.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = threads();
    let first = request(
        &runtime,
        service_request.clone(),
        SpendingServiceStartup::HostEligible,
    )
    .unwrap();
    assert!((first.workspace.tally.year.usd - 2.5).abs() < 1e-9);
    let parse_worker_exit_deadline = std::time::Instant::now() + Duration::from_secs(30);
    let after_first = loop {
        let threads = threads();
        if threads.len() == before.len() + 2
            || std::time::Instant::now() >= parse_worker_exit_deadline
        {
            break threads;
        }
        std::thread::yield_now();
    };
    assert_eq!(
        after_first.len(),
        before.len() + 2,
        "one service and one walker thread"
    );
    let walker_threads = std::fs::read_dir("/proc/self/task")
        .unwrap()
        .filter(|task| {
            std::fs::read_to_string(task.as_ref().unwrap().path().join("comm"))
                .unwrap()
                .trim()
                == "rimz-spending-w"
        })
        .count();
    assert_eq!(walker_threads, 1, "owner has one lifetime walker");
    for _ in 0..4 {
        std::fs::remove_file(runtime.shared_provider_spending_path()).unwrap();
        assert!(super::super::engine::fresh_publication(&runtime, &service_request).is_none());
        let claim_release_deadline = std::time::Instant::now() + Duration::from_secs(30);
        let caches = loop {
            match request(
                &runtime,
                service_request.clone(),
                SpendingServiceStartup::HostEligible,
            ) {
                Err(SpendingServiceClientError::Service(SpendingServiceFailure {
                    code: SpendingServiceErrorCode::Busy,
                    ..
                })) if std::time::Instant::now() < claim_release_deadline => {
                    std::thread::yield_now()
                }
                reply => break reply.unwrap(),
            }
        };
        assert!((caches.workspace.tally.year.usd - 2.5).abs() < 1e-9);
    }
    assert_eq!(threads(), after_first, "requests reuse the same threads");
}

#[test]
fn failed_reply_releases_walker() {
    let (_dir, runtime, request, _discovery) = spending_fixture();
    let (client, server) = UnixStream::pair().unwrap();
    drop(client);
    let busy = Arc::new(AtomicBool::new(true));
    let result = fulfil_request(
        AdmittedRequest {
            stream: server,
            runtime,
            request,
            _claim: WalkerClaim(Arc::clone(&busy)),
        },
        &mut SpendingWalker::new(),
    );
    assert!(result.is_err(), "closed client must fail the reply write");
    assert!(
        !busy.load(Ordering::Acquire),
        "failed reply must release the walker"
    );
}

#[test]
fn concurrent_clients_elect_one_private_socket_owner() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let _discovery = super::super::override_discovered_spending_files_for_test(Vec::new());

    let clients = 6;
    let barrier = Arc::new(Barrier::new(clients));
    let handles = (0..clients)
        .map(|_| {
            let runtime = runtime.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                request(
                    &runtime,
                    SpendingServiceRequest::global(HeadlineSpec::default()),
                    SpendingServiceStartup::HostEligible,
                )
            })
        })
        .collect::<Vec<_>>();
    let mut completed = 0;
    for handle in handles {
        match handle.join().unwrap() {
            Ok(_) => completed += 1,
            Err(SpendingServiceClientError::Service(SpendingServiceFailure {
                code: SpendingServiceErrorCode::Busy,
                ..
            })) => {}
            Err(error) => panic!("unexpected spending service error during election: {error:?}"),
        }
    }
    assert!(
        completed >= 1,
        "at least one electing client must complete its request"
    );

    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let socket = runtime.shared_spending_service_socket_path(
        SPENDING_SERVICE_PROTOCOL_VERSION,
        SPENDING_CACHE_VERSION,
        PROVIDER_SPENDING_VERSION,
        WORKSPACE_SPENDING_VERSION,
        namespace.as_str(),
    );
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(&socket).unwrap().mode() & 0o777, 0o600);
    let owner_lock = runtime.shared_spending_service_owner_lock(
        SPENDING_SERVICE_PROTOCOL_VERSION,
        SPENDING_CACHE_VERSION,
        PROVIDER_SPENDING_VERSION,
        WORKSPACE_SPENDING_VERSION,
        namespace.as_str(),
    );
    assert!(matches!(
        crate::disk::single_flight::coordinate::<()>(&owner_lock, CONNECT_WAIT_STEP, 0, || {
            None
        }),
        crate::disk::single_flight::Coordination::ContentionTimeout
    ));
}

#[test]
fn stale_socket_is_unlinked_only_after_winning_owner_lock() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_shared_dirs().unwrap();
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let socket = runtime.shared_spending_service_socket_path(
        SPENDING_SERVICE_PROTOCOL_VERSION,
        SPENDING_CACHE_VERSION,
        PROVIDER_SPENDING_VERSION,
        WORKSPACE_SPENDING_VERSION,
        namespace.as_str(),
    );
    std::fs::write(&socket, b"stale").unwrap();
    let owner_lock = runtime.shared_spending_service_owner_lock(
        SPENDING_SERVICE_PROTOCOL_VERSION,
        SPENDING_CACHE_VERSION,
        PROVIDER_SPENDING_VERSION,
        WORKSPACE_SPENDING_VERSION,
        namespace.as_str(),
    );
    let held = match crate::disk::single_flight::coordinate::<()>(
        &owner_lock,
        CONNECT_WAIT_STEP,
        0,
        || None,
    ) {
        crate::disk::single_flight::Coordination::Produce(guard) => guard,
        _ => panic!("test owns the lifetime lock"),
    };

    assert!(connect_or_start(&runtime, &namespace, SpendingServiceStartup::HostEligible).is_err());
    assert_eq!(std::fs::read(&socket).unwrap(), b"stale");

    drop(held);
    drop(connect_or_start(&runtime, &namespace, SpendingServiceStartup::HostEligible).unwrap());
    assert!(std::fs::metadata(&socket).unwrap().file_type().is_socket());
}

#[test]
fn busy_walker_returns_immediately_instead_of_queueing() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let request =
        SpendingServiceRequest::global(HeadlineSpec::default()).with_namespace(namespace.clone());
    let (sender, receiver) = mpsc::sync_channel(1);
    let busy = Arc::new(AtomicBool::new(true));
    let (client, server) = UnixStream::pair().unwrap();
    let deadlines = server.try_clone().unwrap();

    let (error, read_timeout, write_timeout, queued) = std::thread::scope(|scope| {
        let client = scope.spawn(|| transact(client, &request));
        admit_connection(server, &runtime, &namespace, &sender, &busy).unwrap();
        let read_timeout = deadlines.read_timeout().unwrap();
        let write_timeout = deadlines.write_timeout().unwrap();
        drop(deadlines);
        let admitted = receiver.try_recv().ok();
        let queued = admitted.is_some();
        drop(admitted);
        (
            client.join().unwrap().unwrap_err(),
            read_timeout,
            write_timeout,
            queued,
        )
    });

    assert!(matches!(
        &error,
        SpendingServiceClientError::Service(SpendingServiceFailure {
            code: SpendingServiceErrorCode::Busy,
            ..
        })
    ));
    assert!(!request_error_is_retryable(&error));
    assert!(!queued, "busy work must never enter the channel");
    assert!(busy.load(Ordering::Acquire));
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert_eq!(read_timeout, Some(CONNECTION_READ_TIMEOUT));
    assert_eq!(write_timeout, Some(REQUEST_TIMEOUT));
}

#[test]
fn fresh_publication_bypasses_busy_walker() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_shared_dirs().unwrap();
    super::super::write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &super::super::ProviderSpendingCache {
            refreshed_at_ms: crate::utils::time::unix_now_ms(),
            day_cutoff_secs: super::super::local_day_start_secs(
                super::super::unix_secs_now(),
                None,
            )
            .unwrap(),
            month_cutoff_secs: super::super::utc_month_start_secs(super::super::unix_secs_now())
                .unwrap(),
            timezone: "UTC".into(),
            chart: super::super::ChartSpend {
                today: (super::super::unix_secs_now() / 86_400) as i64,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let request =
        SpendingServiceRequest::global(HeadlineSpec::default()).with_namespace(namespace.clone());
    let (sender, receiver) = mpsc::sync_channel(1);
    let busy = Arc::new(AtomicBool::new(true));
    let (client, server) = UnixStream::pair().unwrap();

    let caches = std::thread::scope(|scope| {
        let client = scope.spawn(|| transact(client, &request));
        admit_connection(server, &runtime, &namespace, &sender, &busy).unwrap();
        client.join().unwrap()
    });

    assert!(caches.is_ok(), "fresh publication must bypass the walker");
    let caches = caches.unwrap();
    assert!(caches.provider.is_fresh(crate::utils::time::unix_now_ms()));
    assert!(busy.load(Ordering::Acquire));
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
}

#[test]
fn service_election_prepares_shared_dirs_without_workspace_tree() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);

    drop(connect_or_start(&runtime, &namespace, SpendingServiceStartup::HostEligible).unwrap());

    assert!(runtime.shared_root.is_dir());
    assert!(!runtime.root.exists());
}

#[test]
fn one_shot_client_does_not_start_a_service_or_create_directories() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);

    assert!(connect_or_start(&runtime, &namespace, SpendingServiceStartup::OneShot).is_err());
    assert!(!runtime.shared_root.exists());
    assert!(!runtime.root.exists());
}

const PINNED_MIDDAY_UTC: &str = "2026-06-15T12:00:00Z";

fn pin_midday_clock() -> crate::utils::time::ReplayClockGuard {
    crate::utils::time::pin_clock(PINNED_MIDDAY_UTC.parse().unwrap())
}

fn write_fresh_provider(runtime: &RuntimePaths, total_year_usd: f64) {
    assert!(
        crate::utils::time::pinned_clock().is_some(),
        "pin the clock before writing a fresh provider fixture"
    );
    let now_ms = crate::utils::time::unix_now_ms();
    let now_secs = now_ms / 1_000;
    let mut cache = super::super::ProviderSpendingCache {
        refreshed_at_ms: now_ms,
        day_cutoff_secs: super::super::local_day_start_secs(now_secs, Some("UTC")).unwrap(),
        month_cutoff_secs: super::super::utc_month_start_secs(now_secs).unwrap(),
        timezone: "UTC".into(),
        chart: super::super::ChartSpend {
            today: super::super::local_day_index(now_secs, Some("UTC")).unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    cache.spending.total.year.usd = total_year_usd;
    super::super::write_provider_spending_cache(&runtime.shared_provider_spending_path(), &cache);
}

fn write_fresh_workspace(runtime: &RuntimePaths, scope_hash: &str, year_usd: f64) {
    let mut cache = super::super::WorkspaceSpendingCache {
        refreshed_at_ms: crate::utils::time::unix_now_ms(),
        scope_hash: scope_hash.to_owned(),
        ..Default::default()
    };
    cache.tally.year.usd = year_usd;
    super::super::write_workspace_spending_cache(
        &runtime.workspace_spending_path(scope_hash),
        &cache,
    );
}

#[test]
fn fresh_publication_answers_without_listener_or_service_election() {
    let _clock = pin_midday_clock();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace_id = WorkspaceId::from_project_root(&project);
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();

    let scope = super::super::SpendScope::for_workspace(Some(&project), &[], None);
    let scope_hash = scope.hash();
    write_fresh_provider(&runtime, 42.5);
    write_fresh_workspace(&runtime, &scope_hash, 13.25);

    let unnormalized = project.join("sub").join("..").join(".");
    for startup in [
        SpendingServiceStartup::HostEligible,
        SpendingServiceStartup::OneShot,
    ] {
        let global = request(
            &runtime,
            SpendingServiceRequest::global(HeadlineSpec::default()),
            startup,
        )
        .unwrap();
        assert!((global.provider.spending.total.year.usd - 42.5).abs() < 1e-9);
        assert!(global.workspace.tally.is_zero());

        let workspace = request(
            &runtime,
            SpendingServiceRequest::workspace(
                workspace_id.clone(),
                Some(unnormalized.clone()),
                Vec::new(),
                None,
                HashMap::new(),
                HeadlineSpec::default(),
            ),
            startup,
        )
        .unwrap();
        assert!((workspace.provider.spending.total.year.usd - 42.5).abs() < 1e-9);
        assert!((workspace.workspace.tally.year.usd - 13.25).abs() < 1e-9);
    }

    let parses_before = crate::disk::parse_cache::testkit::read_counts().1;
    let warm = request(
        &runtime,
        SpendingServiceRequest::workspace(
            workspace_id.clone(),
            Some(unnormalized),
            Vec::new(),
            None,
            HashMap::new(),
            HeadlineSpec::default(),
        ),
        SpendingServiceStartup::HostEligible,
    )
    .unwrap();
    assert!((warm.workspace.tally.year.usd - 13.25).abs() < 1e-9);
    assert_eq!(
        crate::disk::parse_cache::testkit::read_counts().1 - parses_before,
        0,
        "repeat fresh workspace request must not reparse unchanged publications"
    );

    let invalid = request(
        &runtime,
        SpendingServiceRequest::workspace(
            workspace_id,
            Some(PathBuf::from("relative")),
            Vec::new(),
            None,
            HashMap::new(),
            HeadlineSpec::default(),
        ),
        SpendingServiceStartup::HostEligible,
    )
    .unwrap_err();
    assert!(matches!(
        invalid,
        SpendingServiceClientError::Service(SpendingServiceFailure {
            code: SpendingServiceErrorCode::InvalidPath,
            ..
        })
    ));

    let shared_entries: Vec<_> = std::fs::read_dir(&runtime.shared_root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !shared_entries
            .iter()
            .any(|name| name.starts_with("spending.v")),
        "fresh publication must not create a spending service socket or lock: {shared_entries:?}"
    );
}

#[test]
fn stale_publication_reaches_service_and_refreshes() {
    let (_dir, runtime, service_request, _discovery) = spending_fixture();
    let now_ms = crate::utils::time::unix_now_ms();
    let stale_ms = now_ms.saturating_sub(super::super::SPENDING_TTL.as_millis() as u64 + 1_000);
    let now_secs = now_ms / 1_000;
    super::super::write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &super::super::ProviderSpendingCache {
            refreshed_at_ms: stale_ms,
            day_cutoff_secs: super::super::local_day_start_secs(now_secs, None).unwrap(),
            month_cutoff_secs: super::super::utc_month_start_secs(now_secs).unwrap(),
            timezone: "UTC".into(),
            chart: super::super::ChartSpend {
                today: (now_secs / 86_400) as i64,
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let refreshed = request(
        &runtime,
        service_request.clone(),
        SpendingServiceStartup::HostEligible,
    )
    .unwrap();
    assert!((refreshed.workspace.tally.year.usd - 2.5).abs() < 1e-9);

    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let socket = runtime.shared_spending_service_socket_path(
        SPENDING_SERVICE_PROTOCOL_VERSION,
        SPENDING_CACHE_VERSION,
        PROVIDER_SPENDING_VERSION,
        WORKSPACE_SPENDING_VERSION,
        namespace.as_str(),
    );
    assert!(
        socket.exists(),
        "stale publication must reach and elect the spending service"
    );

    let scope = super::super::SpendScope::for_workspace(
        service_request.project_root.as_deref(),
        &service_request.worktree_roots,
        service_request.worktree_home.as_deref(),
    );
    let sidecar = runtime.workspace_spending_path(&scope.hash());
    std::fs::remove_file(&sidecar).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let rebuilt = loop {
        match request(
            &runtime,
            service_request.clone(),
            SpendingServiceStartup::HostEligible,
        ) {
            Err(SpendingServiceClientError::Service(SpendingServiceFailure {
                code: SpendingServiceErrorCode::Busy,
                ..
            })) if std::time::Instant::now() < deadline => std::thread::yield_now(),
            reply => break reply.unwrap(),
        }
    };
    assert!((rebuilt.workspace.tally.year.usd - 2.5).abs() < 1e-9);
    assert!(
        sidecar.exists(),
        "fresh provider with missing workspace sidecar must still reach the service"
    );
}

#[test]
fn sibling_workspace_request_skips_client_fresh_gate() {
    let _clock = pin_midday_clock();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let own_project = dir.path().join("own");
    let sibling_project = dir.path().join("sibling");
    std::fs::create_dir_all(&own_project).unwrap();
    std::fs::create_dir_all(&sibling_project).unwrap();
    let own_id = WorkspaceId::from_project_root(&own_project);
    let sibling_id = WorkspaceId::from_project_root(&sibling_project);
    let own_runtime = RuntimePaths::under(own_id, dir.path()).unwrap();
    own_runtime.ensure_dirs().unwrap();
    let sibling_runtime = own_runtime
        .for_sibling_workspace(sibling_id.clone())
        .unwrap();
    sibling_runtime.ensure_dirs().unwrap();

    let scope = super::super::SpendScope::for_workspace(Some(&own_project), &[], None);
    let scope_hash = scope.hash();
    write_fresh_provider(&own_runtime, 42.5);
    write_fresh_workspace(&own_runtime, &scope_hash, 11.0);
    write_fresh_workspace(&sibling_runtime, &scope_hash, 77.0);

    let scoped_sibling = SpendingServiceRequest::workspace(
        sibling_id.clone(),
        Some(own_project),
        Vec::new(),
        None,
        HashMap::new(),
        HeadlineSpec::default(),
    );
    let unscoped_sibling = SpendingServiceRequest::workspace(
        sibling_id,
        None,
        Vec::new(),
        None,
        HashMap::new(),
        HeadlineSpec::default(),
    );
    assert!(
        super::super::engine::fresh_publication(&own_runtime, &scoped_sibling).is_some(),
        "own runtime holds fresh publications matching the scoped sibling request"
    );
    assert!(
        super::super::engine::fresh_publication(&own_runtime, &unscoped_sibling).is_some(),
        "own runtime holds a fresh provider publication matching the unscoped sibling request"
    );

    let namespace = SpendingServiceNamespace::for_runtime(&own_runtime);
    let socket = own_runtime.shared_spending_service_socket_path(
        SPENDING_SERVICE_PROTOCOL_VERSION,
        SPENDING_CACHE_VERSION,
        PROVIDER_SPENDING_VERSION,
        WORKSPACE_SPENDING_VERSION,
        namespace.as_str(),
    );
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let done = AtomicBool::new(false);
    let accepted = std::sync::atomic::AtomicUsize::new(0);

    let (scoped_reply, unscoped_reply) = std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let _clock = pin_midday_clock();
            let (sender, receiver) = mpsc::sync_channel(1);
            let busy = Arc::new(AtomicBool::new(true));
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !done.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        accepted.fetch_add(1, Ordering::AcqRel);
                        admit_connection(stream, &own_runtime, &namespace, &sender, &busy).unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("sibling listener accept failed: {error}"),
                }
            }
            assert!(
                matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "fresh sibling publications must not enqueue walker work"
            );
        });
        let scoped_reply = request(
            &own_runtime,
            scoped_sibling,
            SpendingServiceStartup::HostEligible,
        );
        let unscoped_reply = request(
            &own_runtime,
            unscoped_sibling,
            SpendingServiceStartup::OneShot,
        );
        done.store(true, Ordering::Release);
        server.join().unwrap();
        (scoped_reply, unscoped_reply)
    });

    let scoped_reply = scoped_reply.expect("scoped sibling request must reach the service");
    let unscoped_reply = unscoped_reply.expect("unscoped sibling request must reach the service");
    assert_eq!(
        accepted.load(Ordering::Acquire),
        2,
        "both sibling workspace requests must bypass the client-side fresh gate and hit the service"
    );
    assert!((scoped_reply.provider.spending.total.year.usd - 42.5).abs() < 1e-9);
    assert!(
        (scoped_reply.workspace.tally.year.usd - 77.0).abs() < 1e-9,
        "scoped sibling request must serve the sibling sidecar (77.0), not the caller's (11.0): {}",
        scoped_reply.workspace.tally.year.usd
    );
    assert!((unscoped_reply.provider.spending.total.year.usd - 42.5).abs() < 1e-9);
    assert!(unscoped_reply.workspace.tally.is_zero());
}

fn request_against_mock_listener(
    replies: &[Option<SpendingServiceFrame>],
) -> (usize, Result<SpendingCaches>) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_shared_dirs().unwrap();
    let namespace = SpendingServiceNamespace::for_runtime(&runtime);
    let socket = runtime.shared_spending_service_socket_path(
        SPENDING_SERVICE_PROTOCOL_VERSION,
        SPENDING_CACHE_VERSION,
        PROVIDER_SPENDING_VERSION,
        WORKSPACE_SPENDING_VERSION,
        namespace.as_str(),
    );
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let done = AtomicBool::new(false);
    let accepted = std::sync::atomic::AtomicUsize::new(0);

    let response = std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !done.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let connection = accepted.fetch_add(1, Ordering::AcqRel);
                        let _ = read_json_line::<SpendingServiceRequest>(&mut BufReader::new(
                            &mut stream,
                        ));
                        if let Some(Some(frame)) = replies.get(connection) {
                            write_json_line(&mut stream, frame).unwrap();
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock listener accept failed: {error}"),
                }
            }
        });
        let response = request(
            &runtime,
            SpendingServiceRequest::global(HeadlineSpec::default()),
            SpendingServiceStartup::HostEligible,
        );
        done.store(true, Ordering::Release);
        server.join().unwrap();
        response
    });
    (accepted.load(Ordering::Acquire), response)
}

#[test]
fn host_eligible_retries_once_on_hangup_and_stops_on_busy() {
    let (hangup_connections, hangup_result) = request_against_mock_listener(&[]);
    assert!(
        hangup_result.is_err(),
        "hangup must fail: {hangup_result:?}"
    );
    assert_eq!(
        hangup_connections, 2,
        "HostEligible client must connect twice when the listener hangs up"
    );

    let (retry_connections, retry_result) = request_against_mock_listener(&[
        None,
        Some(SpendingServiceFrame::Complete(Box::default())),
    ]);
    assert!(
        retry_result.is_ok(),
        "the second attempt's reply must be returned: {retry_result:?}"
    );
    assert_eq!(
        retry_connections, 2,
        "HostEligible client must succeed on its second connection"
    );

    let (busy_connections, busy_result) =
        request_against_mock_listener(&[Some(SpendingServiceFrame::Error(
            SpendingServiceFailure::new(SpendingServiceErrorCode::Busy, "busy"),
        ))]);
    assert!(
        matches!(
            busy_result,
            Err(SpendingServiceClientError::Service(
                SpendingServiceFailure {
                    code: SpendingServiceErrorCode::Busy,
                    ..
                }
            ))
        ),
        "busy reply must surface as Busy: {busy_result:?}"
    );
    assert_eq!(
        busy_connections, 1,
        "HostEligible client must not retry after a Busy frame"
    );
}
