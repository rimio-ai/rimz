use super::{memory, registry};
use crate::lsp::Result;
use crate::lsp::admission::{self, Headroom};
use registry::StopReason;

pub(super) fn check(policy: &crate::config::LspConfig) -> Result<()> {
    if Headroom::read(policy)?.fits(0) || !crate::lsp::installed::may_stop() {
        return Ok(());
    }
    let Some(_lock) = crate::disk::lock::WorkspaceLock::try_acquire(
        &crate::disk::paths::lsp_runtime_dir().join("admission.lock"),
    )?
    else {
        return Ok(());
    };
    let mut entries = registry::read_entries()?;
    entries.retain(|entry| entry.state.is_running() && entry.broker_is_alive());
    registry::kill_order(&mut entries);
    for mut entry in entries {
        let before = Headroom::read(policy)?;
        if before.fits(0) {
            break;
        }
        let reading = memory::for_entry(&entry);
        entry.peak_rss_kb = entry.peak_rss_kb.max(reading.peak_kb);
        if !crate::lsp::installed::may_stop() {
            return Ok(());
        }
        if admission::stop_victim(&entry, StopReason::MemoryPressure, true)? {
            crate::lsp::record_event(
                &entry.root,
                &entry.server,
                "killed",
                admission::relief_details(
                    StopReason::MemoryPressure,
                    entry.peak_rss_kb,
                    reading.rss_kb,
                    before,
                    memory::sample()?,
                    crate::proc::memory::pressure(),
                ),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headroom(available_bytes: u64, swap_free_bytes: u64, reserve_bytes: u64) -> Headroom {
        Headroom {
            available_bytes,
            swap_free_bytes,
            reserve_bytes,
        }
    }

    #[test]
    fn trigger_counts_swap_toward_the_floor() {
        assert!(headroom(150, 0, 100).fits(0));
        assert!(headroom(100, 0, 100).fits(0));
        assert!(!headroom(99, 0, 100).fits(0));
        assert!(
            headroom(40, 60, 100).fits(0),
            "RAM short, RAM + swap enough"
        );
        assert!(!headroom(40, 59, 100).fits(0));
        assert!(headroom(u64::MAX, 1, u64::MAX).fits(0));
    }

    #[test]
    fn check_records_killed_event_only_when_stop_victim_succeeds() {
        use std::collections::BTreeMap;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::net::UnixListener;
        use std::time::{Duration, Instant};

        let sandbox = tempfile::tempdir().unwrap();
        let bin_dir = sandbox.path().join("bin");
        let home = sandbox.path().join("home");
        let runtime = sandbox.path().join("runtime");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), bin_dir.join("rimz")).unwrap();

        let mut env = BTreeMap::new();
        env.insert("HOME".into(), home.display().to_string());
        env.insert("RIMZ_HOME".into(), home.join(".rimz").display().to_string());
        env.insert("XDG_RUNTIME_DIR".into(), runtime.display().to_string());
        let path = match std::env::var("PATH") {
            Ok(existing) if !existing.is_empty() => format!("{}:{existing}", bin_dir.display()),
            _ => bin_dir.display().to_string(),
        };
        env.insert("PATH".into(), path);

        crate::utils::env::with_frame(env, sandbox.path().to_path_buf(), || {
            assert!(
                crate::lsp::installed::may_stop(),
                "test binary symlinked as rimz must satisfy may_stop()"
            );

            let policy = crate::config::LspConfig {
                reserve_percent: 100,
                reserve_min: "1000000000GB".into(),
                ..Default::default()
            };
            let pid = std::process::id();
            let token = crate::proc::process_start_token(pid).unwrap();
            let log_path = crate::disk::paths::rimz_home().join("logs/lsp.log.jsonl");

            for (label, reply_ok, expected_killed) in
                [("refused", false, 0usize), ("stopped", true, 1)]
            {
                let temp = tempfile::tempdir().unwrap();
                let root = temp.path().canonicalize().unwrap();
                let dir = registry::directory(&root, "rust").unwrap();
                std::fs::create_dir_all(&dir).unwrap();
                let listener = UnixListener::bind(dir.join("sock")).unwrap();
                listener.set_nonblocking(true).unwrap();

                let entry: registry::Entry = serde_json::from_value(serde_json::json!({
                    "root": root,
                    "server": "rust",
                    "nonce": label,
                    "broker_pid": pid,
                    "broker_start_token": token,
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
                registry::publish(&entry).unwrap();

                let nonce = label.to_owned();
                let broker = std::thread::spawn(move || {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(
                                    Instant::now() < deadline,
                                    "{nonce}: timed out waiting for watchdog stop request"
                                );
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(err) => panic!("accept failed: {err}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let mut reply =
                        serde_json::to_vec(&serde_json::json!({"ok": reply_ok, "nonce": nonce}))
                            .unwrap();
                    reply.push(b'\n');
                    stream.write_all(&reply).unwrap();
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                    let mut eof = [0u8; 1];
                    let _ = reader.read(&mut eof);
                    line
                });

                check(&policy).unwrap();
                let received = broker.join().unwrap();
                std::fs::remove_dir_all(&dir).unwrap();

                let log_contents = std::fs::read_to_string(&log_path).unwrap_or_default();
                let killed_count = log_contents
                    .lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .filter(|record| {
                        record["event"] == "killed"
                            && record["root"] == serde_json::json!(root)
                            && record["server"] == "rust"
                    })
                    .count();
                assert_eq!(
                    killed_count, expected_killed,
                    "{label}: expected {expected_killed} killed events, got {killed_count} (received={received:?}, log={log_contents:?})"
                );
            }
        });
    }
}
