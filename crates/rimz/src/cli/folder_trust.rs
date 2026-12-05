//! Folder-trust inspection and consent presentation.

use super::render;
use anyhow::Result;
use rimz::agents::{FolderTrust, FolderTrustGap, FolderTrustRow, RoomLoginSet};
use serde::Serialize;
use std::io::Write;

pub(super) fn collect(workspace: &rimz::ResolvedWorkspace) -> Result<Vec<FolderTrustRow>> {
    let paths = rimz::StatePaths::for_project_root(&workspace.project_root)?;
    let machine = rimz::config::MachineConfig::load()?;
    let agents = super::open_existing_store(workspace)?
        .map(|store| store.snapshot_cached())
        .transpose()?
        .map(|snapshot| snapshot.agents)
        .unwrap_or_default();
    let logins = RoomLoginSet::resolve(
        &paths.workspace_record,
        Some(&workspace.project_root),
        &machine,
    )
    .with_agents(&agents);
    Ok(rimz::agents::folder_trust_rows(
        &logins,
        &workspace.worktree_root,
        workspace.launch_repo_root(),
    ))
}

#[derive(Debug, Serialize)]
pub(super) struct Row {
    pub(super) kind: &'static str,
    pub(super) login: rimz::ids::LoginName,
    #[serde(flatten)]
    pub(super) state: State,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum State {
    Decided,
    Restricted {
        key: String,
        fix: String,
    },
    Undecided {
        key: String,
        path: String,
        fix: String,
    },
}

impl From<&FolderTrustRow> for Row {
    fn from(row: &FolderTrustRow) -> Self {
        Self::with_fix(row, |gap| gap.fix(row.kind, "rimz trust grant"))
    }
}

impl Row {
    /// A row for the machine-wide empty root, whose grant runs from any directory.
    pub(super) fn for_empty_dir(entry: &rimz::agents::empty_dir::AccountRow) -> Self {
        Self::with_fix(&entry.row, |gap| entry.empty_dir_fix(gap))
    }

    fn with_fix(row: &FolderTrustRow, fix: impl FnOnce(&FolderTrustGap) -> String) -> Self {
        Self {
            kind: row.kind,
            login: row.login.clone(),
            state: match &row.trust {
                FolderTrust::Decided => State::Decided,
                FolderTrust::Restricted { key } => State::Restricted {
                    key: key.display().to_string(),
                    fix: FolderTrust::RESTRICTED_FIX.to_owned(),
                },
                FolderTrust::Undecided(gap) => State::Undecided {
                    key: gap.key.display().to_string(),
                    path: gap.path.display().to_string(),
                    fix: fix(gap),
                },
            },
        }
    }
}

fn unique_grants<'a>(rows: &[&'a FolderTrustRow]) -> Vec<&'a FolderTrustRow> {
    let mut seen = std::collections::HashSet::new();
    rows.iter()
        .copied()
        .filter(|row| match &row.trust {
            FolderTrust::Undecided(gap) => seen.insert((
                row.kind,
                gap.path.canonicalize().unwrap_or_else(|_| gap.path.clone()),
            )),
            _ => true,
        })
        .collect()
}

pub(super) fn preview_empty_dir(
    rows: &[&rimz::agents::empty_dir::AccountRow],
    subject: &str,
) -> Result<Vec<String>> {
    let grantable: Vec<_> = rows
        .iter()
        .filter(|entry| !entry.exact_key)
        .map(|entry| &entry.row)
        .collect();
    preview(&grantable, subject)
}

pub(super) fn grant_empty_dir(
    rows: &[&rimz::agents::empty_dir::AccountRow],
    prefix: &str,
    subject: &str,
) -> Result<bool> {
    let mut out = render::err();
    let mut grantable = Vec::new();
    for entry in rows {
        if entry.exact_key {
            writeln!(
                out,
                "{prefix}: {} ({}): skipped — {}",
                entry.row.kind,
                entry.row.login,
                rimz::agents::empty_dir::exact_key_fix(entry.row.kind)
            )?;
        } else {
            grantable.push(&entry.row);
        }
    }
    drop(out);
    grant(&grantable, prefix, subject)
}

pub(super) fn preview(rows: &[&FolderTrustRow], subject: &str) -> Result<Vec<String>> {
    let mut out = render::err();
    let mut grantable = Vec::new();
    for row in unique_grants(rows) {
        let FolderTrust::Undecided(gap) = &row.trust else {
            continue;
        };
        writeln!(
            out,
            "{} ({})",
            render::paint(render::palette::identity(row.kind), row.kind),
            row.login
        )?;
        match &gap.grant {
            Ok(preview) => {
                render::diff::preview_file_diff(
                    &mut out,
                    &gap.path,
                    preview.original.as_deref(),
                    &preview.candidate,
                )?;
                grantable.push(row.kind.to_owned());
            }
            Err(_) => writeln!(out, "  {}", gap.fix(row.kind, subject))?,
        }
    }
    Ok(grantable)
}

pub(super) fn grant(rows: &[&FolderTrustRow], prefix: &str, subject: &str) -> Result<bool> {
    let mut succeeded = true;
    let mut out = render::err();
    for row in unique_grants(rows) {
        if let FolderTrust::Restricted { key } = &row.trust {
            succeeded = false;
            writeln!(
                out,
                "{prefix}: {}: RimZ does not change a saved untrusted decision for `{}`; {}",
                row.kind,
                key.display(),
                FolderTrust::RESTRICTED_FIX
            )?;
            continue;
        }
        let FolderTrust::Undecided(gap) = &row.trust else {
            writeln!(out, "{prefix}: {} already decided", row.kind)?;
            continue;
        };
        match rimz::agents::grant_folder_trust(gap) {
            Ok(()) => writeln!(
                out,
                "{prefix}: {} trusted → {}",
                row.kind,
                gap.path.display()
            )?,
            Err(error) => {
                succeeded = false;
                writeln!(
                    out,
                    "{prefix}: {}: {}",
                    row.kind,
                    grant_error(row.kind, &error, subject)
                )?;
            }
        }
    }
    Ok(succeeded)
}

fn grant_error(kind: &str, error: &rimz::agents::FolderTrustErr, subject: &str) -> String {
    match error {
        rimz::agents::FolderTrustErr::Changed { path } => format!(
            "{} changed since the preview; run `{subject} --harness {kind}`",
            path.display()
        ),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn restricted_rows_have_no_grant_and_report_the_saved_decision() {
        let row = rimz::agents::FolderTrustRow {
            kind: "codex",
            login: rimz::ids::LoginName::default_login(),
            trust: rimz::agents::FolderTrust::Restricted {
                key: "/repo".into(),
            },
        };
        let json = serde_json::to_value(super::Row::from(&row)).unwrap();
        assert_eq!(json["state"], "restricted");
        assert_eq!(json["key"], "/repo");
        assert!(
            super::preview(&[&row], "rimz trust grant")
                .unwrap()
                .is_empty()
        );
        assert!(!super::grant(&[&row], "trust", "rimz trust grant").unwrap());
    }

    #[test]
    fn stale_folder_trust_preview_names_the_grant_command() {
        let error = rimz::agents::FolderTrustErr::Changed {
            path: "/config".into(),
        };
        let advice = super::grant_error("agent", &error, "rimz trust grant");
        assert_eq!(
            advice,
            "/config changed since the preview; run `rimz trust grant --harness agent`"
        );
    }

    #[test]
    fn exact_key_empty_dir_rows_skip_grant_and_never_suggest_empty_dir_command() {
        let entry = rimz::agents::empty_dir::AccountRow {
            row: rimz::agents::FolderTrustRow {
                kind: "grok",
                login: rimz::ids::LoginName::default_login(),
                trust: rimz::agents::FolderTrust::Undecided(rimz::agents::FolderTrustGap {
                    path: "/grok/trusted_folders.toml".into(),
                    key: "/empty".into(),
                    grant: Err(rimz::agents::empty_dir::exact_key_fix("grok")),
                }),
            },
            exact_key: true,
        };
        let json = serde_json::to_value(super::Row::for_empty_dir(&entry)).unwrap();
        assert_eq!(json["state"], "undecided");
        assert_eq!(json["key"], "/empty");
        let fix = json["fix"].as_str().unwrap();
        assert!(
            fix.contains("trusts each folder separately")
                && !fix.contains("rimz trust grant --empty-dir"),
            "{fix}"
        );
        assert!(
            super::preview_empty_dir(&[&entry], "rimz trust grant --empty-dir")
                .unwrap()
                .is_empty()
        );
        assert!(
            super::grant_empty_dir(&[&entry], "trust", "rimz trust grant --empty-dir").unwrap()
        );
    }
}
