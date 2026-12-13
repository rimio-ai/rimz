use super::*;

/// Runs `rimz packs customize <args>` on a terminal with `VISUAL` set, returning its exit status
/// and everything it printed.
fn customize_on_a_terminal(
    env: &Env,
    args: &[&str],
    visual: &str,
) -> (portable_pty::ExitStatus, String) {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::Read as _;

    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.args(["packs", "customize"]);
    command.args(args);
    command.env("VISUAL", visual);
    command.env("NO_COLOR", "1");
    command.cwd(&env.project_root);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0; 4096];
        while let Ok(read) = reader.read(&mut buffer) {
            if read == 0 {
                break;
            }
            output.extend_from_slice(&buffer[..read]);
        }
        let _ = tx.send(output);
    });
    let bytes = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .unwrap_or_else(|error| {
            let _ = child.kill();
            panic!("customize did not close its terminal: {error}");
        });
    let output = String::from_utf8_lossy(&bytes).into_owned();
    (child.wait().unwrap(), output)
}

fn frontmatter(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap();
    let (yaml, _) = text
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---")
        .unwrap();
    serde_saphyr::from_str(yaml).unwrap()
}

/// Installs the test packs with `crew:writer`, an agent no other type names.
fn writer(env: &Env) -> PathBuf {
    let source = installed(env);
    write(
        source.join("crew/agents/writer.md"),
        "---\ndescription: Writer\nharness: pi\n---\nWrite.",
    );
    source
}

#[test]
fn customize_prints_the_receipt_and_prune_output_before_opening_the_editor() {
    let env = Env::new();
    installed(&env);
    let root = env.home_root.join(".claude/skills");
    fs::create_dir_all(&root).unwrap();
    symlink(
        env.agents_home().join("packs/removed/skills/stale"),
        root.join("stale"),
    )
    .unwrap();
    let (status, output) = customize_on_a_terminal(
        &env,
        &["crew:coder", "--type", "agents"],
        "sh -c 'echo editor-opened; exit 7' editor",
    );
    assert!(status.success(), "{status:?}: {output}");
    let created = output.find("Created ").expect(&output);
    let pruned = output.find("Skill links removed from ").expect(&output);
    let editor = output.find("editor-opened").expect(&output);
    assert!(created < pruned && pruned < editor, "{output}");
    let path = env.agents_home().join("agents/coder.md");
    assert!(
        output.contains(&format!(
            "warning: editor exited with exit status: 7; override kept at {}",
            path.display()
        )),
        "{output}"
    );
    assert!(path.is_file());
    assert!(!root.join("stale").is_symlink());
}

#[test]
fn customize_inherits_agents_and_subagents_and_does_not_open_a_nonterminal_editor() {
    for (tree, name, listing) in [
        ("agents", "coder", "agents"),
        ("subagents", "helper", "subagents"),
    ] {
        let env = Env::new();
        let source = installed(&env);
        let shipped = source.join(format!("crew/{tree}/{name}.md"));
        write(
            &shipped,
            "---\ndescription: 'A coder: with # punctuation'\nharness: pi\nmodel: custom\neffort: high\ntools: [Read]\n---\nShipped craft.",
        );
        let path = env.agents_home().join(format!("{tree}/{name}.md"));
        let marker = env.home_root.join("editor-ran");
        env.rimz()
            .args([
                "packs",
                "customize",
                &format!("crew:{name}"),
                "--type",
                tree,
            ])
            .env("VISUAL", format!("touch {}", marker.display()))
            .env("EDITOR", format!("touch {}", marker.display()))
            .assert()
            .success()
            .stdout(contains(path.to_str().unwrap()))
            .stdout(contains(format!("inherits crew:{name}")))
            .stdout(contains(format!("rimz packs diff crew:{name}")))
            .stdout(contains("rimz agents validate"));
        assert!(!marker.exists());
        let text = fs::read_to_string(&path).unwrap();
        let (yaml, _) = text
            .strip_prefix("---\n")
            .unwrap()
            .split_once("\n---")
            .unwrap();
        let frontmatter: Value = serde_saphyr::from_str(yaml).unwrap();
        assert_eq!(frontmatter["extends"], format!("crew:{name}"));
        assert!(!text.contains("Shipped craft."));
        let profiles = json(&env, &[listing, "profiles", "--json"]);
        let row = profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        assert_eq!(row["description"], "A coder: with # punctuation");
        assert_eq!(row["model"], "custom");
        assert_eq!(row["effort"], "high");
        env.rimz()
            .args(["packs", "show", "crew"])
            .assert()
            .success()
            .stdout(contains(format!("overridden by {}", path.display())));
        env.rimz()
            .args(["packs", "diff", &format!("crew:{name}"), "--type", tree])
            .assert()
            .success()
            .stdout(contains(format!("inherits crew:{name}")))
            .stdout(contains(text));
        env.rimz()
            .args(["packs", "reset", &format!("crew:{name}"), "--type", tree])
            .assert()
            .success()
            .stdout(contains(path.to_str().unwrap()))
            .stdout(contains("loads"));
        assert!(!path.exists());
    }
}

#[test]
fn customize_uses_the_shipped_filename_and_preserves_an_explicit_name() {
    let env = Env::new();
    let source = installed(&env);
    write(
        source.join("crew/agents/filename.md"),
        "---\nname: named\ndescription: Named\nharness: pi\n---\nCraft.",
    );
    env.rimz()
        .args(["packs", "customize", "crew:named"])
        .assert()
        .success();
    let path = env.agents_home().join("agents/filename.md");
    let text = fs::read_to_string(path).unwrap();
    let (yaml, _) = text
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---")
        .unwrap();
    let frontmatter: Value = serde_saphyr::from_str(yaml).unwrap();
    assert_eq!(frontmatter["name"], "named");
    assert!(
        json(&env, &["agents", "profiles", "--json"])
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "named")
    );
}

#[test]
fn customize_copy_preserves_definition_bytes_and_skill_ancillary_files() {
    let env = Env::new();
    let source = installed(&env);
    write(
        source.join("crew/skills/coder/scripts/run.sh"),
        "#!/bin/sh\necho craft\n",
    );
    write(
        source.join("crew/workflows/ship/checks/ship.sh"),
        "#!/bin/sh\necho ship\n",
    );
    for (target, kind, relative) in [
        ("crew:coder", "agents", "agents/coder.md"),
        ("crew:coder", "skills", "skills/coder/SKILL.md"),
        ("crew:ship", "workflows", "workflows/ship/workflow.js"),
    ] {
        env.rimz()
            .args(["packs", "customize", target, "--type", kind, "--copy"])
            .assert()
            .success()
            .stdout(contains("copy, no longer follows crew"))
            .stdout(contains(format!(
                "Edit {}",
                env.agents_home().join(relative).display()
            )));
        assert_eq!(
            fs::read(env.agents_home().join(relative)).unwrap(),
            fs::read(source.join("crew").join(relative)).unwrap()
        );
    }
    assert_eq!(
        fs::read(env.agents_home().join("skills/coder/scripts/run.sh")).unwrap(),
        b"#!/bin/sh\necho craft\n"
    );
    assert_eq!(
        fs::read(env.agents_home().join("workflows/ship/checks/ship.sh")).unwrap(),
        b"#!/bin/sh\necho ship\n"
    );
    let show = json(&env, &["packs", "show", "crew", "--json"]);
    assert_eq!(
        item(&show, "workflows", "ship")["fate"]["path"],
        env.agents_home().join("workflows/ship").to_str().unwrap()
    );
    let show = json(&env, &["packs", "show", "crew", "--json"]);
    assert_eq!(
        item(&show, "skills", "coder")["fate"]["path"],
        env.agents_home()
            .join("skills/coder/SKILL.md")
            .to_str()
            .unwrap()
    );
}

#[test]
fn customize_refuses_existing_overrides_and_unclaimed_destinations_without_replacing_bytes() {
    for claims_name in [true, false] {
        let env = Env::new();
        installed(&env);
        let path = env.agents_home().join("agents/coder.md");
        let original = if claims_name {
            "---\ndescription: Home\nharness: pi\n---\nKeep."
        } else {
            "---\nname: another\ndescription: Home\nharness: pi\n---\nKeep."
        };
        write(&path, original);
        let output = env
            .rimz()
            .args(["packs", "customize", "crew:coder", "--type", "agents"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        if claims_name {
            assert!(
                error.contains("rimz packs diff crew:coder --type agents"),
                "{error}"
            );
            assert!(
                error.contains("rimz packs reset crew:coder --type agents"),
                "{error}"
            );
        }
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }
}

#[test]
fn copy_only_types_name_the_copy_command_and_failed_parents_refuse_inheritance() {
    for (name, kind) in [
        ("pair", "teams"),
        ("craft", "traits"),
        ("pi", "agents"),
        ("coder", "skills"),
        ("ship", "workflows"),
    ] {
        let env = Env::new();
        installed(&env);
        env.rimz()
            .args([
                "packs",
                "customize",
                &format!("crew:{name}"),
                "--type",
                kind,
            ])
            .assert()
            .code(2)
            .stderr(contains(format!(
                "rimz packs customize crew:{name} --type {kind} --copy"
            )));
    }
    let env = Env::new();
    let source = installed(&env);
    write(
        source.join("crew/agents/broken.md"),
        "---\ndescription: Broken\nextends: missing\n---\n",
    );
    env.rimz()
        .args(["packs", "customize", "crew:broken"])
        .assert()
        .code(1)
        .stderr(contains(
            "rimz packs customize crew:broken --type agents --copy",
        ));
    env.rimz()
        .args(["packs", "customize", "crew:broken", "--copy"])
        .assert()
        .success();
}

#[test]
fn customize_can_resolve_a_pack_conflict_with_a_qualified_parent() {
    let env = Env::new();
    let source = installed(&env);
    write(
        source.join("tools/agents/coder.md"),
        "---\ndescription: Rival\nharness: pi\n---\nRival.",
    );
    env.rimz()
        .args(["packs", "customize", "crew:coder", "--type", "agents"])
        .assert()
        .success();
    env.rimz().args(["agents", "validate"]).assert().success();
}

#[test]
fn excluded_items_refuse_every_override_verb_and_name_the_working_include_command() {
    for whole_type in [false, true] {
        let env = Env::new();
        installed(&env);
        let mut exclude = env.rimz();
        exclude
            .args([
                "packs",
                "exclude",
                if whole_type { "crew" } else { "crew:coder" },
                "--type",
                "agents",
            ])
            .assert()
            .success();
        for verb in ["customize", "diff", "reset"] {
            env.rimz()
                .args(["packs", verb, "crew:coder", "--type", "agents"])
                .assert()
                .code(1)
                .stderr(contains(if whole_type {
                    "rimz packs include crew --type agents"
                } else {
                    "rimz packs include crew:coder --type agents"
                }));
        }
    }
}

#[test]
fn override_verbs_share_selector_errors() {
    let env = Env::new();
    installed(&env);
    for verb in ["customize", "diff", "reset"] {
        for target in ["bad!:coder", "crew:", "crew:coder"] {
            env.rimz().args(["packs", verb, target]).assert().code(2);
        }
        env.rimz()
            .args(["packs", verb, "absent:coder"])
            .assert()
            .code(1);
        env.rimz()
            .args(["packs", verb, "crew:absent"])
            .assert()
            .code(1);
    }
}

#[test]
fn skill_copy_refuses_symlinks_without_publishing_a_partial_override() {
    let env = Env::new();
    let source = installed(&env);
    let link = source.join("crew/skills/coder/linked");
    symlink("SKILL.md", &link).unwrap();
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .code(1)
        .stderr(contains("skills/coder/linked"));
    assert!(!env.agents_home().join("skills/coder").exists());
}

#[test]
fn diff_handles_no_override_copies_and_skill_additions_and_deletions() {
    let env = Env::new();
    let source = installed(&env);
    let show = json(&env, &["packs", "show", "crew", "--json"]);
    let shipped_path = item(&show, "subagents", "helper")["path"].as_str().unwrap();
    env.rimz()
        .args(["packs", "diff", "crew:helper"])
        .assert()
        .success()
        .stdout(contains("no override"))
        .stdout(contains(shipped_path));
    env.rimz()
        .args(["packs", "reset", "crew:helper"])
        .assert()
        .success()
        .stdout(contains("already"));
    write(
        env.agents_home().join("subagents/helper.md"),
        "---\ndescription: Mine\nharness: pi\n---\nMine.",
    );
    env.rimz()
        .args(["packs", "diff", "crew:helper"])
        .assert()
        .success()
        .stdout(contains(format!("--- {shipped_path}\n")))
        .stdout(contains(format!(
            "+++ {}\n",
            env.agents_home().join("subagents/helper.md").display()
        )))
        .stdout(contains("-Help."))
        .stdout(contains("+Mine."));
    write(source.join("crew/skills/coder/removed.txt"), "Removed\n");
    write(env.agents_home().join("skills/coder/SKILL.md"), "# Home\n");
    write(env.agents_home().join("skills/coder/added.txt"), "Added\n");
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains("-# Coder"))
        .stdout(contains("+# Home"))
        .stdout(contains("removed.txt"))
        .stdout(contains("-Removed"))
        .stdout(contains("added.txt"))
        .stdout(contains("+Added"));
}

#[test]
fn diff_distinguishes_a_deleted_empty_skill_file_from_an_unchanged_file() {
    let env = Env::new();
    let source = installed(&env);
    write(source.join("crew/skills/coder/py.typed"), "");
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    fs::remove_file(env.agents_home().join("skills/coder/py.typed")).unwrap();
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains(
            "py.typed\n    +++ /dev/null\n    @@ deleted file @@",
        ));
}

#[test]
fn diff_of_a_copy_prints_only_differing_files_or_one_matching_line() {
    let env = Env::new();
    let source = installed(&env);
    write(source.join("crew/skills/coder/notes.md"), "Notes\n");
    let skill = env.agents_home().join("skills/coder");
    let helper = env.agents_home().join("subagents/helper.md");
    let ship = env.agents_home().join("workflows/ship");
    for (name, tree, path) in [
        ("coder", "skills", &skill),
        ("helper", "subagents", &helper),
        ("ship", "workflows", &ship),
    ] {
        let item = format!("crew:{name}");
        env.rimz()
            .args(["packs", "customize", &item, "--type", tree, "--copy"])
            .assert()
            .success();
        env.rimz()
            .args(["packs", "diff", &item, "--type", tree])
            .assert()
            .success()
            .stdout(format!(
                "{item} override at {} matches the shipped item.\n",
                path.display()
            ));
    }
    write(skill.join("notes.md"), "Edited\n");
    let assert = env
        .rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    assert!(stdout.contains("    -Notes\n    +Edited\n"), "{stdout}");
    assert!(!stdout.contains("SKILL.md"), "{stdout}");
    assert!(!stdout.contains("matches the shipped item"), "{stdout}");
    write(ship.join("workflow.js"), "// Edited\n");
    env.rimz()
        .args(["packs", "diff", "crew:ship", "--type", "workflows"])
        .assert()
        .success()
        .stdout(contains("+// Edited"));
    env.rimz()
        .args(["packs", "reset", "crew:ship", "--type", "workflows"])
        .assert()
        .success();
    assert!(!ship.exists());
    let show = json(&env, &["packs", "show", "crew", "--json"]);
    assert_eq!(item(&show, "workflows", "ship")["fate"]["state"], "loads");
}

#[test]
fn diff_renders_home_skill_symlinks_without_following_their_targets() {
    let env = Env::new();
    installed(&env);
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    symlink(
        "missing-target",
        env.agents_home().join("skills/coder/link"),
    )
    .unwrap();
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains("+++ "))
        .stdout(contains("+symlink to missing-target"));
}

#[test]
fn reset_refuses_a_home_tree_linked_to_the_shipped_items() {
    for (kind, relative) in [("agents", "coder.md"), ("skills", "coder/SKILL.md")] {
        let env = Env::new();
        let source = installed(&env);
        symlink(source.join("crew").join(kind), env.agents_home().join(kind)).unwrap();
        let before = json(&env, &["packs", "show", "crew", "--json"]);
        let shipped = item(&before, kind, "coder")["path"].as_str().unwrap();
        let home = env.agents_home().join(kind).join(relative);
        let original = fs::read(&home).unwrap();
        env.rimz()
            .args(["packs", "reset", "crew:coder", "--type", kind])
            .assert()
            .code(1)
            .stderr(contains("home entry resolves to the shipped item"))
            .stderr(contains("nothing was removed"))
            .stderr(contains(home.parent().unwrap().to_str().unwrap()))
            .stderr(contains(shipped));
        assert_eq!(fs::read(&home).unwrap(), original);
        assert!(source.join("crew").join(kind).join(relative).exists());
    }
}

#[test]
fn reset_refuses_a_configured_command_even_inside_the_teams_home_tree() {
    let env = Env::new();
    installed(&env);
    let teams = env.agents_home().join("teams");
    let config = teams.join("config.toml");
    let original = "[agents.commands]\npair = 'true'\n";
    write(&config, original);
    env.rimz()
        .env("RIMZ_HOME", &teams)
        .env("RIMZ_AGENTS_HOME", env.agents_home())
        .args(["packs", "reset", "crew:pair"])
        .assert()
        .code(1)
        .stderr(contains("configured command"))
        .stderr(contains(config.to_str().unwrap()));
    assert_eq!(fs::read_to_string(&config).unwrap(), original);
}

#[test]
fn reset_refuses_cross_tree_and_configured_command_overrides_and_diff_names_the_command() {
    let env = Env::new();
    installed(&env);
    let cross_tree = env.agents_home().join("subagents/coder.md");
    write(
        &cross_tree,
        "---\ndescription: Home\nharness: pi\n---\nKeep.",
    );
    env.rimz()
        .args(["packs", "reset", "crew:coder", "--type", "agents"])
        .assert()
        .code(1)
        .stderr(contains(cross_tree.to_str().unwrap()));
    assert!(cross_tree.exists());
    env.rimz()
        .args(["packs", "customize", "crew:coder", "--type", "agents"])
        .assert()
        .code(1)
        .stderr(contains("only overrides in this item's own home tree"));
    let config = env.rimz_home().join("config.toml");
    write(&config, "[agents.commands]\npair = 'true'\n");
    env.rimz()
        .args(["packs", "customize", "crew:pair", "--copy"])
        .assert()
        .code(1)
        .stderr(contains("only overrides in this item's own home tree"));
    env.rimz()
        .args(["packs", "reset", "crew:pair"])
        .assert()
        .code(1)
        .stderr(contains(config.to_str().unwrap()));
    env.rimz()
        .args(["packs", "diff", "crew:pair"])
        .assert()
        .success()
        .stdout(contains(config.to_str().unwrap()))
        .stdout(contains("command pair"));
}

#[test]
fn reset_unlinks_home_symlinks_without_touching_definition_or_skill_targets() {
    for skill in [false, true] {
        let env = Env::new();
        installed(&env);
        let target = env.home_root.join("keep");
        let (path, kind) = if skill {
            write(target.join("SKILL.md"), "# Keep");
            (env.agents_home().join("skills/coder"), "skills")
        } else {
            write(&target, "---\ndescription: Keep\nharness: pi\n---\nKeep.");
            (env.agents_home().join("agents/coder.md"), "agents")
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(&target, &path).unwrap();
        env.rimz()
            .args(["packs", "reset", "crew:coder", "--type", kind])
            .assert()
            .success();
        assert!(!path.is_symlink());
        assert!(target.exists());
    }
}

#[test]
fn skill_overrides_reset_with_a_relative_agents_home() {
    let env = Env::new();
    let source = source(&env);
    env.rimz()
        .env("RIMZ_AGENTS_HOME", "library")
        .args(["packs", "install"])
        .arg(&source)
        .assert()
        .success();
    env.rimz()
        .env("RIMZ_AGENTS_HOME", "library")
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    let path = env.project_root.join("library/skills/coder");
    assert!(path.join("SKILL.md").exists());
    env.rimz()
        .env("RIMZ_AGENTS_HOME", "library")
        .args(["packs", "reset", "crew:coder", "--type", "skills"])
        .assert()
        .success();
    assert!(!path.exists());
}

#[test]
fn customize_sets_fields_on_several_inheriting_overrides_without_opening_an_editor() {
    let env = Env::new();
    let source = writer(&env);
    write(
        source.join("crew/agents/tiered.md"),
        "---\ndescription: Tiered\nharness: pi\ntier: senior\n---\nTiered.",
    );
    let marker = env.home_root.join("editor-ran");
    let (status, output) = customize_on_a_terminal(
        &env,
        &[
            "crew:writer",
            "crew:tiered",
            "--set",
            "model=fable",
            "--set",
            "tools=[Read, Grep]",
        ],
        &format!("touch {}", marker.display()),
    );
    assert!(status.success(), "{output}");
    assert!(!marker.exists(), "{output}");
    assert!(!output.contains("Edit "), "{output}");
    let profiles = json(&env, &["agents", "profiles", "--json"]);
    for name in ["writer", "tiered"] {
        let path = env.agents_home().join(format!("agents/{name}.md"));
        assert!(
            output.contains(&format!(
                "Created {} (inherits crew:{name}).",
                path.display()
            )),
            "{output}"
        );
        let frontmatter = frontmatter(&path);
        assert_eq!(frontmatter["extends"], format!("crew:{name}"));
        assert_eq!(frontmatter["model"], "fable");
        assert_eq!(frontmatter["tools"], serde_json::json!(["Read", "Grep"]));
        let row = profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        assert_eq!(row["model"], "fable", "{row}");
    }

    // `harness` is an editable field on an inheriting stub.
    let env = Env::new();
    writer(&env);
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:writer",
            "--set",
            "harness=codex",
            "--set",
            "tools=[]",
            "--set",
            "description=Custom writer",
        ])
        .assert()
        .success();
    let fm = frontmatter(&env.agents_home().join("agents/writer.md"));
    assert_eq!(fm["extends"], "crew:writer");
    assert_eq!(fm["harness"], "codex");
    assert_eq!(fm["description"], "Custom writer");
    let profiles = json(&env, &["agents", "profiles", "--json"]);
    let row = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "writer")
        .unwrap();
    assert_eq!(row["harness"], "codex", "{row}");
    assert_eq!(row["description"], "Custom writer", "{row}");
    assert!(row.get("agent").is_none(), "{row}");
}

#[test]
fn customize_opens_the_editor_once_on_every_written_override() {
    let env = Env::new();
    writer(&env);
    let (status, output) = customize_on_a_terminal(
        &env,
        &["crew:writer", "crew:helper"],
        "sh -c 'echo \"editor-opened:$#:$*\"' editor",
    );
    assert!(status.success(), "{output}");
    let writer = env.agents_home().join("agents/writer.md");
    let helper = env.agents_home().join("subagents/helper.md");
    assert!(writer.is_file() && helper.is_file(), "{output}");
    assert_eq!(output.matches("editor-opened").count(), 1, "{output}");
    assert!(
        output.contains(&format!(
            "editor-opened:2:{} {}",
            writer.display(),
            helper.display()
        )),
        "{output}"
    );
}

#[test]
fn customize_checks_every_target_and_field_before_writing_any() {
    let copy_only = |name: &str, kind: &str| {
        format!(
            "`--set` needs an inheriting override, and this item supports only a copy; \
             run `rimz packs customize crew:{name} --type {kind} --copy` without `--set`"
        )
    };
    let cases: Vec<(Vec<&str>, i32, Vec<String>)> = vec![
        (
            vec!["crew:writer", "crew:missing"],
            1,
            vec!["missing".into()],
        ),
        (
            vec!["crew:writer", "crew:craft", "--set", "model=x"],
            2,
            vec![copy_only("craft", "traits")],
        ),
        (
            vec!["crew:writer", "crew:ship", "--set", "model=x"],
            2,
            vec![copy_only("ship", "workflows")],
        ),
        (
            vec!["crew:writer", "--copy", "--set", "model=x"],
            2,
            vec!["'--copy' cannot be used with '--set <FIELD=VALUE>'".into()],
        ),
        (
            vec!["crew:writer", "--set", "model"],
            2,
            vec!["invalid value 'model' for '--set <FIELD=VALUE>': use FIELD=VALUE".into()],
        ),
        (
            vec!["crew:writer", "crew:helper", "--set", "#x=1"],
            2,
            vec![
                "--set #x=1: is not a field name; use lowercase letters, digits, `-`, and `_`"
                    .into(),
            ],
        ),
        (
            vec!["crew:writer", "crew:helper", "--set", "\"name\"=x"],
            2,
            vec![
                "--set \"name\"=x: is not a field name; use lowercase letters, digits, `-`, and `_`"
                    .into(),
            ],
        ),
        (
            vec!["crew:writer", "crew:helper", "--set", "colour=red"],
            2,
            vec!["--set colour=red: ".into(), "unknown field `colour`".into()],
        ),
        (
            vec!["crew:writer", "crew:helper", "--set", "model=[a"],
            2,
            vec!["--set model=[a: is not one YAML value: ".into()],
        ),
        (
            vec!["crew:writer", "crew:helper", "--set", "effort=[a, b]"],
            2,
            vec![
                "--set effort=[a, b]: ".into(),
                "malformed frontmatter".into(),
            ],
        ),
        (
            vec![
                "crew:writer",
                "--set",
                "capabilities=[bash]",
                "--set",
                "tools=[Bash]",
            ],
            2,
            vec!["--set tools=[Bash]: sets both `capabilities:` and `tools:`; keep one".into()],
        ),
        (
            vec!["crew:writer", "--set", "skills=[a, +b]"],
            2,
            vec!["--set skills=[a, +b]: sets `skills:` mixing `+` entries with plain ones".into()],
        ),
        (
            vec!["crew:writer", "--set", "extends=other"],
            2,
            vec!["--set extends=other: customize writes this field itself".into()],
        ),
        (
            vec!["crew:writer", "--set", "agent=claude"],
            2,
            vec!["--set agent=claude: ".into(), "`harness: claude`".into()],
        ),
        (
            vec!["crew:writer", "--set", "description=\"\""],
            2,
            vec![
                "--set description=\"\": ".into(),
                "has no non-empty `description:`".into(),
            ],
        ),
        (
            vec!["crew:writer", "--set", "description=null"],
            2,
            vec![
                "--set description=null: ".into(),
                "has no non-empty `description:`".into(),
            ],
        ),
        (
            vec!["crew:writer", "--set", "description=\"   \""],
            2,
            vec![
                "--set description=\"   \": ".into(),
                "has no non-empty `description:`".into(),
            ],
        ),
        (
            vec!["crew:writer", "--set", "description=\"line1\\nline2\""],
            2,
            vec![
                "--set description=\"line1\\nline2\": ".into(),
                "has a multi-line `description:`".into(),
            ],
        ),
        (
            vec!["crew:writer", "crew:writer", "--type", "agents"],
            2,
            vec!["two targets write ".into()],
        ),
    ];
    for (args, code, reasons) in cases {
        let env = Env::new();
        writer(&env);
        let output = env
            .rimz()
            .args(["packs", "customize"])
            .args(&args)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
        for reason in reasons {
            assert!(error.contains(&reason), "{args:?}: {error}");
        }
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("Created"),
            "{args:?}: {output:?}"
        );
        for tree in ["agents", "subagents"] {
            let entries: Vec<_> = fs::read_dir(env.agents_home().join(tree))
                .into_iter()
                .flatten()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert!(entries.is_empty(), "{args:?}: {tree} holds {entries:?}");
        }
    }
    // Generated `--set` YAML carries no file line/column pointing into the shipped pack file.
    {
        let env = Env::new();
        writer(&env);
        let output = env
            .rimz()
            .args(["packs", "customize", "crew:writer", "--set", "agent=claude"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!(
                "error: --set agent=claude: {}: malformed frontmatter: `agent:` was replaced; write `harness: claude`\n",
                env.agents_home()
                    .join("packs/source/crew/agents/writer.md")
                    .display()
            )
        );
    }
    let env = Env::new();
    writer(&env);
    let helper = env.agents_home().join("subagents/helper.md");
    write(&helper, "---\ndescription: Home\nharness: pi\n---\nKeep.");
    let output = env
        .rimz()
        .args([
            "packs",
            "customize",
            "crew:writer",
            "crew:helper",
            "--set",
            "model=x",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("rimz packs reset crew:helper --type subagents"),
        "{error}"
    );
    assert!(!env.agents_home().join("agents/writer.md").exists());
    assert_eq!(
        fs::read_to_string(helper).unwrap(),
        "---\ndescription: Home\nharness: pi\n---\nKeep."
    );

    // A copy that fails in a later item publishes none of the earlier ones.
    let env = Env::new();
    let source = writer(&env);
    symlink(
        source.join("crew/agents/writer.md"),
        source.join("crew/workflows/ship/link"),
    )
    .unwrap();
    let output = env
        .rimz()
        .args(["packs", "customize", "crew:writer", "crew:ship", "--copy"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(&format!(
            "refusing symlink or non-regular entry: {}",
            env.agents_home()
                .join("packs/source/crew/workflows/ship/link")
                .display()
        )),
        "{error}"
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Created"));
    for tree in ["agents", "workflows"] {
        let entries: Vec<_> = fs::read_dir(env.agents_home().join(tree))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(entries.is_empty(), "{tree} holds {entries:?}");
    }
}

#[test]
fn customize_set_preserves_yaml_1_1_booleans_and_leading_zero_strings() {
    let env = Env::new();
    writer(&env);
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:writer",
            "--set",
            "model=no",
            "--set",
            "skills=[no, on, 007, 1_000, 4.50, 0x10]",
            "--set",
            "fast=off",
            "--set",
            "idle-compact=off",
            "--set",
            "smart-compact=off",
            "--set",
            "keep-warm=off",
            "--set",
            "model-reminder=false",
        ])
        .assert()
        .success();
    let fm = frontmatter(&env.agents_home().join("agents/writer.md"));
    assert_eq!(fm["model"], "no");
    assert_eq!(
        fm["skills"],
        serde_json::json!(["no", "on", "007", "1_000", "4.50", "0x10"])
    );
    assert_eq!(fm["fast"], "off");
    assert_eq!(fm["idle-compact"], "off");
    assert_eq!(fm["smart-compact"], "off");
    assert_eq!(fm["keep-warm"], "off");
    assert_eq!(fm["model-reminder"], false);
    let profiles = json(&env, &["agents", "profiles", "--json"]);
    let row = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "writer")
        .unwrap();
    assert_eq!(row["model"], "no", "{row}");

    for value in ["on", "007", "1_000", "4.50", "0x10", "true"] {
        let env = Env::new();
        writer(&env);
        env.rimz()
            .args([
                "packs",
                "customize",
                "crew:writer",
                "--set",
                &format!("model={value}"),
            ])
            .assert()
            .success();
        let fm = frontmatter(&env.agents_home().join("agents/writer.md"));
        assert_eq!(fm["model"], value);
        let profiles = json(&env, &["agents", "profiles", "--json"]);
        let row = profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "writer")
            .unwrap();
        assert_eq!(row["model"], value, "{row}");
    }
}

#[test]
fn diff_does_not_report_copy_only_overrides_as_inheriting() {
    for (kind, relative, key) in [
        ("traits", "traits/craft.md", "crew:craft"),
        ("teams", "teams/pair.md", "crew:pair"),
        ("agents", "agents/pi.md", "crew:pi"),
    ] {
        let env = Env::new();
        installed(&env);
        write(
            env.agents_home().join(relative),
            &format!("---\nextends: {key}\n---\nBody.\n"),
        );
        let assert = env
            .rimz()
            .args(["packs", "diff", key, "--type", kind])
            .assert()
            .success();
        let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
        assert!(
            !stdout.contains("Override inherits") && !stdout.contains("inherits "),
            "{kind}: {stdout}"
        );
        assert!(
            stdout.contains("--- ")
                && stdout.contains("+++ ")
                && stdout.contains(&format!("+extends: {key}")),
            "{kind}: {stdout}"
        );
    }
}

#[test]
fn diff_and_identical_reset_track_empty_dirs_and_entry_kinds() {
    let env = Env::new();
    installed(&env);
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    let added_dir = env.agents_home().join("skills/coder/empty_dir");
    fs::create_dir(&added_dir).unwrap();
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains(format!(
            "Empty directory added: {}",
            added_dir.display()
        )));
    env.rimz()
        .args(["packs", "reset", "crew", "--identical"])
        .assert()
        .success()
        .stdout(contains("Kept crew:coder (skills)"));
    assert!(added_dir.is_dir());

    let env = Env::new();
    let source = installed(&env);
    fs::create_dir(source.join("crew/skills/coder/shipped_empty")).unwrap();
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    let removed_dir = env.agents_home().join("skills/coder/shipped_empty");
    assert!(removed_dir.is_dir());
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains("matches the shipped item."));
    fs::remove_dir(&removed_dir).unwrap();
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains(format!(
            "Empty directory removed: {}",
            removed_dir.display()
        )));
    env.rimz()
        .args(["packs", "reset", "crew", "--identical"])
        .assert()
        .success()
        .stdout(contains("Kept crew:coder (skills)"));
    assert!(env.agents_home().join("skills/coder/SKILL.md").exists());

    let env = Env::new();
    let source = installed(&env);
    write(source.join("crew/skills/coder/note"), "symlink to foo\n");
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    let home_note = env.agents_home().join("skills/coder/note");
    fs::remove_file(&home_note).unwrap();
    symlink("foo", &home_note).unwrap();
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains(format!(
            "Entry kind differs: {} (shipped file, override symlink)",
            home_note.display()
        )));

    let env = Env::new();
    let source = installed(&env);
    let home_skill = env.agents_home().join("skills/coder");
    write(
        home_skill.join("SKILL.md"),
        &fs::read_to_string(source.join("crew/skills/coder/SKILL.md")).unwrap(),
    );
    symlink("foo", source.join("crew/skills/coder/note")).unwrap();
    write(home_skill.join("note"), "symlink to foo\n");
    symlink("old-target", source.join("crew/skills/coder/link")).unwrap();
    symlink("new-target", home_skill.join("link")).unwrap();
    fs::create_dir(source.join("crew/skills/coder/slot")).unwrap();
    write(home_skill.join("slot"), "data\n");
    write(source.join("crew/skills/coder/other"), "data\n");
    fs::create_dir(home_skill.join("other")).unwrap();
    env.rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success()
        .stdout(contains(format!(
            "Entry kind differs: {} (shipped symlink, override file)",
            home_skill.join("note").display()
        )))
        .stdout(contains(format!(
            "Entry kind differs: {} (shipped empty directory, override file)",
            home_skill.join("slot").display()
        )))
        .stdout(contains(format!(
            "Entry kind differs: {} (shipped file, override empty directory)",
            home_skill.join("other").display()
        )))
        .stdout(contains("-symlink to old-target"))
        .stdout(contains("+symlink to new-target"));

    let env = Env::new();
    let source = installed(&env);
    fs::create_dir(source.join("crew/skills/coder/assets")).unwrap();
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    let logo = env.agents_home().join("skills/coder/assets/logo.txt");
    write(&logo, "logo\n");
    let assert = env
        .rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    assert!(stdout.contains("+logo"), "{stdout}");
    assert!(!stdout.contains("Empty directory removed"), "{stdout}");

    let env = Env::new();
    let source = installed(&env);
    write(source.join("crew/skills/coder/assets/logo.txt"), "logo\n");
    env.rimz()
        .args([
            "packs",
            "customize",
            "crew:coder",
            "--type",
            "skills",
            "--copy",
        ])
        .assert()
        .success();
    fs::remove_file(env.agents_home().join("skills/coder/assets/logo.txt")).unwrap();
    let assert = env
        .rimz()
        .args(["packs", "diff", "crew:coder", "--type", "skills"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    assert!(stdout.contains("-logo"), "{stdout}");
    assert!(!stdout.contains("Empty directory added"), "{stdout}");
}
