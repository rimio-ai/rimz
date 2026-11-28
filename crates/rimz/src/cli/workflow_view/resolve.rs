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
        shell_command(["workflow", "show", run])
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
                format!("rimz --root ~/{}", shell_command([tail]))
            } else if root == "~" {
                "rimz --root ~".into()
            } else {
                shell_command(["rimz", "--root", &root])
            }
        },
    )
}
