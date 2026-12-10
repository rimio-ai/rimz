use super::*;

fn publish(repo: &Path) -> String {
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "update fixture"]);
    git_stdout(repo, &["rev-parse", "HEAD"])
}

fn install(fixture: &Fixture, source: &str) {
    let output = fixture.run(&["packs", "install", source, "--yes"]);
    assert!(output.status.success(), "{output:?}");
}

fn worker_mode(fixture: &Fixture, mode: &str) {
    let path = fixture.crew.join("agents/worker.md");
    let text = fs::read_to_string(&path).unwrap();
    write(path, &text.replace("mode: auto", &format!("mode: {mode}")));
}

fn add_cross_source_requirement(fixture: &Fixture) -> (String, String) {
    let skills = fixture.crew.parent().unwrap().join("rimz-skills");
    let manifest = fs::read_to_string(skills.join("rimz-packs.toml")).unwrap();
    write(skills.join("extra/traits/extra.md"), "Extra.");
    write(
        skills.join("rimz-packs.toml"),
        &format!("{manifest}[[pack]]\nname = 'extra'\ndescription = 'Extra'\npath = 'extra'\n"),
    );
    write(
        skills.join("agents/helper.md"),
        "---\ndescription: Helper\nharness: claude\nmode: yolo\ntools: [Read]\n---\nHelp.",
    );
    let skills_commit = publish(&skills);
    let path = fixture.crew.join("rimz-packs.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    write(
        path,
        &manifest.replace("['skills/essential']", "['skills/extra']"),
    );
    (publish(&fixture.crew), skills_commit)
}

#[test]
fn one_update_reviews_and_moves_a_following_dependency_that_lacks_a_new_requirement() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let before = fixture.record();
    let (crew_commit, skills_commit) = add_cross_source_requirement(&fixture);
    let held = fixture.run(&["packs", "update", "crew"]);
    assert_eq!(held.status.code(), Some(1), "{held:?}");
    let stdout = String::from_utf8_lossy(&held.stdout);
    assert!(
        stdout.contains("helper")
            && stdout.contains("mode: yolo [widened]")
            && stdout.contains("Held crew"),
        "the dependency's existing pack must be reviewed: {held:?}"
    );
    assert_eq!(fixture.record(), before);
    let output = fixture.run(&["packs", "update", "--yes"]);
    assert!(
        output.status.success(),
        "one update must move both sources: {output:?}"
    );
    let record = fixture.record();
    assert_eq!(record["sources"][0]["commit"], crew_commit);
    assert_eq!(record["sources"][1]["commit"], skills_commit);
    assert_eq!(record["sources"][1]["pinned"], false);
    assert_eq!(record["sources"][1]["packs"].as_array().unwrap().len(), 2);
}

#[test]
fn a_pinned_dependency_missing_a_new_requirement_refuses_with_a_reinstall_command() {
    let fixture = Fixture::new();
    install(&fixture, "skills/essential@main");
    install(&fixture, "crew");
    let before = fixture.record();
    add_cross_source_requirement(&fixture);
    let output = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Git source skills: no pack extra at its installed commit; available packs: essential"
        ) && stderr.contains(
            "retry after `rimz packs install skills/extra`, which unpins the source, or pin a ref \
             that ships it"
        ) && !stderr.contains(".checkouts/"),
        "{stderr}"
    );
    assert_eq!(fixture.record(), before);
}

#[test]
fn a_following_dependency_still_missing_a_requirement_names_no_reinstall() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let before = fixture.record();
    let path = fixture.crew.join("rimz-packs.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    write(
        path,
        &manifest.replace("['skills/essential']", "['skills/missing']"),
    );
    publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Git source skills: no pack missing at its installed commit; available packs: essential"
        ) && !stderr.contains("retry after"),
        "{stderr}"
    );
    assert_eq!(fixture.record(), before);
}

#[test]
fn provider_switches_with_unchanged_grants_apply_without_asking_and_print_the_new_kind() {
    let fixture = Fixture::new();
    write(
        fixture.crew.join("agents/codex.md"),
        "---\ndescription: Base\n---\nBase.",
    );
    worker_mode(&fixture, "ask");
    publish(&fixture.crew);
    install(&fixture, "crew");
    let path = fixture.crew.join("agents/worker.md");
    let text = fs::read_to_string(&path).unwrap();
    write(path, &text.replace("harness: claude", "harness: codex"));
    let commit = publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("worker") && stdout.contains("  kind: codex\n"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("[widened]") && !stdout.contains("Held crew"),
        "{stdout}"
    );
    assert_eq!(fixture.record()["sources"][0]["commit"], commit);
}

#[test]
fn pinned_skip_hints_select_an_installed_pack_instead_of_adding_defaults() {
    let fixture = Fixture::new();
    install(&fixture, "skills/essential@main");
    let output = fixture.run(&["packs", "update"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("rimz packs install skills/essential`"),
        "{stdout}"
    );
}

#[test]
fn non_widening_updates_apply_without_a_terminal_and_preserve_retired_checkouts() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let before = fixture.record();
    let entry = fixture
        .env
        .agents_home()
        .join("packs")
        .join(before["sources"][0]["entry"].as_str().unwrap());
    let retired = fs::canonicalize(&entry).unwrap();
    worker_mode(&fixture, "ask");
    let commit = publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Updated crew") && stdout.contains("mode: ask"),
        "{stdout}"
    );
    assert!(!stdout.contains("[widened]"), "{stdout}");
    assert!(
        !stdout.contains("(named)"),
        "update reasons are not recorded: {stdout}"
    );
    assert_eq!(fixture.record()["sources"][0]["commit"], commit);
    assert_ne!(fs::canonicalize(&entry).unwrap(), retired);
    assert!(retired.is_dir());
    let output = fixture.run(&["packs", "update", "crew"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Already up to date"),
        "{output:?}"
    );
    assert!(!retired.exists());
}

#[test]
fn one_update_retains_every_sources_retired_checkout_until_the_next_command() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let before = fixture.record();
    let retired: Vec<_> = before["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| {
            fs::canonicalize(
                fixture
                    .env
                    .agents_home()
                    .join("packs")
                    .join(source["entry"].as_str().unwrap()),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(retired.len(), 2);
    worker_mode(&fixture, "ask");
    let crew_commit = publish(&fixture.crew);
    let skills = fixture.crew.parent().unwrap().join("rimz-skills");
    write(skills.join("skills/review/SKILL.md"), "# Revised review");
    let skills_commit = publish(&skills);
    let output = fixture.run(&["packs", "update"]);
    assert!(output.status.success(), "{output:?}");
    let record = fixture.record();
    assert_eq!(record["sources"][0]["commit"], crew_commit);
    assert_eq!(record["sources"][1]["commit"], skills_commit);
    for checkout in &retired {
        assert!(
            checkout.is_dir(),
            "every retired checkout must survive the update command: {checkout:?}"
        );
    }
    let output = fixture.run(&["packs", "include", "crew", "--type", "traits"]);
    assert!(output.status.success(), "{output:?}");
    for checkout in &retired {
        assert!(
            !checkout.exists(),
            "the next pack mutation must collect every retired checkout: {checkout:?}"
        );
    }
}

#[test]
fn an_update_that_breaks_a_workflow_lists_it_failed_and_applies_without_a_terminal() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    write(
        fixture.crew.join("workflows/ship/workflow.js"),
        "export const meta = {\nthis is not js\n",
    );
    let commit = publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for text in ["workflows/ship: failed: line 2: ", "Updated crew"] {
        assert!(stdout.contains(text), "missing {text:?}: {stdout}");
    }
    assert!(!stdout.contains("this is not js"), "{stdout}");
    assert_eq!(fixture.record()["sources"][0]["commit"], commit);
}

#[test]
fn widening_updates_hold_without_a_terminal_until_yes_and_leave_no_hold_record() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let path = fixture.env.agents_home().join("packs/installed.json");
    let before = fs::read(&path).unwrap();
    worker_mode(&fixture, "yolo");
    let commit = publish(&fixture.crew);
    for _ in 0..2 {
        let output = fixture.run(&["packs", "update", "crew"]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        for text in [
            "Held crew",
            "worker",
            "mode",
            "[widened]",
            "rimz packs update crew",
            "--yes",
        ] {
            assert!(stdout.contains(text), "missing {text:?}: {stdout}");
        }
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    let output = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.record()["sources"][0]["commit"], commit);
}

#[test]
fn declining_a_widening_update_on_a_terminal_holds_successfully() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let before = fixture.record();
    worker_mode(&fixture, "yolo");
    publish(&fixture.crew);
    let (code, output) = answer(
        &fixture,
        &["packs", "update", "crew"],
        "Apply this widening update?",
        b"n\n",
    );
    assert_eq!(code, 0, "{output}");
    assert!(
        output.contains("Held crew")
            && output.contains("mode")
            && output.contains("rimz packs update crew"),
        "{output}"
    );
    assert_eq!(fixture.record(), before);
}

#[test]
fn pinned_and_linked_sources_are_skipped_even_with_yes() {
    let fixture = Fixture::new();
    install(&fixture, "crew@main");
    let linked = fixture.env.home_root.join("linked");
    write(
        linked.join("rimz-packs.toml"),
        "[[pack]]\nname = 'local'\ndescription = 'Local'\npath = '.'\n",
    );
    write(linked.join("traits/local.md"), "Local.");
    install(&fixture, linked.to_str().unwrap());
    let before = fixture.record();
    worker_mode(&fixture, "yolo");
    publish(&fixture.crew);
    fs::remove_dir_all(fixture.crew.parent().unwrap().join("rimz-skills")).unwrap();
    let output = fixture.run(&["packs", "update", "--yes"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for text in [
        "crew",
        "pinned at main",
        "rimz packs install crew",
        "essential",
        "local",
        "linked edits show at once",
    ] {
        assert!(stdout.contains(text), "missing {text:?}: {stdout}");
    }
    assert_eq!(fixture.record(), before);
}

#[test]
fn a_failed_source_does_not_stop_later_sources_and_failures_are_reported_last() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let moved = fixture.crew.with_extension("moved");
    fs::rename(&fixture.crew, &moved).unwrap();
    let skills = fixture.crew.parent().unwrap().join("rimz-skills");
    write(skills.join("skills/review/SKILL.md"), "# Revised review");
    let commit = publish(&skills);
    let output = fixture.run(&["packs", "update"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("Updated essential"), "{stdout}");
    assert!(
        stderr.contains("crew: Git source https://github.com/rimio-ai/rimz-crew: fatal:")
            && !stderr.contains("essential:"),
        "{stderr}"
    );
    let record = fixture.record();
    assert_eq!(record["sources"][0]["commit"], fixture.commit);
    assert_eq!(record["sources"][1]["commit"], commit);
}

#[test]
fn source_failures_survive_a_simultaneous_host_link_cleanup_failure() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let before = fixture.record();
    fs::rename(&fixture.crew, fixture.crew.with_extension("moved")).unwrap();
    write(
        fixture.env.home_root.join(".claude/skills"),
        "not a directory",
    );
    let output = fixture.run(&["packs", "update", "crew"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("crew: Git source https://github.com/rimio-ai/rimz-crew:")
            && stderr.contains("host skill link cleanup is incomplete")
            && !stderr.contains("pack change committed"),
        "{stderr}"
    );
    assert_eq!(fixture.record(), before);
}

#[test]
fn update_preserves_installed_selection_and_exclusions_but_resolves_new_requirements() {
    let fixture = Fixture::new();
    let skills = fixture.crew.parent().unwrap().join("rimz-skills");
    let manifest = fs::read_to_string(skills.join("rimz-packs.toml")).unwrap();
    write(skills.join("support/traits/support.md"), "Support.");
    write(
        skills.join("rimz-packs.toml"),
        &format!(
            "{manifest}[[pack]]\nname = 'support'\ndescription = 'Support'\npath = 'support'\n"
        ),
    );
    let skills_commit = publish(&skills);
    let manifest = fs::read_to_string(fixture.crew.join("rimz-packs.toml")).unwrap();
    write(fixture.crew.join("extra/traits/extra.md"), "Extra.");
    write(
        fixture.crew.join("rimz-packs.toml"),
        &format!("{manifest}[[pack]]\nname = 'extra'\ndescription = 'Extra'\npath = 'extra'\n"),
    );
    publish(&fixture.crew);
    install(&fixture, "crew");
    packs::exclude(
        &fixture.env.agents_home(),
        &"extra".parse().unwrap(),
        &ExclusionTarget::Type(ItemType::Traits),
    )
    .unwrap();
    let before = fixture.record();
    let manifest = fs::read_to_string(fixture.crew.join("rimz-packs.toml")).unwrap();
    let manifest = manifest.replace(
        "['skills/essential']",
        "['skills/essential', 'skills/support']",
    );
    write(fixture.crew.join("new/traits/new.md"), "New.");
    write(
        fixture.crew.join("rimz-packs.toml"),
        &format!(
            "{manifest}[[pack]]\nname = 'new-default'\ndescription = 'New'\npath = 'new'\ndefault = true\n"
        ),
    );
    let commit = publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "extra"]);
    assert!(output.status.success(), "{output:?}");
    let record = fixture.record();
    assert_eq!(record["sources"][0]["commit"], commit);
    assert_eq!(record["sources"][0]["packs"], before["sources"][0]["packs"]);
    assert_eq!(record["sources"][1]["commit"], skills_commit);
    assert_eq!(
        record["sources"][1]["packs"].as_array().unwrap().len(),
        2,
        "{record}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("required by crew"),
        "{output:?}"
    );
}

#[test]
fn a_removed_installed_pack_refuses_the_whole_source_update() {
    let fixture = Fixture::new();
    let manifest = fs::read_to_string(fixture.crew.join("rimz-packs.toml")).unwrap();
    write(fixture.crew.join("extra/traits/extra.md"), "Extra.");
    write(
        fixture.crew.join("rimz-packs.toml"),
        &format!("{manifest}[[pack]]\nname = 'extra'\ndescription = 'Extra'\npath = 'extra'\n"),
    );
    publish(&fixture.crew);
    install(&fixture, "crew");
    let before = fixture.record();
    write(fixture.crew.join("rimz-packs.toml"), &manifest);
    publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Git source crew: no pack extra; available packs: crew")
            && stderr.contains("rimz packs remove extra"),
        "{stderr}"
    );
    assert_eq!(fixture.record(), before);
}

#[test]
fn unpinned_third_party_updates_follow_the_default_branch() {
    let fixture = Fixture::new();
    let url = url::Url::from_directory_path(&fixture.crew)
        .unwrap()
        .to_string();
    install(&fixture, &url);
    worker_mode(&fixture, "ask");
    let commit = publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew"]);
    assert!(output.status.success(), "{output:?}");
    let record = fixture.record();
    assert_eq!(record["sources"][0]["commit"], commit);
    assert_eq!(record["sources"][0]["ref"], "main");
    assert_eq!(record["sources"][0]["pinned"], false);
}

#[test]
fn updates_fetch_the_recorded_transport_not_a_normalized_neighbor() {
    let fixture = Fixture::new();
    let repo = fixture.env.home_root.join("transport.git");
    let neighbor = fixture.env.home_root.join("transport");
    for target in [&repo, &neighbor] {
        git(
            &fixture.env.project_root,
            &[
                "clone",
                "--",
                fixture.crew.to_str().unwrap(),
                target.to_str().unwrap(),
            ],
        );
    }
    git(&repo, &["config", "user.name", "Pack Test"]);
    git(&repo, &["config", "user.email", "packs@example.test"]);
    let url = url::Url::from_directory_path(&repo).unwrap().to_string();
    install(&fixture, &url);
    let path = repo.join("agents/worker.md");
    let text = fs::read_to_string(&path).unwrap();
    write(path, &text.replace("mode: auto", "mode: ask"));
    let commit = publish(&repo);
    let output = fixture.run(&["packs", "update", "crew"]);
    assert!(output.status.success(), "{output:?}");
    let record = fixture.record();
    assert_eq!(
        record["sources"][0]["commit"], commit,
        "updates must fetch the recorded URL"
    );
    assert_eq!(record["sources"][0]["url"], url);
}

#[test]
fn unknown_update_packs_fail_and_list_installed_names() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let before = fixture.record();
    let output = fixture.run(&["packs", "update", "absent"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown pack absent; installed packs: crew, essential"),
        "{stderr}"
    );
    assert_eq!(fixture.record(), before);
}

#[test]
fn a_pack_workflow_run_reads_its_definition_through_the_entry_link_across_an_update() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    fixture.env.record(&fixture.env.project_root);
    let state = rimz::StatePaths::for_project_root_under(
        &fixture.env.project_root,
        &fixture.env.rimz_home(),
    )
    .unwrap();
    // A run seals the script it reads at its start, beside the directory it read it from.
    let sealed = || {
        let started = fixture.run(&["workflow", "run", "ship"]);
        assert!(started.status.success(), "{started:?}");
        let stdout = String::from_utf8(started.stdout).unwrap();
        let id = stdout
            .split_whitespace()
            .find(|word| word.starts_with("wf_"))
            .unwrap_or_else(|| panic!("the receipt names the run: {stdout}"));
        let root = state.workflow_runs_dir().join(id).join("files/1/root");
        let read: Value =
            serde_json::from_slice(&fs::read(root.join("read.json")).unwrap()).unwrap();
        let script = fs::read_to_string(root.join("workflow/workflow.js")).unwrap();
        (PathBuf::from(read["origin_dir"].as_str().unwrap()), script)
    };
    let record = fixture.record();
    let entry = record["sources"][0]["entry"].as_str().unwrap();
    let packs = fixture.env.agents_home().join("packs");
    let installed = packs
        .join(".checkouts")
        .join(format!("{entry}-{}", fixture.commit));
    assert!(installed.is_dir());
    // The run records the stable entry link, never the commit's checkout.
    let (dir, _) = sealed();
    assert_eq!(dir, packs.join(entry).join("workflows/ship"));

    let path = fixture.crew.join("workflows/ship/workflow.js");
    let text = fs::read_to_string(&path).unwrap();
    write(&path, &format!("// updated\n{text}"));
    let commit = publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.record()["sources"][0]["commit"], commit);
    // The update keeps the checkout it retired; the next pack change collects it.
    let output = fixture.run(&["packs", "exclude", "crew:craft", "--type", "traits"]);
    assert!(output.status.success(), "{output:?}");
    assert!(!installed.exists(), "the old checkout is collected");
    let (dir, script) = sealed();
    assert_eq!(dir, packs.join(entry).join("workflows/ship"));
    assert!(script.starts_with("// updated\n"), "{script}");
}

#[test]
fn a_pack_newly_selected_at_an_unmoved_commit_is_range_checked() {
    let fixture = Fixture::new();
    let skills = fixture.crew.parent().unwrap().join("rimz-skills");
    let manifest = fs::read_to_string(skills.join("rimz-packs.toml")).unwrap();
    write(skills.join("extra/traits/extra.md"), "Extra.");
    write(
        skills.join("rimz-packs.toml"),
        &format!(
            "{manifest}[[pack]]\nname = 'extra'\ndescription = 'Extra'\npath = 'extra'\n\
             rimz = '>=999.0.0'\n"
        ),
    );
    let skills_commit = publish(&skills);
    install(&fixture, "crew");
    let path = fixture.env.agents_home().join("packs/installed.json");
    let before = fs::read(&path).unwrap();
    let manifest = fixture.crew.join("rimz-packs.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    write(
        &manifest,
        &text.replace("['skills/essential']", "['skills/extra']"),
    );
    publish(&fixture.crew);
    let output = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected = format!(
        "extra from skills at {} requires RimZ >=999.0.0, but this is RimZ {}.",
        &skills_commit[..8],
        env!("CARGO_PKG_VERSION")
    );
    assert!(
        stdout.contains(&expected) && !stdout.contains("Updated"),
        "{stdout}"
    );
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn an_update_that_needs_another_rimz_holds_its_source_and_others_carry_on() {
    let fixture = Fixture::new();
    install(&fixture, "crew");
    let path = fixture.env.agents_home().join("packs/installed.json");
    let before = fs::read(&path).unwrap();
    let manifest = fixture.crew.join("rimz-packs.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    write(
        &manifest,
        &text.replacen("path = '.'\n", "path = '.'\nrimz = '>=999.0.0'\n", 1),
    );
    let held = publish(&fixture.crew);
    let expected = format!(
        "Held crew: crew from crew at {} requires RimZ >=999.0.0, but this is RimZ {}.",
        &held[..8],
        env!("CARGO_PKG_VERSION")
    );
    let output = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains(&expected) && stdout.contains("rimz update") && !stdout.contains("Updated"),
        "{stdout}"
    );
    assert!(
        stderr.contains(
            "Pack updates incomplete:\n  crew: update held: a pack needs another RimZ version"
        ),
        "{stderr}"
    );
    assert_eq!(fs::read(&path).unwrap(), before);

    let skills = fixture.crew.parent().unwrap().join("rimz-skills");
    write(skills.join("skills/review/SKILL.md"), "# Revised review");
    let moved = publish(&skills);
    let output = fixture.run(&["packs", "update", "--yes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&expected) && stdout.contains("Updated essential."),
        "{stdout}"
    );
    let record = fixture.record();
    assert_eq!(record["sources"][0]["commit"], fixture.commit);
    assert_eq!(record["sources"][1]["commit"], moved);
}

#[test]
fn kindless_inheriting_subagent_widening_capabilities_holds_pack_update() {
    let fixture = Fixture::new();
    let path = fixture.crew.join("subagents/general.md");
    write(
        &path,
        "---\ndescription: General\nmodel: inherit\ncapabilities: [read]\n---\nWork.",
    );
    publish(&fixture.crew);
    install(&fixture, "crew");
    let before = fixture.record();
    write(
        &path,
        "---\ndescription: General\nmodel: inherit\ncapabilities: [read, write]\n---\nWork.",
    );
    let updated = publish(&fixture.crew);
    let held = fixture.run(&["packs", "update", "crew"]);
    assert_eq!(held.status.code(), Some(1), "{held:?}");
    let stdout = String::from_utf8_lossy(&held.stdout);
    assert!(
        stdout.contains("general (subagents)")
            && stdout.contains("[widened]")
            && stdout.contains("Held crew"),
        "widening a kindless inheriting subagent must hold the update: {held:?}"
    );
    assert_eq!(fixture.record(), before);
    let accepted = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert!(accepted.status.success(), "{accepted:?}");
    assert_eq!(fixture.record()["sources"][0]["commit"], updated);
}

#[test]
fn yolo_group_auto_approve_shows_both_modes_and_moving_to_yolo_holds_update() {
    let fixture = Fixture::new();
    let path = fixture.crew.join("agents/kiro_worker.md");
    write(
        &path,
        "---\ndescription: Kiro worker\nharness: kiro\nmode: auto\n---\n",
    );
    publish(&fixture.crew);
    install(&fixture, "crew");

    // Moving auto -> auto-approve on a Yolo-group kind widens to Yolo transport and displays both
    // the transport and recorded modes.
    write(
        &path,
        "---\ndescription: Kiro worker\nharness: kiro\nmode: auto-approve\n---\n",
    );
    let aa_commit = publish(&fixture.crew);
    let held_aa = fixture.run(&["packs", "update", "crew"]);
    assert_eq!(held_aa.status.code(), Some(1), "{held_aa:?}");
    let stdout_aa = String::from_utf8_lossy(&held_aa.stdout);
    assert!(
        stdout_aa.contains("kiro_worker (agents)")
            && stdout_aa.contains("mode: yolo (recorded auto-approve) [widened]")
            && stdout_aa.contains("Held crew: kiro_worker: mode."),
        "auto -> auto-approve on kiro must display both modes and hold: {stdout_aa}"
    );
    let accepted_aa = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert!(accepted_aa.status.success(), "{accepted_aa:?}");
    assert_eq!(fixture.record()["sources"][0]["commit"], aa_commit);

    // Moving auto-approve -> yolo on a Yolo-group kind widens the recorded child ceiling and must
    // hold again.
    write(
        &path,
        "---\ndescription: Kiro worker\nharness: kiro\nmode: yolo\n---\n",
    );
    let yolo_commit = publish(&fixture.crew);
    let held_yolo = fixture.run(&["packs", "update", "crew"]);
    assert_eq!(held_yolo.status.code(), Some(1), "{held_yolo:?}");
    let stdout_yolo = String::from_utf8_lossy(&held_yolo.stdout);
    assert!(
        stdout_yolo.contains("kiro_worker (agents)")
            && stdout_yolo.contains("mode: yolo [widened]")
            && stdout_yolo.contains("Held crew: kiro_worker: mode."),
        "auto-approve -> yolo on kiro must hold as a recorded-mode widening: {stdout_yolo}"
    );
    assert_eq!(fixture.record()["sources"][0]["commit"], aa_commit);
    let accepted_yolo = fixture.run(&["packs", "update", "crew", "--yes"]);
    assert!(accepted_yolo.status.success(), "{accepted_yolo:?}");
    assert_eq!(fixture.record()["sources"][0]["commit"], yolo_commit);
}
