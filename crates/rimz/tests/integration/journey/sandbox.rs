//! A real team consumes peer messages, a subagent's shared temp unit, and the room's shared dir
//! across mount views.

#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use rimz::config::Isolation;

use crate::common::{CommandTimeoutExt, Env, path_with_front, write_hook_firing_agent};

/// The host temp unit of the team seat playing `role`, once its row names it.
fn seat_unit(store: &rimz::Store, role: &str, deadline: Instant) -> std::path::PathBuf {
    loop {
        let name = store.snapshot().ok().and_then(|snapshot| {
            snapshot
                .agents
                .iter()
                .find(|agent| agent.role.as_deref() == Some(role))
                .and_then(|agent| agent.name.clone())
        });
        if let Some(name) = name {
            return store.paths().temp_unit_dir(Some(&name));
        }
        assert!(Instant::now() < deadline, "no {role} seat row");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn tmux_sandbox_subagent_skills_are_judged_from_host_truth() {
    use rimz::store::run::RunStatus;

    if which::which("tmux").is_err() {
        crate::common::skip("tmux not on PATH");
        return;
    }
    if let Err(err) = rimz::sandbox::preflight(Isolation::Scoped) {
        crate::common::skip(&format!("bubblewrap unusable: {err}"));
        return;
    }
    for author_marked in [false, true] {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        env.install_agent_hooks("claude");
        crate::common::trust_claude_project(&env, &env.project_root);
        let skill_dir = env.home_root.join(".claude/skills/librarian");
        std::fs::create_dir_all(&skill_dir).expect("skill directory");
        let skill = skill_dir.join("SKILL.md");
        let marker = if author_marked {
            "disable-model-invocation: true\n"
        } else {
            ""
        };
        let source = format!(
            "---\nname: librarian\ndescription: Test skill\n{marker}---\nRead the library.\n"
        );
        std::fs::write(&skill, &source).expect("host skill");
        let agent_bin = write_hook_firing_agent(&env, "claude");
        let shim = agent_bin.join("claude");
        let mut body = std::fs::read_to_string(&shim).expect("hook-firing shim");
        body = body.replace("sess-hook-agent", "sandbox-skills-$$");
        let tail = body
            .rfind("feed '{\"hook_event_name\":\"Stop\"")
            .expect("completion hook");
        body.truncate(tail);
        body.push_str(
            r#"set -eu
test "$TMPDIR" = /tmp
case "$*" in *'- tmp: /tmp (`$TMPDIR`): every temporary file you make.'*) ;; *) exit 1 ;; esac
skill="$HOME/.claude/skills/librarian/SKILL.md"
case "$*" in
    *sandbox-librarian-task*)
        cp "$skill" /tmp/child-skill
        if grep -q 'disable-model-invocation' "$skill"; then exit 1; fi
        feed '{"hook_event_name":"Stop","session_id":"'"$session"'","last_assistant_message":"child skill callable"}'
        exit 0
        ;;
esac
grep -q 'disable-model-invocation: true' "$skill"
cp "$skill" /tmp/parent-skill
feed '{"hook_event_name":"Stop","session_id":"'"$session"'","last_assistant_message":"ready"}'
if "$rimz" --mux tmux subagents librarian-child sandbox-librarian-task --timeout 1m > /tmp/child-launch 2>&1; then
    printf '0\n' > /tmp/child-launch-status
else
    printf '%s\n' "$?" > /tmp/child-launch-status
fi
while IFS= read -r line; do :; done
"#,
        );
        std::fs::write(&shim, body).expect("sandbox skill agent");
        let config = toml::to_string(&serde_json::json!({
            "agents": [{
                "name": "claude",
                "env": {"PATH": path_with_front(&agent_bin).to_str().expect("agent PATH")},
            }],
        }))
        .expect("agent environment");
        env.write_config(&env.project_root, &config);
        env.rimz()
            .args(["trust", "grant"])
            .assert_success_within_timeout("trust sandbox skill agent");
        std::fs::create_dir_all(env.rimz_home()).expect("machine config directory");
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = \"scoped\"\n",
        )
        .expect("sandbox config");
        crate::common::write_definition(
            &env,
            "agents",
            "claude",
            "description: Claude base",
            "Follow instructions.",
        );
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Parent\nharness: claude\ntools: [Skill]\nskills: []",
            "",
        );
        let child_definition = crate::common::write_definition(
            &env,
            "subagents",
            "librarian-child",
            "description: Child\nharness: claude\ntools: [Skill]\nskills: [librarian]",
            "",
        );
        crate::common::write_definition(
            &env,
            "teams",
            "library",
            "layout: parent\nleader: parent\nstages: [Build]\nroles:\n  - {role: parent, profile: worker, owns: [Build]}",
            "Complete the work.",
        );
        env.rimz()
            .env("PATH", path_with_front(&agent_bin))
            .args(["--mux", "tmux", "start", "--no-attach"])
            .assert_success_within_timeout("start sandbox skill room");
        env.rimz()
            .env("PATH", path_with_front(&agent_bin))
            .args(["--mux", "tmux", "teams", "library", "--bg"])
            .assert_success_within_timeout("launch sandbox parent seat");
        let store = env.store();
        let deadline = Instant::now() + Duration::from_secs(90);
        // The child shares the parent seat's unit.
        let tmp = &seat_unit(&store, "parent", deadline);
        let (child_run, launch_status) = loop {
            let launch_status = std::fs::read_to_string(tmp.join("child-launch-status"))
                .ok()
                .filter(|status| status.ends_with('\n'));
            // Read after the status, the runs hold any record the launch wrote before it exited. A
            // refused launch writes none, so its exit status alone ends the wait.
            let runs = rimz::harness::run::list(store.paths()).expect("child runs");
            assert!(runs.len() <= 1, "unexpected child runs: {runs:?}");
            let child_run = runs.into_iter().next();
            if let Some(status) = launch_status
                && (author_marked
                    || child_run
                        .as_ref()
                        .is_some_and(|run| run.status.is_terminal()))
            {
                break (child_run, status);
            }
            assert!(
                Instant::now() < deadline,
                "child did not finish (author_marked={author_marked}): launch={:?}, parent skill={:?}",
                std::fs::read_to_string(tmp.join("child-launch")),
                std::fs::read_to_string(tmp.join("parent-skill")),
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            std::fs::read_to_string(tmp.join("parent-skill"))
                .expect("parent consumed its skill view")
                .contains("disable-model-invocation: true")
        );
        if author_marked {
            assert!(
                child_run.is_none(),
                "refused launch wrote a run: {child_run:?}"
            );
            assert_eq!(launch_status, "1\n");
            let detail = std::fs::read_to_string(tmp.join("child-launch")).expect("launch refusal");
            assert!(
                detail.contains(&format!(
                    "{}: lists skill 'librarian'",
                    child_definition.display()
                )),
                "{detail}"
            );
            assert!(detail.contains("marks user-only for claude"), "{detail}");
            assert!(detail.contains(&skill.display().to_string()), "{detail}");
            assert!(!tmp.join("child-skill").exists(), "provider must not start");
        } else {
            let terminal = child_run.expect("terminal child run");
            assert_eq!(terminal.status, RunStatus::Completed, "{terminal:?}");
            assert_eq!(launch_status, "0\n");
            let child_skill = std::fs::read_to_string(tmp.join("child-skill"))
                .expect("child consumed its skill view");
            assert!(!child_skill.contains("disable-model-invocation"));
            assert!(child_skill.contains("Read the library."));
        }
        assert_eq!(
            std::fs::read(&skill).expect("host source"),
            source.as_bytes()
        );
    }
}

#[test]
fn tmux_sandbox_team_consumes_message_and_subagent_shared_tmp() {
    if which::which("tmux").is_err() {
        crate::common::skip("tmux not on PATH");
        return;
    }
    if let Err(err) = rimz::sandbox::preflight(Isolation::Scoped) {
        crate::common::skip(&format!("bubblewrap unusable: {err}"));
        return;
    }
    let env = Env::new();
    if env.skip_if_sandboxed() {
        return;
    }
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    for name in ["visible", "hidden"] {
        let dir = env.home_root.join(".claude/skills").join(name);
        std::fs::create_dir_all(&dir).expect("skill directory");
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill\n---\n{name}\n"),
        )
        .expect("skill content");
    }
    let library = env.agents_home().join("skills/visible");
    std::fs::create_dir_all(&library).expect("skill library directory");
    std::fs::write(
        library.join("SKILL.md"),
        "---\nname: visible\ndescription: Test skill\n---\nvisible\n",
    )
    .expect("skill library content");
    let agent_bin = write_hook_firing_agent(&env, "claude");
    let shim = agent_bin.join("claude");
    let mut body = std::fs::read_to_string(&shim).expect("read hook-firing shim");
    body = body.replace("sess-hook-agent", "sandbox-$$");
    let tail = body
        .rfind("feed '{\"hook_event_name\":\"Stop\"")
        .expect("hook-firing shim completion hook");
    body.truncate(tail);
    body.push_str(
        r#"set -eu
test "$TMPDIR" = /tmp
test -d "$RIMZ_SHARED"
case "$*" in *'- tmp: /tmp (`$TMPDIR`): every temporary file you make.'*"- shared: $RIMZ_SHARED"*) ;; *) exit 1 ;; esac
test ! -e "$RIMZ_TEST_HOST_TMP_FILE"
handoff=$RIMZ_SHARED/handoff
grep -q 'disable-model-invocation: true' "$HOME/.claude/skills/hidden/SKILL.md"
grep -qx visible "$HOME/.claude/skills/visible/SKILL.md"
case "$*" in
    *sandbox-child-task*)
        case "$*" in *'You share it with your caller'*) ;; *) exit 1 ;; esac
        test "$(cat /tmp/parent-file)" = parent-to-child
        printf '%s\n' child-to-parent > /tmp/child-file
        feed '{"hook_event_name":"Stop","session_id":"'"$session"'","last_assistant_message":"tmp written"}'
        exit 0
        ;;
esac
feed '{"hook_event_name":"Stop","session_id":"'"$session"'","last_assistant_message":"ready"}'
case "$RIMZ_AGENT_ROLE" in
    parent)
        printf '%s\n' parent-to-child > /tmp/parent-file
        "$rimz" --mux tmux subagents worker-child sandbox-child-task --timeout 1m > /tmp/child-launch 2>&1
        while [ ! -s /tmp/child-file ] || [ ! -e "$handoff/other-ready" ]; do sleep 0.1; done
        child_text=$(cat /tmp/child-file)
        test "$child_text" = child-to-parent
        printf '%s\n' child-to-room > "$handoff/child-file"
        "$rimz" --mux tmux message @other "sandbox-handoff:$handoff/child-file" > /tmp/message-send 2>&1
        while [ ! -s "$handoff/other-consumed" ]; do sleep 0.1; done
        test "$(cat "$handoff/other-consumed")" = child-to-room
        "$rimz" --mux tmux shell -- "printf 'wait-file\n'" > /tmp/wait-launch 2>&1
        while IFS= read -r line; do
            case "$line" in
                *'response: '*'/out/'*)
                    response_path=${line#*response: }
                    response_path=${response_path%% (*}
                    test "$(cat "$response_path")" = 'tmp written'
                    case "$line" in *'(<1k tokens, 1 line)'*) ;; *) exit 1 ;; esac
                    printf '%s\n' "$response_path" > /tmp/response-consumed
                    ;;
                *'output: '*'/out/'*'(<1k tokens, 1 line)'*)
                    wake_path=${line#*output: }
                    wake_path=${wake_path%% (*}
                    test "$(cat "$wake_path")" = wait-file
                    printf '%s\n' "$wake_path" > /tmp/wait-consumed
                    ;;
            esac
            if [ -s /tmp/response-consumed ] && [ -s /tmp/wait-consumed ]; then break; fi
        done
        printf '%s\n' "parent-read:$child_text" > /tmp/journey-complete
        ;;
    other)
        printf '%s\n' "$$" > /tmp/other-generation
        mkdir -p "$handoff"
        touch "$handoff/other-ready"
        while IFS= read -r line; do
            case "$line" in
                *sandbox-handoff:"$handoff/child-file"*)
                    test ! -e /tmp/parent-file
                    test ! -e /tmp/child-file
                    child_text=$(cat "$handoff/child-file")
                    test "$child_text" = child-to-room
                    printf '%s\n' "$child_text" > "$handoff/other-consumed"
                    break
                    ;;
            esac
        done
        ;;
esac
while IFS= read -r line; do :; done
"#,
    );
    std::fs::write(&shim, body).expect("write sandbox journey agent");

    let host_tmp = tempfile::NamedTempFile::new_in("/tmp").expect("host-only tmp sentinel");
    let config = toml::to_string(&serde_json::json!({
        "agents": [{
            "name": "claude",
            "env": {
                "PATH": path_with_front(&agent_bin).to_str().expect("agent PATH"),
                "RIMZ_TEST_HOST_TMP_FILE": host_tmp.path().to_str().expect("sentinel path"),
            },
        }],
    }))
    .expect("serialize agent environment");
    env.write_config(&env.project_root, &config);
    env.rimz()
        .args(["trust", "grant"])
        .assert_success_within_timeout("trust sandbox journey agent environment");
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("create machine config directory");
    std::fs::write(
        config_dir.join("config.toml"),
        "[agents]\nisolation = \"scoped\"\n",
    )
    .expect("write sandbox team config");
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base",
        "Follow instructions.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: [Skill]\nskills: [visible]",
        "",
    );
    crate::common::write_definition(
        &env,
        "subagents",
        "worker-child",
        "description: Child\nharness: claude\ntools: [Skill]\nskills: [visible]",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "duo",
        "layout: parent+other\nleader: parent\nstages: [Build]\nroles:\n  - {role: parent, profile: worker, owns: [Build]}\n  - {role: other, profile: worker}",
        "Complete the work.",
    );

    env.rimz()
        .env("PATH", path_with_front(&agent_bin))
        .args(["--mux", "tmux", "start", "--no-attach"])
        .assert_success_within_timeout("start sandbox team room");
    let output = env
        .rimz()
        .env("PATH", path_with_front(&agent_bin))
        .args(["--mux", "tmux", "teams", "duo", "--bg"])
        .bounded_output()
        .expect("launch sandbox team");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let store = env.store();
    let deadline = Instant::now() + Duration::from_secs(90);
    let tmp = seat_unit(&store, "parent", deadline);
    let other_tmp = seat_unit(&store, "other", deadline);
    let handoff = store.paths().room_shared_dir.join("handoff");
    loop {
        let completed = std::fs::read_to_string(tmp.join("journey-complete"));
        if matches!(completed.as_deref(), Ok("parent-read:child-to-parent\n")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "sandbox consumers did not finish: completion={completed:?}, child launch={:?}, message send={:?}, teammate read={:?}, wait launch={:?}, response read={:?}, wait read={:?}",
            std::fs::read_to_string(tmp.join("child-launch")),
            std::fs::read_to_string(tmp.join("message-send")),
            std::fs::read_to_string(handoff.join("other-consumed")),
            std::fs::read_to_string(tmp.join("wait-launch")),
            std::fs::read_to_string(tmp.join("response-consumed")),
            std::fs::read_to_string(tmp.join("wait-consumed")),
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        std::fs::read_to_string(handoff.join("other-consumed")).expect("teammate consumed message"),
        "child-to-room\n",
    );
    assert!(
        !other_tmp.join("child-file").exists(),
        "a peer's temp unit is its own"
    );
    assert!(host_tmp.path().exists(), "host tmp remains untouched");
    let generation =
        std::fs::read_to_string(other_tmp.join("other-generation")).expect("first generation");
    env.rimz()
        .env("PATH", path_with_front(&agent_bin))
        .args(["--mux", "tmux", "agents", "restart", "@other"])
        .assert_success_within_timeout("restart sandboxed teammate");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let next = std::fs::read_to_string(other_tmp.join("other-generation"));
        if next
            .as_ref()
            .is_ok_and(|next| !next.is_empty() && next != &generation)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "restarted teammate never became ready: {next:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        std::fs::read_to_string(tmp.join("child-file")).expect("tmp survives restart"),
        "child-to-parent\n"
    );
    let owned = store.paths().agents_dir.join("reset-proof/note");
    std::fs::create_dir_all(owned.parent().unwrap()).unwrap();
    std::fs::write(&owned, "owned state").unwrap();
    env.rimz()
        .args(["--mux", "tmux", "reset", "--no-start", "--yes"])
        .assert_success_within_timeout("reset sandbox room");
    assert_eq!(
        std::fs::read_to_string(tmp.join("child-file")).unwrap(),
        "child-to-parent\n"
    );
    assert_eq!(
        std::fs::read_to_string(handoff.join("child-file")).unwrap(),
        "child-to-room\n"
    );
    assert_eq!(std::fs::read_to_string(&owned).unwrap(), "owned state");
    env.rimz()
        .args(["--mux", "tmux", "reset", "--hard", "--no-start", "--yes"])
        .assert_success_within_timeout("hard reset sandbox room");
    assert!(
        !store.paths().tmp_dir.exists(),
        "hard reset removes temp units"
    );
    assert!(
        !store.paths().room_shared_dir.exists(),
        "hard reset removes the shared dir"
    );
    assert!(
        !store.paths().agents_dir.exists(),
        "hard reset removes owned state"
    );
    assert!(
        !store.paths().skills_dir.exists(),
        "hard reset removes skill copies"
    );
}
