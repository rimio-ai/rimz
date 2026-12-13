use super::*;
use crate::config::{CombinationFields, CombinationKey, MachineConfig, effective::ProfileScope};
use crate::harness::plan::{EmbeddedAdmission, LaunchFinalizeOptions};
use crate::harness::seat::LaunchOverrides;

struct Env {
    _root: tempfile::TempDir,
    machine: MachineConfig,
    effective: LaunchAgents,
}

impl Env {
    fn new(definitions: &[(&str, &str)], teams_toml: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("agents")).unwrap();
        for (name, fields) in definitions {
            let tools = if fields.is_empty()
                || fields.contains("tools:")
                || fields.contains("capabilities:")
            {
                ""
            } else {
                "tools: [Read]\n"
            };
            std::fs::write(
                root.path().join(format!("agents/{name}.md")),
                format!("---\ndescription: Test {name}\n{fields}{tools}---\nBody."),
            )
            .unwrap();
        }
        let mut machine = MachineConfig::default();
        let loaded = crate::config::definitions::load(
            root.path(),
            crate::config::definitions::SkillCheck::Skip,
            &machine.agents.commands,
            &root.path().join("config.toml"),
            &machine.tiers,
            None,
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        machine.agents.profiles = loaded.agent_profiles;
        if let Some(toml_str) = teams_toml {
            machine.agents.teams = toml::from_str(toml_str).unwrap();
        }
        let effective = crate::config::effective::load(&machine, root.path()).unwrap();
        Self {
            _root: root,
            machine,
            effective,
        }
    }

    fn resolve(&self, spec: &str, overrides: &LaunchOverrides) -> (LayoutSpec, Option<String>) {
        let selection = crate::config::Selection::new(&self.machine.tiers)
            .harness(overrides.harness)
            .model(overrides.preset.model.as_deref())
            .tier(overrides.tier);
        let mut resolved = crate::harness::plan::resolve_launch(
            &self.effective,
            ProfileScope::Agents,
            &self.machine.agents.commands,
            Some(spec),
            &selection,
            EmbeddedAdmission::None,
        )
        .unwrap();
        crate::harness::plan::finalize_launch_layout(
            &mut resolved.layout,
            LaunchFinalizeOptions {
                smart_compact: Some(crate::harness::plan::LaunchCompactPolicy::new(
                    &self.effective,
                    &self.machine.harness,
                    ProfileScope::Agents,
                    resolved.team_name.as_deref(),
                )),
                harness: overrides.harness,
                permission_mode: overrides
                    .mode
                    .map(crate::harness::plan::PermissionModeChoice::Explicit),
                isolation: overrides.isolation,
                preset: &overrides.preset,
                passthrough: &overrides.passthrough,
                budget: None,
                max_turns: None,
                machine_config: Some(&self.machine),
            },
        )
        .unwrap();
        (resolved.layout, resolved.team_name)
    }

    fn raw_candidate(
        &self,
        spec: &str,
        overrides: &LaunchOverrides,
        origin: Option<LaunchOrigin>,
        teams_scene: bool,
    ) -> Option<HistoryCandidate> {
        let (layout, team_name) = self.resolve(spec, overrides);
        compute_candidate(CandidateInputs {
            origin,
            effective: &self.effective,
            machine_config: &self.machine,
            layout: &layout,
            raw_spec: Some(spec),
            team_name: team_name.as_deref(),
            teams_scene,
            subagent: false,
            subagent_profile: false,
            selection: LaunchSelection::Fresh,
            starter: Starter::Human,
            ancestry: None,
            automation: None,
            loop_fire: None,
            loop_task: None,
            typed_model: overrides.preset.model.as_deref(),
            typed_tier: overrides.tier,
            typed_harness: overrides.harness,
            typed_effort: overrides.preset.effort.as_deref(),
            typed_fast: overrides.preset.fast,
            typed_mode: overrides.mode,
        })
    }

    fn candidate(
        &self,
        spec: &str,
        overrides: &LaunchOverrides,
        origin: Option<LaunchOrigin>,
    ) -> Option<(CombinationKey, LaunchOrigin)> {
        match self.raw_candidate(spec, overrides, origin, false)? {
            HistoryCandidate::Combination(key, origin) => Some((key, origin)),
            HistoryCandidate::Team(team, origin) => {
                panic!(
                    "expected single-agent candidate for `{spec}`, got team `{team}` ({origin:?})"
                )
            }
        }
    }
}

fn key(fields: CombinationFields) -> CombinationKey {
    CombinationKey::new(fields).unwrap()
}

#[test]
fn plain_tier_harness_and_mode_launches_keep_their_explicit_fields() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("codex", ""),
            ("pi", ""),
            (
                "brainstormer",
                "harness: claude\nmodel: opus\neffort: high\n",
            ),
        ],
        None,
    );

    let got = env.candidate(
        "brainstormer",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("brainstormer").unwrap(),
            LaunchOrigin::Shell,
        ))
    );

    let overrides = LaunchOverrides {
        tier: Some(ModelTier::Senior),
        harness: Some(crate::agents::find_runtime("pi").unwrap()),
        mode: Some(PermissionMode::Yolo),
        ..Default::default()
    };
    let got = env.candidate("brainstormer", &overrides, Some(LaunchOrigin::Palette));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "brainstormer".into(),
                tier: Some(ModelTier::Senior),
                harness: Some("pi".into()),
                mode: Some(PermissionMode::Yolo),
                ..Default::default()
            }),
            LaunchOrigin::Palette,
        ))
    );

    // Inline ad-hoc role is an agent handle, not part of the combination.
    let got = env.candidate(
        "brainstormer:lead",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("brainstormer").unwrap(),
            LaunchOrigin::Shell,
        ))
    );
}

#[test]
fn model_canonicalization_strips_default_keeps_different_and_never_folds_aliases() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("pi", ""),
            ("brainstormer", "harness: claude\nmodel: opus\n"),
        ],
        None,
    );

    // Explicit model equal to profile default is recorded as absent.
    let mut same = LaunchOverrides::default();
    same.preset.model = Some("opus".into());
    let got = env.candidate("brainstormer", &same, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("brainstormer").unwrap(),
            LaunchOrigin::Shell,
        ))
    );

    // Different model kept verbatim.
    let mut diff = LaunchOverrides::default();
    diff.preset.model = Some("sonnet".into());
    let got = env.candidate("brainstormer", &diff, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "brainstormer".into(),
                model: Some("sonnet".into()),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // Alias spelling is NOT folded: typing the full ID while profile says `opus` keeps the typed
    // spelling verbatim.
    let mut full_id = LaunchOverrides::default();
    full_id.preset.model = Some("claude-opus-4-6".into());
    let got = env.candidate("brainstormer", &full_id, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "brainstormer".into(),
                model: Some("claude-opus-4-6".into()),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // `--harness H --model M` cannot omit `--model` (`NeedsModel`), so model is always kept.
    let mut pinned = LaunchOverrides {
        harness: Some(crate::agents::find_runtime("pi").unwrap()),
        ..Default::default()
    };
    pinned.preset.model = Some("opus".into());
    let got = env.candidate("brainstormer", &pinned, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "brainstormer".into(),
                model: Some("opus".into()),
                harness: Some("pi".into()),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );
}

#[test]
fn effort_and_fast_canonicalize_against_the_launches_model_and_profile_defaults() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("codex", ""),
            (
                "brainstormer",
                "harness: claude\nmodel: sonnet\neffort: low\n",
            ),
            (
                "speedy",
                "harness: codex\nmodel: gpt-5.4\neffort: high\nfast: true\n",
            ),
            ("steady", "harness: codex\nmodel: gpt-5.4\nfast: false\n"),
            ("plain_codex", "harness: codex\nmodel: gpt-5.4\n"),
        ],
        None,
    );

    // Effort equal to profile default -> absent.
    let mut same_effort = LaunchOverrides::default();
    same_effort.preset.effort = Some("low".into());
    let got = env.candidate("brainstormer", &same_effort, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("brainstormer").unwrap(),
            LaunchOrigin::Shell,
        ))
    );

    // Effort differing from profile default -> kept.
    let mut diff_effort = LaunchOverrides::default();
    diff_effort.preset.effort = Some("high".into());
    let got = env.candidate("brainstormer", &diff_effort, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "brainstormer".into(),
                effort: Some("high".into()),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // `--model gpt-5.4 --effort low` on `brainstormer`: brainstormer's own `effort: low` still
    // applies under `gpt-5.4`, so `--effort low` matches what `brainstormer --model gpt-5.4`
    // would have used and strips `effort` while keeping `model`.
    let mut model_same_effort = LaunchOverrides::default();
    model_same_effort.preset.model = Some("gpt-5.4".into());
    model_same_effort.preset.effort = Some("low".into());
    let got = env.candidate(
        "brainstormer",
        &model_same_effort,
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "brainstormer".into(),
                model: Some("gpt-5.4".into()),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // `--fast` on a `fast: true` profile -> absent; `--no-fast` -> `Some(false)`.
    let mut same_fast = LaunchOverrides::default();
    same_fast.preset.fast = Some(true);
    let got = env.candidate("speedy", &same_fast, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("speedy").unwrap(),
            LaunchOrigin::Shell,
        ))
    );

    let mut force_off = LaunchOverrides::default();
    force_off.preset.fast = Some(false);
    let got = env.candidate("speedy", &force_off, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "speedy".into(),
                fast: Some(false),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // `--no-fast` on a `fast: false` profile -> absent.
    let got = env.candidate("steady", &force_off, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("steady").unwrap(),
            LaunchOrigin::Shell,
        ))
    );

    // On a profile with no `fast:` (`None`), BOTH `--fast` and `--no-fast` differ from default.
    let got = env.candidate("plain_codex", &same_fast, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "plain_codex".into(),
                fast: Some(true),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );
    let got = env.candidate("plain_codex", &force_off, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "plain_codex".into(),
                fast: Some(false),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );
}

#[test]
fn suffix_and_virtual_specs_split_into_listed_profile_plus_explicit_fields() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("codex", ""),
            ("opencode", ""),
            ("antigravity", ""),
            ("plain_codex", "harness: codex\nmodel: gpt-5.4\n"),
            ("speedy", "harness: codex\nmodel: gpt-5.4\nfast: true\n"),
            ("literal-fast", "harness: codex\nmodel: gpt-5.4\n"),
        ],
        None,
    );

    // `<profile>-fast` splits to `profile` + `fast: true` when default fast is unset.
    let got = env.candidate(
        "plain_codex-fast",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "plain_codex".into(),
                fast: Some(true),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // `<profile>-fast` on a `fast: true` profile canonicalizes `fast` away.
    let got = env.candidate(
        "speedy-fast",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("speedy").unwrap(),
            LaunchOrigin::Shell,
        ))
    );

    // A profile literally named `literal-fast` keeps its own name with no fast override.
    let got = env.candidate(
        "literal-fast",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("literal-fast").unwrap(),
            LaunchOrigin::Shell,
        ))
    );

    // `<profile>-fast --no-fast`: explicit `--no-fast` wins over the suffix.
    let mut no_fast = LaunchOverrides::default();
    no_fast.preset.fast = Some(false);
    let got = env.candidate("plain_codex-fast", &no_fast, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "plain_codex".into(),
                fast: Some(false),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // Virtual `<kind>-yolo` and `<kind>-auto-approve` over a listed kind base.
    let got = env.candidate(
        "claude-yolo",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "claude".into(),
                mode: Some(PermissionMode::Yolo),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // Virtual `<kind>-yolo-fast` splits both mode and fast.
    let got = env.candidate(
        "codex-yolo-fast",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "codex".into(),
                fast: Some(true),
                mode: Some(PermissionMode::Yolo),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // Virtual `<kind>-plan` and `<kind>-auto` are outside the key's mode set, so not recorded.
    for unrecordable in ["claude-plan", "claude-auto"] {
        let got = env.candidate(
            unrecordable,
            &LaunchOverrides::default(),
            Some(LaunchOrigin::Shell),
        );
        assert_eq!(got, None, "{unrecordable} must not record");
    }

    // Explicit `--yolo` overrides virtual `-plan`, so the launch records `claude · yolo`.
    let overrides = LaunchOverrides {
        mode: Some(PermissionMode::Yolo),
        ..Default::default()
    };
    let got = env.candidate("claude-plan", &overrides, Some(LaunchOrigin::Shell));
    assert_eq!(
        got,
        Some((
            key(CombinationFields {
                profile: "claude".into(),
                mode: Some(PermissionMode::Yolo),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        ))
    );

    // Alias `agy` resolves to listed `antigravity`; named variant `opencode-mini` resolves when
    // `opencode` base is listed.
    let got = env.candidate(
        "agy",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("antigravity").unwrap(),
            LaunchOrigin::Shell,
        ))
    );
    let got = env.candidate(
        "opencode-mini",
        &LaunchOverrides::default(),
        Some(LaunchOrigin::Shell),
    );
    assert_eq!(
        got,
        Some((
            CombinationKey::for_profile("opencode-mini").unwrap(),
            LaunchOrigin::Shell,
        ))
    );
}

#[test]
fn unlisted_profiles_multi_seat_layouts_and_excluded_origins_record_nothing() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("codex", ""),
            ("worker", "harness: claude\nmodel: opus\n"),
        ],
        Some("[forge]\nleader = 'lead'\nroles = [{role = 'lead', profile = 'worker'}]"),
    );

    // Unlisted bare kind (no `pi.md` row) and unlisted variant (`opencode-mini` without
    // `opencode`).
    for spec in [
        "pi",
        "pi-yolo",
        "opencode-mini",
        "term",
        "worker,codex",
        "worker+term",
        "forge.lead",
    ] {
        let got = env.candidate(spec, &LaunchOverrides::default(), Some(LaunchOrigin::Shell));
        assert_eq!(got, None, "{spec} must not record");
    }

    // Check every exclusion flag on an otherwise eligible single-agent layout.
    let (layout, _) = env.resolve("worker", &LaunchOverrides::default());
    let base = || CandidateInputs {
        origin: Some(LaunchOrigin::Shell),
        effective: &env.effective,
        machine_config: &env.machine,
        layout: &layout,
        raw_spec: Some("worker"),
        team_name: None,
        teams_scene: false,
        subagent: false,
        subagent_profile: false,
        selection: LaunchSelection::Fresh,
        starter: Starter::Human,
        ancestry: None,
        automation: None,
        loop_fire: None,
        loop_task: None,
        typed_model: None,
        typed_tier: None,
        typed_harness: None,
        typed_effort: None,
        typed_fast: None,
        typed_mode: None,
    };

    assert!(
        compute_candidate(base()).is_some(),
        "baseline must be eligible"
    );

    let mut no_origin = base();
    no_origin.origin = None;
    assert_eq!(compute_candidate(no_origin), None, "opt-in missing");

    let peer = LaunchAncestry::Peer {
        launch_generation: 1,
        launched_by: None,
    };
    let mut with_ancestry = base();
    with_ancestry.ancestry = Some(&peer);
    assert_eq!(compute_candidate(with_ancestry), None, "agent ancestry");

    let loop_auto = Automation::Loop;
    let mut with_auto = base();
    with_auto.automation = Some(&loop_auto);
    assert_eq!(compute_candidate(with_auto), None, "loop automation");

    let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
    let mut with_fire = base();
    with_fire.loop_fire = Some(&fire);
    assert_eq!(compute_candidate(with_fire), None, "loop fire");

    let mut with_task = base();
    with_task.loop_task = Some("nightly");
    assert_eq!(compute_candidate(with_task), None, "loop task");

    for starter in [Starter::Workflow, Starter::Agent] {
        let mut s = base();
        s.starter = starter;
        assert_eq!(compute_candidate(s), None, "starter {starter:?}");
    }

    let mut team = base();
    team.team_name = Some("forge");
    assert_eq!(compute_candidate(team), None, "team_name");

    let mut teams_scene = base();
    teams_scene.teams_scene = true;
    assert_eq!(compute_candidate(teams_scene), None, "teams_scene");

    let mut sub = base();
    sub.subagent = true;
    assert_eq!(compute_candidate(sub), None, "subagent");

    let mut sub_prof = base();
    sub_prof.subagent_profile = true;
    assert_eq!(compute_candidate(sub_prof), None, "subagent_profile");

    let mut picker = base();
    picker.selection = LaunchSelection::Picker;
    assert_eq!(compute_candidate(picker), None, "resume picker");

    let mut cohort = base();
    cohort.selection = LaunchSelection::Cohort;
    assert_eq!(compute_candidate(cohort), None, "cohort continue");
}

#[test]
fn fresh_human_team_launches_record_team_name_and_respect_all_vetoes() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("codex", ""),
            ("worker", "harness: claude\nmodel: opus\n"),
        ],
        Some(
            "[forge]\nleader = 'lead'\nroles = [{role = 'lead', profile = 'worker'}]\n\
             [duo]\nlayout = 'lead, helper'\nleader = 'lead'\n\
             roles = [{role = 'lead', profile = 'worker'}, {role = 'helper', profile = 'codex'}]",
        ),
    );

    for (spec, expected, teams_scene, origin) in [
        ("forge", "forge", true, LaunchOrigin::Shell),
        ("forge", "forge", false, LaunchOrigin::Palette),
        ("duo", "duo", true, LaunchOrigin::Palette),
    ] {
        let got = env.raw_candidate(spec, &LaunchOverrides::default(), Some(origin), teams_scene);
        assert_eq!(
            got,
            Some(HistoryCandidate::Team(expected.to_owned(), origin)),
            "spec={spec} teams_scene={teams_scene} origin={origin:?}"
        );
    }

    assert_eq!(
        env.raw_candidate(
            "forge.lead",
            &LaunchOverrides::default(),
            Some(LaunchOrigin::Shell),
            false,
        ),
        None
    );

    let (duo_layout, duo_team) = env.resolve("duo", &LaunchOverrides::default());
    assert_eq!(duo_team.as_deref(), Some("duo"));
    let base = || CandidateInputs {
        origin: Some(LaunchOrigin::Shell),
        effective: &env.effective,
        machine_config: &env.machine,
        layout: &duo_layout,
        raw_spec: Some("duo"),
        team_name: Some("duo"),
        teams_scene: true,
        subagent: false,
        subagent_profile: false,
        selection: LaunchSelection::Fresh,
        starter: Starter::Human,
        ancestry: None,
        automation: None,
        loop_fire: None,
        loop_task: None,
        typed_model: None,
        typed_tier: None,
        typed_harness: None,
        typed_effort: None,
        typed_fast: None,
        typed_mode: None,
    };

    assert_eq!(
        compute_candidate(base()),
        Some(HistoryCandidate::Team(
            "duo".to_owned(),
            LaunchOrigin::Shell
        ))
    );

    let mut lane_qualified = base();
    lane_qualified.raw_spec = Some("duo#feat");
    assert_eq!(
        compute_candidate(lane_qualified),
        Some(HistoryCandidate::Team(
            "duo".to_owned(),
            LaunchOrigin::Shell
        )),
        "lane-qualified team spec"
    );

    let mut bare_role = base();
    bare_role.raw_spec = Some("lead");
    assert_eq!(compute_candidate(bare_role), None, "bare role spec");

    let mut unknown_team = base();
    unknown_team.raw_spec = Some("ghost");
    unknown_team.team_name = Some("ghost");
    assert_eq!(compute_candidate(unknown_team), None, "unknown team");

    let mut no_origin = base();
    no_origin.origin = None;
    assert_eq!(compute_candidate(no_origin), None, "opt-in missing");

    let peer = LaunchAncestry::Peer {
        launch_generation: 1,
        launched_by: None,
    };
    let mut with_ancestry = base();
    with_ancestry.ancestry = Some(&peer);
    assert_eq!(compute_candidate(with_ancestry), None, "agent ancestry");

    let loop_auto = Automation::Loop;
    let mut with_auto = base();
    with_auto.automation = Some(&loop_auto);
    assert_eq!(compute_candidate(with_auto), None, "loop automation");

    let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
    let mut with_fire = base();
    with_fire.loop_fire = Some(&fire);
    assert_eq!(compute_candidate(with_fire), None, "loop fire");

    let mut with_task = base();
    with_task.loop_task = Some("nightly");
    assert_eq!(compute_candidate(with_task), None, "loop task");

    for starter in [Starter::Workflow, Starter::Agent] {
        let mut s = base();
        s.starter = starter;
        assert_eq!(compute_candidate(s), None, "starter {starter:?}");
    }

    let mut sub = base();
    sub.subagent = true;
    assert_eq!(compute_candidate(sub), None, "subagent");

    let mut sub_prof = base();
    sub_prof.subagent_profile = true;
    assert_eq!(compute_candidate(sub_prof), None, "subagent_profile");

    let mut picker = base();
    picker.selection = LaunchSelection::Picker;
    assert_eq!(compute_candidate(picker), None, "resume picker");

    let mut cohort = base();
    cohort.selection = LaunchSelection::Cohort;
    assert_eq!(compute_candidate(cohort), None, "cohort continue");
}

#[test]
fn profile_switched_by_middleware_still_records_callers_typed_combination() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("codex", ""),
            (
                "brainstormer",
                "harness: claude\nmodel: opus\neffort: low\n",
            ),
            (
                "speedy",
                "harness: codex\nmodel: gpt-5.4\neffort: high\nfast: true\n",
            ),
        ],
        None,
    );

    let (rewritten_codex, _) = env.resolve("codex", &LaunchOverrides::default());
    let candidate = |raw_spec: &str, overrides: &LaunchOverrides, layout: &LayoutSpec| {
        compute_candidate(CandidateInputs {
            origin: Some(LaunchOrigin::Shell),
            effective: &env.effective,
            machine_config: &env.machine,
            layout,
            raw_spec: Some(raw_spec),
            team_name: None,
            teams_scene: false,
            subagent: false,
            subagent_profile: false,
            selection: LaunchSelection::Fresh,
            starter: Starter::Human,
            ancestry: None,
            automation: None,
            loop_fire: None,
            loop_task: None,
            typed_model: overrides.preset.model.as_deref(),
            typed_tier: overrides.tier,
            typed_harness: overrides.harness,
            typed_effort: overrides.preset.effort.as_deref(),
            typed_fast: overrides.preset.fast,
            typed_mode: overrides.mode,
        })
    };

    assert_eq!(
        candidate("claude", &LaunchOverrides::default(), &rewritten_codex),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("claude").unwrap(),
            LaunchOrigin::Shell,
        )),
        "middleware switching claude -> codex must keep caller's typed claude profile"
    );

    assert_eq!(
        candidate("claude-yolo", &LaunchOverrides::default(), &rewritten_codex),
        Some(HistoryCandidate::Combination(
            key(CombinationFields {
                profile: "claude".into(),
                mode: Some(PermissionMode::Yolo),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        )),
        "middleware switching claude-yolo -> codex must keep caller's typed posture"
    );

    let mut diff_effort = LaunchOverrides::default();
    diff_effort.preset.effort = Some("high".into());
    assert_eq!(
        candidate("brainstormer", &diff_effort, &rewritten_codex),
        Some(HistoryCandidate::Combination(
            key(CombinationFields {
                profile: "brainstormer".into(),
                effort: Some("high".into()),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        )),
        "explicit effort differing from typed profile default stays kept after profile switch"
    );

    let mut same_effort = LaunchOverrides::default();
    same_effort.preset.effort = Some("low".into());
    assert_eq!(
        candidate("brainstormer", &same_effort, &rewritten_codex),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("brainstormer").unwrap(),
            LaunchOrigin::Shell,
        )),
        "explicit effort matching typed profile default strips against typed profile baseline"
    );

    assert_eq!(
        candidate("speedy-fast", &LaunchOverrides::default(), &rewritten_codex),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("speedy").unwrap(),
            LaunchOrigin::Shell,
        )),
        "suffix fast matching typed profile default strips against typed profile baseline"
    );

    let (rewritten_claude, _) = env.resolve("claude", &LaunchOverrides::default());
    assert_eq!(
        candidate("pi", &LaunchOverrides::default(), &rewritten_claude),
        None,
        "unlisted typed profile stays excluded even if middleware switched to a listed profile"
    );
}

#[test]
fn repo_shadowed_machine_profile_excludes_history_with_and_without_middleware() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("worker", "harness: claude\nmodel: opus\ntools: [Read]\n"),
        ("coder", "harness: codex\nmodel: gpt-5.4\ntools: [Read]\n"),
    ] {
        std::fs::write(
            home.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Machine {name}\n{fields}---\nBody.\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    for (name, fields) in [
        ("worker", "harness: claude\nmodel: sonnet\ntools: [Read]\n"),
        (
            "coder-fast",
            "harness: codex\nmodel: gpt-5.4\ntools: [Read]\n",
        ),
    ] {
        std::fs::write(
            project.path().join(format!(".rimz/agents/{name}.md")),
            format!("---\ndescription: Repo {name}\n{fields}---\nBody.\n"),
        )
        .unwrap();
    }

    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let machine = MachineConfig::parse_text(&cfg_path, "", home.path()).unwrap();

    let untrusted =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(!untrusted.profiles.0.contains_key("~worker"));
    assert!(!untrusted.profiles.0.contains_key("~coder-fast"));
    let machine_only = crate::config::effective::load(&machine, home.path()).unwrap();
    let machine_env = Env {
        _root: tempfile::tempdir().unwrap(),
        machine: machine.clone(),
        effective: machine_only,
    };
    let (machine_worker_layout, _) = machine_env.resolve("worker", &LaunchOverrides::default());
    let (machine_coder_fast_layout, _) =
        machine_env.resolve("coder-fast", &LaunchOverrides::default());
    assert_eq!(
        compute_candidate(CandidateInputs {
            origin: Some(LaunchOrigin::Shell),
            effective: &untrusted,
            machine_config: &machine,
            layout: &machine_worker_layout,
            raw_spec: Some("worker"),
            team_name: None,
            teams_scene: false,
            subagent: false,
            subagent_profile: false,
            selection: LaunchSelection::Fresh,
            starter: Starter::Human,
            ancestry: None,
            automation: None,
            loop_fire: None,
            loop_task: None,
            typed_model: None,
            typed_tier: None,
            typed_harness: None,
            typed_effort: None,
            typed_fast: None,
            typed_mode: None,
        }),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("worker").unwrap(),
            LaunchOrigin::Shell,
        )),
        "untrusted repo does not shadow machine profile"
    );
    assert_eq!(
        compute_candidate(CandidateInputs {
            origin: Some(LaunchOrigin::Shell),
            effective: &untrusted,
            machine_config: &machine,
            layout: &machine_coder_fast_layout,
            raw_spec: Some("coder-fast"),
            team_name: None,
            teams_scene: false,
            subagent: false,
            subagent_profile: false,
            selection: LaunchSelection::Fresh,
            starter: Starter::Human,
            ancestry: None,
            automation: None,
            loop_fire: None,
            loop_task: None,
            typed_model: None,
            typed_tier: None,
            typed_harness: None,
            typed_effort: None,
            typed_fast: None,
            typed_mode: None,
        }),
        Some(HistoryCandidate::Combination(
            key(CombinationFields {
                profile: "coder".into(),
                fast: Some(true),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        )),
        "untrusted repo does not shadow suffix spec"
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let trusted =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(trusted.profiles.0.contains_key("worker"));
    assert!(trusted.profiles.0.contains_key("~worker"));
    assert!(trusted.profiles.0.contains_key("coder"));
    assert!(trusted.profiles.0.contains_key("~coder-fast"));
    let env = Env {
        _root: tempfile::tempdir().unwrap(),
        machine,
        effective: trusted,
    };

    let (worker_layout, _) = env.resolve("worker", &LaunchOverrides::default());
    assert_eq!(
        worker_layout
            .agent_cells()
            .next()
            .and_then(|cell| cell.launch.profile.as_deref()),
        Some("~worker")
    );
    let (coder_fast_layout, _) = env.resolve("coder-fast", &LaunchOverrides::default());
    assert_eq!(
        coder_fast_layout
            .agent_cells()
            .next()
            .and_then(|cell| cell.launch.profile.as_deref()),
        Some("~coder-fast")
    );

    for spec in ["worker", "worker-fast", "worker:lead", "coder-fast"] {
        assert_eq!(
            env.candidate(spec, &LaunchOverrides::default(), Some(LaunchOrigin::Shell)),
            None,
            "repo-shadowed `{spec}` must not record to machine launch history"
        );
    }

    let (rewritten_claude, _) = env.resolve("claude", &LaunchOverrides::default());
    for spec in ["worker", "worker-fast", "worker:lead", "coder-fast"] {
        let got = compute_candidate(CandidateInputs {
            origin: Some(LaunchOrigin::Shell),
            effective: &env.effective,
            machine_config: &env.machine,
            layout: &rewritten_claude,
            raw_spec: Some(spec),
            team_name: None,
            teams_scene: false,
            subagent: false,
            subagent_profile: false,
            selection: LaunchSelection::Fresh,
            starter: Starter::Human,
            ancestry: None,
            automation: None,
            loop_fire: None,
            loop_task: None,
            typed_model: None,
            typed_tier: None,
            typed_harness: None,
            typed_effort: None,
            typed_fast: None,
            typed_mode: None,
        });
        assert_eq!(
            got, None,
            "repo-shadowed `{spec}` rewritten to claude by middleware must stay excluded"
        );
    }

    assert_eq!(
        env.candidate(
            "coder",
            &LaunchOverrides::default(),
            Some(LaunchOrigin::Shell)
        ),
        Some((
            CombinationKey::for_profile("coder").unwrap(),
            LaunchOrigin::Shell,
        )),
        "unshadowed machine profile still records"
    );
    assert_eq!(
        env.candidate(
            "claude",
            &LaunchOverrides::default(),
            Some(LaunchOrigin::Shell)
        ),
        Some((
            CombinationKey::for_profile("claude").unwrap(),
            LaunchOrigin::Shell,
        )),
        "unshadowed built-in profile still records"
    );
}

#[test]
fn same_profile_middleware_edits_and_team_role_switch_keep_typed_history() {
    let env = Env::new(
        &[
            ("claude", ""),
            ("codex", ""),
            ("opencode", ""),
            (
                "brainstormer",
                "harness: claude\nmodel: sonnet\neffort: low\n",
            ),
            (
                "speedy",
                "harness: codex\nmodel: gpt-5.4\neffort: high\nfast: true\n",
            ),
            ("worker", "harness: claude\nmodel: opus\n"),
        ],
        Some("[forge]\nleader = 'lead'\nroles = [{role = 'lead', profile = 'worker'}]"),
    );

    let candidate = |raw_spec: &str, overrides: &LaunchOverrides, layout: &LayoutSpec| {
        compute_candidate(CandidateInputs {
            origin: Some(LaunchOrigin::Shell),
            effective: &env.effective,
            machine_config: &env.machine,
            layout,
            raw_spec: Some(raw_spec),
            team_name: None,
            teams_scene: false,
            subagent: false,
            subagent_profile: false,
            selection: LaunchSelection::Fresh,
            starter: Starter::Human,
            ancestry: None,
            automation: None,
            loop_fire: None,
            loop_task: None,
            typed_model: overrides.preset.model.as_deref(),
            typed_tier: overrides.tier,
            typed_harness: overrides.harness,
            typed_effort: overrides.preset.effort.as_deref(),
            typed_fast: overrides.preset.fast,
            typed_mode: overrides.mode,
        })
    };

    let mut low = LaunchOverrides::default();
    low.preset.effort = Some("low".into());
    let (accepted_low, _) = env.resolve("brainstormer", &low);

    let mut high = LaunchOverrides::default();
    high.preset.effort = Some("high".into());
    let (accepted_high, _) = env.resolve("brainstormer", &high);

    assert_eq!(
        candidate("brainstormer", &high, &accepted_low),
        Some(HistoryCandidate::Combination(
            key(CombinationFields {
                profile: "brainstormer".into(),
                effort: Some("high".into()),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        )),
        "same-profile middleware lowering typed --effort high to default low must keep effort"
    );

    assert_eq!(
        candidate("brainstormer", &low, &accepted_high),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("brainstormer").unwrap(),
            LaunchOrigin::Shell,
        )),
        "same-profile middleware raising typed --effort low to high must still strip default effort"
    );

    let mut fast_on = LaunchOverrides::default();
    fast_on.preset.fast = Some(true);
    let (accepted_fast_on, _) = env.resolve("speedy", &fast_on);

    let mut fast_off = LaunchOverrides::default();
    fast_off.preset.fast = Some(false);
    let (accepted_fast_off, _) = env.resolve("speedy", &fast_off);

    assert_eq!(
        candidate("speedy", &fast_off, &accepted_fast_on),
        Some(HistoryCandidate::Combination(
            key(CombinationFields {
                profile: "speedy".into(),
                fast: Some(false),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        )),
        "same-profile middleware flipping typed --no-fast to default true must keep fast=false"
    );

    assert_eq!(
        candidate("speedy", &fast_on, &accepted_fast_off),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("speedy").unwrap(),
            LaunchOrigin::Shell,
        )),
        "same-profile middleware flipping typed --fast to false must still strip default fast"
    );

    let (accepted_codex_fast, _) = env.resolve("codex", &fast_on);
    assert_eq!(
        candidate("opencode", &fast_on, &accepted_codex_fast),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("opencode").unwrap(),
            LaunchOrigin::Shell,
        )),
        "unsupported --fast on typed opencode must strip even when middleware switches to codex"
    );

    let (accepted_opencode_fast, _) = env.resolve("opencode", &fast_on);
    assert_eq!(
        candidate("codex", &fast_on, &accepted_opencode_fast),
        Some(HistoryCandidate::Combination(
            key(CombinationFields {
                profile: "codex".into(),
                fast: Some(true),
                ..Default::default()
            }),
            LaunchOrigin::Shell,
        )),
        "supported --fast on typed codex must stay kept even when middleware switches to opencode"
    );

    let (accepted_team_role, team_name) = env.resolve("forge.lead", &LaunchOverrides::default());
    assert_eq!(team_name.as_deref(), Some("forge"));
    assert_eq!(
        candidate("worker", &LaunchOverrides::default(), &accepted_team_role),
        Some(HistoryCandidate::Combination(
            CombinationKey::for_profile("worker").unwrap(),
            LaunchOrigin::Shell,
        )),
        "typed listed profile switched by middleware to a team.role must still record"
    );
}
