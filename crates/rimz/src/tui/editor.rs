use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::disk::paths::{PathErr, RuntimePaths};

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

impl EditorCommand {
    pub fn from_env() -> Result<Option<Self>, EditorErr> {
        Ok(None)
    }

    pub fn from_env_or_vi() -> Result<Self, EditorErr> {
        Ok(Self::default_vi())
    }

    pub fn parse(_visual: Option<&str>, _editor: Option<&str>) -> Result<Option<Self>, EditorErr> {
        Ok(None)
    }

    pub fn parse_or_vi(_visual: Option<&str>, _editor: Option<&str>) -> Result<Self, EditorErr> {
        Ok(Self::default_vi())
    }

    pub fn program(&self) -> &OsStr {
        &self.program
    }

    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    pub fn display_name(&self) -> String {
        Path::new(&self.program)
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("vi")
            .to_owned()
    }

    pub fn command_for_paths(&self, paths: &[PathBuf]) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).args(paths);
        command
    }

    pub fn edit_text_in(
        &self,
        initial: &str,
        _cwd: &Path,
        _dir: &Path,
    ) -> Result<EditOutcome, EditorErr> {
        Ok(EditOutcome::Edited {
            editor: self.display_name(),
            text: initial.to_owned(),
        })
    }

    fn default_vi() -> Self {
        Self {
            program: OsString::from("vi"),
            args: Vec::new(),
        }
    }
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
    command.edit_text_in(initial, cwd, &runtime.prompt_dir())
}
