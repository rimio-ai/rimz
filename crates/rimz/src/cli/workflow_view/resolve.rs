//! The copyable `rimz workflow` command that names a run, and the room a command acts in.

use std::path::Path;

use rimz::disk::paths;

use crate::cli::GlobalFlags;
use crate::cli::render;
use crate::cli::usage::shell_command;

pub(in crate::cli) fn caller(globals: &GlobalFlags) -> Option<rimz::ResolvedWorkspace> {
    let workspace =
        rimz::workspace::WorkspaceResolver::resolve_participant(".", globals.root.clone()).ok()?;
    let recorded = paths::StatePaths::for_project_root(&workspace.project_root)
        .ok()
        .is_some_and(|state| rimz::workspace::record::read(&state.workspace_record).is_ok());
    if globals.root.is_none()
        && workspace.root_class == rimz::workspace::RootClass::Directory
        && !recorded
    {
        return None;
    }
    Some(workspace)
}

/// The copyable `rimz workflow show <run>` command, with `--root` when `root` is another room.
pub(in crate::cli) fn show_command(run: &str, root: Option<&Path>) -> String {
    format!(
        "{} {}",
        rimz_prefix(root),
        format_command(["workflow", "show", run])
    )
}

/// The copyable `rimz workflow show <run> <step>` command, with `--root` when `root` is another
/// room.
pub(in crate::cli) fn show_step_command(run: &str, step: u64, root: Option<&Path>) -> String {
    let step = step.to_string();
    format!(
        "{} {}",
        rimz_prefix(root),
        format_command(["workflow", "show", run, &step])
    )
}

/// The copyable `rimz workflow resume <run>` command, with `--root` when `root` is another room.
pub(in crate::cli) fn resume_command(run: &str, root: Option<&Path>) -> String {
    format!(
        "{} {}",
        rimz_prefix(root),
        format_command(["workflow", "resume", run])
    )
}

/// The copyable `rimz transcript @<session> --all -n 0` command, with `--root` when `root` is
/// another room.
pub(in crate::cli) fn transcript_command(session: &str, root: Option<&Path>) -> String {
    let target = format!("@{session}");
    format!(
        "{} {}",
        rimz_prefix(root),
        format_command(["transcript", &target, "--all", "-n", "0"])
    )
}

/// The copyable `rimz agents history @<session>` command, with `--root` when `root` is another
/// room.
pub(in crate::cli) fn history_command(session: &str, root: Option<&Path>) -> String {
    let target = format!("@{session}");
    format!(
        "{} {}",
        rimz_prefix(root),
        format_command(["agents", "history", &target])
    )
}

/// The copyable `rimz agents focus <target>` command, with `--root` when `root` is another room.
pub(in crate::cli) fn focus_command(target: &str, root: Option<&Path>) -> String {
    format!(
        "{} {}",
        rimz_prefix(root),
        format_command(["agents", "focus", target])
    )
}

/// `rimz`, with `--root` when the command must reach another room.
pub(in crate::cli) fn rimz_prefix(root: Option<&Path>) -> String {
    root.map_or_else(
        || "rimz".into(),
        |root| {
            let root = render::home_relative_path(root);
            if let Some(tail) = root.strip_prefix("~/") {
                // Keep tilde expansion outside the quoted path tail.
                format!("rimz --root ~/{}", format_arg(tail))
            } else if root == "~" {
                "rimz --root ~".into()
            } else {
                format_command(["rimz", "--root", &root])
            }
        },
    )
}

/// Format shell arguments, quoting only when the shell would reinterpret an argument (`#` mid-word
/// does not start a shell comment).
fn format_command<'a>(argv: impl IntoIterator<Item = &'a str>) -> String {
    argv.into_iter()
        .map(format_arg)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg.starts_with('#')
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'-' | b'.' | b'/' | b':' | b'@' | b'%' | b'+' | b'=' | b',' | b'#'
                )
        })
    {
        return arg.to_owned();
    }
    shell_command([arg])
}
