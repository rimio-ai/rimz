use super::*;

#[test]
fn every_stage_steps_and_only_launch_and_explicit_resume_models_are_prepared() {
    let root = tempfile::tempdir().unwrap();
    for (label, kind, action, model, override_model, prompt, expected) in [
        (
            "fresh",
            "opencode",
            "launch",
            Some("provider/model"),
            false,
            None,
            true,
        ),
        ("bare", "opencode", "launch", None, false, None, false),
        ("empty", "opencode", "launch", Some(""), false, None, false),
        (
            "child",
            "opencode",
            "launch",
            Some("provider/model"),
            false,
            Some("task; text"),
            true,
        ),
        (
            "resume",
            "opencode",
            "resume",
            Some("provider/model"),
            false,
            None,
            false,
        ),
        (
            "override",
            "opencode",
            "resume",
            Some("provider/model"),
            true,
            None,
            true,
        ),
        (
            "empty override",
            "opencode",
            "resume",
            None,
            true,
            None,
            false,
        ),
        (
            "restart",
            "opencode",
            "resume",
            Some("provider/model"),
            false,
            None,
            false,
        ),
        (
            "other adapter",
            "claude",
            "launch",
            Some("provider/model"),
            false,
            None,
            false,
        ),
    ] {
        let mut invocation = request(kind, action_with_args(action, vec![]));
        invocation.identity.params.model = model.map(str::to_owned);
        invocation.identity.params.effort = Some("high".into());
        invocation.identity.resume_model_override = override_model;
        if let ExecAction::Launch { prompt: text, .. } = &mut invocation.action {
            *text = prompt.map(str::to_owned);
        }
        invocation.subagent = prompt.is_some();
        let plan = compile_prompt_request(root.path(), &invocation, None, None);
        let process = plan.process();
        let step = process
            .argv
            .windows(3)
            .position(|args| args == ["agents", "session-step", kind]);
        assert!(step.is_some(), "{label}: {:?}", process.argv);
        assert_eq!(
            process.argv[step.unwrap() + 3] == "--model",
            expected,
            "{label}: {:?}",
            process.argv
        );
        assert_eq!(process.provider_program, kind);
        assert_eq!(process.provider_argv[0], kind);
        let (validation, _) = launch::compile_managed_agent_process(
            root.path(),
            &invocation,
            root.path(),
            &crate::agents::ManagedLaunchState::PendingResolution,
            None,
        )
        .unwrap();
        assert!(!validation.argv.iter().any(|arg| arg == "session-step"));
        if kind != "opencode" {
            continue;
        }
        assert_eq!(validation.provider_argv, process.provider_argv);
        // No digest is recorded, so every resume reads as a changed system prompt.
        let changed = (action == "resume").then_some("--changed-system-prompt");
        if !expected {
            let stepped = ["/bin/rimz", "agents", "session-step", kind]
                .into_iter()
                .chain(changed)
                .chain(["--"])
                .map(str::to_owned)
                .chain(validation.provider_argv.iter().cloned())
                .collect::<Vec<_>>();
            assert_eq!(process.argv, process.login_shell_argv(&stepped), "{label}");
            continue;
        }
        let mut expected = vec![
            "/bin/rimz",
            "agents",
            "session-step",
            "opencode",
            "--model",
            "provider/model",
            "--effort",
            "high",
        ];
        if action == "resume" {
            expected.extend(["--session", "session"]);
        }
        expected.extend(changed);
        expected.push("--");
        let mut expected = expected.into_iter().map(str::to_owned).collect::<Vec<_>>();
        expected.extend(process.provider_argv.iter().cloned());
        assert_eq!(&process.argv[step.unwrap() - 1..], expected);
        let mut pinned = process.clone();
        pinned.pin_env(BTreeMap::from([(
            "STEP_PIN".into(),
            crate::sandbox::EnvPin::Set("kept".into()),
        )]));
        assert!(pinned.argv.ends_with(&expected));
        assert!(!process.provider_argv.contains(&"--model".into()));
        if let Some(prompt) = prompt {
            assert!(
                process
                    .provider_argv
                    .windows(2)
                    .any(|args| args == ["--prompt", prompt])
            );
        }
    }
}

#[test]
fn plain_opencode_resume_clears_the_model_but_keeps_its_launch_record() {
    let machine = crate::config::MachineConfig::default();
    for explicit in [false, true] {
        let mut invocation = host_request("opencode", action_with_args("resume", vec![]));
        invocation.identity.params.model = Some("provider/model".into());
        invocation.identity.params.effort = Some("high".into());
        invocation.identity.params.record = Some(Box::new(crate::agents::LaunchRecord {
            model: Some("provider/model".into()),
            effort: Some("high".into()),
            ..Default::default()
        }));
        invocation.identity.resume_model_override = explicit;
        let prepared = prepare(&invocation, None, &machine, None, &|| Ok(Vec::new()));
        let (plan, _) = prepared.outcome.unwrap();
        assert_eq!(
            plan.request
                .identity
                .params
                .record
                .as_ref()
                .unwrap()
                .effort
                .as_deref(),
            Some("high")
        );
        assert!(prepared.model_warnings.is_empty());
        assert_eq!(plan.request.identity.params.model.is_some(), explicit);
        assert_eq!(
            plan.request
                .identity
                .params
                .record
                .as_ref()
                .unwrap()
                .model
                .as_deref(),
            Some("provider/model")
        );
        let argv = &plan.process().argv;
        let step = argv.iter().position(|arg| arg == "session-step").unwrap();
        assert_eq!(argv[step + 2] == "--model", explicit, "{argv:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_step_is_inside_the_login_shell_scoped_view_and_hibernation_scope() {
    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    let mut invocation = request("opencode", action_with_args("launch", vec![]));
    invocation.identity.params.model = Some("provider/model".into());
    for isolation in [Isolation::Host, Isolation::Scoped] {
        for hibernate in [false, true] {
            let plan = compile(LaunchPlanInputs {
                request: &invocation,
                cwd: root.path(),
                project_root: root.path(),
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                effective: None,
                machine: &machine,
                accounts: &machine.accounts,
                isolation,
                bwrap: isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap")),
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &BTreeMap::new(),
                agent_shell: Some(Path::new("/bin/sh")),
                hibernate,
                recorded_system_prompt_digest: None,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
            let argv = &plan.process().argv;
            let step = argv.iter().position(|arg| arg == "session-step");
            assert!(
                step.is_some(),
                "{isolation:?} hibernate={hibernate}: {argv:?}"
            );
            let step = step.unwrap();
            let shell = argv.iter().position(|arg| arg == "/bin/sh").unwrap();
            let assignment = argv
                .iter()
                .position(|arg| arg == "RIMZ_AGENT_MODEL=provider/model")
                .unwrap();
            assert!(shell < assignment && assignment < step);
            assert_eq!(argv[0] == "systemd-run", hibernate);
            if isolation.is_scoped() {
                assert!(argv.iter().position(|arg| arg == "/usr/bin/bwrap").unwrap() < shell);
            }
            assert!(argv.ends_with(&["--".into(), "opencode".into(), "--standalone".into()]));
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_unload_no_session_check_reads_the_provider_argv_of_every_launch_shape() {
    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    let machine = crate::config::MachineConfig::default();
    for (kind, flag) in [
        ("pi", "--no-session"),
        ("omp", "--no-session"),
        ("muse", "--no-session-log"),
    ] {
        for extra_args in [vec![], vec![flag.to_owned()]] {
            let ephemeral = !extra_args.is_empty();
            let invocation = request(kind, action_with_args("launch", extra_args));
            for isolation in [Isolation::Host, Isolation::Scoped] {
                for hibernate in [false, true] {
                    for agent_shell in [None, Some(Path::new("/bin/sh"))] {
                        let plan = compile(LaunchPlanInputs {
                            request: &invocation,
                            cwd: root.path(),
                            project_root: root.path(),
                            rimz_bin: Path::new("/bin/rimz"),
                            runtime: &runtime,
                            state: &state,
                            effective: None,
                            machine: &machine,
                            accounts: &machine.accounts,
                            isolation,
                            bwrap: isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap")),
                            agents: Ok(&crate::store::runtime::AuditRows::default()),
                            ambient_env: &BTreeMap::new(),
                            agent_shell,
                            hibernate,
                            recorded_system_prompt_digest: None,
                            host_mnt_ns: None,
                            host_relay: None,
                        })
                        .unwrap();
                        let process = plan.process();
                        let expected = ephemeral.then(|| {
                            crate::harness::hibernate::Hold::SessionPersistenceDisabled {
                                flag: flag.into(),
                            }
                        });
                        // The wrapper's child reads as the whole launch argv until the session
                        // step replaces itself with the provider.
                        for argv in [&process.argv, &process.provider_argv] {
                            assert_eq!(
                                crate::harness::hibernate::session_persistence_hold_from_argv(
                                    kind,
                                    Some(argv)
                                ),
                                expected,
                                "{isolation:?} hibernate={hibernate} shell={agent_shell:?}: {argv:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
