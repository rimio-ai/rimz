use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use super::{MuxErr, Result};
use crate::child_process::{TEMP_ROOT_KEYS_ENV, USER_TMPDIR_ENV, user_temp_env};
use crate::proc::{KillScope, pump_child};

pub(super) const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) const LIST_SESSIONS_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Default)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_remove: BTreeSet<String>,
    pub cwd: Option<PathBuf>,
    stdin: Option<Vec<u8>>,
    refusal_retry: Option<Box<RefusalRetry>>,
    error_redaction: Option<Box<(usize, &'static str)>>,
    track_mux_wait: bool,
}

#[derive(Clone, Copy)]
pub(in crate::mux) struct RefusalRetry {
    pub(in crate::mux) is_refusal: fn(&CommandSpec, &Output) -> bool,
    pub(in crate::mux) reruns: u32,
    pub(in crate::mux) delay: Duration,
}

impl std::fmt::Debug for CommandSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env", &self.env)
            .field("env_remove", &self.env_remove)
            .field("cwd", &self.cwd)
            .field("stdin_len", &self.stdin.as_ref().map(Vec::len))
            .finish()
    }
}

impl CommandSpec {
    pub(super) fn redact_arg_in_errors(mut self, index: usize, replacement: &'static str) -> Self {
        self.error_redaction = Some(Box::new((index, replacement)));
        self
    }

    fn error_text(&self, text: String) -> String {
        match self.error_redaction.as_deref() {
            Some(&(index, replacement)) => text.replace(&self.args[index], replacement),
            None => text,
        }
    }

    pub(super) fn command_error(&self, stderr: String) -> MuxErr {
        MuxErr::Command {
            program: self.program.clone(),
            args: self.error_text(self.args.join(" ")),
            stderr: self.error_text(stderr),
        }
    }

    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            env_remove: BTreeSet::new(),
            cwd: None,
            stdin: None,
            refusal_retry: None,
            error_redaction: None,
            track_mux_wait: false,
        }
    }

    pub(in crate::mux) fn retry_refusal(mut self, retry: RefusalRetry) -> Self {
        self.refusal_retry = Some(Box::new(retry));
        self
    }

    pub(in crate::mux) fn track_mux_wait(mut self) -> Self {
        self.track_mux_wait = true;
        self
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub(crate) fn env_remove(mut self, key: impl Into<String>) -> Self {
        self.env_remove.insert(key.into());
        self
    }

    pub(crate) fn without_mux_context(self) -> Self {
        super::AMBIENT_MUX_ENV
            .into_iter()
            .fold(self, |spec, key| spec.env_remove(key))
    }

    pub(super) fn restore_user_tmpdir(
        self,
        saved: Option<&str>,
        temp_root_keys: Option<&str>,
    ) -> Self {
        let Some(restore) = user_temp_env(saved, temp_root_keys) else {
            return self;
        };
        let mut spec = self;
        for key in restore.removed {
            spec = spec.env_remove(key);
        }
        match restore.tmpdir {
            Some(tmpdir) => spec.env("TMPDIR", tmpdir),
            None => spec.env_remove("TMPDIR"),
        }
    }

    pub(super) fn restore_process_user_tmpdir(self) -> Self {
        let saved = crate::utils::env::var(USER_TMPDIR_ENV).ok();
        let temp_root_keys = crate::utils::env::var(TEMP_ROOT_KEYS_ENV).ok();
        self.restore_user_tmpdir(saved.as_deref(), temp_root_keys.as_deref())
    }

    pub(super) fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    pub fn stdin_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }

    pub fn display_line(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }

    pub fn to_command(&self) -> Command {
        let mut command = crate::child_process::command(&self.program);
        command.args(&self.args);
        for key in &self.env_remove {
            command.env_remove(key);
        }
        command.envs(&self.env);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        command
    }

    pub(super) fn output_raw(&self) -> Result<Output> {
        #[cfg(test)]
        self.assert_mux_command_allowed();
        self.to_command()
            .output()
            .map_err(|err| self.spawn_error(err))
    }

    pub(crate) fn output_raw_with_timeout(&self, timeout: Duration) -> Result<Output> {
        let started = Instant::now();
        let mut reruns = 0;
        let result = loop {
            let result = self.run_bounded_inner(timeout, started);
            let Some(retry) = self.refusal_retry.as_deref() else {
                break result;
            };
            let refused = matches!(&result, Ok(output) if (retry.is_refusal)(self, output));
            if !refused || reruns == retry.reruns || started.elapsed() + retry.delay >= timeout {
                break result;
            }
            reruns += 1;
            std::thread::sleep(retry.delay);
        };
        if self.track_mux_wait {
            crate::lane::add_mux_wait_ms(duration_ms(started.elapsed()));
        }
        result
    }

    pub fn run(&self) -> Result<Output> {
        self.run_with_timeout(COMMAND_TIMEOUT)
    }

    pub fn run_with_timeout(&self, timeout: Duration) -> Result<Output> {
        let output = self.output_raw_with_timeout(timeout)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            tracing::debug!(
                program = %self.program,
                args = ?self.args,
                stderr = %stderr,
                "mux command exited unsuccessfully",
            );
            return Err(self.command_error(stderr));
        }
        Ok(output)
    }

    fn run_bounded_inner(&self, timeout: Duration, started: Instant) -> Result<Output> {
        #[cfg(test)]
        self.assert_mux_command_allowed();
        crate::proc::testkit::count_spawn();
        let child = self
            .to_command()
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| self.spawn_error(err))?;
        let output = pump_child(
            child,
            self.stdin.as_deref(),
            started + timeout,
            KillScope::Process,
        )?;
        if output.timed_out {
            return Err(MuxErr::Timeout {
                program: self.program.clone(),
                args: self.error_text(self.args.join(" ")),
                timeout,
            });
        }
        if output.status.success()
            && let Some(Err(err)) = output.stdin
        {
            return Err(MuxErr::Io(err));
        }
        Ok(Output {
            status: output.status,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn spawn_error(&self, err: io::Error) -> MuxErr {
        match err.kind() {
            io::ErrorKind::NotFound => MuxErr::NotInstalled {
                program: self.program.clone(),
            },
            _ => MuxErr::Io(err),
        }
    }

    #[cfg(test)]
    fn assert_mux_command_allowed(&self) {
        if FORBID_MUX_COMMANDS.get() {
            panic!("{FORBIDDEN_MUX_COMMAND_PREFIX}: {}", self.display_line());
        }
    }
}

#[cfg(test)]
pub(crate) const FORBIDDEN_MUX_COMMAND_PREFIX: &str = "a unit test must not ask a multiplexer";

#[cfg(test)]
thread_local! {
    static FORBID_MUX_COMMANDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn forbid_mux_commands_in<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORBID_MUX_COMMANDS.set(self.0);
        }
    }
    let previous = FORBID_MUX_COMMANDS.replace(true);
    let _reset = Reset(previous);
    f()
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::child_process::{TEMP_ROOT_KEYS_ENV, USER_TMPDIR_ENV};

    #[test]
    fn mux_context_removal_preserves_explicit_env_and_endpoints() {
        let spec = CommandSpec::new("zellij")
            .env_remove("ALREADY_REMOVED")
            .env("ZELLIJ_PANE_ID", "terminal_7")
            .without_mux_context()
            .env("TMUX_PANE", "%8");
        let names = [
            "TMUX",
            "TMUX_PANE",
            "ZELLIJ",
            "ZELLIJ_PANE_ID",
            "ZELLIJ_SESSION_NAME",
            "ZELLIJ_SESSION_ID",
        ];
        assert_eq!(crate::mux::AMBIENT_MUX_ENV.as_slice(), names.as_slice());
        for key in names {
            assert!(spec.env_remove.contains(key), "{key} remains inherited");
        }
        assert_eq!(spec.env_remove.len(), names.len() + 1);
        assert!(spec.env_remove.contains("ALREADY_REMOVED"));
        for key in ["TMUX_TMPDIR", "ZELLIJ_SOCKET_DIR"] {
            assert!(!spec.env_remove.contains(key));
        }
        for (key, value) in [("ZELLIJ_PANE_ID", "terminal_7"), ("TMUX_PANE", "%8")] {
            assert_eq!(spec.env.get(key).map(String::as_str), Some(value));
            assert_eq!(
                spec.to_command()
                    .get_envs()
                    .find(|(name, _)| *name == key)
                    .and_then(|(_, value)| value),
                Some(std::ffi::OsStr::new(value)),
            );
        }
    }

    #[test]
    fn a_saved_user_tmpdir_replaces_the_inherited_one() {
        let outside =
            CommandSpec::new("zellij").restore_user_tmpdir(None, Some("CLAUDE_CODE_TMPDIR"));
        assert!(outside.env.is_empty() && outside.env_remove.is_empty());

        let saved = CommandSpec::new("zellij").restore_user_tmpdir(
            Some("/var/folders/t"),
            Some("CLAUDE_CODE_TMPDIR OTHER_TMPDIR"),
        );
        assert_eq!(
            saved.env.get("TMPDIR").map(String::as_str),
            Some("/var/folders/t")
        );
        assert!(saved.env_remove.contains(USER_TMPDIR_ENV));
        assert!(!saved.env.contains_key(USER_TMPDIR_ENV));
        for key in ["CLAUDE_CODE_TMPDIR", "OTHER_TMPDIR", TEMP_ROOT_KEYS_ENV] {
            assert!(saved.env_remove.contains(key), "{key}");
        }

        let none = CommandSpec::new("zellij").restore_user_tmpdir(Some(""), None);
        assert!(none.env.is_empty());
        assert!(none.env_remove.contains("TMPDIR") && none.env_remove.contains(USER_TMPDIR_ENV));

        let pinned = CommandSpec::new("zellij")
            .restore_user_tmpdir(Some(""), None)
            .env("TMPDIR", "/run/test");
        let command = pinned.to_command();
        assert_eq!(
            command
                .get_envs()
                .find(|(key, _)| *key == "TMPDIR")
                .and_then(|(_, value)| value),
            Some(std::ffi::OsStr::new("/run/test")),
            "an explicit spec TMPDIR still wins"
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_tracked_commands_record_mux_wait_ms() {
        let lane = crate::lane::WorkLane::Other;
        crate::lane::set(lane);

        let before_untracked = crate::lane::mux_wait_ms(lane);
        CommandSpec::new("/bin/sh")
            .args(["-c", "sleep 0.05"])
            .output_raw_with_timeout(Duration::from_secs(2))
            .expect("untracked command runs");
        assert_eq!(
            crate::lane::mux_wait_ms(lane),
            before_untracked,
            "untracked CommandSpec must not record mux_wait_ms"
        );

        let before_tracked = crate::lane::mux_wait_ms(lane);
        CommandSpec::new("/bin/sh")
            .args(["-c", "sleep 0.05"])
            .track_mux_wait()
            .output_raw_with_timeout(Duration::from_secs(2))
            .expect("tracked command runs");
        assert!(
            crate::lane::mux_wait_ms(lane) > before_tracked,
            "tracked CommandSpec must record mux_wait_ms"
        );
    }
}
