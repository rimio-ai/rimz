use super::*;
use crate::config::Profile;

fn profile(
    mode: Option<PermissionMode>,
    isolation: Option<Isolation>,
    tools: Option<&[&str]>,
    allowed: &[&str],
) -> Profile {
    let mut profile = super::super::agent::empty_profile("claude");
    profile.mode = mode;
    profile.isolation = isolation;
    profile.tools = tools.map(|tools| {
        crate::agents::ToolSet::parse(
            &tools
                .iter()
                .map(|tool| tool.to_string())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    });
    profile.allowed_tools = Some(allowed.iter().map(|rule| rule.parse().unwrap()).collect());
    profile
}

fn grants(profile: Profile, machine: Isolation) -> EffectiveGrants {
    let profiles =
        super::super::ProfilesConfig::from(BTreeMap::from([("probe".to_owned(), profile)]));
    EffectiveGrants::of(
        &crate::harness::spec::resolve_profile("probe", &profiles).unwrap(),
        machine,
    )
}

#[test]
fn review_defaults_and_maps_modes_and_marks_dropping_codex_ask_widened() {
    use PermissionMode::{Ask, Auto, Yolo};
    for (kind, expected) in [
        ("claude", Auto),
        ("codex", Auto),
        ("opencode", Auto),
        ("pi", Yolo),
    ] {
        let mut declared = profile(None, None, None, &[]);
        declared.agent = kind.into();
        let default = grants(declared.clone(), Isolation::Host);
        assert_eq!(default.mode, expected, "{kind}");
        declared.mode = Some(Ask);
        let ask = grants(declared, Isolation::Host);
        if kind == "codex" {
            assert_eq!(default.widened_from(&ask), ["mode"]);
        } else if kind == "opencode" || kind == "pi" {
            assert_eq!(ask.mode, expected, "{kind} ask maps");
        }
    }
}

#[test]
fn widening_compares_effective_grants_in_both_directions() {
    use Isolation::{Host, Sandbox, Scoped};
    use PermissionMode::{Ask, Auto};
    let cases = [
        (
            profile(Some(Ask), None, None, &[]),
            profile(Some(Auto), None, None, &[]),
            Host,
        ),
        (
            profile(None, None, None, &[]),
            profile(Some(Ask), None, None, &[]),
            Host,
        ),
        (
            profile(None, None, None, &[]),
            profile(None, Some(Host), None, &[]),
            Scoped,
        ),
        (
            profile(None, None, None, &[]),
            profile(None, Some(Sandbox), None, &[]),
            Scoped,
        ),
        (
            profile(None, None, Some(&["Read"]), &[]),
            profile(None, None, None, &[]),
            Host,
        ),
        (
            profile(None, None, Some(&["Read"]), &[]),
            profile(None, None, Some(&["Read", "Write"]), &[]),
            Host,
        ),
        (
            profile(None, None, Some(&["Agent(a)"]), &[]),
            profile(None, None, Some(&["Agent(a,b)"]), &[]),
            Host,
        ),
        (
            profile(None, None, Some(&["Agent(a)"]), &[]),
            profile(None, None, Some(&["Agent"]), &[]),
            Host,
        ),
        (
            profile(None, None, Some(&["Bash(git *)"]), &[]),
            profile(None, None, Some(&["Bash(cargo *)"]), &[]),
            Host,
        ),
        (
            profile(None, None, None, &[]),
            profile(None, None, None, &["Bash(git *)"]),
            Host,
        ),
        (
            profile(None, None, None, &["Bash(git *)"]),
            profile(None, None, None, &["Bash(git diff*)"]),
            Host,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(old, new, machine)| {
            let old = grants(old.clone(), *machine);
            let new = grants(new.clone(), *machine);
            (new.widened_from(&old), old.widened_from(&new))
        })
        .collect();
    let expected = vec![
        (vec!["mode"], vec![]),
        (vec![], vec!["mode"]),
        (vec!["isolation"], vec![]),
        (vec![], vec!["isolation"]),
        (vec!["tools"], vec![]),
        (vec!["tools"], vec![]),
        (vec!["tools"], vec![]),
        (vec!["tools"], vec![]),
        (vec![], vec![]),
        (vec!["allowed-tools"], vec![]),
        (vec!["allowed-tools"], vec!["allowed-tools"]),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn a_resolved_kind_change_alone_widens_in_neither_direction() {
    let claude = profile(Some(PermissionMode::Ask), None, Some(&["Read"]), &[]);
    let mut codex = claude.clone();
    codex.agent = "codex".to_owned();
    let claude = grants(claude, Isolation::Host);
    let codex = grants(codex, Isolation::Host);
    assert_ne!(codex.kind, claude.kind);
    assert!(codex.widened_from(&claude).is_empty());
    assert!(claude.widened_from(&codex).is_empty());
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn definition(root: &Path, name: &str, frontmatter: &str) {
    write(
        root,
        &format!("agents/{name}.md"),
        &format!("---\ndescription: Test\n{frontmatter}\n---\nPrompt."),
    );
}

#[test]
fn candidate_review_sees_staged_skills_inheritance_defaults_and_launch_names_once() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let staged = tempfile::tempdir().unwrap();
    definition(home.path(), "claude", "");
    definition(home.path(), "home-worker", "extends: crew:worker");
    for root in [source.path(), staged.path()] {
        write(
            root,
            "rimz-packs.toml",
            "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n",
        );
    }
    definition(
        source.path(),
        "worker",
        "harness: claude\nmode: ask\ntools: [Read]",
    );
    definition(
        staged.path(),
        "worker",
        "harness: claude\nmode: auto\ntools: [Read]",
    );
    definition(
        staged.path(),
        "new-worker",
        "harness: claude\ntools: [Skill]\nskills: [staged]",
    );
    write(
        staged.path(),
        "skills/staged/SKILL.md",
        "---\ndescription: Staged\n---\n# Staged",
    );
    write(
        staged.path(),
        "subagents/helper.md",
        "---\ndescription: Helper\nharness: claude\ntools: [Read]\n---\nHelp.",
    );
    write(
        staged.path(),
        "teams/pair.md",
        "---\nleader: lead\nstages: [Work]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Work]\n---\nPair.",
    );
    crate::packs::install(home.path(), source.path()).unwrap();
    let before = crate::packs::resolve(home.path());
    let mut after = before.clone();
    after.packs[0].root = staged.path().to_owned();
    let env = BTreeMap::new();
    let machine = super::super::super::MachineConfig::default();
    let review = compare(
        home.path(),
        super::super::SkillCheck::Check {
            env: &env,
            machine_isolation: Isolation::Scoped,
            cwd: None,
        },
        &machine,
        &before,
        &after,
    );
    let names: Vec<_> = review
        .profiles
        .iter()
        .map(|profile| profile.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["helper", "home-worker", "new-worker", "pair.lead", "worker"],
        "{:?}",
        review
            .inventory
            .packs
            .iter()
            .map(|pack| &pack.items)
            .collect::<Vec<_>>()
    );
    for name in ["helper", "home-worker", "worker", "new-worker", "pair.lead"] {
        let profile = review
            .profiles
            .iter()
            .find(|profile| profile.name == name)
            .unwrap();
        assert_eq!(profile.grants.mode, PermissionMode::Auto);
        assert!(profile.widened.contains(&"mode"), "{profile:?}");
    }
    assert_eq!(
        review
            .profiles
            .iter()
            .find(|profile| profile.name == "new-worker")
            .unwrap()
            .widened,
        ["mode"]
    );
    let pack = &review.inventory.packs[0];
    assert!(
        pack.items
            .iter()
            .any(|item| item.kind == crate::packs::ItemType::Skills
                && item.name == "staged"
                && item.fate == crate::packs::ItemFate::Loads),
        "{:?}",
        pack.items
    );
    assert_eq!(
        crate::packs::Record::read(home.path()).unwrap(),
        before.record
    );
}

#[test]
fn changing_only_skill_content_does_not_repeat_unchanged_profiles() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let staged = tempfile::tempdir().unwrap();
    definition(home.path(), "claude", "");
    for root in [source.path(), staged.path()] {
        write(
            root,
            "rimz-packs.toml",
            "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n",
        );
        definition(root, "worker", "harness: claude\ntools: [Read]");
    }
    write(
        staged.path(),
        "skills/staged/SKILL.md",
        "---\ndescription: Staged\n---\n# Staged",
    );
    crate::packs::install(home.path(), source.path()).unwrap();
    let before = crate::packs::resolve(home.path());
    let mut after = before.clone();
    after.packs[0].root = staged.path().to_owned();
    let review = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &super::super::super::MachineConfig::default(),
        &before,
        &after,
    );
    assert!(review.profiles.is_empty(), "{:?}", review.profiles);
    assert!(
        review.inventory.packs[0]
            .items
            .iter()
            .any(|item| { item.name == "worker" && item.fate == crate::packs::ItemFate::Loads })
    );
    assert_eq!(
        review
            .inventory
            .packs
            .first()
            .and_then(|pack| pack.counts.get(&crate::packs::ItemType::Skills)),
        Some(&1)
    );
}

#[test]
fn a_new_kind_base_is_reported_once_for_both_launch_surfaces() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    write(
        source.path(),
        "rimz-packs.toml",
        "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n",
    );
    definition(source.path(), "claude", "");
    definition(source.path(), "worker", "harness: claude\ntools: [Read]");
    crate::packs::install(home.path(), source.path()).unwrap();
    let after = crate::packs::resolve(home.path());
    let review = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &super::super::super::MachineConfig::default(),
        &ResolvedPacks::default(),
        &after,
    );
    assert_eq!(
        review
            .profiles
            .iter()
            .map(|profile| profile.name.as_str())
            .collect::<Vec<_>>(),
        ["claude", "worker"],
        "{:?}",
        review
            .inventory
            .packs
            .iter()
            .map(|pack| &pack.items)
            .collect::<Vec<_>>()
    );
    assert_eq!(review.profiles[0].namespace, "agents/subagents");
    assert_eq!(review.profiles[0].widened, ["mode"]);
}

#[test]
fn updating_only_subagent_timeout_on_a_kind_base_reports_the_change() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let staged = tempfile::tempdir().unwrap();
    for root in [source.path(), staged.path()] {
        write(
            root,
            "rimz-packs.toml",
            "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n",
        );
    }
    definition(source.path(), "claude", "timeout: 5m");
    definition(staged.path(), "claude", "timeout: 15m");
    crate::packs::install(home.path(), source.path()).unwrap();
    let before = crate::packs::resolve(home.path());
    let mut after = before.clone();
    after.packs[0].root = staged.path().to_owned();
    let machine = super::super::super::MachineConfig::default();

    let unchanged = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &machine,
        &before,
        &before,
    );
    assert!(unchanged.profiles.is_empty(), "{:?}", unchanged.profiles);

    let review = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &machine,
        &before,
        &after,
    );
    let claude = review
        .profiles
        .iter()
        .find(|profile| profile.name == "claude")
        .unwrap_or_else(|| {
            panic!(
                "expected claude kind base in pack review, got {:?}",
                review.profiles
            )
        });
    assert_eq!(claude.namespace, "agents/subagents");
    assert_eq!(claude.grants.kind.as_str(), "claude");
    assert!(claude.widened.is_empty(), "{claude:?}");
}

#[test]
fn a_capabilities_word_gained_widens_tools_and_a_rimz_capability_gained_does_not() {
    let read = ["Read", "Grep", "Glob", "LS", "Skill"];
    let lowered = |tools: &[&str], grant: &[&str]| {
        let mut declared = profile(None, None, Some(tools), &[]);
        declared.tools = declared.tools.map(|tools| {
            tools.with_rimz(grant.iter().map(|entry| entry.parse().unwrap()).collect())
        });
        grants(declared, Isolation::Host)
    };
    let previous = lowered(&read, &[]);
    assert_eq!(
        lowered(&read, &["rimz-lsp"]).widened_from(&previous),
        Vec::<&str>::new()
    );
    let bash: Vec<&str> = ["Bash"].into_iter().chain(read).collect();
    assert_eq!(lowered(&bash, &[]).widened_from(&previous), ["tools"]);
    let quiet = |tools: &[&str], grant: &[&str]| {
        let mut declared = profile(None, None, Some(tools), &[]);
        declared.skills = Some(Vec::new());
        declared.tools = declared.tools.map(|tools| {
            tools.with_rimz(grant.iter().map(|entry| entry.parse().unwrap()).collect())
        });
        grants(declared, Isolation::Host)
    };
    let previous = quiet(&read[..4], &[]);
    assert_eq!(
        quiet(&read, &["rimz-lsp"]).widened_from(&previous),
        Vec::<&str>::new()
    );
    assert_eq!(quiet(&read, &[]).widened_from(&previous), ["tools"]);
}

#[test]
fn kindless_inheriting_subagent_widening_is_reported_and_unchanged_is_skipped() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let staged = tempfile::tempdir().unwrap();
    definition(home.path(), "claude", "");
    for root in [source.path(), staged.path()] {
        write(
            root,
            "rimz-packs.toml",
            "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n",
        );
    }
    write(
        source.path(),
        "subagents/general.md",
        "---\ndescription: General\nmodel: inherit\ncapabilities: [read]\n---\nWork.",
    );
    write(
        staged.path(),
        "subagents/general.md",
        "---\ndescription: General\nmodel: inherit\ncapabilities: [read, write]\n---\nWork.",
    );
    crate::packs::install(home.path(), source.path()).unwrap();
    let before = crate::packs::resolve(home.path());
    let mut after = before.clone();
    after.packs[0].root = staged.path().to_owned();
    let machine = super::super::super::MachineConfig::default();

    let unchanged = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &machine,
        &before,
        &before,
    );
    assert!(unchanged.profiles.is_empty(), "{:?}", unchanged.profiles);

    let review = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &machine,
        &before,
        &after,
    );
    let general = review
        .profiles
        .iter()
        .find(|profile| profile.name == "general")
        .expect("kindless inheriting subagent must appear in pack review");
    assert_eq!(general.namespace, "subagents");
    assert!(
        general.widened.contains(&"tools"),
        "widening capabilities on a kindless inheriting row must mark tools widened: {general:?}"
    );
}

#[test]
fn review_of_staged_pack_lists_embedded_workflow_profiles() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let staged = tempfile::tempdir().unwrap();
    definition(home.path(), "claude", "");
    for root in [source.path(), staged.path()] {
        write(
            root,
            "rimz-packs.toml",
            "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n",
        );
    }
    write(staged.path(), "workflows/ship/workflow.js", "");
    write(
        staged.path(),
        "workflows/ship/agents/triager.md",
        "---\ndescription: Triager\nharness: claude\nmode: auto\ntools: [Read]\n---\nTriage.",
    );
    write(
        staged.path(),
        "workflows/ship/subagents/helper.md",
        "---\ndescription: Helper\nharness: claude\ntools: [Read]\n---\nHelp.",
    );
    crate::packs::install(home.path(), source.path()).unwrap();
    let before = crate::packs::resolve(home.path());
    let mut after = before.clone();
    after.packs[0].root = staged.path().to_owned();
    let machine = super::super::super::MachineConfig::default();
    let review = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &machine,
        &before,
        &after,
    );
    let names: Vec<_> = review
        .profiles
        .iter()
        .map(|profile| profile.name.as_str())
        .collect();
    assert_eq!(names, ["ship~helper", "ship~triager"]);

    write(
        staged.path(),
        "workflows/ship/workflow.js",
        "export const meta = { name: 'ship', description: 'Ship it' }\n\
         export default async function () { return 1 }\n",
    );
    write(
        staged.path(),
        "workflows/ship/agents/broken.md",
        "---\ndescription: Broken\nextends: nonexistent_parent\n---\nBroken.",
    );
    let review = compare(
        home.path(),
        super::super::SkillCheck::Skip,
        &machine,
        &before,
        &after,
    );
    let pack = &review.inventory.packs[0];
    let ship = pack
        .items
        .iter()
        .find(|item| item.kind == crate::packs::ItemType::Workflows && item.name == "ship")
        .expect("ship workflow item");
    assert!(
        matches!(
            &ship.fate,
            crate::packs::ItemFate::Failed { message }
                if message.contains("agents/broken.md") && message.contains("nonexistent_parent")
        ),
        "expected workflow item to carry embedded definition failure: {:?}",
        ship.fate
    );
    assert_eq!(
        pack.counts.get(&crate::packs::ItemType::Workflows),
        Some(&0),
        "{:?}",
        pack.counts
    );
    assert!(
        pack.problems.iter().any(|problem| {
            problem.path.ends_with("workflows/ship/agents/broken.md")
                && problem.message.contains("nonexistent_parent")
        }),
        "expected broken embedded file in pack problems: {:?}",
        pack.problems
    );
}

#[test]
fn widening_ranks_auto_approve_between_auto_and_yolo() {
    use Isolation::Host;
    use PermissionMode::{Auto, AutoApprove, Yolo};

    let auto = grants(profile(Some(Auto), None, None, &[]), Host);
    let auto_approve = grants(profile(Some(AutoApprove), None, None, &[]), Host);
    let yolo = grants(profile(Some(Yolo), None, None, &[]), Host);

    assert_eq!(auto_approve.mode, AutoApprove);
    assert_eq!(auto_approve.widened_from(&auto), ["mode"]);
    assert_eq!(yolo.widened_from(&auto_approve), ["mode"]);
    assert!(auto.widened_from(&auto_approve).is_empty());
    assert!(auto_approve.widened_from(&yolo).is_empty());

    for kind in ["codex", "droid"] {
        let mut kind_auto = profile(Some(Auto), None, None, &[]);
        kind_auto.agent = kind.into();
        let mut kind_aa = profile(Some(AutoApprove), None, None, &[]);
        kind_aa.agent = kind.into();
        let g_auto = grants(kind_auto, Host);
        let g_aa = grants(kind_aa, Host);
        assert_eq!(g_aa.mode, Auto, "{kind}");
        assert!(g_aa.widened_from(&g_auto).is_empty(), "{kind}");
    }

    let group_actual: Vec<_> = ["opencode", "kiro", "deepseek", "omp"]
        .into_iter()
        .map(|kind| {
            let mut p_auto = profile(Some(Auto), None, None, &[]);
            p_auto.agent = kind.into();
            let mut p_aa = profile(Some(AutoApprove), None, None, &[]);
            p_aa.agent = kind.into();
            let mut p_yolo = profile(Some(Yolo), None, None, &[]);
            p_yolo.agent = kind.into();
            let g_auto = grants(p_auto, Host);
            let g_aa = grants(p_aa, Host);
            let g_yolo = grants(p_yolo, Host);
            (
                kind,
                g_aa.mode,
                g_aa.recorded_mode,
                g_aa.widened_from(&g_auto),
                g_yolo.widened_from(&g_aa),
                g_aa.widened_from(&g_yolo),
            )
        })
        .collect();
    let group_expected: Vec<_> = ["opencode", "kiro", "deepseek", "omp"]
        .into_iter()
        .map(|kind| (kind, Yolo, AutoApprove, vec!["mode"], vec!["mode"], vec![]))
        .collect();
    assert_eq!(group_actual, group_expected);

    let mut pi_auto = profile(Some(Auto), None, None, &[]);
    pi_auto.agent = "pi".into();
    let mut pi_aa = profile(Some(AutoApprove), None, None, &[]);
    pi_aa.agent = "pi".into();
    let mut pi_yolo = profile(Some(Yolo), None, None, &[]);
    pi_yolo.agent = "pi".into();
    let g_pi_auto = grants(pi_auto, Host);
    let g_pi_aa = grants(pi_aa, Host);
    let g_pi_yolo = grants(pi_yolo, Host);
    assert_eq!(g_pi_aa.mode, Yolo);
    assert_eq!(g_pi_aa.recorded_mode, AutoApprove);
    assert!(g_pi_aa.widened_from(&g_pi_auto).is_empty());
    assert_eq!(g_pi_yolo.widened_from(&g_pi_aa), ["mode"]);
    assert!(g_pi_aa.widened_from(&g_pi_yolo).is_empty());
}
