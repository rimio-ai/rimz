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
