use std::io;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::worktree_entry::EntryRefusal;
use super::{Interaction, Notice};

pub const LAUNCH_ANSWERS_ENV: &str = "RIMZ_LAUNCH_ANSWERS";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum LaunchAsk {
    UnmanagedCheckout {
        text: String,
        name: String,
        path: String,
    },
    CrossRepo {
        text: String,
        room_root: String,
        git_root: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refused", rename_all = "snake_case")]
pub enum LaunchRefusal {
    WorkInProgress {
        name: String,
        facts: Vec<String>,
        existing: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<Vec<String>>,
    },
}

impl From<&EntryRefusal> for LaunchRefusal {
    fn from(refusal: &EntryRefusal) -> Self {
        Self::WorkInProgress {
            name: refusal.name().to_owned(),
            facts: refusal.facts().to_vec(),
            existing: refusal.existing().to_vec(),
            resume: refusal.resume().map(<[String]>::to_vec),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChildMessage {
    Ask(LaunchAsk),
    Refused(LaunchRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostReply {
    pub answer: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecvStatus {
    Message(ChildMessage),
    Pending,
    Closed,
}

#[must_use = "call after_spawn after Command::spawn so the child end closes in the parent"]
#[derive(Debug)]
pub struct PendingAnswerHost {
    _private: (),
}

impl PendingAnswerHost {
    pub fn after_spawn(self) -> AnswerHost {
        AnswerHost { _private: () }
    }
}

#[derive(Debug)]
pub struct AnswerHost {
    _private: (),
}

impl AnswerHost {
    pub fn attach(_command: &mut Command) -> io::Result<PendingAnswerHost> {
        Ok(PendingAnswerHost { _private: () })
    }

    pub fn try_recv(&mut self) -> RecvStatus {
        RecvStatus::Closed
    }

    pub fn send_answer(&mut self, _answer: bool) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub struct AnswerChannel {
    _private: (),
}

impl AnswerChannel {
    pub fn adopt_from_env() -> Option<Self> {
        None
    }

    pub fn ask(&mut self, _question: &LaunchAsk) -> bool {
        false
    }

    pub fn send_refusal(&mut self, _refusal: &LaunchRefusal) -> io::Result<()> {
        Ok(())
    }
}

pub fn pair() -> io::Result<(AnswerHost, AnswerChannel)> {
    Ok((AnswerHost { _private: () }, AnswerChannel { _private: () }))
}

#[derive(Debug)]
pub struct ChannelInteraction<N> {
    channel: AnswerChannel,
    notices: N,
}

impl<N: Interaction> ChannelInteraction<N> {
    pub fn new(channel: AnswerChannel, notices: N) -> Self {
        Self { channel, notices }
    }

    pub fn channel_mut(&mut self) -> &mut AnswerChannel {
        &mut self.channel
    }

    pub fn into_channel(self) -> AnswerChannel {
        self.channel
    }
}

impl<N: Interaction> Interaction for ChannelInteraction<N> {
    fn cross_repo(&mut self, _workspace: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn unmanaged_checkout(&mut self, _name: &str, _cwd: &Path) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()> {
        self.notices.notice(notice)
    }
}
