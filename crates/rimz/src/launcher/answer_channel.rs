use std::io;
#[cfg(unix)]
use std::io::{Read as _, Write as _};
#[cfg(unix)]
use std::os::fd::{AsFd as _, AsRawFd as _, OwnedFd};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::worktree_entry::EntryRefusal;
use super::{Interaction, Notice, SplitClearance};
use crate::ids::PaneId;

pub const LAUNCH_ANSWERS_ENV: &str = crate::child_process::LAUNCH_ANSWERS_ENV;

#[cfg(unix)]
const MAX_LINE_BYTES: usize = 2 * 1024 * 1024;
#[cfg(unix)]
const SEND_POLL_TIMEOUT_MS: u16 = 5_000;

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
#[serde(tag = "receipt", rename_all = "snake_case")]
pub enum LaunchReceipt {
    Resumed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    Reopened {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    StartedFresh {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    AlreadyLive {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChildMessage {
    Ask(LaunchAsk),
    Refused(LaunchRefusal),
    Receipt(LaunchReceipt),
    Placing {
        #[serde(rename = "placing")]
        pane: PaneId,
    },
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
    #[cfg(unix)]
    host: UnixStream,
    #[cfg(unix)]
    _child: UnixStream,
    #[cfg(not(unix))]
    _private: (),
}

impl PendingAnswerHost {
    pub fn after_spawn(self) -> AnswerHost {
        #[cfg(unix)]
        {
            AnswerHost {
                stream: self.host,
                buf: Vec::new(),
                closed: false,
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self._private;
            AnswerHost { _private: () }
        }
    }
}

#[derive(Debug)]
pub struct AnswerHost {
    #[cfg(unix)]
    stream: UnixStream,
    #[cfg(unix)]
    buf: Vec<u8>,
    #[cfg(unix)]
    closed: bool,
    #[cfg(not(unix))]
    _private: (),
}

impl AnswerHost {
    pub fn attach(command: &mut Command) -> io::Result<PendingAnswerHost> {
        #[cfg(unix)]
        {
            let (host, child) = UnixStream::pair()?;
            host.set_nonblocking(true)?;
            child.set_nonblocking(false)?;
            disable_sigpipe(&host);
            disable_sigpipe(&child);
            rustix::io::fcntl_setfd(&child, rustix::io::FdFlags::empty())
                .map_err(io::Error::from)?;
            command.env(LAUNCH_ANSWERS_ENV, child.as_raw_fd().to_string());
            Ok(PendingAnswerHost {
                host,
                _child: child,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = command;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "launch answer channel is unavailable on this platform",
            ))
        }
    }

    pub fn try_recv(&mut self) -> RecvStatus {
        #[cfg(unix)]
        {
            if let Some(status) = self.take_buffered_message() {
                return status;
            }
            if self.closed {
                return RecvStatus::Closed;
            }
            let mut chunk = [0u8; 8192];
            loop {
                match self.stream.read(&mut chunk) {
                    Ok(0) => {
                        self.close();
                        break;
                    }
                    Ok(n) => {
                        self.buf.extend_from_slice(&chunk[..n]);
                        if chunk[..n].contains(&b'\n') {
                            break;
                        }
                        if self.buf.len() > MAX_LINE_BYTES {
                            self.buf.clear();
                            self.close();
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.close();
                        break;
                    }
                }
            }
            if let Some(status) = self.take_buffered_message() {
                return status;
            }
            if self.closed {
                RecvStatus::Closed
            } else {
                RecvStatus::Pending
            }
        }
        #[cfg(not(unix))]
        {
            RecvStatus::Closed
        }
    }

    #[cfg(unix)]
    fn close(&mut self) {
        self.closed = true;
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    #[cfg(unix)]
    fn take_buffered_message(&mut self) -> Option<RecvStatus> {
        let newline = self.buf.iter().position(|&byte| byte == b'\n')?;
        if newline > MAX_LINE_BYTES {
            self.buf.clear();
            self.close();
            return Some(RecvStatus::Closed);
        }
        let mut line: Vec<u8> = self.buf.drain(..=newline).collect();
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        match serde_json::from_slice::<ChildMessage>(&line) {
            Ok(message) => Some(RecvStatus::Message(message)),
            Err(_) => {
                self.close();
                Some(RecvStatus::Closed)
            }
        }
    }

    pub fn send_answer(&mut self, answer: bool) -> io::Result<()> {
        #[cfg(unix)]
        {
            let mut bytes = serde_json::to_vec(&HostReply { answer }).map_err(io::Error::other)?;
            bytes.push(b'\n');
            write_all_nonblocking(&mut self.stream, &bytes)
        }
        #[cfg(not(unix))]
        {
            let _ = answer;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "launch answer channel is unavailable on this platform",
            ))
        }
    }
}

#[derive(Debug)]
pub struct AnswerChannel {
    #[cfg(unix)]
    stream: UnixStream,
    #[cfg(not(unix))]
    _private: (),
}

impl AnswerChannel {
    pub fn adopt_from_env() -> Option<Self> {
        let is_agent = crate::harness::ancestry::CallerIdentity::from_env().is_some()
            || crate::sandbox::is_forwarded();
        if is_agent || crate::utils::env::current_frame().is_some() {
            return None;
        }
        let raw = crate::utils::env::var(LAUNCH_ANSWERS_ENV).ok();
        Self::adopt_from_raw(raw.as_deref())
    }

    fn adopt_from_raw(raw: Option<&str>) -> Option<Self> {
        #[cfg(unix)]
        {
            let fd = parse_inherited_fd(raw?)?;
            let owned = crate::child_process::adopt_inherited_fd_if(fd, is_connected_unix_stream)
                .ok()
                .flatten()?;
            let stream = UnixStream::from(owned);
            stream.set_nonblocking(false).ok()?;
            disable_sigpipe(&stream);
            Some(Self { stream })
        }
        #[cfg(not(unix))]
        {
            let _ = raw;
            None
        }
    }

    pub fn ask(&mut self, question: &LaunchAsk) -> bool {
        self.request(question)
    }

    fn request(&mut self, message: &impl Serialize) -> bool {
        #[cfg(unix)]
        {
            let Ok(mut bytes) = serde_json::to_vec(message) else {
                return false;
            };
            bytes.push(b'\n');
            if write_all_blocking(&mut self.stream, &bytes).is_err() {
                return false;
            }
            let Some(line) = read_line_blocking(&mut self.stream) else {
                return false;
            };
            serde_json::from_slice::<HostReply>(&line).is_ok_and(|reply| reply.answer)
        }
        #[cfg(not(unix))]
        {
            let _ = message;
            false
        }
    }

    pub fn send_refusal(&mut self, refusal: &LaunchRefusal) -> io::Result<()> {
        #[cfg(unix)]
        {
            let mut bytes = serde_json::to_vec(refusal).map_err(io::Error::other)?;
            bytes.push(b'\n');
            write_all_blocking(&mut self.stream, &bytes)
        }
        #[cfg(not(unix))]
        {
            let _ = refusal;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "launch answer channel is unavailable on this platform",
            ))
        }
    }

    pub fn send_receipt(&mut self, receipt: &LaunchReceipt) -> io::Result<()> {
        #[cfg(unix)]
        {
            let mut bytes = serde_json::to_vec(receipt).map_err(io::Error::other)?;
            bytes.push(b'\n');
            write_all_blocking(&mut self.stream, &bytes)
        }
        #[cfg(not(unix))]
        {
            let _ = receipt;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "launch answer channel is unavailable on this platform",
            ))
        }
    }
}

pub fn pair() -> io::Result<(AnswerHost, AnswerChannel)> {
    #[cfg(unix)]
    {
        let (host, child) = UnixStream::pair()?;
        host.set_nonblocking(true)?;
        child.set_nonblocking(false)?;
        disable_sigpipe(&host);
        disable_sigpipe(&child);
        Ok((
            AnswerHost {
                stream: host,
                buf: Vec::new(),
                closed: false,
            },
            AnswerChannel { stream: child },
        ))
    }
    #[cfg(not(unix))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "launch answer channel is unavailable on this platform",
        ))
    }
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
    fn cross_repo(&mut self, workspace: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
        let Some(cwd_root) = workspace.cwd_project_root.as_deref() else {
            return Ok(true);
        };
        if cwd_root == workspace.project_root {
            return Ok(true);
        }
        let (details, prompt_question) =
            super::checkout::cross_repo_prompt(&workspace.project_root, cwd_root);
        let room_root = workspace.project_root.display().to_string();
        let git_root = cwd_root.display().to_string();
        let question = LaunchAsk::CrossRepo {
            text: format!(
                "The room root and current Git root differ.\n{details}\n{prompt_question}"
            ),
            room_root,
            git_root,
        };
        if !self.channel.ask(&question) {
            self.notices
                .notice(Notice::Warning("Launch aborted; nothing changed."))?;
            return Ok(false);
        }
        Ok(true)
    }

    fn unmanaged_checkout(&mut self, name: &str, cwd: &Path) -> anyhow::Result<bool> {
        let question = LaunchAsk::UnmanagedCheckout {
            text: super::checkout::unmanaged_checkout_prompt(name, cwd),
            name: name.to_owned(),
            path: cwd.display().to_string(),
        };
        Ok(self.channel.ask(&question))
    }

    fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()> {
        self.notices.notice(notice)
    }

    fn clear_split(&mut self, pane: &PaneId) -> SplitClearance {
        let placing = ChildMessage::Placing { pane: pane.clone() };
        if self.channel.request(&placing) {
            SplitClearance::Cleared
        } else {
            SplitClearance::Refused
        }
    }
}

#[cfg(unix)]
fn parse_inherited_fd(raw: &str) -> Option<i32> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let fd = raw.parse::<i32>().ok()?;
    (fd > 2).then_some(fd)
}

#[cfg(unix)]
fn is_connected_unix_stream(fd: &OwnedFd) -> bool {
    if rustix::net::sockopt::socket_type(fd) != Ok(rustix::net::SocketType::STREAM) {
        return false;
    }
    let Ok(addr) = rustix::net::getsockname(fd) else {
        return false;
    };
    if addr.address_family() != rustix::net::AddressFamily::UNIX {
        return false;
    }
    rustix::net::getpeername(fd).is_ok()
}

#[cfg(unix)]
fn disable_sigpipe(stream: &UnixStream) {
    #[cfg(target_os = "macos")]
    let _ = rustix::net::sockopt::set_socket_nosigpipe(stream, true);
    #[cfg(not(target_os = "macos"))]
    let _ = stream;
}

#[cfg(unix)]
fn write_all_blocking(stream: &mut UnixStream, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "answer channel closed during write",
                ));
            }
            Ok(n) => data = &data[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    stream.flush()
}

#[cfg(unix)]
fn write_all_nonblocking(stream: &mut UnixStream, mut data: &[u8]) -> io::Result<()> {
    use nix::errno::Errno;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "answer channel closed during write",
                ));
            }
            Ok(n) => data = &data[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [PollFd::new(stream.as_fd(), PollFlags::POLLOUT)];
                loop {
                    match poll(&mut fds, PollTimeout::from(SEND_POLL_TIMEOUT_MS)) {
                        Ok(0) => {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "timed out writing answer reply",
                            ));
                        }
                        Ok(_) => break,
                        Err(Errno::EINTR) => continue,
                        Err(err) => return Err(err.into()),
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn read_line_blocking(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => {
                if byte[0] == b'\n' {
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    return Some(line);
                }
                if line.len() >= MAX_LINE_BYTES {
                    return None;
                }
                line.push(byte[0]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
