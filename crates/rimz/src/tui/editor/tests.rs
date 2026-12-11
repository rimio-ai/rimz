use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use crate::disk::paths::RuntimePaths;
use crate::ids::WorkspaceId;

use super::{EditOutcome, EditorCommand, EditorErr, display_name, edit_text};

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn run_reexec_case(test_name: &str, case_env: &str, case: &str, envs: &[(&str, Option<&str>)]) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test_name, "--nocapture"])
        .env(case_env, case)
        .env_remove("VISUAL")
        .env_remove("EDITOR");
    for (key, value) in envs {
        match value {
            Some(val) => {
                command.env(key, val);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "case {case} failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn resolution_order_prefers_visual_then_editor_and_vi_fallback_only_for_round_trip() {
    let paths = &[PathBuf::from("/some path/coder.md")];

    let visual = EditorCommand::parse(Some("code --wait 'two words'"), Some("vi"))
        .unwrap()
        .expect("visual command");
    let cmd = visual.command_for_paths(paths);
    assert_eq!(cmd.get_program(), OsStr::new("code"));
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(
        args,
        vec![
            OsStr::new("--wait"),
            OsStr::new("two words"),
            OsStr::new("/some path/coder.md"),
        ]
    );
    assert_eq!(visual.display_name(), "code");

    let editor = EditorCommand::parse(None, Some("/usr/bin/nvim -f"))
        .unwrap()
        .expect("editor command");
    let cmd = editor.command_for_paths(paths);
    assert_eq!(cmd.get_program(), OsStr::new("/usr/bin/nvim"));
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(
        args,
        vec![OsStr::new("-f"), OsStr::new("/some path/coder.md")]
    );
    assert_eq!(editor.display_name(), "nvim");

    let blank_visual = EditorCommand::parse(Some("   "), Some("nano"))
        .unwrap()
        .expect("blank visual falls back to editor");
    assert_eq!(blank_visual.display_name(), "nano");

    assert!(EditorCommand::parse(None, None).unwrap().is_none());
    assert!(
        EditorCommand::parse(Some("  "), Some(""))
            .unwrap()
            .is_none()
    );

    let fallback = crate::utils::env::with_frame(
        BTreeMap::new(),
        PathBuf::from("/"),
        EditorCommand::from_env_or_vi,
    )
    .unwrap();
    assert_eq!(fallback.display_name(), "vi");
    assert_eq!(
        fallback.command_for_paths(paths).get_program(),
        OsStr::new("vi")
    );

    assert!(matches!(
        EditorCommand::parse(Some("'unfinished"), Some("vi")),
        Err(EditorErr::InvalidQuoting)
    ));
    assert!(matches!(
        crate::utils::env::with_frame(
            BTreeMap::from([
                ("VISUAL".to_owned(), "'unfinished".to_owned()),
                ("EDITOR".to_owned(), "vi".to_owned()),
            ]),
            PathBuf::from("/"),
            EditorCommand::from_env_or_vi,
        ),
        Err(EditorErr::InvalidQuoting)
    ));
    assert!(matches!(
        EditorCommand::parse(None, Some("'unfinished")),
        Err(EditorErr::InvalidQuoting)
    ));
    assert!(matches!(
        EditorCommand::parse(Some("# comment only"), Some("vi")),
        Err(EditorErr::EmptyCommand)
    ));
    assert!(matches!(
        EditorCommand::parse(Some("''"), Some("vi")),
        Err(EditorErr::EmptyCommand)
    ));
}

#[test]
fn env_resolution_and_display_name_follow_visual_editor_and_vi_order() {
    const CASE_ENV: &str = "RIMZ_TEST_EDITOR_ENV_CASE";
    const TEST_NAME: &str =
        "tui::editor::tests::env_resolution_and_display_name_follow_visual_editor_and_vi_order";

    let Ok(case) = std::env::var(CASE_ENV) else {
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "visual_wins",
            &[
                ("VISUAL", Some("/usr/local/bin/nvim --clean")),
                ("EDITOR", Some("nano")),
            ],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "editor_second",
            &[("VISUAL", Some("   ")), ("EDITOR", Some("/bin/nano -w"))],
        );
        run_reexec_case(TEST_NAME, CASE_ENV, "unset", &[]);
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "bad_visual",
            &[("VISUAL", Some("'broken")), ("EDITOR", Some("nano"))],
        );
        return;
    };

    match case.as_str() {
        "visual_wins" => {
            let cmd = EditorCommand::from_env().unwrap().expect("visual");
            assert_eq!(
                cmd.command_for_paths(&[]).get_program(),
                OsStr::new("/usr/local/bin/nvim")
            );
            assert_eq!(display_name(), "nvim");
        }
        "editor_second" => {
            let cmd = EditorCommand::from_env().unwrap().expect("editor");
            assert_eq!(
                cmd.command_for_paths(&[]).get_program(),
                OsStr::new("/bin/nano")
            );
            assert_eq!(display_name(), "nano");
        }
        "unset" => {
            assert!(EditorCommand::from_env().unwrap().is_none());
            assert_eq!(display_name(), "vi");
        }
        "bad_visual" => {
            assert!(matches!(
                EditorCommand::from_env(),
                Err(EditorErr::InvalidQuoting)
            ));
            assert_eq!(display_name(), "vi");
        }
        other => panic!("unexpected case: {other}"),
    }
}

#[test]
fn edit_text_round_trip_outcomes_and_scratch_file_cleanup() {
    const CASE_ENV: &str = "RIMZ_TEST_EDITOR_ROUND_TRIP_CASE";
    const TEST_NAME: &str =
        "tui::editor::tests::edit_text_round_trip_outcomes_and_scratch_file_cleanup";

    let Ok(case) = std::env::var(CASE_ENV) else {
        let dir = TempDir::new().unwrap();
        let edited_script = write_script(
            dir.path(),
            "fake-nvim",
            r#"
file="$1"
printf '%s' "$PWD" > "$RIMZ_TEST_CWD_OUT"
printf '%s' "$RIMZ_TEST_KEEP_ENV" > "$RIMZ_TEST_ENV_OUT"
cat "$file" > "$RIMZ_TEST_INITIAL_OUT"
if [ "$(uname)" = "Darwin" ]; then
  stat -f '%Lp' "$file" > "$RIMZ_TEST_MODE_OUT"
else
  stat -c '%a' "$file" > "$RIMZ_TEST_MODE_OUT"
fi
printf 'edited line 1\nedited line 2\n' > "$file"
"#,
        );
        let double_nl_script = write_script(
            dir.path(),
            "fake-double-nl",
            r#"printf 'keep one\n\n' > "$1""#,
        );
        let crlf_script = write_script(
            dir.path(),
            "fake-crlf",
            r#"printf 'line1\r\nline2\rline3\r\n' > "$1""#,
        );
        let nonzero_script = write_script(
            dir.path(),
            "fake-fail",
            r#"printf 'discard me\n' > "$1"; exit 7"#,
        );
        let signal_script = write_script(dir.path(), "fake-sig", r#"kill -TERM $$"#);
        let vi_dir = dir.path().join("bin");
        fs::create_dir_all(&vi_dir).unwrap();
        let _vi_script = write_script(&vi_dir, "vi", r#"printf 'from vi fallback\n' > "$1""#);
        let path_with_vi = format!(
            "{}:{}",
            vi_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let missing = dir.path().join("does-not-exist-editor");

        let cwd_out = dir.path().join("cwd.txt");
        let env_out = dir.path().join("env.txt");
        let initial_out = dir.path().join("initial.txt");
        let mode_out = dir.path().join("mode.txt");

        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "edited",
            &[
                ("VISUAL", Some(edited_script.to_str().unwrap())),
                ("RIMZ_TEST_KEEP_ENV", Some("preserved-value")),
                ("RIMZ_TEST_CWD_OUT", Some(cwd_out.to_str().unwrap())),
                ("RIMZ_TEST_ENV_OUT", Some(env_out.to_str().unwrap())),
                ("RIMZ_TEST_INITIAL_OUT", Some(initial_out.to_str().unwrap())),
                ("RIMZ_TEST_MODE_OUT", Some(mode_out.to_str().unwrap())),
            ],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "double_nl",
            &[("VISUAL", Some(double_nl_script.to_str().unwrap()))],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "crlf_and_cr",
            &[("VISUAL", Some(crlf_script.to_str().unwrap()))],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "nonzero",
            &[("VISUAL", Some(nonzero_script.to_str().unwrap()))],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "signal",
            &[("VISUAL", Some(signal_script.to_str().unwrap()))],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "spawn_err",
            &[("VISUAL", Some(missing.to_str().unwrap()))],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "bad_visual",
            &[
                ("VISUAL", Some("'broken")),
                ("EDITOR", Some(edited_script.to_str().unwrap())),
            ],
        );
        run_reexec_case(
            TEST_NAME,
            CASE_ENV,
            "vi_fallback",
            &[("PATH", Some(&path_with_vi))],
        );
        return;
    };

    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let runtime_root = tmp.path().join("runtime");
    let workspace_id = WorkspaceId::from_project_root(&project);
    let runtime = RuntimePaths::under(workspace_id, &runtime_root).unwrap();
    let prompt_dir = runtime.prompt_dir();

    match case.as_str() {
        "edited" => {
            fs::create_dir_all(&prompt_dir).unwrap();
            fs::set_permissions(&prompt_dir, fs::Permissions::from_mode(0o755)).unwrap();

            let outcome = edit_text("initial body", &project, &runtime).unwrap();
            assert_eq!(
                outcome,
                EditOutcome::Edited {
                    editor: "fake-nvim".to_owned(),
                    text: "edited line 1\nedited line 2".to_owned(),
                }
            );
            let cwd_out = PathBuf::from(std::env::var("RIMZ_TEST_CWD_OUT").unwrap());
            let env_out = PathBuf::from(std::env::var("RIMZ_TEST_ENV_OUT").unwrap());
            let initial_out = PathBuf::from(std::env::var("RIMZ_TEST_INITIAL_OUT").unwrap());
            let mode_out = PathBuf::from(std::env::var("RIMZ_TEST_MODE_OUT").unwrap());
            assert_eq!(
                fs::canonicalize(fs::read_to_string(&cwd_out).unwrap()).unwrap(),
                fs::canonicalize(&project).unwrap()
            );
            assert_eq!(fs::read_to_string(&env_out).unwrap(), "preserved-value");
            assert_eq!(fs::read_to_string(&initial_out).unwrap(), "initial body");
            assert_eq!(fs::read_to_string(&mode_out).unwrap().trim(), "600");
            let dir_mode = fs::metadata(&prompt_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(fs::read_dir(&prompt_dir).unwrap().count(), 0);
        }
        "double_nl" => {
            let outcome = edit_text("seed", &project, &runtime).unwrap();
            assert_eq!(
                outcome,
                EditOutcome::Edited {
                    editor: "fake-double-nl".to_owned(),
                    text: "keep one\n".to_owned(),
                }
            );
            assert_eq!(fs::read_dir(&prompt_dir).unwrap().count(), 0);
        }
        "crlf_and_cr" => {
            let outcome = edit_text("seed", &project, &runtime).unwrap();
            assert_eq!(
                outcome,
                EditOutcome::Edited {
                    editor: "fake-crlf".to_owned(),
                    text: "line1\nline2\nline3".to_owned(),
                }
            );
            assert_eq!(fs::read_dir(&prompt_dir).unwrap().count(), 0);
        }
        "nonzero" => {
            let outcome = edit_text("seed", &project, &runtime).unwrap();
            assert_eq!(
                outcome,
                EditOutcome::NonZeroExit {
                    editor: "fake-fail".to_owned(),
                    code: Some(7),
                }
            );
            assert_eq!(fs::read_dir(&prompt_dir).unwrap().count(), 0);
        }
        "signal" => {
            let outcome = edit_text("seed", &project, &runtime).unwrap();
            assert_eq!(
                outcome,
                EditOutcome::NonZeroExit {
                    editor: "fake-sig".to_owned(),
                    code: None,
                }
            );
            assert_eq!(fs::read_dir(&prompt_dir).unwrap().count(), 0);
        }
        "spawn_err" => {
            let err = edit_text("seed", &project, &runtime).unwrap_err();
            let rendered = err.to_string();
            assert!(
                matches!(err, EditorErr::Spawn { ref editor, .. } if editor == "does-not-exist-editor"),
                "unexpected error: {rendered}"
            );
            assert!(
                rendered.starts_with("could not start does-not-exist-editor: "),
                "{rendered}"
            );
            assert_eq!(fs::read_dir(&prompt_dir).unwrap().count(), 0);
        }
        "bad_visual" => {
            let err = edit_text("seed", &project, &runtime).unwrap_err();
            assert!(matches!(err, EditorErr::InvalidQuoting), "{err}");
            assert!(!prompt_dir.exists());
        }
        "vi_fallback" => {
            let outcome = edit_text("seed", &project, &runtime).unwrap();
            assert_eq!(
                outcome,
                EditOutcome::Edited {
                    editor: "vi".to_owned(),
                    text: "from vi fallback".to_owned(),
                }
            );
            assert_eq!(fs::read_dir(&prompt_dir).unwrap().count(), 0);
        }
        other => panic!("unexpected case: {other}"),
    }
}
