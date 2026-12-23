use super::*;

#[test]
fn follower_seed_uses_one_record_generation_across_concurrent_moves() {
    let generation = std::cell::Cell::new(0);
    let mut reads = 0;
    let seed = record_generation(
        || Some(SystemTime::UNIX_EPOCH + Duration::from_secs(generation.get())),
        || {
            reads += 1;
            generation.set((generation.get() + 1).min(2));
            format!("build-{}", generation.get())
        },
    );
    assert_eq!(
        seed,
        (
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(2)),
            "build-2".to_owned(),
        ),
        "the seed must not absorb a build move paired with an older mtime",
    );
    assert_eq!(reads, 3);
}

#[test]
fn record_change_requires_a_new_mtime_and_preserves_verification() {
    let prior = SystemTime::UNIX_EPOCH;
    let next = prior + Duration::from_secs(1);
    let target = crate::reload::StagedBuild {
        path: PathBuf::from("/state/builds/next/rimz"),
        build: "next".to_owned(),
    };
    assert_eq!(
        record_change(
            Some(prior),
            Some(prior),
            crate::reload::WorkspaceReexecTarget::Verified(target.clone()),
        ),
        None,
    );
    assert_eq!(
        record_change(
            Some(prior),
            Some(next),
            crate::reload::WorkspaceReexecTarget::Verified(target.clone()),
        ),
        Some(RecordChange::Verified(target)),
    );
    assert_eq!(
        record_change(
            Some(prior),
            Some(next),
            crate::reload::WorkspaceReexecTarget::Invalid,
        ),
        Some(RecordChange::Unavailable),
    );
}

#[test]
fn reexec_target_resolves_the_replacement_after_an_install() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("rimz");
    std::fs::write(&real, b"x").unwrap();
    let deleted = PathBuf::from(format!("{} (deleted)", real.display()));
    assert!(!deleted.is_file(), "the annotated path must not exist");
    assert_eq!(resolve_reexec_target(deleted), Some(real.clone()));
    assert_eq!(resolve_reexec_target(real.clone()), Some(real));
}

#[test]
fn reexec_target_is_none_when_nothing_exists_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("rimz");
    let deleted = PathBuf::from(format!("{} (deleted)", missing.display()));
    assert_eq!(resolve_reexec_target(deleted), None);
    assert_eq!(resolve_reexec_target(missing), None);
}

fn staging_elf(note_offset: usize) -> Vec<u8> {
    let mut image = vec![0_u8; note_offset.max(1 << 20) + 24];
    image[..6].copy_from_slice(b"\x7fELF\x02\x01");
    image[0x20..0x28].copy_from_slice(&64_u64.to_le_bytes());
    image[0x36..0x38].copy_from_slice(&56_u16.to_le_bytes());
    image[0x38..0x3a].copy_from_slice(&1_u16.to_le_bytes());
    image[64..68].copy_from_slice(&4_u32.to_le_bytes());
    image[72..80].copy_from_slice(&(note_offset as u64).to_le_bytes());
    image[96..104].copy_from_slice(&24_u64.to_le_bytes());
    image[note_offset..note_offset + 4].copy_from_slice(&4_u32.to_le_bytes());
    image[note_offset + 4..note_offset + 8].copy_from_slice(&8_u32.to_le_bytes());
    image[note_offset + 8..note_offset + 12].copy_from_slice(&3_u32.to_le_bytes());
    image[note_offset + 12..note_offset + 24].copy_from_slice(b"GNU\0build-id");
    image
}

#[test]
fn staging_copies_and_verifies_file_identity() {
    for note_offset in [0x100, (1 << 20) + 0x100] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source-rimz");
        let image = staging_elf(note_offset);
        fs::write(&source, &image).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
        let expected = crate::build_id::of_file(&source).unwrap();

        let staged = stage_build_under(&source, dir.path()).unwrap();

        assert_eq!(staged.build, expected);
        assert_eq!(
            staged.path,
            dir.path().join("builds").join(&expected).join("rimz")
        );
        assert_eq!(
            crate::build_id::of_file(&staged.path).unwrap(),
            staged.build
        );
        assert_eq!(fs::read(&staged.path).unwrap(), image);
        assert_eq!(
            fs::read_dir(staged.path.parent().unwrap()).unwrap().count(),
            1
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = fs::metadata(&staged.path).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o755);
            assert_ne!(metadata.ino(), fs::metadata(&source).unwrap().ino());
        }
    }
}

#[test]
fn staging_reuses_header_identity_without_reading_sparse_image() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source-rimz");
    fs::write(&source, staging_elf(0x100)).unwrap();
    let first = stage_build_under(&source, dir.path()).unwrap();
    let before = fs::metadata(&first.path).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&source)
        .unwrap()
        .set_len(1 << 40)
        .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&first.path, fs::Permissions::from_mode(0o644)).unwrap();

    let reused = stage_build_under(&source, dir.path());

    assert!(
        reused.is_ok(),
        "a header-identical sparse image must reuse: {reused:?}"
    );
    assert_eq!(reused.unwrap(), first);
    let after = fs::metadata(&first.path).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert_eq!(before.len(), after.len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before.ino(), after.ino());
        assert_eq!(after.permissions().mode() & 0o777, 0o755);
    }
}

#[test]
fn staging_is_idempotent_and_executable() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source-rimz");
    std::fs::write(&source, b"one immutable build").unwrap();

    let first = stage_build_under(&source, dir.path()).unwrap();
    let second = stage_build_under(&source, dir.path()).unwrap();

    assert_eq!(first, second);
    assert_eq!(std::fs::read(&first.path).unwrap(), b"one immutable build");
    assert_eq!(crate::build_id::of_file(&first.path).unwrap(), first.build);
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&first.path).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[test]
fn staging_sweeps_only_unreferenced_builds() {
    let dir = tempfile::tempdir().unwrap();
    let first_source = dir.path().join("first");
    let second_source = dir.path().join("second");
    std::fs::write(&first_source, b"first build").unwrap();
    std::fs::write(&second_source, b"second build").unwrap();
    let first = stage_build_under(&first_source, dir.path()).unwrap();

    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let mut record = crate::workspace::record::WorkspaceRecord::from_resolved(&workspace);
    record.rimz_bin = Some(first.path.clone());
    record.rimz_build = Some(first.build.clone());
    record::write(&paths, &record).unwrap();
    let known = KnownWorkspace {
        dir_name: paths.dir_name.clone(),
        workspace_id: workspace.workspace_id.clone(),
        project_root: workspace.project_root.clone(),
        session_name: workspace.session_name.clone(),
        rimz_bin: record.rimz_bin.clone(),
        updated_at: record.updated_at,
    };

    let unreferenced = crate::disk::paths::builds_dir_under(dir.path()).join("unused");
    std::fs::create_dir_all(&unreferenced).unwrap();
    std::fs::write(unreferenced.join("rimz"), b"unused").unwrap();
    std::fs::File::open(&unreferenced)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - STAGED_BUILD_GC_GRACE - Duration::from_secs(1))
        .unwrap();
    let second = stage_build_under(&second_source, dir.path()).unwrap();
    let recorded = record_live_room_bin_at(
        &known,
        &second,
        &paths,
        &runtime,
        &MachineConfig::default(),
        true,
    )
    .unwrap();
    assert!(recorded.build_changed, "a new build is a change");
    let room_bin = recorded.bin;
    let again = record_live_room_bin_at(
        &known,
        &second,
        &paths,
        &runtime,
        &MachineConfig::default(),
        true,
    )
    .unwrap();
    assert!(
        !again.build_changed,
        "recording the same build is no change"
    );

    assert!(
        first.path.is_file(),
        "previously recorded build remains staged"
    );
    assert!(second.path.is_file(), "new build remains staged");
    assert!(!unreferenced.exists(), "unreferenced build is swept");
    assert_eq!(std::fs::read(room_bin).unwrap(), b"second build");
    let updated = record::read(&paths.workspace_record).unwrap();
    assert_eq!(updated.rimz_bin.as_deref(), Some(second.path.as_path()));
    assert_eq!(updated.rimz_build.as_deref(), Some(second.build.as_str()));

    #[cfg(target_os = "linux")]
    {
        let mut foreign_host = updated;
        foreign_host.host_pid_ns = Some("9999999999".to_owned());
        record::write(&paths, &foreign_host).unwrap();
        record_live_room_bin_at(
            &known,
            &second,
            &paths,
            &runtime,
            &MachineConfig::default(),
            false,
        )
        .unwrap();
        assert_eq!(
            record::read(&paths.workspace_record)
                .unwrap()
                .host_pid_ns
                .as_deref(),
            Some("9999999999"),
            "reload without shared PID namespace proof must preserve prior host_pid_ns"
        );
    }
}

#[test]
fn staging_sweeps_builds_only_referenced_by_legacy_rooms() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), home.path()).unwrap();
    let mut record = record::WorkspaceRecord::from_resolved(&workspace);
    record.layout = 1;
    record.rimz_build = Some("legacy".to_owned());
    std::fs::create_dir_all(&paths.root).unwrap();
    std::fs::write(
        &paths.workspace_record,
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let builds = crate::disk::paths::builds_dir_under(home.path());
    let legacy = builds.join("legacy");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::File::open(&legacy)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - STAGED_BUILD_GC_GRACE - Duration::from_secs(1))
        .unwrap();
    sweep_unreferenced_builds(home.path(), &builds, "new");
    assert!(!legacy.exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ReapOnDrop(Option<std::process::Child>);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ReapOnDrop {
    fn spawn_staged_sleep(staged_bin: &Path) -> Self {
        use std::os::unix::process::CommandExt as _;
        use std::process::{Command, Stdio};

        let mut child = Command::new(staged_bin);
        child
            .arg0("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = child.spawn().expect("spawn staged sleep");
        assert!(
            child.try_wait().unwrap().is_none(),
            "staged sleep exited immediately"
        );
        Self(Some(child))
    }

    fn pid(&self) -> u32 {
        self.0.as_ref().expect("live child").id()
    }

    fn kill_and_reap(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

fn backdate_past_grace(dir: &Path) {
    fs::File::open(dir)
        .unwrap()
        .set_modified(SystemTime::now() - STAGED_BUILD_GC_GRACE - Duration::from_secs(1))
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn staging_spares_unreferenced_build_while_a_live_process_runs_from_it() {
    let dir = tempfile::tempdir().unwrap();
    let sleep_bin = which::which("sleep").expect("sleep binary on PATH");
    let first = stage_build_under(&sleep_bin, dir.path()).unwrap();
    let second_source = dir.path().join("second");
    fs::write(&second_source, b"second build").unwrap();

    let mut live = ReapOnDrop::spawn_staged_sleep(&first.path);
    let expected_exe = fs::canonicalize(&first.path).unwrap();
    assert_eq!(
        crate::proc::exe_path(live.pid()),
        Some((expected_exe, false)),
        "live child must report the staged build executable"
    );
    let first_dir = first.path.parent().unwrap();
    backdate_past_grace(first_dir);

    let second = stage_build_under(&second_source, dir.path()).unwrap();
    assert!(
        first.path.is_file(),
        "unreferenced staged build past grace must survive while a live process runs from it: {}",
        first.path.display(),
    );
    assert!(second.path.is_file());

    live.kill_and_reap();
    let again = stage_build_under(&second_source, dir.path()).unwrap();
    assert_eq!(again, second);
    assert!(
        !first_dir.exists(),
        "first staging after the live process is reaped must remove the unreferenced build: {}",
        first_dir.display(),
    );
    assert!(second.path.is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn staging_spares_restaged_build_while_a_process_runs_its_deleted_inode() {
    let dir = tempfile::tempdir().unwrap();
    let sleep_bin = which::which("sleep").expect("sleep binary on PATH");
    let first = stage_build_under(&sleep_bin, dir.path()).unwrap();
    let second_source = dir.path().join("second");
    fs::write(&second_source, b"second build").unwrap();

    let mut live = ReapOnDrop::spawn_staged_sleep(&first.path);
    let expected_exe = fs::canonicalize(&first.path).unwrap();
    fs::remove_file(&first.path).unwrap();
    assert_eq!(
        crate::proc::exe_path(live.pid()),
        Some((expected_exe, true)),
        "unlinked staged binary must report deleted=true at its original path"
    );
    let restaged = stage_build_under(&sleep_bin, dir.path()).unwrap();
    assert_eq!(restaged, first);
    let first_dir = first.path.parent().unwrap();
    backdate_past_grace(first_dir);

    let second = stage_build_under(&second_source, dir.path()).unwrap();
    assert!(
        first.path.is_file(),
        "restaged build must survive while a process runs from its deleted inode: {}",
        first.path.display(),
    );
    assert!(second.path.is_file());

    live.kill_and_reap();
    stage_build_under(&second_source, dir.path()).unwrap();
    assert!(
        !first_dir.exists(),
        "first staging after the deleted-inode process is reaped must remove the build: {}",
        first_dir.display(),
    );
}

#[test]
fn sweep_scans_processes_only_when_an_old_unreferenced_build_exists() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), home.path()).unwrap();
    let mut record = record::WorkspaceRecord::from_resolved(&workspace);
    record.rimz_build = Some("recorded".to_owned());
    record::write(&paths, &record).unwrap();

    let builds = crate::disk::paths::builds_dir_under(home.path());
    for name in ["keep", "recorded", "young"] {
        let dir = builds.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rimz"), name).unwrap();
    }
    backdate_past_grace(&builds.join("keep"));
    backdate_past_grace(&builds.join("recorded"));

    let mut scans = 0usize;
    sweep_unreferenced_builds_with(home.path(), &builds, "keep", || {
        scans += 1;
        Some(Vec::new())
    });
    assert_eq!(
        scans, 0,
        "sweep with no old unreferenced build must not scan processes"
    );
    for name in ["keep", "recorded", "young"] {
        assert!(builds.join(name).exists(), "{name} must remain");
    }

    for name in ["live", "other-file", "nested", "dead"] {
        let dir = builds.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rimz"), name).unwrap();
        backdate_past_grace(&dir);
    }
    let canonical_builds = fs::canonicalize(&builds).unwrap();
    sweep_unreferenced_builds_with(home.path(), &builds, "keep", || {
        scans += 1;
        Some(vec![
            canonical_builds.join("live/rimz"),
            canonical_builds.join("other-file/not-rimz"),
            canonical_builds.join("nested/sub/rimz"),
            PathBuf::from("/elsewhere/builds/dead/rimz"),
        ])
    });
    assert_eq!(
        (
            scans,
            builds.join("live").exists(),
            builds.join("other-file").exists(),
            builds.join("nested").exists(),
            builds.join("dead").exists(),
        ),
        (1, true, false, false, false),
        "sweep must scan once and spare only exact builds/<id>/rimz matches",
    );

    // When the process view is unknown, the sweep removes nothing.
    sweep_unreferenced_builds_with(home.path(), &builds, "keep", || {
        scans += 1;
        None
    });
    assert_eq!(
        (scans, builds.join("live").exists()),
        (2, true),
        "unknown process view must keep the old unreferenced build",
    );

    // A known-empty executable list still sweeps the old unreferenced build.
    sweep_unreferenced_builds_with(home.path(), &builds, "keep", || {
        scans += 1;
        Some(Vec::new())
    });
    assert_eq!(
        (scans, builds.join("live").exists()),
        (3, false),
        "known-empty executable list must sweep the old unreferenced build",
    );
}

#[test]
fn recorded_target_requires_the_recorded_digest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rimz");
    std::fs::write(&path, b"verified build").unwrap();
    let build = crate::build_id::of_file(&path).unwrap();

    assert_eq!(
        resolve_recorded_target(Some(path.clone()), Some(build.clone())),
        WorkspaceReexecTarget::Verified(StagedBuild {
            path: path.clone(),
            build,
        })
    );
    assert_eq!(
        resolve_recorded_target(Some(path.clone()), Some("wrong".to_owned())),
        WorkspaceReexecTarget::Invalid
    );
    assert_eq!(
        resolve_recorded_target(Some(path), None),
        WorkspaceReexecTarget::Absent
    );
    assert_eq!(
        resolve_recorded_target(None, Some("orphan".to_owned())),
        WorkspaceReexecTarget::Invalid
    );
}

#[test]
fn a_staged_wrapper_wakes_on_its_rooms_build_and_any_other_on_its_own() {
    let home = tempfile::tempdir().unwrap();
    let builds = crate::disk::paths::builds_dir_under(home.path());
    let build = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("rimz");
        std::fs::write(&path, dir.as_os_str().as_encoded_bytes()).unwrap();
        path.canonicalize().unwrap()
    };
    let old = build(&builds.join("old"));
    let new = build(&builds.join("new"));
    let installed = build(&home.path().join("bin"));
    let verified = || {
        WorkspaceReexecTarget::Verified(StagedBuild {
            path: new.clone(),
            build: "new".to_owned(),
        })
    };
    let wakes_on = |exe: &Path, recorded: &dyn Fn() -> WorkspaceReexecTarget| {
        resolve_wake_target(exe.to_path_buf(), &builds, recorded)
    };
    assert_eq!(wakes_on(&old, &verified), Some(new.clone()));
    assert_eq!(wakes_on(&installed, &verified), Some(installed.clone()));
    for unusable in [
        WorkspaceReexecTarget::Absent,
        WorkspaceReexecTarget::Invalid,
    ] {
        assert_eq!(wakes_on(&old, &|| unusable.clone()), Some(old.clone()));
    }
    std::fs::remove_file(&old).unwrap();
    let mut swept = old.into_os_string();
    swept.push(" (deleted)");
    assert_eq!(wakes_on(Path::new(&swept), &verified), Some(new.clone()));
}

#[test]
fn born_recently_holds_inside_the_grace_and_for_clock_fuzz() {
    let now = jiff::Timestamp::from_second(1_000_000).unwrap();
    let grace = crate::sidebar::FRESH_PANE_GRACE;
    let at = |secs_ago: i64| jiff::Timestamp::from_second(1_000_000 - secs_ago).unwrap();
    assert!(crate::sidebar::born_recently(at(0), now, grace));
    assert!(crate::sidebar::born_recently(
        at(i64::try_from(grace.as_secs()).unwrap()),
        now,
        grace
    ));
    assert!(
        !crate::sidebar::born_recently(at(i64::try_from(grace.as_secs()).unwrap() + 1), now, grace,),
        "one second past the grace is old",
    );
    assert!(
        crate::sidebar::born_recently(at(-3), now, grace),
        "a start after `now` is a just-spawned process under clock fuzz",
    );
}

#[test]
fn live_session_claim_is_once_per_mux_session() {
    let mut seen = HashSet::new();
    assert!(claim_live_session(
        &mut seen,
        MuxName::Zellij,
        "rimz-query-engine"
    ));
    assert!(!claim_live_session(
        &mut seen,
        MuxName::Zellij,
        "rimz-query-engine"
    ));
    assert!(
        claim_live_session(&mut seen, MuxName::Tmux, "rimz-query-engine"),
        "the same name on a different mux is a different live session",
    );
}

#[test]
fn reload_outcome_merge_sums_every_field() {
    let mut base = ReloadOutcome {
        sessions: 1,
        presence_dead: 2,
        busy: 4,
        plugin_current: 3,
        plugin_upgraded: 4,
        plugin_reconciled: 18,
        already_current: 5,
        reexeced: 6,
        unconverged: 7,
        unverified: 8,
        recovered: 9,
        closed: 10,
        reaped: 11,
        drainers_restarted: 2,
        drainers_stop_failed: 3,
        failed: 14,
        deferred: 15,
        redocked: 16,
        misdocked: 17,
        sidebar_silent: 36,
        sidebar_foreign_protocol: 1,
        daemon_reopened: 2,
        daemon_reopen_deferred: 1,
        daemon_reopen_failed: 3,
    };
    base.merge(ReloadOutcome {
        sessions: 18,
        presence_dead: 19,
        busy: 5,
        plugin_current: 20,
        plugin_upgraded: 21,
        plugin_reconciled: 35,
        already_current: 22,
        reexeced: 23,
        unconverged: 24,
        unverified: 25,
        recovered: 26,
        closed: 27,
        reaped: 28,
        drainers_restarted: 4,
        drainers_stop_failed: 5,
        failed: 31,
        deferred: 32,
        redocked: 33,
        misdocked: 34,
        sidebar_silent: 37,
        sidebar_foreign_protocol: 2,
        daemon_reopened: 4,
        daemon_reopen_deferred: 3,
        daemon_reopen_failed: 5,
    });

    assert_eq!(
        base,
        ReloadOutcome {
            sessions: 19,
            presence_dead: 21,
            busy: 9,
            plugin_current: 23,
            plugin_upgraded: 25,
            plugin_reconciled: 53,
            already_current: 27,
            reexeced: 29,
            unconverged: 31,
            unverified: 33,
            recovered: 35,
            closed: 37,
            reaped: 39,
            drainers_restarted: 6,
            drainers_stop_failed: 8,
            failed: 45,
            deferred: 47,
            redocked: 49,
            misdocked: 51,
            sidebar_silent: 73,
            sidebar_foreign_protocol: 3,
            daemon_reopened: 6,
            daemon_reopen_deferred: 4,
            daemon_reopen_failed: 8,
        }
    );
}

#[test]
fn presence_health_never_gates_structural_repair() {
    use crate::mux::zellij::PresenceProbe;
    for presence in [
        PresenceProbe::Silent,
        PresenceProbe::Stale {
            ghost_panes: vec![],
            produced_at_ms: 200,
            observed_at_ms: 100,
            writer: None,
        },
        PresenceProbe::Current,
    ] {
        let calls = std::cell::Cell::new(0);
        let outcome = reconcile_repair("room", Some(&presence), || {
            calls.set(calls.get() + 1);
            Ok(Some(crate::mux::SidebarRecovery {
                recovered: 2,
                ..Default::default()
            }))
        });
        assert_eq!(calls.get(), 1, "{presence:?} must still reconcile");
        assert_eq!(outcome.recovered, 2);
        assert_eq!(
            outcome.presence_dead,
            usize::from(presence != PresenceProbe::Current)
        );
    }
}

#[test]
fn repair_counts_lock_contention_separately_from_failure() {
    let busy = reconcile_repair("room", None, || Ok(None));
    assert_eq!(busy.busy, 1);
    assert_eq!(busy.failed, 0);
    let failed = reconcile_repair("room", None, || {
        Err(crate::mux::MuxErr::SessionNotFound {
            session: "room".to_owned(),
        }
        .into())
    });
    assert_eq!(failed.busy, 0);
    assert_eq!(failed.failed, 1);
}

#[test]
fn mount_pass_counts_adds_and_reads_deferred_adds_not_geometry() {
    let mut outcome = ReloadOutcome::default();
    record_mount(
        &mut outcome,
        "room",
        Ok(Some(crate::mux::SidebarRecovery {
            recovered: 2,
            failed: 1,
            deferred: 3,
            deferred_adds: 1,
            misdocked: 1,
            redocked: 4,
            ..Default::default()
        })),
    );
    assert_eq!(
        (
            outcome.recovered,
            outcome.failed,
            outcome.deferred,
            outcome.misdocked,
            outcome.redocked,
            outcome.busy
        ),
        (2, 1, 1, 1, 0, 0)
    );
    let mut busy = ReloadOutcome::default();
    record_mount(&mut busy, "room", Ok(None));
    assert_eq!((busy.busy, busy.failed), (1, 0));
    let mut failed = ReloadOutcome::default();
    record_mount(
        &mut failed,
        "room",
        Err(crate::mux::MuxErr::SessionNotFound {
            session: "room".to_owned(),
        }
        .into()),
    );
    assert_eq!((failed.busy, failed.failed), (0, 1));
}

fn heartbeat(raw: &str, build: Option<&str>) -> SidebarHeartbeat {
    let pane = PaneId::from_parts(MuxName::Tmux, raw);
    let mut hb = SidebarHeartbeat::new(
        crate::WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
        crate::SidebarInstanceId::new(),
        MuxName::Tmux,
        "rimz-test",
        std::path::PathBuf::from(format!("/tmp/{raw}.sock")),
        Some(pane),
    );
    hb.build = build.map(str::to_owned);
    hb
}

#[test]
fn build_partition_marks_missing_or_stale_builds_as_awaiting() {
    let heartbeats = vec![
        heartbeat("%1", Some("current")),
        heartbeat("%2", Some("old")),
        heartbeat("%3", None),
    ];

    assert_eq!(current_located_count(&heartbeats, "current"), 1);
    let awaiting = awaiting_panes(&heartbeats, "current");
    assert!(!awaiting.contains(&PaneId::from_parts(MuxName::Tmux, "%1")));
    assert!(awaiting.contains(&PaneId::from_parts(MuxName::Tmux, "%2")));
    assert!(awaiting.contains(&PaneId::from_parts(MuxName::Tmux, "%3")));
}

#[test]
fn current_located_count_deduplicates_pane_claims() {
    let heartbeats = vec![
        heartbeat("%1", Some("current")),
        heartbeat("%1", Some("current")),
    ];

    assert_eq!(current_located_count(&heartbeats, "current"), 1);
}

#[test]
fn convergence_wait_settles_when_awaiting_pane_flips_current() {
    let awaiting = [PaneId::from_parts(MuxName::Tmux, "%1")].into();
    let mut reads = 0;

    let heartbeats = wait_for_convergence_with(
        &awaiting,
        "current",
        Duration::from_secs(1),
        Duration::ZERO,
        || {
            reads += 1;
            if reads == 1 {
                vec![heartbeat("%1", Some("old"))]
            } else {
                vec![heartbeat("%1", Some("current"))]
            }
        },
    );

    assert_eq!(reads, 2);
    assert_eq!(
        current_build_claims(&heartbeats, "current"),
        [PaneId::from_parts(MuxName::Tmux, "%1")].into(),
    );
}

#[test]
fn convergence_wait_returns_latest_heartbeat_on_timeout() {
    let awaiting = [PaneId::from_parts(MuxName::Tmux, "%1")].into();

    let heartbeats =
        wait_for_convergence_with(&awaiting, "current", Duration::ZERO, Duration::ZERO, || {
            vec![heartbeat("%1", Some("old"))]
        });

    assert_eq!(heartbeats.len(), 1);
    assert_eq!(heartbeats[0].build.as_deref(), Some("old"));
}

/// Runs the repair hold on a fake clock that only `sleep` advances, with
/// `count` answering from the elapsed time. Returns when the hold ended.
fn hold_ends_after(count: impl Fn(Duration) -> usize) -> Duration {
    let start = Instant::now();
    let clock = std::cell::Cell::new(start);
    hold_for_heartbeats_with(
        Duration::from_secs(5),
        Duration::from_secs(30),
        Duration::from_millis(150),
        || clock.get(),
        |step| clock.set(clock.get() + step),
        || count(clock.get() - start),
    );
    clock.get() - start
}

#[test]
fn repair_hold_waits_for_returning_heartbeats_to_stop_changing() {
    // Absent for 2 s, then one sidebar, then three from 4 s on.
    let ended = hold_ends_after(|elapsed| match elapsed.as_millis() {
        0..2_000 => 0,
        2_000..4_000 => 1,
        _ => 3,
    });

    assert!(
        ended >= Duration::from_secs(9) && ended < Duration::from_millis(9_300),
        "hold ends one TTL after the last change, ended at {ended:?}",
    );
}

#[test]
fn repair_hold_ends_at_the_cap_when_no_sidebar_reports() {
    let ended = hold_ends_after(|_| 0);

    assert_eq!(ended, Duration::from_secs(30));
}

#[test]
fn repair_hold_ends_one_ttl_after_an_already_stable_count() {
    let ended = hold_ends_after(|_| 2);

    assert!(
        ended >= Duration::from_secs(5) && ended < Duration::from_millis(5_300),
        "a count already stable holds one TTL, ended at {ended:?}",
    );
}

#[test]
fn repair_hold_restarts_its_window_when_the_count_drops() {
    // A pane going silent is a view a Full pass would replace.
    let ended = hold_ends_after(|elapsed| match elapsed.as_millis() {
        1_000..2_000 => 1,
        _ => 2,
    });

    assert!(
        ended >= Duration::from_secs(7) && ended < Duration::from_millis(7_300),
        "a dip and return restarts the stable window, ended at {ended:?}",
    );
}

#[test]
fn repair_hold_waits_out_a_decline_then_rebuild() {
    // Old beats age out while the new host re-attaches: 3, 3, 1, 1, 2, 2, 3.
    let ended = hold_ends_after(|elapsed| match elapsed.as_millis() {
        0..3_000 => 3,
        3_000..6_000 => 1,
        6_000..9_000 => 2,
        _ => 3,
    });

    assert!(
        ended >= Duration::from_secs(14) && ended < Duration::from_millis(14_300),
        "hold ends one TTL after the last change, ended at {ended:?}",
    );
}
