use std::path::{Path, PathBuf};

use super::login::RoomLoginSet;
use crate::ids::LoginName;

pub(super) fn read_trust_file(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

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
enum CliGrantDir {
    Key,
    Dir(PathBuf),
    NoneInKey,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FolderTrustPreview {
    pub original: Option<String>,
    pub candidate: String,
    create_mode: Option<u32>,
    cli_grant_dir: CliGrantDir,
}

impl FolderTrustPreview {
    pub fn new(original: Option<String>, candidate: String) -> Self {
        Self {
            original,
            candidate,
            create_mode: None,
            cli_grant_dir: CliGrantDir::Key,
        }
    }

    pub(super) const fn with_create_mode(mut self, mode: u32) -> Self {
        self.create_mode = Some(mode);
        self
    }

    pub(super) fn with_cli_grant_dir(mut self, dir: PathBuf) -> Self {
        self.cli_grant_dir = CliGrantDir::Dir(dir);
        self
    }

    pub(super) fn without_cli_grant(mut self) -> Self {
        self.cli_grant_dir = CliGrantDir::NoneInKey;
        self
    }

    pub(super) fn cli_grant_dir<'a>(&'a self, key: &'a Path) -> Option<&'a Path> {
        match &self.cli_grant_dir {
            CliGrantDir::Key => Some(key),
            CliGrantDir::Dir(dir) => Some(dir.as_path()),
            CliGrantDir::NoneInKey => None,
        }
    }
}

fn ungrantable_key_fix(
    kind: &str,
    key: &Path,
    prompt_cwd: Option<&Path>,
    account: Option<&LoginName>,
) -> String {
    let covers_children =
        super::find_definition(kind).is_none_or(|adapter| adapter.folder_trust_covers_children());
    let location = match prompt_cwd {
        Some(cwd) if cwd != key => format!("`{}`", cwd.display()),
        _ => format!("a subfolder of `{}`", key.display()),
    };
    let prompt = match account {
        Some(login) => format!(
            "answer {kind}'s folder-trust prompt once in {location} on account `{login}`: run `rimz agents {kind} --account {login}` there"
        ),
        None => format!("answer {kind}'s folder-trust prompt once in {location}"),
    };
    let disable = if covers_children {
        String::new()
    } else {
        format!(", or disable {kind}'s folder trust for this account")
    };
    format!(
        "{prompt}{disable} (a grant run in `{}` itself does nothing because {kind} always trusts it)",
        key.display()
    )
}

impl FolderTrustGap {
    pub(super) fn empty_dir_fix(&self, kind: &str) -> String {
        match &self.grant {
            Ok(_) => "run `rimz trust grant --empty-dir`".to_owned(),
            Err(_) => self.fix(kind),
        }
    }

    pub(super) fn wider_key_fix(
        &self,
        kind: &str,
        login: &LoginName,
        key_grant_covers_login: bool,
    ) -> String {
        if key_grant_covers_login {
            return self.fix(kind);
        }
        match &self.grant {
            Err(_) => self.fix(kind),
            Ok(preview) => match preview.cli_grant_dir(&self.key) {
                Some(dir) => format!(
                    "answer {kind}'s folder-trust prompt once in `{}` on account `{login}`: run `rimz agents {kind} --account {login}` there",
                    dir.display()
                ),
                None => ungrantable_key_fix(kind, &self.key, None, Some(login)),
            },
        }
    }

    pub(crate) fn launch_fix(&self, kind: &str, cwd: &Path, covers_children: bool) -> String {
        let empty_root = crate::disk::paths::empty_dir_root();
        if crate::disk::paths::is_under_root(cwd, &empty_root)
            && crate::disk::paths::is_under_root(&self.key, &empty_root)
            && covers_children
        {
            self.empty_dir_fix(kind)
        } else if matches!(&self.grant, Ok(preview) if preview.cli_grant_dir(&self.key).is_none()) {
            ungrantable_key_fix(kind, &self.key, Some(cwd), None)
        } else {
            self.fix(kind)
        }
    }

    pub fn fix(&self, kind: &str) -> String {
        match &self.grant {
            Ok(preview) => match preview.cli_grant_dir(&self.key) {
                Some(dir) => format!(
                    "run `rimz trust grant --harness {kind}` in `{}`, or answer {kind}'s folder-trust prompt once there",
                    dir.display()
                ),
                None => ungrantable_key_fix(kind, &self.key, None, None),
            },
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
