use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::disk::paths::{PathErr, RuntimePaths, ensure_private_runtime_dir};

#[derive(Debug, thiserror::Error)]
pub enum EditorErr {
    #[error("editor contains invalid shell quoting")]
    InvalidQuoting,
    #[error("editor command is empty")]
    EmptyCommand,
    #[error(transparent)]
    RuntimeDir(#[from] PathErr),
    #[error("creating editor scratch file {path}: {source}")]
    TempFile {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not start {editor}: {source}")]
    Spawn {
        editor: String,
        #[source]
        source: io::Error,
    },
    #[error("reading edited text {path}: {source}")]
    ReadEdited {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditOutcome {
    Edited { editor: String, text: String },
    NonZeroExit { editor: String, code: Option<i32> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorCommand {
    program: OsString,
    args: Vec<OsString>,
}

struct ScratchFile(PathBuf);

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl EditorCommand {
    pub fn from_env() -> Result<Option<Self>, EditorErr> {
        let visual = crate::utils::env::var("VISUAL").ok();
        let editor = crate::utils::env::var("EDITOR").ok();
        Self::parse(visual.as_deref(), editor.as_deref())
    }

    pub fn command_for_paths(&self, paths: &[PathBuf]) -> Command {
        let mut command = crate::child_process::command(&self.program);
        command.args(&self.args).args(paths);
        command
    }

    fn from_env_or_vi() -> Result<Self, EditorErr> {
        let visual = crate::utils::env::var("VISUAL").ok();
        let editor = crate::utils::env::var("EDITOR").ok();
        Self::parse_or_vi(visual.as_deref(), editor.as_deref())
    }

    fn parse(visual: Option<&str>, editor: Option<&str>) -> Result<Option<Self>, EditorErr> {
        let Some(raw) = visual
            .filter(|value| !value.trim().is_empty())
            .or_else(|| editor.filter(|value| !value.trim().is_empty()))
        else {
            return Ok(None);
        };
        let words = shlex::split(raw).ok_or(EditorErr::InvalidQuoting)?;
        let mut iter = words.into_iter();
        let Some(program) = iter.next().filter(|word| !word.is_empty()) else {
            return Err(EditorErr::EmptyCommand);
        };
        Ok(Some(Self {
            program: OsString::from(program),
            args: iter.map(OsString::from).collect(),
        }))
    }

    fn parse_or_vi(visual: Option<&str>, editor: Option<&str>) -> Result<Self, EditorErr> {
        Ok(Self::parse(visual, editor)?.unwrap_or_else(Self::default_vi))
    }

    fn display_name(&self) -> String {
        Path::new(&self.program)
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.program.to_string_lossy().into_owned())
    }

    fn edit_text_in(
        &self,
        initial: &str,
        cwd: &Path,
        dir: &Path,
    ) -> Result<EditOutcome, EditorErr> {
        let path = dir.join(format!("prompt-{}.md", uuid::Uuid::now_v7().simple()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path).map_err(|source| EditorErr::TempFile {
            path: path.clone(),
            source,
        })?;
        let scratch = ScratchFile(path);
        if let Err(source) = file
            .write_all(initial.as_bytes())
            .and_then(|()| file.flush())
        {
            return Err(EditorErr::TempFile {
                path: scratch.0.clone(),
                source,
            });
        }
        drop(file);

        let editor = self.display_name();
        let mut command = self.command_for_paths(std::slice::from_ref(&scratch.0));
        command.current_dir(cwd);
        let status = command.status().map_err(|source| EditorErr::Spawn {
            editor: editor.clone(),
            source,
        })?;
        if !status.success() {
            return Ok(EditOutcome::NonZeroExit {
                editor,
                code: status.code(),
            });
        }
        let raw = std::fs::read_to_string(&scratch.0).map_err(|source| EditorErr::ReadEdited {
            path: scratch.0.clone(),
            source,
        })?;
        Ok(EditOutcome::Edited {
            editor,
            text: strip_one_trailing_newline(&raw).to_owned(),
        })
    }

    fn default_vi() -> Self {
        Self {
            program: OsString::from("vi"),
            args: Vec::new(),
        }
    }
}

fn strip_one_trailing_newline(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text)
}

pub fn display_name() -> String {
    EditorCommand::from_env_or_vi()
        .map(|command| command.display_name())
        .unwrap_or_else(|_| "vi".to_owned())
}

pub fn edit_text(
    initial: &str,
    cwd: &Path,
    runtime: &RuntimePaths,
) -> Result<EditOutcome, EditorErr> {
    let command = EditorCommand::from_env_or_vi()?;
    let dir = runtime.prompt_dir();
    ensure_private_runtime_dir(&dir)?;
    command.edit_text_in(initial, cwd, &dir)
}

#[cfg(test)]
mod tests;
