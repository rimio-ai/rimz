use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::disk::paths::RuntimePaths;
use crate::ids::WorkspaceId;
use crate::utils::env::with_frame;

use super::{
    EditOutcome, EditorCommand, EditorErr, display_name, edit_text, normalize_edited_text,
};

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn with_env<T>(vars: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
    let env: BTreeMap<String, String> = vars
        .iter()
        .map(|&(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    with_frame(env, PathBuf::from("/"), f)
}

#[test]
fn from_env_display_name_and_command_for_paths_follow_precedence_and_quoting() {
    struct Case<'a> {
        label: &'a str,
        vars: &'a [(&'a str, &'a str)],
        paths: &'a [PathBuf],
        program: &'a str,
        args: &'a [&'a str],
        name: &'a str,
    }

    let paths = &[PathBuf::from("/some path/coder.md")];
    let resolved_cases = [
        Case {
            label: "visual_quoted_over_editor",
            vars: &[("VISUAL", "code --wait 'two words'"), ("EDITOR", "vi")],
            paths,
            program: "code",
            args: &["--wait", "two words", "/some path/coder.md"],
            name: "code",
        },
        Case {
            label: "editor_only",
            vars: &[("EDITOR", "/usr/bin/nvim -f")],
            paths,
            program: "/usr/bin/nvim",
            args: &["-f", "/some path/coder.md"],
            name: "nvim",
        },
        Case {
            label: "visual_path_over_editor",
            vars: &[
                ("VISUAL", "/usr/local/bin/nvim --clean"),
                ("EDITOR", "nano"),
            ],
            paths: &[],
            program: "/usr/local/bin/nvim",
            args: &["--clean"],
            name: "nvim",
        },
        Case {
            label: "blank_visual_falls_back_to_editor",
            vars: &[("VISUAL", "   "), ("EDITOR", "/bin/nano -w")],
            paths: &[],
            program: "/bin/nano",
            args: &["-w"],
            name: "nano",
        },
        Case {
            label: "display_name_root",
            vars: &[("VISUAL", "/")],
            paths: &[],
            program: "/",
            args: &[],
            name: "/",
        },
        Case {
            label: "display_name_parent",
            vars: &[("VISUAL", "..")],
            paths: &[],
            program: "..",
            args: &[],
            name: "..",
        },
    ];

    let observed: Vec<_> = resolved_cases
        .iter()
        .map(|case| {
            with_env(case.vars, || {
                let parsed = EditorCommand::from_env().unwrap().expect(case.label);
                let cmd = parsed.command_for_paths(case.paths);
                let program = cmd.get_program().to_string_lossy().into_owned();
                let args: Vec<String> = cmd
                    .get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect();
                (
                    case.label,
                    program,
                    args,
                    parsed.display_name(),
                    display_name(),
                )
            })
        })
        .collect();
    let expected: Vec<_> = resolved_cases
        .iter()
        .map(|case| {
            (
                case.label,
                case.program.to_owned(),
                case.args
                    .iter()
                    .map(|&arg| arg.to_owned())
                    .collect::<Vec<_>>(),
                case.name.to_owned(),
                case.name.to_owned(),
            )
        })
        .collect();
    assert_eq!(observed, expected);

    for vars in [&[][..], &[("VISUAL", "  "), ("EDITOR", "")][..]] {
        with_env(vars, || {
            assert!(EditorCommand::from_env().unwrap().is_none());
            assert_eq!(display_name(), "vi");
            let fallback = EditorCommand::from_env_or_vi().unwrap();
            assert_eq!(fallback.display_name(), "vi");
            assert_eq!(
                fallback.command_for_paths(paths).get_program(),
                OsStr::new("vi")
            );
        });
    }

    for vars in [
        &[("VISUAL", "'unfinished"), ("EDITOR", "vi")][..],
        &[("EDITOR", "'unfinished")][..],
    ] {
        with_env(vars, || {
            assert!(matches!(
                EditorCommand::from_env(),
                Err(EditorErr::InvalidQuoting)
            ));
            assert!(matches!(
                EditorCommand::from_env_or_vi(),
                Err(EditorErr::InvalidQuoting)
            ));
            assert_eq!(display_name(), "vi");
        });
    }

    for raw in ["# comment only", "''"] {
        with_env(&[("VISUAL", raw), ("EDITOR", "vi")], || {
            assert!(matches!(
                EditorCommand::from_env(),
                Err(EditorErr::EmptyCommand)
            ));
            assert_eq!(display_name(), "vi");
        });
    }
}

#[test]
fn normalize_edited_text_handles_line_endings_and_single_trailing_newline() {
    let cases = [
        ("empty", "", ""),
        ("plain", "hello", "hello"),
        ("trailing_lf", "hello\n", "hello"),
        ("trailing_crlf", "hello\r\n", "hello"),
        ("single_lf", "\n", ""),
        ("single_crlf", "\r\n", ""),
        ("double_lf", "keep one\n\n", "keep one\n"),
        ("double_crlf", "keep one\r\n\r\n", "keep one\n"),
        (
            "mixed_crlf_and_cr",
            "line1\r\nline2\rline3\r\n",
            "line1\nline2\nline3",
        ),
    ];
    let observed: Vec<_> = cases
        .iter()
        .map(|&(label, raw, _)| (label, normalize_edited_text(raw)))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|&(label, _, want)| (label, want.to_owned()))
        .collect();
    assert_eq!(observed, expected);
}

#[test]
fn edit_text_round_trip_outcomes_and_scratch_file_cleanup() {
    let tmp = TempDir::new().unwrap();
    let scripts = tmp.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    let project = tmp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let workspace_id = WorkspaceId::from_project_root(&project);
    let base_path = std::env::var("PATH").unwrap_or_default();
    let frame_cwd = tmp.path().to_path_buf();

    let runtime_for = |name: &str| {
        RuntimePaths::under(workspace_id.clone(), &tmp.path().join(format!("rt-{name}"))).unwrap()
    };
    let run_case = |rt: &RuntimePaths, extra_env: &[(&str, &str)], initial: &str| {
        let mut env = BTreeMap::from([("PATH".to_owned(), base_path.clone())]);
        for &(key, value) in extra_env {
            env.insert(key.to_owned(), value.to_owned());
        }
        with_frame(env, frame_cwd.clone(), || edit_text(initial, &project, rt))
    };

    let edited_script = write_script(
        &scripts,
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
    let nonzero_script = write_script(
        &scripts,
        "fake-fail",
        r#"printf 'discard me\n' > "$1"; exit 7"#,
    );
    let signal_script = write_script(&scripts, "fake-sig", r#"kill -TERM $$"#);
    let unlink_script = write_script(&scripts, "fake-unlink", r#"rm -f "$1""#);
    let vi_dir = scripts.join("bin");
    fs::create_dir_all(&vi_dir).unwrap();
    let _vi_script = write_script(&vi_dir, "vi", r#"printf 'from vi fallback\n' > "$1""#);
    let path_with_vi = format!("{}:{base_path}", vi_dir.display());
    let missing = scripts.join("does-not-exist-editor");

    let cwd_out = tmp.path().join("cwd.txt");
    let env_out = tmp.path().join("env.txt");
    let initial_out = tmp.path().join("initial.txt");
    let mode_out = tmp.path().join("mode.txt");

    let edited_rt = runtime_for("edited");
    let edited_prompt_dir = edited_rt.prompt_dir();
    fs::create_dir_all(&edited_prompt_dir).unwrap();
    fs::set_permissions(&edited_prompt_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let outcome = run_case(
        &edited_rt,
        &[
            ("VISUAL", edited_script.to_str().unwrap()),
            ("RIMZ_TEST_KEEP_ENV", "preserved-value"),
            ("RIMZ_TEST_CWD_OUT", cwd_out.to_str().unwrap()),
            ("RIMZ_TEST_ENV_OUT", env_out.to_str().unwrap()),
            ("RIMZ_TEST_INITIAL_OUT", initial_out.to_str().unwrap()),
            ("RIMZ_TEST_MODE_OUT", mode_out.to_str().unwrap()),
        ],
        "initial body",
    )
    .unwrap();
    assert_eq!(
        outcome,
        EditOutcome::Edited {
            editor: "fake-nvim".to_owned(),
            text: "edited line 1\nedited line 2".to_owned(),
        }
    );
    assert_eq!(
        fs::canonicalize(fs::read_to_string(&cwd_out).unwrap()).unwrap(),
        fs::canonicalize(&project).unwrap()
    );
    assert_eq!(fs::read_to_string(&env_out).unwrap(), "preserved-value");
    assert_eq!(fs::read_to_string(&initial_out).unwrap(), "initial body");
    assert_eq!(fs::read_to_string(&mode_out).unwrap().trim(), "600");
    assert_eq!(
        fs::metadata(&edited_prompt_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(&edited_prompt_dir).unwrap().count(), 0);

    let nonzero_rt = runtime_for("nonzero");
    assert_eq!(
        run_case(
            &nonzero_rt,
            &[("VISUAL", nonzero_script.to_str().unwrap())],
            "seed"
        )
        .unwrap(),
        EditOutcome::NonZeroExit {
            editor: "fake-fail".to_owned(),
            code: Some(7),
        }
    );
    assert_eq!(fs::read_dir(nonzero_rt.prompt_dir()).unwrap().count(), 0);

    let signal_rt = runtime_for("signal");
    assert_eq!(
        run_case(
            &signal_rt,
            &[("VISUAL", signal_script.to_str().unwrap())],
            "seed"
        )
        .unwrap(),
        EditOutcome::NonZeroExit {
            editor: "fake-sig".to_owned(),
            code: None,
        }
    );
    assert_eq!(fs::read_dir(signal_rt.prompt_dir()).unwrap().count(), 0);

    let spawn_rt = runtime_for("spawn");
    let err = run_case(&spawn_rt, &[("VISUAL", missing.to_str().unwrap())], "seed").unwrap_err();
    let rendered = err.to_string();
    assert!(
        matches!(err, EditorErr::Spawn { ref editor, .. } if editor == "does-not-exist-editor"),
        "unexpected error: {rendered}"
    );
    assert!(
        rendered.starts_with("could not start does-not-exist-editor: "),
        "{rendered}"
    );
    assert_eq!(fs::read_dir(spawn_rt.prompt_dir()).unwrap().count(), 0);

    let bad_visual_rt = runtime_for("bad-visual");
    let err = run_case(
        &bad_visual_rt,
        &[
            ("VISUAL", "'broken"),
            ("EDITOR", edited_script.to_str().unwrap()),
        ],
        "seed",
    )
    .unwrap_err();
    assert!(matches!(err, EditorErr::InvalidQuoting), "{err}");
    assert!(!bad_visual_rt.prompt_dir().exists());

    let vi_rt = runtime_for("vi");
    assert_eq!(
        run_case(&vi_rt, &[("PATH", &path_with_vi)], "seed").unwrap(),
        EditOutcome::Edited {
            editor: "vi".to_owned(),
            text: "from vi fallback".to_owned(),
        }
    );
    assert_eq!(fs::read_dir(vi_rt.prompt_dir()).unwrap().count(), 0);

    let read_edited_rt = runtime_for("read-edited");
    let read_prompt_dir = read_edited_rt.prompt_dir();
    let err = run_case(
        &read_edited_rt,
        &[("VISUAL", unlink_script.to_str().unwrap())],
        "seed",
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            EditorErr::ReadEdited { ref path, ref source }
                if path.parent() == Some(read_prompt_dir.as_path())
                    && source.kind() == io::ErrorKind::NotFound
        ),
        "unexpected error: {err}"
    );
    assert_eq!(fs::read_dir(&read_prompt_dir).unwrap().count(), 0);

    let not_a_dir = tmp.path().join("not-a-dir");
    fs::write(&not_a_dir, b"x").unwrap();
    let err = with_frame(
        BTreeMap::from([("PATH".to_owned(), base_path)]),
        frame_cwd,
        || EditorCommand::default_vi().edit_text_in("seed", &project, &not_a_dir),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            EditorErr::TempFile { ref path, .. } if path.parent() == Some(not_a_dir.as_path())
        ),
        "unexpected error: {err}"
    );
}
