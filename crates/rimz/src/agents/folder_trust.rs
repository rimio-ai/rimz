//! Provider-owned folder-trust decisions and explicitly approved writes.

use std::path::{Path, PathBuf};

use super::login::RoomLoginSet;
use crate::ids::LoginName;

#[derive(Debug, PartialEq, Eq)]
pub enum FolderTrust {
    Decided,
    Restricted { key: PathBuf },
    Undecided(FolderTrustGap),
}

impl FolderTrust {
    pub const RESTRICTED_FIX: &'static str =
        "pick Open restricted in the pane, or trust the folder in Codex";
}

#[derive(Debug, PartialEq, Eq)]
pub struct FolderTrustGap {
    pub path: PathBuf,
    pub key: PathBuf,
    pub grant: Result<FolderTrustPreview, String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FolderTrustPreview {
    pub original: Option<String>,
    pub candidate: String,
    create_mode: Option<u32>,
}

impl FolderTrustPreview {
    pub fn new(original: Option<String>, candidate: String) -> Self {
        Self {
            original,
            candidate,
            create_mode: None,
        }
    }

    pub(super) const fn with_create_mode(mut self, mode: u32) -> Self {
        self.create_mode = Some(mode);
        self
    }
}

impl FolderTrustGap {
    /// The fix for a gap on the machine-wide empty root. Its grant reads no
    /// workspace and, without `--harness`, takes every undecided account, so
    /// the fix names neither a folder to run it in nor a kind.
    pub(super) fn empty_dir_fix(&self, kind: &str) -> String {
        match &self.grant {
            Ok(_) => "run `rimz trust grant --empty-dir`".to_owned(),
            Err(_) => self.fix(kind),
        }
    }

    pub(crate) fn launch_fix(&self, kind: &str, cwd: &Path, covers_children: bool) -> String {
        if crate::disk::paths::is_under_root(cwd, &crate::disk::paths::empty_dir_root())
            && covers_children
        {
            self.empty_dir_fix(kind)
        } else {
            self.fix(kind)
        }
    }

    pub fn fix(&self, kind: &str) -> String {
        match &self.grant {
            Ok(_) => format!(
                "run `rimz trust grant --harness {kind}` in `{}`, or answer {kind}'s folder-trust prompt once there",
                self.key.display()
            ),
            Err(reason) => format!(
                "{reason}; or answer {kind}'s folder-trust prompt once in `{}`",
                self.key.display()
            ),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FolderTrustErr {
    #[error("{0}")]
    NotGrantable(String),
    #[error("{} changed since the preview; run the command again", path.display())]
    Changed { path: PathBuf },
    #[error(transparent)]
    Io(#[from] crate::disk::atomic::AtomicErr),
}

/// Publish an approved preview only if its original bytes are still current.
pub fn grant_folder_trust(gap: &FolderTrustGap) -> Result<(), FolderTrustErr> {
    use crate::disk::atomic::AtomicErr;
    let preview = gap
        .grant
        .as_ref()
        .map_err(|reason| FolderTrustErr::NotGrantable(reason.clone()))?;
    let current = match std::fs::read(&gap.path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(AtomicErr::Io {
                path: gap.path.clone(),
                source,
            }
            .into());
        }
    };
    if current.as_deref() != preview.original.as_deref().map(str::as_bytes) {
        return Err(FolderTrustErr::Changed {
            path: gap.path.clone(),
        });
    }
    if let Some(parent) = gap
        .path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|source| AtomicErr::Io {
            path: parent.into(),
            source,
        })?;
    }
    super::provider_file::write_bytes_with_create_mode(
        &gap.path,
        preview.candidate.as_bytes(),
        preview.create_mode,
    )?;
    Ok(())
}

#[derive(Debug)]
pub struct FolderTrustRow {
    pub kind: &'static str,
    pub login: LoginName,
    pub trust: FolderTrust,
}

pub fn folder_trust_rows(
    logins: &RoomLoginSet,
    cwd: &Path,
    repo_root: &Path,
) -> Vec<FolderTrustRow> {
    rows_with_locator(logins, cwd, repo_root, super::locate_binary)
}

fn rows_with_locator(
    logins: &RoomLoginSet,
    cwd: &Path,
    repo_root: &Path,
    locate: impl Fn(&super::AgentSpec) -> Option<PathBuf>,
) -> Vec<FolderTrustRow> {
    super::all_definitions()
        .filter(|adapter| locate(adapter.spec()).is_some())
        .flat_map(|adapter| {
            let kind = adapter.spec().kind;
            logins.in_use(kind).into_iter().filter_map(move |login| {
                let trust = adapter.folder_trust(cwd, Some(repo_root), &logins.env(&login))?;
                Some(FolderTrustRow {
                    kind,
                    login: login.name().clone(),
                    trust,
                })
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
