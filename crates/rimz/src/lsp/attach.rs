use super::{LspErr, Result, admission, protocol, registry};
use crate::config::LspServerConfig;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub struct Target {
    root: PathBuf,
    project: PathBuf,
    server: String,
    servers: BTreeMap<String, LspServerConfig>,
    held_servers: BTreeMap<String, crate::trust::HeldItemRefusal>,
    policy: crate::config::LspConfig,
    runtime: crate::RuntimePaths,
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "language server {} for {}",
            self.server,
            self.root.display()
        )
    }
}

impl Target {
    pub fn resolve(root: Option<&Path>, first: &Value, server: Option<&str>) -> Result<Self> {
        if first["method"] != "initialize" {
            return Err(LspErr::Protocol("expected initialize".into()));
        }
        let cwd = editor_root(root, first, &crate::utils::env::current_dir()?)?.canonicalize()?;
        let entries = registry::sweep()?;
        let checkout = registry::enclosing_checkout(&cwd, &entries);
        let workspace =
            crate::workspace::WorkspaceResolver::resolve(checkout.unwrap_or(&cwd), None)
                .map_err(|error| LspErr::Configuration(error.to_string()))?;
        let root = checkout.unwrap_or(&workspace.worktree_root).to_owned();
        let machine = crate::config::MachineConfig::load()
            .map_err(|error| LspErr::Configuration(error.to_string()))?;
        let mut effective = crate::config::effective::load(&machine, workspace.launch_repo_root())
            .map_err(|error| LspErr::Configuration(error.to_string()))?;
        if let Some(requested) = server
            && let Some(refusal) = effective.held_lsp_servers.get(requested)
        {
            return Err(LspErr::Held(refusal.clone()));
        }
        let server = select_server(
            &root,
            &effective.lsp_servers,
            held_lsp_matching_root(&effective, &root),
            server,
        )?;
        effective.lsp_servers.retain(|name, _| name == &server);
        effective.held_lsp_servers.retain(|name, _| name == &server);
        Ok(Self {
            root,
            project: workspace.launch_repo_root().to_owned(),
            server,
            servers: effective.lsp_servers,
            held_servers: effective.held_lsp_servers,
            policy: machine.lsp,
            runtime: crate::RuntimePaths::for_project_root(&workspace.project_root)?,
        })
    }

    pub fn admit(&self, queue: &mut admission::WaitQueue) -> Result<admission::Admitted> {
        if crate::workspace::record::workspace_id_is_foreign_pid_ns(&self.runtime.workspace_id) {
            return Err(LspErr::Protocol(
                "cannot attach to a language server from a private PID namespace; rerun outside the sandbox"
                    .into(),
            ));
        }
        super::reconcile::run_logging(
            super::reconcile::Scope::Server {
                root: &self.root,
                server: &self.server,
            },
            &self.servers,
            &self.held_servers,
            "before attach",
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let entries = registry::sweep()?;
            let entry = entries
                .into_iter()
                .find(|entry| entry.root == self.root && entry.server == self.server);
            match entry {
                Some(registry::Entry {
                    state: registry::State::Stopped { reason, .. },
                    ..
                }) => {
                    if Instant::now() >= deadline {
                        return Ok(admission::Admitted {
                            startup_refused: vec![format!("{self} is stopped: {reason}")],
                            ..Default::default()
                        });
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Some(entry) => {
                    if super::reconcile::classify(&entry, &self.servers, &self.held_servers)
                        == super::reconcile::Disposition::Untrusted
                        && let Some(refusal) = self.held_servers.get(&entry.server)
                    {
                        return Err(LspErr::Held(refusal.clone()));
                    }
                    return Ok(admission::Admitted {
                        admitted: vec![entry],
                        ..Default::default()
                    });
                }
                None => {
                    return admission::admit_launch(
                        &admission::AdmissionRequest {
                            root: &self.root,
                            project: &self.project,
                            servers: &self.servers,
                            held_servers: &self.held_servers,
                            policy: &self.policy,
                            runtime: &self.runtime,
                        },
                        queue,
                    );
                }
            }
        }
    }
}

pub enum Outcome {
    EditorClosed,
    EditorFailed(String),
    BrokerClosed(String),
    Refused(String),
}

pub fn bridge(
    entry: &registry::Entry,
    input: impl Read + Send + 'static,
    mut output: impl Write + Send + 'static,
    first: &Value,
) -> Result<Outcome> {
    if crate::workspace::record::project_root_is_foreign_pid_ns(
        entry.project.as_deref().unwrap_or(&entry.root),
    ) {
        return Ok(Outcome::Refused(
            "cannot attach to a language server from a private PID namespace; rerun outside the sandbox"
                .into(),
        ));
    }
    let socket = registry::directory(&entry.root, &entry.server)?.join("sock");
    let stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(error) => return Ok(Outcome::BrokerClosed(error.to_string())),
    };
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid)
        .ok_or_else(|| LspErr::Protocol("cannot identify bridge process".into()))?;
    if let Err(error) = writeln!(
        &stream,
        "{}",
        serde_json::json!({"op":"attach","pid":pid,"start_token":token})
    ) {
        return Ok(Outcome::BrokerClosed(error.to_string()));
    }
    let mut line = String::new();
    if let Err(error) = reader.by_ref().take(1024 * 1024).read_line(&mut line) {
        return Ok(Outcome::BrokerClosed(error.to_string()));
    }
    if !line.ends_with('\n') {
        return Ok(Outcome::BrokerClosed("closed during attach".into()));
    }
    let response: Value = serde_json::from_str(&line)?;
    if let Some(error) = response.get("error") {
        return Ok(Outcome::Refused(
            error["message"]
                .as_str()
                .unwrap_or("attach refused")
                .to_owned(),
        ));
    }
    if response["ok"] != true || response["nonce"] != serde_json::to_value(&entry.nonce)? {
        return Ok(Outcome::Refused("invalid attach acknowledgement".into()));
    }
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    if let Err(error) = protocol::write_frame(&mut &stream, first) {
        return Ok(Outcome::BrokerClosed(error.to_string()));
    }
    let (send, receive) = mpsc::channel();
    let exit_forwarded = Arc::new(Mutex::new(false));
    let editor_exit = exit_forwarded.clone();
    let mut writer = stream.try_clone()?;
    let editor_done = send.clone();
    std::thread::Builder::new()
        .name("lsp-editor-input".into())
        .spawn(move || {
            let mut input = BufReader::new(input);
            let outcome = loop {
                let frame = match read_next_frame(&mut input) {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break Outcome::EditorClosed,
                    Err(error) => break Outcome::EditorFailed(error.to_string()),
                };
                let exit = frame["method"] == "exit";
                if exit {
                    let mut forwarded = editor_exit.lock().unwrap_or_else(|e| e.into_inner());
                    if protocol::write_frame(&mut writer, &frame).is_err() {
                        return;
                    }
                    *forwarded = true;
                    break Outcome::EditorClosed;
                }
                if protocol::write_frame(&mut writer, &frame).is_err() {
                    return;
                }
            };
            let _ = editor_done.send(outcome);
        })?;
    std::thread::Builder::new()
        .name("lsp-editor-output".into())
        .spawn(move || {
            let closed = relay(&mut reader, &mut output);
            let outcome = if *exit_forwarded.lock().unwrap_or_else(|e| e.into_inner()) {
                Outcome::EditorClosed
            } else {
                closed
            };
            let _ = send.send(outcome);
        })?;
    let outcome = receive
        .recv()
        .map_err(|_| LspErr::Protocol("bridge pumps stopped".into()))?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(outcome)
}

fn read_next_frame(reader: &mut impl BufRead) -> Result<Option<Value>> {
    if reader.fill_buf()?.is_empty() {
        return Ok(None);
    }
    protocol::read_frame(reader).map(Some)
}

fn relay(reader: &mut impl BufRead, output: &mut impl Write) -> Outcome {
    let mut stopped = None;
    loop {
        let frame = match read_next_frame(reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => return Outcome::BrokerClosed(error.to_string()),
        };
        if frame["method"] == protocol::STOPPED {
            stopped =
                serde_json::from_value::<registry::StopReason>(frame["params"]["reason"].clone())
                    .ok();
            continue;
        }
        if let Err(error) = protocol::write_frame(output, &frame) {
            return Outcome::EditorFailed(error.to_string());
        }
    }
    Outcome::BrokerClosed(
        stopped.map_or_else(|| "closed".into(), |reason| format!("stopped: {reason}")),
    )
}

fn editor_root(root: Option<&Path>, first: &Value, cwd: &Path) -> Result<PathBuf> {
    if let Some(root) = root {
        return Ok(root.to_owned());
    }
    let uri = first["params"]["rootUri"]
        .as_str()
        .or_else(|| first["params"]["workspaceFolders"][0]["uri"].as_str());
    let Some(uri) = uri else {
        return Ok(cwd.to_owned());
    };
    url::Url::parse(uri)
        .ok()
        .and_then(|uri| uri.to_file_path().ok())
        .ok_or_else(|| LspErr::Configuration("initialize root must be a file URI".into()))
}

fn held_lsp_matching_root<'a>(
    effective: &'a crate::config::effective::LaunchAgents,
    root: &Path,
) -> Option<&'a crate::trust::HeldItemRefusal> {
    effective
        .held_lsp_servers
        .iter()
        .find_map(|(name, refusal)| {
            let matches = effective
                .held_lsp_root_markers
                .get(name)
                .is_some_and(|markers| markers.iter().any(|marker| root.join(marker).exists()));
            matches.then_some(refusal)
        })
        .or_else(|| {
            effective
                .lsp_config_unreadable
                .as_ref()
                .and_then(|_| effective.held_lsp_servers.values().next())
        })
}

fn select_server(
    root: &Path,
    servers: &BTreeMap<String, LspServerConfig>,
    held_matching_root: Option<&crate::trust::HeldItemRefusal>,
    name: Option<&str>,
) -> Result<String> {
    if let Some(name) = name {
        if servers.contains_key(name) {
            return Ok(name.to_owned());
        }
        return Err(LspErr::Configuration(format!(
            "unknown language server {name}; choose --server NAME from the configured servers"
        )));
    }
    let mut matched = servers
        .iter()
        .filter(|(_, config)| config.matches_root(root));
    match (matched.next(), matched.next(), held_matching_root) {
        (Some((name, _)), None, _) => Ok(name.clone()),
        (None, _, Some(refusal)) => Err(LspErr::Held(refusal.clone())),
        _ => Err(LspErr::Configuration(
            "expected one matching language server; choose --server NAME".into(),
        )),
    }
}

pub fn install_shim(server: &str, directory: &Path) -> Result<PathBuf> {
    registry::key(directory, server)?;
    let path = directory.join(format!("rimz-lsp-{server}"));
    match std::fs::read_to_string(&path) {
        Ok(text) if text.starts_with("#!/bin/sh\n# rimz lsp attach shim\n") => {}
        Ok(_) => {
            return Err(LspErr::Configuration(format!(
                "refusing to overwrite {}: not a RimZ shim",
                path.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let exe = crate::proc::rimz_exe();
    let exe = exe
        .to_str()
        .ok_or_else(|| LspErr::Configuration("RimZ executable path is not UTF-8".into()))?;
    let quoted = shlex::try_quote(exe).map_err(|error| LspErr::Configuration(error.to_string()))?;
    let script = format!(
        "#!/bin/sh\n# rimz lsp attach shim\nexec {quoted} lsp attach --server {server} \"$@\"\n"
    );
    std::fs::create_dir_all(directory)?;
    crate::disk::atomic::write_executable_bytes_atomically(&path, script.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn root_precedence() {
        let cwd = Path::new("/cwd");
        let first = json!({"params":{"rootUri":"file:///root%20uri","workspaceFolders":[{"uri":"file:///folder"}]}});
        assert_eq!(
            editor_root(Some(Path::new("/explicit")), &first, cwd).unwrap(),
            Path::new("/explicit")
        );
        assert_eq!(
            editor_root(None, &first, cwd).unwrap(),
            Path::new("/root uri")
        );
        assert_eq!(
            editor_root(
                None,
                &json!({"params":{"rootUri":null,"workspaceFolders":[{"uri":"file:///folder"}]}}),
                cwd
            )
            .unwrap(),
            Path::new("/folder")
        );
        assert_eq!(editor_root(None, &json!({"params":{}}), cwd).unwrap(), cwd);
        assert!(
            editor_root(
                None,
                &json!({"params":{"rootUri":"https://example.com"}}),
                cwd
            )
            .is_err()
        );
    }

    #[test]
    fn relay_reports_the_stop_reason_the_broker_sent_last() {
        let reply = json!({"jsonrpc":"2.0","id":1,"result":null});
        let mut broker = Vec::new();
        protocol::write_frame(&mut broker, &reply).unwrap();
        let mut output = Vec::new();
        let closed = relay(&mut broker.clone().as_slice(), &mut output);
        assert!(matches!(closed, Outcome::BrokerClosed(reason) if reason == "closed"));
        assert_eq!(output, broker);

        protocol::write_frame(&mut broker, &json!({"jsonrpc":"2.0","method":protocol::STOPPED,"params":{"reason":"checkout removed"}})).unwrap();
        let mut output = Vec::new();
        let closed = relay(&mut broker.as_slice(), &mut output);
        assert!(
            matches!(&closed, Outcome::BrokerClosed(reason) if reason == "stopped: checkout removed")
        );
        let mut forwarded = output.as_slice();
        assert_eq!(protocol::read_frame(&mut forwarded).unwrap(), reply);
        assert!(forwarded.is_empty(), "the stop frame stays with attach");
    }

    #[test]
    fn bridge_input_write_error_defers_to_output_pump_stop_reason() {
        use std::os::unix::net::UnixListener;

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        struct GatedInput {
            bytes: std::io::Cursor<Vec<u8>>,
            ready: Option<mpsc::Receiver<()>>,
            delivered: Option<mpsc::Sender<()>>,
        }

        impl Read for GatedInput {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if let Some(ready) = self.ready.take() {
                    let _ = ready.recv_timeout(Duration::from_secs(5));
                }
                let n = self.bytes.read(buf)?;
                if self.bytes.position() as usize >= self.bytes.get_ref().len()
                    && let Some(delivered) = self.delivered.take()
                {
                    let _ = delivered.send(());
                }
                Ok(n)
            }
        }

        let root = tempfile::tempdir().unwrap();
        let dir = registry::directory(root.path(), "rust").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        let listener = UnixListener::bind(dir.join("sock")).unwrap();

        let (read_closed_tx, read_closed_rx) = mpsc::channel();
        let (frame_fed_tx, frame_fed_rx) = mpsc::channel();
        let broker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writeln!(
                stream,
                r#"{{"ok":true,"nonce":"test-nonce","client_id":1}}"#
            )
            .unwrap();
            let _init = protocol::read_frame(&mut reader).unwrap();
            stream.shutdown(Shutdown::Read).unwrap();
            read_closed_tx.send(()).unwrap();
            frame_fed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            let _ = protocol::write_frame(
                &mut stream,
                &json!({
                    "jsonrpc": "2.0",
                    "method": protocol::STOPPED,
                    "params": {"reason": "checkout removed"}
                }),
            );
        });

        let mut second_frame = Vec::new();
        protocol::write_frame(
            &mut second_frame,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/hover", "params": {}}),
        )
        .unwrap();
        let entry: registry::Entry = serde_json::from_value(json!({
            "root": root.path(),
            "server": "rust",
            "nonce": "test-nonce",
            "broker_pid": std::process::id(),
            "broker_start_token": "tok",
            "server_pid": null,
            "server_start_token": null,
            "state": "ready",
            "started_at_ms": 0,
            "ready_at_ms": 0,
            "estimate_bytes": 1,
            "settings_hash": "s",
            "request_count": 0,
            "last_request_at_ms": null,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap();
        let input = GatedInput {
            bytes: std::io::Cursor::new(second_frame),
            ready: Some(read_closed_rx),
            delivered: Some(frame_fed_tx),
        };
        let outcome = bridge(
            &entry,
            input,
            Vec::<u8>::new(),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .unwrap();
        broker.join().unwrap();
        assert!(
            matches!(&outcome, Outcome::BrokerClosed(reason) if reason == "stopped: checkout removed"),
            "expected stopped reason from output pump, got {:?}",
            match outcome {
                Outcome::EditorClosed => "EditorClosed".to_owned(),
                Outcome::EditorFailed(e) => format!("EditorFailed({e})"),
                Outcome::BrokerClosed(r) => format!("BrokerClosed({r})"),
                Outcome::Refused(r) => format!("Refused({r})"),
            }
        );
    }

    #[test]
    fn server_selection_requires_one_matching_configuration() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("Cargo.toml"), "").unwrap();
        let config: LspServerConfig = serde_json::from_value(
            json!({"command":["rust-analyzer"],"extensions":["rs"],"root-markers":["Cargo.toml"]}),
        )
        .unwrap();
        let mut servers = BTreeMap::from([("rust".into(), config.clone())]);
        let held = crate::trust::HeldItemRefusal::direct(
            crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "pyright"),
            crate::trust::ItemState::New,
            None,
            None,
        );
        assert_eq!(
            select_server(root.path(), &servers, Some(&held), None).unwrap(),
            "rust"
        );
        servers.insert("another".into(), config);
        assert!(
            select_server(root.path(), &servers, Some(&held), None)
                .unwrap_err()
                .to_string()
                .contains("--server")
        );
        assert_eq!(
            select_server(root.path(), &servers, Some(&held), Some("rust")).unwrap(),
            "rust"
        );
        assert!(select_server(root.path(), &servers, Some(&held), Some("missing")).is_err());
        std::fs::remove_file(root.path().join("Cargo.toml")).unwrap();
        assert!(
            select_server(root.path(), &servers, None, None)
                .unwrap_err()
                .to_string()
                .contains("--server")
        );
        assert!(matches!(
            select_server(root.path(), &servers, Some(&held), None),
            Err(LspErr::Held(refusal)) if refusal == held
        ));
    }

    #[test]
    fn shim_refuses_foreign_files_and_replaces_its_own() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("rimz-lsp-rust");
        std::fs::write(&path, "#!/bin/sh\necho unrelated\n").unwrap();
        assert!(install_shim("rust", root.path()).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "#!/bin/sh\necho unrelated\n"
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(install_shim("rust", root.path()).unwrap(), path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("#!/bin/sh\n"));
        assert!(text.contains("lsp attach --server"));
        assert_eq!(install_shim("rust", root.path()).unwrap(), path);
        assert!(install_shim("../escape", root.path()).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn target_admit_refuses_foreign_pid_ns() {
        let current_ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("foreign-attach");
        std::fs::create_dir_all(&project).unwrap();
        let resolved = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
        let paths =
            crate::disk::paths::StatePaths::for_workspace(resolved.workspace_id.clone()).unwrap();
        let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
        rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
        rec.host_pid_ns = Some(format!("{current_ns}9"));
        crate::workspace::record::write(&paths, &rec).unwrap();

        let target = Target {
            root: project.clone(),
            project: project.clone(),
            server: "rust".into(),
            servers: BTreeMap::new(),
            held_servers: BTreeMap::new(),
            policy: crate::config::LspConfig::default(),
            runtime: crate::RuntimePaths::for_project_root(&project).unwrap(),
        };
        let mut queue = admission::WaitQueue::default();
        let err = target
            .admit(&mut queue)
            .err()
            .expect("foreign PID namespace must refuse lsp attach");
        assert!(
            matches!(&err, LspErr::Protocol(msg) if msg.contains("private PID namespace")),
            "expected private PID namespace refusal, got {err}"
        );
    }

    #[test]
    fn target_admit_refuses_surviving_untrusted_broker() {
        use std::os::unix::net::UnixListener;

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = registry::directory(&root, "rust").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        let listener = UnixListener::bind(dir.join("sock")).unwrap();

        let pid = std::process::id();
        let entry: registry::Entry = serde_json::from_value(json!({
            "root": root,
            "server": "rust",
            "nonce": "surviving-untrusted",
            "broker_pid": pid,
            "broker_start_token": crate::proc::process_start_token(pid).unwrap(),
            "server_pid": null,
            "server_start_token": null,
            "state": "ready",
            "started_at_ms": 0,
            "ready_at_ms": 0,
            "estimate_bytes": 1,
            "settings_hash": "untrusted-project-hash",
            "request_count": 0,
            "last_request_at_ms": null,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap();
        registry::publish(&entry).unwrap();

        let broker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["op"], "retire");
            assert_eq!(req["reason"], "untrusted");
            writeln!(
                stream,
                r#"{{"ok":true,"exiting":false,"nonce":"surviving-untrusted"}}"#
            )
            .unwrap();
        });

        let machine_cfg: LspServerConfig = serde_json::from_value(json!({
            "command": ["stub"],
            "extensions": ["rs"],
            "root-markers": ["Cargo.toml"]
        }))
        .unwrap();
        let refusal = crate::trust::HeldItemRefusal::direct(
            crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
            crate::trust::ItemState::Changed,
            None,
            None,
        );
        let target = Target {
            root: root.clone(),
            project: root.clone(),
            server: "rust".into(),
            servers: BTreeMap::from([("rust".into(), machine_cfg)]),
            held_servers: BTreeMap::from([("rust".into(), refusal.clone())]),
            policy: crate::config::LspConfig::default(),
            runtime: crate::RuntimePaths::for_project_root(&root).unwrap(),
        };
        let mut queue = admission::WaitQueue::default();
        let err = target
            .admit(&mut queue)
            .err()
            .expect("surviving untrusted broker must not be admitted");
        broker.join().unwrap();
        assert!(
            matches!(&err, LspErr::Held(got) if *got == refusal),
            "expected held refusal, got {err}"
        );
    }

    #[test]
    fn bridge_non_exit_write_block_does_not_deadlock_stop_reason() {
        use std::os::unix::net::UnixListener;

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        struct NotifyingInput {
            bytes: std::io::Cursor<Vec<u8>>,
            delivered: Option<mpsc::Sender<()>>,
        }

        impl Read for NotifyingInput {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.bytes.read(buf)?;
                if self.bytes.position() as usize >= self.bytes.get_ref().len()
                    && let Some(delivered) = self.delivered.take()
                {
                    let _ = delivered.send(());
                }
                Ok(n)
            }
        }

        let root = tempfile::tempdir().unwrap();
        let dir = registry::directory(root.path(), "rust").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        let listener = UnixListener::bind(dir.join("sock")).unwrap();

        let (frame_fed_tx, frame_fed_rx) = mpsc::channel();
        let (release_broker_tx, release_broker_rx) = mpsc::channel();
        let broker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writeln!(
                stream,
                r#"{{"ok":true,"nonce":"test-nonce","client_id":1}}"#
            )
            .unwrap();
            let _init = protocol::read_frame(&mut reader).unwrap();
            frame_fed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            let _ = protocol::write_frame(
                &mut stream,
                &json!({
                    "jsonrpc": "2.0",
                    "method": protocol::STOPPED,
                    "params": {"reason": "checkout removed"}
                }),
            );
            let _ = stream.shutdown(Shutdown::Write);
            let _ = release_broker_rx.recv_timeout(Duration::from_secs(5));
        });

        let mut large_frame = Vec::new();
        protocol::write_frame(
            &mut large_frame,
            &json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {"text": "x".repeat(4 * 1024 * 1024)}
            }),
        )
        .unwrap();
        let entry: registry::Entry = serde_json::from_value(json!({
            "root": root.path(),
            "server": "rust",
            "nonce": "test-nonce",
            "broker_pid": std::process::id(),
            "broker_start_token": "tok",
            "server_pid": null,
            "server_start_token": null,
            "state": "ready",
            "started_at_ms": 0,
            "ready_at_ms": 0,
            "estimate_bytes": 1,
            "settings_hash": "s",
            "request_count": 0,
            "last_request_at_ms": null,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap();
        let input = NotifyingInput {
            bytes: std::io::Cursor::new(large_frame),
            delivered: Some(frame_fed_tx),
        };
        let (done_tx, done_rx) = mpsc::channel();
        let bridge_thread = std::thread::spawn(move || {
            let result = bridge(
                &entry,
                input,
                Vec::<u8>::new(),
                &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            );
            let _ = done_tx.send(result);
        });
        let result = done_rx.recv_timeout(Duration::from_secs(2));
        let _ = release_broker_tx.send(());
        broker.join().unwrap();
        let outcome = result
            .expect("bridge must not deadlock when a non-exit write blocks while broker closes")
            .unwrap();
        bridge_thread.join().unwrap();
        assert!(
            matches!(&outcome, Outcome::BrokerClosed(reason) if reason == "stopped: checkout removed"),
            "expected stopped reason from output pump"
        );
    }
}
