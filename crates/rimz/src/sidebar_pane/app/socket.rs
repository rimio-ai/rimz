//! Liveness heartbeat refresh and terminal input words on the attach stream.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::RuntimePaths;
use crate::sidebar::timing::HEARTBEAT_WRITE_INTERVAL;
use crate::sidebar_pane::pixel::probe::KITTY_PROBE_ID;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use tracing::warn;

use super::input::{KITTY_QUERY_OK, KITTY_QUERY_UNSUPPORTED, encode_key, encode_mouse};
use super::{Result, ServeConfig, SidebarAppErr};

pub(super) fn heartbeat_write_due(last_heartbeat: Option<Instant>) -> bool {
    last_heartbeat.is_none_or(|last| last.elapsed() >= HEARTBEAT_WRITE_INTERVAL)
}

/// Publish a changed claim or renew an unchanged one by pathname mtime.
pub(super) fn write_heartbeat(
    config: &ServeConfig,
    runtime: &RuntimePaths,
    socket_path: &Path,
    size: Option<crate::wakeup::heartbeat::SidebarSize>,
    lease: &mut crate::wakeup::heartbeat::HeartbeatLease,
) -> Result<()> {
    let mut heartbeat = crate::wakeup::heartbeat::SidebarHeartbeat::new(
        config.room.workspace_id.clone(),
        config.instance_id.clone(),
        config.room.mux,
        &config.room.session_name,
        socket_path.to_path_buf(),
        Some(config.own_pane.clone()),
    );
    heartbeat.build = crate::build_id::current().map(str::to_owned);
    heartbeat.version = Some(crate::build_id::VERSION.to_owned());
    heartbeat.size = size;
    lease
        .renew(runtime, &heartbeat)
        .map_err(|err| SidebarAppErr::Heartbeat(err.to_string()))
}

/// How often a stoppable forwarder looks for its stop request. Events still
/// wake it at once.
const FORWARDER_STOP_POLL: Duration = Duration::from_millis(250);
/// How long to wait for the next key of an in-flight kitty APC reply before
/// flushing the buffered keys unchanged.
const APC_REPLY_TIMEOUT: Duration = Duration::from_millis(50);
/// Maximum ASCII payload bytes buffered for one kitty APC reply.
const MAX_APC_PAYLOAD: usize = 256;

pub(super) fn send_input(stream: &mut UnixStream, word: &str) -> io::Result<()> {
    stream.set_write_timeout(Some(FORWARDER_STOP_POLL))?;
    write_word(stream, word)
}

/// Write one word whole or not at all. A timeout before its first byte drops
/// the word; a timeout after it would leave a fragment the host joins to the
/// next word, so it fails as a stream error instead.
fn write_word(out: &mut impl Write, word: &str) -> io::Result<()> {
    let line = format!("{word}\n");
    let mut written = 0;
    while written < line.len() {
        match out.write(&line.as_bytes()[written..]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => written += count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) if written > 0 && dropped(&err) => {
                return Err(io::Error::other(format!(
                    "input word torn after {written} of {} bytes: {err}",
                    line.len()
                )));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// A write that timed out and so dropped its word; forwarding goes on.
fn dropped(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Why a forwarder stopped forwarding before it was asked to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) enum ForwarderEnd {
    /// The terminal's event source failed.
    Input,
    /// The attach stream failed or tore a word.
    Stream,
}

/// The supervisor's terminal input forwarding for one host attachment.
pub(in crate::sidebar_pane) struct EventForwarder {
    stop: Arc<AtomicBool>,
    ended: Arc<OnceLock<ForwarderEnd>>,
    thread: std::thread::JoinHandle<()>,
}

impl EventForwarder {
    pub(in crate::sidebar_pane) fn start(mut stream: UnixStream) -> Self {
        // Settle any resize that raced the fd handover before forwarding input.
        let settled = send_input(&mut stream, "resize");
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let ended = Arc::new(OnceLock::new());
        let end = ended.clone();
        let thread = std::thread::spawn(move || {
            let reason = match settled {
                Err(err) if !dropped(&err) => Some(ForwarderEnd::Stream),
                _ => {
                    let mut reader = TerminalWordReader::new(read_terminal_event);
                    forward_events(
                        &mut stream,
                        |poll| reader.next_word(poll),
                        FORWARDER_STOP_POLL,
                        &stopped,
                    )
                }
            };
            if let Some(reason) = reason {
                let _ = end.set(reason);
            }
        });
        Self {
            stop,
            ended,
            thread,
        }
    }

    /// Why the forwarder ended on its own, once it has.
    pub(in crate::sidebar_pane) fn ended(&self) -> Option<ForwarderEnd> {
        self.ended.get().copied()
    }

    /// Returns once the thread has left the terminal's event source.
    pub(in crate::sidebar_pane) fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.thread.join();
    }
}

/// Forward until stopped (`None`) or until the terminal or the stream fails.
pub(super) fn forward_events(
    out: &mut impl Write,
    mut next_word: impl FnMut(Duration) -> io::Result<Option<String>>,
    poll: Duration,
    stop: &AtomicBool,
) -> Option<ForwarderEnd> {
    while !stop.load(Ordering::SeqCst) {
        let word = match next_word(poll) {
            Ok(word) => word,
            Err(err) => {
                warn!(error = %err, "event waker stopping: terminal events failed");
                return Some(ForwarderEnd::Input);
            }
        };
        if let Some(word) = word
            && let Err(err) = write_word(out, &word)
            && !dropped(&err)
        {
            return Some(ForwarderEnd::Stream);
        }
    }
    None
}

/// The next raw event from the terminal, waiting at most `poll`.
fn read_terminal_event(poll: Duration) -> io::Result<Option<Event>> {
    if !event::poll(poll)? {
        return Ok(None);
    }
    event::read().map(Some)
}

fn encode_event(event: Event) -> Option<String> {
    match event {
        Event::Resize(_, _) => Some("resize".to_owned()),
        Event::Key(key) if key.kind == KeyEventKind::Press => encode_key(key.code, key.modifiers),
        Event::Mouse(mouse) => encode_mouse(mouse.kind, mouse.column, mouse.row),
        _ => None,
    }
}

/// Crossterm 0.29 parses an in-band kitty graphics APC reply
/// (`\x1b_Gi=<id>;<status>\x1b\\`) as a run of key presses (`Alt+'_'`, or `Esc`
/// followed by `'_'` when the opening ESC arrives alone or coalesces with a
/// pressed Esc into `ESC ESC`, then `'G'`, ASCII payload, and `Alt+'\\'` or
/// `Esc` followed by `'\\'`). Recognize a complete reply for the host's query
/// and emit one dedicated word; flush anything incomplete or non-matching as
/// the original key words.
struct TerminalWordReader<F> {
    next_event: F,
    pending: VecDeque<String>,
    apc: ApcState,
}

enum ApcState {
    Idle,
    SawEsc {
        raw: Vec<String>,
    },
    SawStart {
        raw: Vec<String>,
    },
    InBody {
        payload: String,
        raw: Vec<String>,
        saw_esc: bool,
    },
}

enum KittyPayload {
    Match(bool),
    OtherKitty,
    NotKitty,
}

fn classify_kitty_payload(payload: &str) -> KittyPayload {
    let Some(rest) = payload.strip_prefix("i=") else {
        return KittyPayload::NotKitty;
    };
    let Some((id_str, status)) = rest.split_once(';') else {
        return KittyPayload::NotKitty;
    };
    if id_str.is_empty() || !id_str.bytes().all(|byte| byte.is_ascii_digit()) {
        return KittyPayload::NotKitty;
    }
    match id_str.parse::<u32>() {
        Ok(id) if id == KITTY_PROBE_ID => KittyPayload::Match(status == "OK"),
        Ok(_) => KittyPayload::OtherKitty,
        Err(_) => KittyPayload::NotKitty,
    }
}

fn has_ctrl_or_alt(mods: KeyModifiers) -> bool {
    mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn is_alt_only(mods: KeyModifiers) -> bool {
    mods.contains(KeyModifiers::ALT) && !mods.contains(KeyModifiers::CONTROL)
}

impl<F> TerminalWordReader<F>
where
    F: FnMut(Duration) -> io::Result<Option<Event>>,
{
    fn new(next_event: F) -> Self {
        Self {
            next_event,
            pending: VecDeque::new(),
            apc: ApcState::Idle,
        }
    }

    fn flush_apc(&mut self) {
        match std::mem::replace(&mut self.apc, ApcState::Idle) {
            ApcState::Idle => {}
            ApcState::SawEsc { raw }
            | ApcState::SawStart { raw }
            | ApcState::InBody { raw, .. } => {
                self.pending.extend(raw);
            }
        }
    }

    fn feed_idle(&mut self, event: Event) {
        if let Event::Key(key) = &event
            && key.kind == KeyEventKind::Press
        {
            if key.code == KeyCode::Char('_') && is_alt_only(key.modifiers) {
                let mut raw = Vec::new();
                if let Some(word) = encode_key(key.code, key.modifiers) {
                    raw.push(word);
                }
                self.apc = ApcState::SawStart { raw };
                return;
            }
            if key.code == KeyCode::Esc && !has_ctrl_or_alt(key.modifiers) {
                let mut raw = Vec::new();
                if let Some(word) = encode_key(key.code, key.modifiers) {
                    raw.push(word);
                }
                self.apc = ApcState::SawEsc { raw };
                return;
            }
        }
        if let Some(word) = encode_event(event) {
            self.pending.push_back(word);
        }
    }

    fn finish_body(&mut self, payload: String, mut raw: Vec<String>, terminator: Option<String>) {
        match classify_kitty_payload(&payload) {
            KittyPayload::Match(true) => self.pending.push_back(KITTY_QUERY_OK.to_owned()),
            KittyPayload::Match(false) => {
                self.pending.push_back(KITTY_QUERY_UNSUPPORTED.to_owned());
            }
            KittyPayload::OtherKitty => {}
            KittyPayload::NotKitty => {
                if let Some(word) = terminator {
                    raw.push(word);
                }
                self.pending.extend(raw);
            }
        }
    }

    fn feed(&mut self, event: Event) {
        if matches!(event, Event::Resize(_, _)) {
            self.pending.push_back("resize".to_owned());
            return;
        }
        if let Event::Key(key) = &event
            && key.kind != KeyEventKind::Press
        {
            return;
        }
        match std::mem::replace(&mut self.apc, ApcState::Idle) {
            ApcState::Idle => self.feed_idle(event),
            ApcState::SawEsc { mut raw } => {
                if let Event::Key(key) = &event
                    && key.code == KeyCode::Char('_')
                    && !has_ctrl_or_alt(key.modifiers)
                {
                    if let Some(word) = encode_key(key.code, key.modifiers) {
                        raw.push(word);
                    }
                    self.apc = ApcState::SawStart { raw };
                } else {
                    self.pending.extend(raw);
                    self.feed_idle(event);
                }
            }
            ApcState::SawStart { mut raw } => {
                if let Event::Key(key) = &event
                    && key.code == KeyCode::Char('G')
                    && !has_ctrl_or_alt(key.modifiers)
                {
                    if let Some(word) = encode_key(key.code, key.modifiers) {
                        raw.push(word);
                    }
                    self.apc = ApcState::InBody {
                        payload: String::new(),
                        raw,
                        saw_esc: false,
                    };
                } else {
                    self.pending.extend(raw);
                    self.feed_idle(event);
                }
            }
            ApcState::InBody {
                mut payload,
                mut raw,
                saw_esc,
            } => {
                let Event::Key(key) = &event else {
                    self.pending.extend(raw);
                    self.feed_idle(event);
                    return;
                };
                if saw_esc {
                    if key.code == KeyCode::Char('\\') && !has_ctrl_or_alt(key.modifiers) {
                        self.finish_body(payload, raw, encode_key(key.code, key.modifiers));
                    } else {
                        self.pending.extend(raw);
                        self.feed_idle(event);
                    }
                    return;
                }
                if key.code == KeyCode::Char('\\') && is_alt_only(key.modifiers) {
                    self.finish_body(payload, raw, encode_key(key.code, key.modifiers));
                    return;
                }
                if key.code == KeyCode::Esc && !has_ctrl_or_alt(key.modifiers) {
                    if let Some(word) = encode_key(key.code, key.modifiers) {
                        raw.push(word);
                    }
                    self.apc = ApcState::InBody {
                        payload,
                        raw,
                        saw_esc: true,
                    };
                    return;
                }
                if let KeyCode::Char(ch) = key.code
                    && !has_ctrl_or_alt(key.modifiers)
                    && (ch.is_ascii_graphic() || ch == ' ')
                    && payload.len() < MAX_APC_PAYLOAD
                {
                    payload.push(ch);
                    if let Some(word) = encode_key(key.code, key.modifiers) {
                        raw.push(word);
                    }
                    self.apc = ApcState::InBody {
                        payload,
                        raw,
                        saw_esc: false,
                    };
                    return;
                }
                self.pending.extend(raw);
                self.feed_idle(event);
            }
        }
    }

    fn next_word(&mut self, poll: Duration) -> io::Result<Option<String>> {
        loop {
            if let Some(word) = self.pending.pop_front() {
                return Ok(Some(word));
            }
            let wait = if matches!(self.apc, ApcState::Idle) {
                poll
            } else {
                poll.min(APC_REPLY_TIMEOUT)
            };
            match (self.next_event)(wait)? {
                Some(event) => {
                    self.feed(event);
                    if self.pending.is_empty() && matches!(self.apc, ApcState::Idle) {
                        return Ok(None);
                    }
                }
                None => {
                    if matches!(self.apc, ApcState::Idle) {
                        return Ok(None);
                    }
                    self.flush_apc();
                    if self.pending.is_empty() {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::sidebar_pane::app::input::{KITTY_QUERY_OK, KITTY_QUERY_UNSUPPORTED};

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn key(ch: char) -> Event {
        let mods = if ch.is_ascii_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        press(KeyCode::Char(ch), mods)
    }

    fn apc_reply(payload: &str) -> Vec<Event> {
        let mut events = vec![press(KeyCode::Char('_'), KeyModifiers::ALT), key('G')];
        events.extend(payload.chars().map(key));
        events.push(press(KeyCode::Char('\\'), KeyModifiers::ALT));
        events
    }

    fn drain_words(script: Vec<Option<Event>>) -> Vec<String> {
        let mut queue: VecDeque<Option<Event>> = script.into();
        let mut reader = TerminalWordReader::new(move |_| Ok(queue.pop_front().flatten()));
        let mut out = Vec::new();
        for _ in 0..256 {
            if let Some(word) = reader.next_word(Duration::from_millis(50)).unwrap() {
                out.push(word);
            }
        }
        out
    }

    #[test]
    fn recognizes_kitty_query_ok_and_error_replies_without_leaking_keys() {
        let mut script: Vec<Option<Event>> = vec![Some(key('j'))];
        script.extend(apc_reply("i=5392717;OK").into_iter().map(Some));
        script.push(Some(key('k')));
        script.extend(
            apc_reply("i=5392717;ENOTSUPPORTED:kitty graphics not supported by host terminal")
                .into_iter()
                .map(Some),
        );
        assert_eq!(
            drain_words(script),
            vec![
                "press:-:char:j",
                KITTY_QUERY_OK,
                "press:-:char:k",
                KITTY_QUERY_UNSUPPORTED,
            ]
        );
    }

    #[test]
    fn recognizes_split_esc_backslash_st_and_preserves_mid_reply_resize() {
        let mut script: Vec<Option<Event>> = vec![
            Some(press(KeyCode::Char('_'), KeyModifiers::ALT)),
            Some(key('G')),
            Some(key('i')),
            Some(Event::Resize(40, 20)),
        ];
        script.extend("=5392717;OK".chars().map(|ch| Some(key(ch))));
        script.push(Some(press(KeyCode::Esc, KeyModifiers::NONE)));
        script.push(Some(key('\\')));
        assert_eq!(drain_words(script), vec!["resize", KITTY_QUERY_OK]);
    }

    #[test]
    fn flushes_false_starts_and_incomplete_runs_as_original_keys() {
        let false_start = vec![
            Some(press(KeyCode::Char('_'), KeyModifiers::ALT)),
            Some(key('x')),
        ];
        assert_eq!(
            drain_words(false_start),
            vec!["press:a:char:_", "press:-:char:x"]
        );

        let truncated = vec![
            Some(press(KeyCode::Char('_'), KeyModifiers::ALT)),
            Some(key('G')),
            Some(key('i')),
            Some(key('=')),
            None,
        ];
        assert_eq!(
            drain_words(truncated),
            vec![
                "press:a:char:_",
                "press:-:char:G",
                "press:-:char:i",
                "press:-:char:=",
            ]
        );

        let lone_alt_underscore = vec![Some(press(KeyCode::Char('_'), KeyModifiers::ALT)), None];
        assert_eq!(drain_words(lone_alt_underscore), vec!["press:a:char:_"]);
    }

    #[test]
    fn swallows_other_kitty_ids_and_flushes_non_kitty_apc_runs() {
        let other_id: Vec<Option<Event>> = apc_reply("i=99;OK").into_iter().map(Some).collect();
        assert!(drain_words(other_id).is_empty());

        let non_kitty: Vec<Option<Event>> = apc_reply("foo").into_iter().map(Some).collect();
        assert_eq!(
            drain_words(non_kitty),
            vec![
                "press:a:char:_",
                "press:-:char:G",
                "press:-:char:f",
                "press:-:char:o",
                "press:-:char:o",
                "press:a:char:\\",
            ]
        );
    }

    #[test]
    fn next_word_returns_none_on_ignored_event_so_forwarder_rechecks_stop() {
        let mut polls = 0usize;
        let mut reader = TerminalWordReader::new(|_| {
            polls += 1;
            assert!(
                polls <= 2,
                "next_word must not loop unboundedly on ignored events"
            );
            Ok(Some(Event::FocusGained))
        });
        assert_eq!(reader.next_word(Duration::from_millis(50)).unwrap(), None);
        assert_eq!(
            polls, 1,
            "an ignored event with no APC in flight must return Ok(None) after one poll"
        );

        let stop = AtomicBool::new(false);
        let mut forward_polls = 0usize;
        let mut reader = TerminalWordReader::new(|_| {
            forward_polls += 1;
            if forward_polls == 1 {
                stop.store(true, Ordering::SeqCst);
            }
            assert!(
                forward_polls <= 2,
                "forward_events must recheck stop between ignored events"
            );
            Ok(Some(Event::FocusGained))
        });
        let mut out = Vec::new();
        let end = forward_events(
            &mut out,
            |poll| reader.next_word(poll),
            Duration::from_millis(50),
            &stop,
        );
        assert_eq!(end, None);
        assert_eq!(forward_polls, 1);
        assert!(out.is_empty());
    }

    #[test]
    fn recognizes_esc_coalesced_and_split_kitty_replies_through_crossterm_pty() {
        use std::os::fd::AsFd;

        use crate::sidebar_pane::app::backend::tests::Pty;

        let mut pty = Pty::open(40, 12);
        let slave = pty.slave();
        nix::fcntl::fcntl(
            &slave,
            nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
        )
        .expect("nonblocking slave");

        struct StdinRestore(std::os::fd::OwnedFd);
        impl Drop for StdinRestore {
            fn drop(&mut self) {
                let _ = rustix::stdio::dup2_stdin(&self.0);
            }
        }
        let saved_stdin = rustix::io::dup(rustix::stdio::stdin()).expect("dup stdin");
        let _restore = StdinRestore(saved_stdin);
        rustix::stdio::dup2_stdin(slave.as_fd()).expect("dup2 slave onto stdin");

        // 1. User Esc coalesced with kitty OK reply in one tty read (ESC ESC _ G ... ESC \).
        pty.master
            .write_all(b"\x1b\x1b_Gi=5392717;OK\x1b\\")
            .unwrap();
        let mut reader = TerminalWordReader::new(read_terminal_event);
        assert_eq!(
            reader.next_word(Duration::from_millis(200)).unwrap(),
            Some(KITTY_QUERY_OK.to_owned()),
            "coalesced ESC + reply must emit kitty-query:ok"
        );
        assert_eq!(
            reader.next_word(Duration::from_millis(80)).unwrap(),
            None,
            "no _, G, or digits may leak after a coalesced OK reply"
        );

        // 2. Coalesced Esc + unsupported reply in one tty read.
        pty.master
            .write_all(b"\x1b\x1b_Gi=5392717;ENOTSUPPORTED:no\x1b\\")
            .unwrap();
        assert_eq!(
            reader.next_word(Duration::from_millis(200)).unwrap(),
            Some(KITTY_QUERY_UNSUPPORTED.to_owned()),
            "coalesced ESC + unsupported reply must emit kitty-query:unsupported"
        );
        assert_eq!(
            reader.next_word(Duration::from_millis(80)).unwrap(),
            None,
            "no keys may leak after a coalesced unsupported reply"
        );

        // 3. Reply opening ESC arrives alone in its own read, followed by `_Gi=5392717;OK\x1b\\`.
        pty.master.write_all(b"\x1b").unwrap();
        let mut tail = Some(b"_Gi=5392717;OK\x1b\\".as_slice());
        let mut split_reader = TerminalWordReader::new(|wait| {
            let ev = read_terminal_event(wait)?;
            if ev.is_some()
                && let Some(bytes) = tail.take()
            {
                pty.master.write_all(bytes)?;
            }
            Ok(ev)
        });
        assert_eq!(
            split_reader.next_word(Duration::from_millis(200)).unwrap(),
            Some(KITTY_QUERY_OK.to_owned()),
            "split opening ESC + reply must emit kitty-query:ok"
        );
        assert_eq!(
            split_reader.next_word(Duration::from_millis(80)).unwrap(),
            None,
            "no keys may leak after a split reply"
        );

        // 4. Lone Esc (no `_` follows) reaches the sidebar unchanged after at most
        //    APC_REPLY_TIMEOUT.
        pty.master.write_all(b"\x1b").unwrap();
        let mut reader = TerminalWordReader::new(read_terminal_event);
        assert_eq!(
            reader.next_word(Duration::from_millis(200)).unwrap(),
            Some("press:-:esc".to_owned()),
            "lone Esc must still reach the sidebar"
        );

        // 5. Esc followed by a non-`_` key (`j`) flushes both in order.
        pty.master.write_all(b"\x1b").unwrap();
        let mut after_esc = Some(b"j".as_slice());
        let mut esc_j = TerminalWordReader::new(|wait| {
            let ev = read_terminal_event(wait)?;
            if ev.is_some()
                && let Some(bytes) = after_esc.take()
            {
                pty.master.write_all(bytes)?;
            }
            Ok(ev)
        });
        assert_eq!(
            esc_j.next_word(Duration::from_millis(200)).unwrap(),
            Some("press:-:esc".to_owned())
        );
        assert_eq!(
            esc_j.next_word(Duration::from_millis(200)).unwrap(),
            Some("press:-:char:j".to_owned())
        );

        // 6. Esc followed by `_x` (not `G`) flushes all three keys unchanged.
        pty.master.write_all(b"\x1b").unwrap();
        let mut after_esc_false = Some(b"_x".as_slice());
        let mut esc_false = TerminalWordReader::new(|wait| {
            let ev = read_terminal_event(wait)?;
            if ev.is_some()
                && let Some(bytes) = after_esc_false.take()
            {
                pty.master.write_all(bytes)?;
            }
            Ok(ev)
        });
        assert_eq!(
            esc_false.next_word(Duration::from_millis(200)).unwrap(),
            Some("press:-:esc".to_owned())
        );
        assert_eq!(
            esc_false.next_word(Duration::from_millis(200)).unwrap(),
            Some("press:-:char:_".to_owned())
        );
        assert_eq!(
            esc_false.next_word(Duration::from_millis(200)).unwrap(),
            Some("press:-:char:x".to_owned())
        );
    }
}
