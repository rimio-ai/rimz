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
use super::{Interaction, Notice};

pub const LAUNCH_ANSWERS_ENV: &str = crate::child_process::LAUNCH_ANSWERS_ENV;

#[cfg(unix)]
const MAX_LINE_BYTES: usize = 256 * 1024;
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
            let mut chunk = [0u8; 1024];
            loop {
                match self.stream.read(&mut chunk) {
                    Ok(0) => {
                        self.closed = true;
                        break;
                    }
                    Ok(n) => {
                        self.buf.extend_from_slice(&chunk[..n]);
                        if self.buf.len() >= MAX_LINE_BYTES {
                            self.closed = true;
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.closed = true;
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
    fn take_buffered_message(&mut self) -> Option<RecvStatus> {
        let newline = self.buf.iter().position(|&byte| byte == b'\n')?;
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
                self.closed = true;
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
        #[cfg(unix)]
        {
            let Ok(mut bytes) = serde_json::to_vec(question) else {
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
            let _ = question;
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
        let room_root = workspace.project_root.display().to_string();
        let git_root = cwd_root.display().to_string();
        let question = LaunchAsk::CrossRepo {
            text: format!(
                "The room root ({room_root}) and current Git root ({git_root}) differ. \
                 The worktree will be created under the current Git root's configured worktree directory; \
                 this room will not list, remove, or garbage-collect it. \
                 Create the worktree at the current Git root and manage its cleanup from there?"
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
        let normalized = crate::utils::path::normalize_path_lexical(cwd);
        let question = LaunchAsk::UnmanagedCheckout {
            text: super::checkout::unmanaged_checkout_prompt(name, &normalized),
            name: name.to_owned(),
            path: normalized.display().to_string(),
        };
        Ok(self.channel.ask(&question))
    }

    fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()> {
        self.notices.notice(notice)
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
    #[cfg(not(target_vendor = "apple"))]
    {
        !rustix::net::sockopt::socket_acceptconn(fd).unwrap_or(false)
    }
    #[cfg(target_vendor = "apple")]
    {
        rustix::net::getpeername(fd).is_ok()
            || rustix::net::SocketAddrUnix::try_from(addr)
                .ok()
                .is_none_or(|unix| unix.path_bytes().is_none())
    }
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
mod tests {
    use super::*;
    use std::net::Shutdown;
    use std::os::fd::IntoRawFd as _;
    use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    struct RecordedNotices(Vec<String>);

    impl Interaction for RecordedNotices {
        fn cross_repo(&mut self, _: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
            Ok(false)
        }

        fn unmanaged_checkout(&mut self, _: &str, _: &Path) -> anyhow::Result<bool> {
            Ok(false)
        }

        fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()> {
            if let Some(line) = notice.line() {
                self.0.push(line);
            }
            Ok(())
        }
    }

    fn wait_recv(host: &mut AnswerHost) -> RecvStatus {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match host.try_recv() {
                RecvStatus::Pending if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                status => return status,
            }
        }
    }

    fn resolved_cross_repo(room_root: &str, cwd_root: Option<&str>) -> crate::ResolvedWorkspace {
        let project_root = PathBuf::from(room_root);
        let cwd_project_root = cwd_root.map(PathBuf::from);
        let worktree_root = cwd_project_root
            .clone()
            .unwrap_or_else(|| project_root.clone());
        crate::ResolvedWorkspace {
            workspace_id: crate::ids::WorkspaceId::from_project_root(&project_root),
            session_name: "rimz-test".to_owned(),
            project_root,
            worktree_root,
            cwd_project_root,
            root_class: crate::workspace::RootClass::Repo,
            worktree_branch: Some("main".to_owned()),
            mux_hint: None,
        }
    }

    #[test]
    fn pair_round_trips_asks_and_replies() {
        let (mut host, mut channel) = pair().unwrap();
        let ask = LaunchAsk::UnmanagedCheckout {
            text: "enter review?".to_owned(),
            name: "review".to_owned(),
            path: "/tmp/review".to_owned(),
        };
        let expected = ask.clone();
        let worker = std::thread::spawn(move || {
            let yes = channel.ask(&ask);
            let no = channel.ask(&ask);
            (yes, no)
        });

        assert_eq!(
            wait_recv(&mut host),
            RecvStatus::Message(ChildMessage::Ask(expected.clone()))
        );
        host.send_answer(true).unwrap();
        assert_eq!(
            wait_recv(&mut host),
            RecvStatus::Message(ChildMessage::Ask(expected))
        );
        host.send_answer(false).unwrap();
        assert_eq!(worker.join().unwrap(), (true, false));
        assert_eq!(wait_recv(&mut host), RecvStatus::Closed);
    }

    #[test]
    fn host_try_recv_yields_buffered_lines_before_closed_and_handles_partial_writes() {
        let mut command = Command::new("true");
        let pending = AnswerHost::attach(&mut command).unwrap();
        let raw_fd: i32 = command
            .get_envs()
            .find_map(|(k, v)| (k == LAUNCH_ANSWERS_ENV).then(|| v?.to_str()?.parse().ok())?)
            .expect("attach must set LAUNCH_ANSWERS_ENV");
        assert_eq!(raw_fd, pending._child.as_raw_fd());
        assert!(raw_fd > 2);
        let child_flags = rustix::io::fcntl_getfd(&pending._child).unwrap();
        assert!(!child_flags.contains(rustix::io::FdFlags::CLOEXEC));
        let mut child_stream = pending._child.try_clone().unwrap();
        let mut host = pending.after_spawn();

        let ask = LaunchAsk::UnmanagedCheckout {
            text: "enter?".to_owned(),
            name: "spike".to_owned(),
            path: "/tmp/spike".to_owned(),
        };
        let refusal = LaunchRefusal::WorkInProgress {
            name: "spike".to_owned(),
            facts: vec![
                "worktree `spike`: created just now".to_owned(),
                "last agent activity: none recorded".to_owned(),
                "1 uncommitted file(s); not landed".to_owned(),
            ],
            existing: vec!["rimz".to_owned(), "agents".to_owned(), "claude".to_owned()],
            resume: None,
        };
        let ask_line = format!("{}\n", serde_json::to_string(&ask).unwrap());
        let refusal_line = format!("{}\n", serde_json::to_string(&refusal).unwrap());
        let split = ask_line.len() / 2;

        child_stream
            .write_all(&ask_line.as_bytes()[..split])
            .unwrap();
        child_stream.flush().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(host.try_recv(), RecvStatus::Pending);

        let mut rest = Vec::new();
        rest.extend_from_slice(&ask_line.as_bytes()[split..]);
        rest.extend_from_slice(refusal_line.as_bytes());
        child_stream.write_all(&rest).unwrap();
        child_stream.flush().unwrap();
        drop(child_stream);

        assert_eq!(
            wait_recv(&mut host),
            RecvStatus::Message(ChildMessage::Ask(ask))
        );
        assert_eq!(
            host.try_recv(),
            RecvStatus::Message(ChildMessage::Refused(refusal))
        );
        assert_eq!(host.try_recv(), RecvStatus::Closed);
    }

    #[test]
    fn ask_returns_false_on_eof_host_drop_and_garbage_reply() {
        let ask = LaunchAsk::UnmanagedCheckout {
            text: "enter?".to_owned(),
            name: "review".to_owned(),
            path: "/tmp/review".to_owned(),
        };

        let (host, mut channel) = pair().unwrap();
        drop(host);
        assert!(!channel.ask(&ask));

        for reply in [None, Some("not-json\n"), Some("{}\n")] {
            let (mut peer, child) = UnixStream::pair().unwrap();
            let raw = child.into_raw_fd().to_string();
            let mut channel = AnswerChannel::adopt_from_raw(Some(&raw))
                .expect("connected unix stream socketpair must adopt");
            let peer_thread = std::thread::spawn(move || {
                let mut buf = [0u8; 512];
                let n = peer.read(&mut buf).unwrap();
                assert!(n > 0);
                match reply {
                    Some(bytes) => {
                        peer.write_all(bytes.as_bytes()).unwrap();
                        peer.flush().unwrap();
                    }
                    None => {
                        peer.shutdown(Shutdown::Write).unwrap();
                    }
                }
            });
            assert!(!channel.ask(&ask));
            peer_thread.join().unwrap();
        }
    }

    #[test]
    fn channel_interaction_cross_repo_and_unmanaged_checkout_contracts() {
        let workspace = resolved_cross_repo("/repos/room", Some("/repos/other"));
        let (mut host, channel) = pair().unwrap();
        let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
        let ws = workspace.clone();
        let worker = std::thread::spawn(move || {
            let yes = interaction.cross_repo(&ws).unwrap();
            let no = interaction.cross_repo(&ws).unwrap();
            (yes, no, interaction.notices.0)
        });

        let first = wait_recv(&mut host);
        match first {
            RecvStatus::Message(ChildMessage::Ask(LaunchAsk::CrossRepo {
                text,
                room_root,
                git_root,
            })) => {
                assert_eq!(room_root, "/repos/room");
                assert_eq!(git_root, "/repos/other");
                assert!(text.contains("/repos/room"), "{text}");
                assert!(text.contains("/repos/other"), "{text}");
                assert!(!text.contains("--root"), "{text}");
            }
            other => panic!("expected CrossRepo ask, got {other:?}"),
        }
        host.send_answer(true).unwrap();

        assert!(matches!(
            wait_recv(&mut host),
            RecvStatus::Message(ChildMessage::Ask(LaunchAsk::CrossRepo { .. }))
        ));
        host.send_answer(false).unwrap();

        let (yes, no, notices) = worker.join().unwrap();
        assert!(yes);
        assert!(!no);
        assert_eq!(notices, vec!["Launch aborted; nothing changed."]);

        let (mut host, channel) = pair().unwrap();
        let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
        assert!(
            interaction
                .cross_repo(&resolved_cross_repo("/repos/room", None))
                .unwrap()
        );
        assert!(
            interaction
                .cross_repo(&resolved_cross_repo("/repos/room", Some("/repos/room")))
                .unwrap()
        );
        assert_eq!(host.try_recv(), RecvStatus::Pending);

        let worker = std::thread::spawn(move || {
            let yes = interaction
                .unmanaged_checkout("review", Path::new("/tmp/review"))
                .unwrap();
            let no = interaction
                .unmanaged_checkout("review", Path::new("/tmp/review"))
                .unwrap();
            (yes, no, interaction.notices.0)
        });
        assert_eq!(
            wait_recv(&mut host),
            RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
                text: "Worktree `review` at /tmp/review is not RimZ-managed. Enter it without adopting it or enabling automatic cleanup?".to_owned(),
                name: "review".to_owned(),
                path: "/tmp/review".to_owned(),
            }))
        );
        host.send_answer(true).unwrap();
        assert!(matches!(
            wait_recv(&mut host),
            RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout { .. }))
        ));
        host.send_answer(false).unwrap();
        let (yes, no, notices) = worker.join().unwrap();
        assert!(yes);
        assert!(!no);
        assert!(notices.is_empty());
    }

    #[test]
    fn adopt_enforces_agent_frame_and_fd_validation_and_arms_cloexec() {
        let (peer, child) = UnixStream::pair().unwrap();
        let raw = child.as_raw_fd().to_string();
        let agent_env = std::collections::BTreeMap::from([
            (
                crate::harness::launch::ENV_AGENT_KIND.to_owned(),
                "claude".to_owned(),
            ),
            (LAUNCH_ANSWERS_ENV.to_owned(), raw),
        ]);
        assert!(
            crate::utils::env::with_frame(agent_env, PathBuf::from("/"), || {
                AnswerChannel::adopt_from_env()
            })
            .is_none()
        );
        let frame_env = std::collections::BTreeMap::from([(
            LAUNCH_ANSWERS_ENV.to_owned(),
            child.as_raw_fd().to_string(),
        )]);
        assert!(
            crate::utils::env::with_frame(frame_env, PathBuf::from("/"), || {
                AnswerChannel::adopt_from_env()
            })
            .is_none()
        );
        assert!(rustix::io::fcntl_getfd(&child).is_ok());
        drop((peer, child));

        for invalid in [
            None,
            Some(""),
            Some("nope"),
            Some("-1"),
            Some("+4"),
            Some("0"),
            Some("1"),
            Some("2"),
            Some("999999"),
        ] {
            assert!(
                AnswerChannel::adopt_from_raw(invalid).is_none(),
                "expected None for {invalid:?}"
            );
        }

        let (pipe_r, pipe_w) = nix::unistd::pipe().unwrap();
        assert!(AnswerChannel::adopt_from_raw(Some(&pipe_r.as_raw_fd().to_string())).is_none());
        assert!(rustix::io::fcntl_getfd(&pipe_r).is_ok());
        drop((pipe_r, pipe_w));

        let file = tempfile::tempfile().unwrap();
        assert!(AnswerChannel::adopt_from_raw(Some(&file.as_raw_fd().to_string())).is_none());
        assert!(rustix::io::fcntl_getfd(&file).is_ok());
        drop(file);

        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("listen.sock")).unwrap();
        assert!(AnswerChannel::adopt_from_raw(Some(&listener.as_raw_fd().to_string())).is_none());
        assert!(rustix::io::fcntl_getfd(&listener).is_ok());
        drop(listener);

        let (dgram_a, dgram_b) = UnixDatagram::pair().unwrap();
        assert!(AnswerChannel::adopt_from_raw(Some(&dgram_a.as_raw_fd().to_string())).is_none());
        assert!(rustix::io::fcntl_getfd(&dgram_a).is_ok());
        drop((dgram_a, dgram_b));

        let (mut peer, child) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        rustix::io::fcntl_setfd(&child, rustix::io::FdFlags::empty()).unwrap();
        let raw_num = child.into_raw_fd();
        let adopted = AnswerChannel::adopt_from_raw(Some(&raw_num.to_string()))
            .expect("valid connected unix stream socketpair must adopt");
        let adopted_flags = rustix::io::fcntl_getfd(&adopted.stream).unwrap();
        assert!(
            adopted_flags.contains(rustix::io::FdFlags::CLOEXEC),
            "adopted fd must have FD_CLOEXEC set: {adopted_flags:?}"
        );
        drop(adopted);
        assert_eq!(
            peer.read(&mut [0]).unwrap(),
            0,
            "original raw fd stayed open after adopt"
        );

        let (dropped_peer, orphan_child) = UnixStream::pair().unwrap();
        drop(dropped_peer);
        rustix::io::fcntl_setfd(&orphan_child, rustix::io::FdFlags::empty()).unwrap();
        let raw_num = orphan_child.into_raw_fd();
        let mut orphan_channel = AnswerChannel::adopt_from_raw(Some(&raw_num.to_string()))
            .expect("socketpair whose host already dropped must still adopt so ask declines");
        assert!(!orphan_channel.ask(&LaunchAsk::UnmanagedCheckout {
            text: "enter?".to_owned(),
            name: "review".to_owned(),
            path: "/tmp/review".to_owned(),
        }));
    }
}
