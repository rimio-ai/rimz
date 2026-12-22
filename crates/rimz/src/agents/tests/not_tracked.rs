use super::*;
use crate::agents::capabilities::*;
use crate::agents::definition::{CoverageAnnotations, ToolClassification};

struct Unregistered {
    spec: &'static AgentSpec,
    hooks: &'static Hooks,
}

struct Hooks {
    installed: bool,
    untrusted: bool,
    disabled: bool,
}

impl CoreCapability for Unregistered {
    fn spec(&self) -> &'static AgentSpec {
        self.spec
    }
}
impl HookCapability for Unregistered {}
impl LaunchCapability for Unregistered {}
impl SessionCapability for Unregistered {}
impl TranscriptCapability for Unregistered {}
impl ContextCapability for Unregistered {}
impl AccountCapability for Unregistered {}
impl SpendingCapability for Unregistered {}
impl RuntimeControlCapability for Unregistered {}
impl InstallationCapability for Unregistered {
    fn managed_integration(&self) -> Option<&'static dyn ManagedIntegration> {
        Some(self.hooks)
    }

    fn untracked_mode_fix(&self, command_line: &str) -> Option<String> {
        (command_line == "unregistered --detached")
            .then(|| "unregistered without --detached, then restart".to_owned())
    }
}

impl ManagedIntegration for Hooks {
    fn installed(&self, _env: &BTreeMap<String, String>) -> bool {
        self.installed
    }

    fn hooks_disabled(&self, _env: &BTreeMap<String, String>) -> Option<HookPreflightErr> {
        self.disabled.then(|| HookPreflightErr::HooksDisabled {
            reason: "policy blocks hooks".to_owned(),
            fix: "enable hooks".to_owned(),
        })
    }

    fn untrusted_installed_hooks(&self, _env: &BTreeMap<String, String>) -> Vec<String> {
        if self.untrusted {
            vec!["Stop".to_owned()]
        } else {
            Vec::new()
        }
    }

    fn install(
        &self,
        _: &BTreeMap<String, String>,
        _: HookInstallOptions,
    ) -> Result<HookInstallReport> {
        unreachable!("the preflight fixture never installs hooks")
    }

    fn preview(
        &self,
        _: &BTreeMap<String, String>,
        _: HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        unreachable!("the preflight fixture never previews hooks")
    }

    fn uninstall(&self, _: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        unreachable!("the preflight fixture never uninstalls hooks")
    }

    fn outdated_files(&self, _: &BTreeMap<String, String>, _: HookInstallOptions) -> Vec<PathBuf> {
        Vec::new()
    }
}

fn adapter(hooks: Hooks, discovery: LocalSessionDiscovery, wired: bool) -> AgentDefinition {
    let base = registry::BUILTINS[0].spec();
    let spec = AgentSpec {
        kind: "unregistered",
        capabilities: definition::Capabilities {
            local_session_discovery: discovery,
            hook_install: if wired {
                definition::HookInstallSupport::Managed
            } else {
                definition::HookInstallSupport::SelfManaged {
                    reason: "self-managed",
                }
            },
            ..base.capabilities
        },
        coverage: CoverageAnnotations {
            hook_install: if wired {
                ConcernCoverage::Wired { via: "fixture" }
            } else {
                ConcernCoverage::Unsupported {
                    reason: "self-managed",
                }
            },
            ..base.coverage
        },
        aliases: &[],
        display_name: "Unregistered",
        brand: definition::Brand {
            emblem: None,
            color: 252,
            color_rgb: (216, 216, 216),
        },
        plan_label: definition::PlanLabel::TitleCaseOnly,
        plan_capacities: None,
        expected_windows: &[],
        tools: ToolClassification {
            input_key: None,
            mutating: &[],
            editing: &[],
            blocking: &[],
        },
        user_coverage: base.user_coverage,
        lifecycle_hooks: base.lifecycle_hooks,
        default_context_window: None,
        default_model: None,
        process_names: &["unregistered"],
        bin_names: &["unregistered"],
        bin_identity: None,
        extra_bin_dirs: &[],
        thread_key: base.thread_key,
        launch: LaunchSpec::EMPTY,
        actions: ActionRecipes::EMPTY,
        host_skills: skills::HostSkills::Unsupported,
        tool_rules: skills::ToolRules::Unsupported,
    };
    AgentDefinition::new(Box::leak(Box::new(Unregistered {
        spec: Box::leak(Box::new(spec)),
        hooks: Box::leak(Box::new(hooks)),
    })))
}

#[test]
fn hook_reasons_follow_preflight_order_and_only_known_installations() {
    let actual: Vec<_> = [
        (
            false,
            false,
            false,
            LocalSessionDiscovery::Unsupported,
            true,
        ),
        (true, true, false, LocalSessionDiscovery::Unsupported, true),
        (true, false, true, LocalSessionDiscovery::Unsupported, true),
        (false, false, true, LocalSessionDiscovery::Unsupported, true),
        (true, false, false, LocalSessionDiscovery::Unsupported, true),
        (false, false, true, LocalSessionDiscovery::FullScan, true),
        (false, false, true, LocalSessionDiscovery::PerPane, true),
        (
            false,
            false,
            true,
            LocalSessionDiscovery::Unsupported,
            false,
        ),
    ]
    .into_iter()
    .map(|(installed, untrusted, disabled, discovery, wired)| {
        not_tracked_hooks(
            &adapter(
                Hooks {
                    installed,
                    untrusted,
                    disabled,
                },
                discovery,
                wired,
            ),
            &BTreeMap::new(),
        )
    })
    .collect();
    assert_eq!(
        actual,
        vec![
            Some(NotTracked {
                reason: NotTrackedReason::HooksMissing,
                fix: "rimz hooks install unregistered, then restart".to_owned()
            }),
            Some(NotTracked {
                reason: NotTrackedReason::HooksBlocked,
                fix: "run /hooks inside unregistered and trust the RimZ hooks, then restart"
                    .to_owned()
            }),
            Some(NotTracked {
                reason: NotTrackedReason::HooksBlocked,
                fix: "enable hooks, then restart".to_owned()
            }),
            Some(NotTracked {
                reason: NotTrackedReason::HooksBlocked,
                fix: "enable hooks, then restart".to_owned()
            }),
            None,
            None,
            None,
            None,
        ]
    );
}

#[test]
fn mode_fix_defaults_to_none_and_definition_reaches_override() {
    struct DefaultMode;
    impl CoreCapability for DefaultMode {
        fn spec(&self) -> &'static AgentSpec {
            unreachable!("the default mode check needs no spec")
        }
    }
    impl InstallationCapability for DefaultMode {}
    assert_eq!(
        DefaultMode.untracked_mode_fix("unregistered --detached"),
        None
    );
    let definition = adapter(
        Hooks {
            installed: true,
            untrusted: false,
            disabled: false,
        },
        LocalSessionDiscovery::Unsupported,
        true,
    );
    assert_eq!(definition.untracked_mode_fix("unregistered"), None);
    assert_eq!(
        definition.untracked_mode_fix("unregistered --detached"),
        Some("unregistered without --detached, then restart".to_owned())
    );
}

/// A login env over an empty scratch home. Copilot and Droid resolve their hook files from the
/// process environment instead, so hooks another test leaves in the shared sandbox home read as
/// installed here: the pins below count an installed kind with a checked or reported one.
fn empty_home_env(dir: &std::path::Path) -> BTreeMap<String, String> {
    let home = dir.display().to_string();
    let config = dir.join("config").display().to_string();
    let data = dir.join("data").display().to_string();
    BTreeMap::from([
        ("HOME".to_owned(), home),
        ("XDG_CONFIG_HOME".to_owned(), config),
        ("XDG_DATA_HOME".to_owned(), data),
    ])
}

#[test]
fn preflight_hooks_managed_install_pins_every_builtin_and_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let env = empty_home_env(dir.path());
    let builtins: Vec<_> = registry::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|adapter| {
            let kind = adapter.spec().kind;
            let checked = match preflight_hooks(adapter, &env, TurnLifecycleNeed::None) {
                Ok(()) => adapter.hooks_installed(&env),
                Err(
                    HookPreflightErr::HooksMissing
                    | HookPreflightErr::HooksDisabled { .. }
                    | HookPreflightErr::HooksUntrusted { .. },
                ) => true,
                Err(other) => panic!("unexpected preflight error for {kind}: {other}"),
            };
            (kind, checked)
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", true),
            ("antigravity", true),
            ("claude", true),
            ("codex", true),
            ("copilot", true),
            ("deepseek", true),
            ("droid", true),
            ("grok", true),
            ("hermes", true),
            ("kimi", true),
            ("kiro", true),
            ("minimax", true),
            ("muse", true),
            ("omp", true),
            ("opencode", true),
            ("pi", true),
            ("qoder", true),
            ("qwen", true),
        ]
    );

    let _plugins = registry::overlay_standard_test_plugins();
    for kind in ["testbot", "minimalbot"] {
        let adapter = definition_by_kind(kind).unwrap();
        let result = preflight_hooks(adapter, &env, TurnLifecycleNeed::None);
        assert!(
            result.is_ok(),
            "self-managed plugin {kind} must skip managed hook preflight checks, got {result:?}"
        );
    }
}

#[test]
fn not_tracked_hooks_pins_every_builtin_and_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let env = empty_home_env(dir.path());
    let builtins: Vec<_> = registry::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|adapter| {
            let kind = adapter.spec().kind;
            let installed_from_process_env = || adapter.hooks_installed(&env);
            let reported =
                not_tracked_hooks(adapter, &env).is_some() || installed_from_process_env();
            (kind, reported)
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", true),
            ("antigravity", false),
            ("claude", false),
            ("codex", false),
            ("copilot", true),
            ("deepseek", false),
            ("droid", true),
            ("grok", false),
            ("hermes", true),
            ("kimi", true),
            ("kiro", false),
            ("minimax", true),
            ("muse", true),
            ("omp", true),
            ("opencode", true),
            ("pi", true),
            ("qoder", true),
            ("qwen", true),
        ]
    );

    let _plugins = registry::overlay_standard_test_plugins();
    for kind in ["testbot", "minimalbot"] {
        let adapter = definition_by_kind(kind).unwrap();
        assert_eq!(
            not_tracked_hooks(adapter, &env),
            None,
            "self-managed plugin {kind} must not report not_tracked_hooks"
        );
    }
}

#[test]
fn managed_source_wiring_input_paths_pins_every_builtin_and_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let env = empty_home_env(dir.path());
    let builtins: Vec<_> = registry::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let sample = crate::agents::managed_source::ManagedSource::new(
        "sample",
        "// _rimz_managed\n",
        &[],
        "hook",
        |env| Ok(PathBuf::from(env.get("HOME").unwrap()).join("hooks.json")),
    );
    let mut actual: Vec<_> = builtins
        .iter()
        .map(|adapter| {
            let spec = adapter.spec();
            (spec.kind, !sample.wiring_input_paths(spec, &env).is_empty())
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", true),
            ("antigravity", false),
            ("claude", false),
            ("codex", false),
            ("copilot", true),
            ("deepseek", false),
            ("droid", true),
            ("grok", false),
            ("hermes", true),
            ("kimi", true),
            ("kiro", false),
            ("minimax", true),
            ("muse", true),
            ("omp", true),
            ("opencode", true),
            ("pi", true),
            ("qoder", true),
            ("qwen", true),
        ]
    );

    let _plugins = registry::overlay_standard_test_plugins();
    for kind in ["testbot", "minimalbot"] {
        let adapter = definition_by_kind(kind).unwrap();
        assert!(
            sample.wiring_input_paths(adapter.spec(), &env).is_empty(),
            "ManagedSource::wiring_input_paths must return empty for self-managed plugin {kind}"
        );
        assert!(
            adapter.wiring_input_paths(&env).is_empty(),
            "plugin {kind} has no managed integration wiring inputs"
        );
    }
}
