use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use rusqlite::{Connection, OpenFlags, backup::Backup};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::builder::RawEvent;
use super::isolation::{create_dir_0700, write_file_with_mode};
use super::recipe::{PathRoot, SnapshotFileKind, SnapshotSpec};

pub(crate) const RECORDER_SUBCOMMAND: &str = "__capture-record";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct RecorderConfig {
    pub(crate) raw_dir: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) provider_home: PathBuf,
    pub(crate) workspace: PathBuf,
    pub(crate) rimz_bin: PathBuf,
    pub(crate) forward_to_rimz: bool,
    pub(crate) snapshot_files: Vec<SnapshotSpec>,
    pub(crate) transcript_globs: Vec<String>,
}

impl RecorderConfig {
    pub(crate) fn root_path(&self, root: PathRoot) -> &Path {
        match root {
            PathRoot::ProviderHome => &self.provider_home,
            PathRoot::Home => &self.home,
            PathRoot::Workspace => &self.workspace,
        }
    }
}

pub(crate) fn path_root_tag(root: PathRoot) -> &'static str {
    match root {
        PathRoot::ProviderHome => "provider_home",
        PathRoot::Home => "home",
        PathRoot::Workspace => "workspace",
    }
}

pub(crate) fn install_recorder_shim(
    shim_dir: &Path,
    shim_name: &str,
    config: &RecorderConfig,
) -> Result<(PathBuf, PathBuf)> {
    create_dir_0700(&config.raw_dir)?;
    fs::create_dir_all(shim_dir)?;

    let config_path = config.raw_dir.join("recorder.json");
    fs::write(&config_path, serde_json::to_string_pretty(config)?)
        .with_context(|| format!("writing recorder config `{}`", config_path.display()))?;

    let xtask_exe = std::env::current_exe().context("resolving current xtask executable")?;
    let exe_str = xtask_exe.to_string_lossy().into_owned();
    let cfg_str = config_path.to_string_lossy().into_owned();
    let exe_quoted = shlex::try_quote(&exe_str)
        .map_err(|err| anyhow::anyhow!("quoting xtask exe path: {err}"))?;
    let cfg_quoted = shlex::try_quote(&cfg_str)
        .map_err(|err| anyhow::anyhow!("quoting recorder config path: {err}"))?;

    let shim_path = shim_dir.join(shim_name);
    let script = format!(
        "#!/bin/sh\nexec {exe_quoted} {RECORDER_SUBCOMMAND} --config {cfg_quoted} -- \"$@\"\n"
    );
    write_file_with_mode(&shim_path, script.as_bytes(), 0o700)
        .with_context(|| format!("writing recorder shim `{}`", shim_path.display()))?;

    Ok((shim_path, config_path))
}

pub(crate) fn run_recorder_mode(args: &[String]) -> Result<bool> {
    if args.first().map(String::as_str) != Some(RECORDER_SUBCOMMAND) {
        return Ok(false);
    }
    let mut config_path: Option<PathBuf> = None;
    let mut forwarded: Vec<String> = Vec::new();
    let mut idx = 1;
    while idx < args.len() {
        match args[idx].as_str() {
            "--config" => {
                idx += 1;
                let value = args
                    .get(idx)
                    .ok_or_else(|| anyhow::anyhow!("--config requires a path"))?;
                config_path = Some(PathBuf::from(value));
                idx += 1;
            }
            "--" => {
                forwarded.extend(args[idx + 1..].iter().cloned());
                break;
            }
            other => bail!("unexpected recorder argument `{other}`"),
        }
    }
    let config_path = config_path.ok_or_else(|| anyhow::anyhow!("missing --config"))?;
    let raw_cfg = fs::read_to_string(&config_path)
        .with_context(|| format!("reading recorder config `{}`", config_path.display()))?;
    let config: RecorderConfig = serde_json::from_str(&raw_cfg)?;

    if should_skip_mcp_invocation(&forwarded) {
        return Ok(true);
    }

    let mut stdin_bytes = Vec::new();
    std::io::stdin().read_to_end(&mut stdin_bytes)?;

    let payload: Value = if stdin_bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&stdin_bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&stdin_bytes).into_owned()))
    };
    let (channel, event) = classify_invocation(&forwarded, &payload);

    record_event(&config, &channel, event, payload)?;

    if config.forward_to_rimz {
        let mut child = Command::new(&config.rimz_bin)
            .args(&forwarded)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                format!(
                    "forwarding hook to `{}` {:?}",
                    config.rimz_bin.display(),
                    forwarded
                )
            })?;
        if let Some(mut child_stdin) = child.stdin.take() {
            let _ = child_stdin.write_all(&stdin_bytes);
        }
        let output = child.wait_with_output()?;
        if !output.stdout.is_empty() {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&output.stdout)?;
            stdout.flush()?;
        }
        if !output.stderr.is_empty() {
            let mut stderr = std::io::stderr().lock();
            stderr.write_all(&output.stderr)?;
            stderr.flush()?;
        }
        if let Some(code) = output.status.code()
            && code != 0
        {
            std::process::exit(code);
        }
    }

    Ok(true)
}

pub(crate) fn record_manual_snapshot(
    config: &RecorderConfig,
    label: &str,
    extra_sqlite: Option<(PathRoot, &str, &Path)>,
) -> Result<u64> {
    let lock_file = open_lock(&config.raw_dir)?;
    lock_file.lock()?;

    let seq = next_seq(&config.raw_dir)?;
    let ts_ms = Timestamp::now().as_millisecond();
    let transcript_lines = collect_transcript_lines(config);
    let (snapshots_saved, mut sqlite_snapshots) = snapshot_watched_files(config, seq, true)?;

    if let Some((root, rel_path, source_db)) = extra_sqlite {
        let tag = path_root_tag(root);
        let rel_dest = format!("snapshots/seq-{seq:04}/{tag}/{rel_path}");
        let dest = config.raw_dir.join(&rel_dest);
        backup_sqlite_file(source_db, &dest)?;
        sqlite_snapshots.insert(format!("{tag}:{rel_path}"), rel_dest);
    }

    let event = RawEvent {
        seq,
        ts_ms,
        channel: "snapshot".to_owned(),
        event: Some(label.to_owned()),
        payload: json!({ "label": label }),
        transcript_lines,
        snapshots_saved,
        sqlite_snapshots,
    };
    append_event(&config.raw_dir, &event)?;
    Ok(seq)
}

pub(crate) fn current_seq(raw_dir: &Path) -> u64 {
    if !raw_dir.is_dir() {
        return 0;
    }
    let Ok(lock_file) = open_lock(raw_dir) else {
        return 0;
    };
    if lock_file.lock().is_err() {
        return 0;
    }
    fs::read_to_string(raw_dir.join(".seq"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn record_event(
    config: &RecorderConfig,
    channel: &str,
    event_name: Option<String>,
    payload: Value,
) -> Result<u64> {
    let lock_file = open_lock(&config.raw_dir)?;
    lock_file.lock()?;

    let seq = next_seq(&config.raw_dir)?;
    let ts_ms = Timestamp::now().as_millisecond();
    let transcript_lines = collect_transcript_lines(config);
    let (snapshots_saved, sqlite_snapshots) = snapshot_watched_files(config, seq, false)?;

    let event = RawEvent {
        seq,
        ts_ms,
        channel: channel.to_owned(),
        event: event_name,
        payload,
        transcript_lines,
        snapshots_saved,
        sqlite_snapshots,
    };
    append_event(&config.raw_dir, &event)?;
    Ok(seq)
}

fn open_lock(raw_dir: &Path) -> Result<File> {
    fs::create_dir_all(raw_dir)?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(raw_dir.join(".lock"))
        .context("opening recorder lock file")
}

fn next_seq(raw_dir: &Path) -> Result<u64> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq_path = raw_dir.join(".seq");
    let current = fs::read_to_string(&seq_path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let next = current + 1;
    let nonce = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = raw_dir.join(format!(".seq.tmp.{}.{nonce}", std::process::id()));
    fs::write(&tmp_path, format!("{next}\n"))?;
    fs::rename(&tmp_path, &seq_path)?;
    Ok(next)
}

fn append_event(raw_dir: &Path, event: &RawEvent) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(raw_dir.join("events.jsonl"))?;
    let line = serde_json::to_string(event)?;
    writeln!(file, "{line}")?;
    file.flush()?;
    Ok(())
}

fn classify_invocation(argv: &[String], payload: &Value) -> (String, Option<String>) {
    let mut non_flag: Vec<&str> = Vec::new();
    let mut explicit_event: Option<String> = None;
    let mut source: Option<String> = None;
    let mut idx = 0;
    while idx < argv.len() {
        let arg = argv[idx].as_str();
        if let Some(val) = arg.strip_prefix("--event=") {
            explicit_event = Some(val.to_owned());
            idx += 1;
        } else if arg == "--event" {
            if let Some(val) = argv.get(idx + 1) {
                explicit_event = Some(val.clone());
            }
            idx += 2;
        } else if let Some(val) = arg.strip_prefix("--source=") {
            source = Some(val.to_owned());
            idx += 1;
        } else if matches!(arg, "--source" | "--agent" | "--provider") {
            if let Some(val) = argv.get(idx + 1) {
                source = Some(val.clone());
            }
            idx += 2;
        } else if arg.starts_with("--") {
            idx += 1;
        } else {
            non_flag.push(arg);
            idx += 1;
        }
    }

    let payload_event = payload
        .get("hook_event_name")
        .or_else(|| payload.get("hookEventName"))
        .or_else(|| payload.get("event"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let normalize = |raw: Option<String>| -> Option<String> {
        let name = raw?;
        if source.as_deref() == Some("grok") {
            Some(canonical_grok_event(&name))
        } else {
            Some(name)
        }
    };

    match non_flag.first().copied() {
        Some("statusline") => ("statusline".to_owned(), None),
        Some("mod") | Some("mod-report") | Some("mod_report") => ("mod".to_owned(), None),
        Some("hook") | Some("hooks") => {
            let positional_ev = non_flag
                .get(2)
                .copied()
                .filter(|s| !matches!(*s, "feed" | "install" | "uninstall"))
                .map(str::to_owned);
            let ev = explicit_event.or(payload_event).or(positional_ev);
            if ev.as_deref() == Some("statusline") {
                ("statusline".to_owned(), None)
            } else {
                ("hook".to_owned(), normalize(ev))
            }
        }
        Some(other) => (
            "hook".to_owned(),
            normalize(
                explicit_event
                    .or(payload_event)
                    .or_else(|| Some(other.to_owned())),
            ),
        ),
        None => (
            "hook".to_owned(),
            normalize(explicit_event.or(payload_event)),
        ),
    }
}

fn canonical_grok_event(raw: &str) -> String {
    let key: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match key.as_str() {
        "sessionstart" => "SessionStart".to_owned(),
        "userpromptsubmit" => "UserPromptSubmit".to_owned(),
        "pretooluse" => "PreToolUse".to_owned(),
        "posttooluse" => "PostToolUse".to_owned(),
        "posttoolusefailure" => "PostToolUseFailure".to_owned(),
        "permissiondenied" => "PermissionDenied".to_owned(),
        "notification" => "Notification".to_owned(),
        "stop" => "Stop".to_owned(),
        "stopfailure" => "StopFailure".to_owned(),
        "stopcancelled" => "StopCancelled".to_owned(),
        "subagentstart" => "SubagentStart".to_owned(),
        "subagentstop" | "subagentend" => "SubagentStop".to_owned(),
        "precompact" => "PreCompact".to_owned(),
        "postcompact" => "PostCompact".to_owned(),
        "sessionend" => "SessionEnd".to_owned(),
        _ => raw.trim().to_owned(),
    }
}

fn collect_transcript_lines(config: &RecorderConfig) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for pattern in &config.transcript_globs {
        let full = config.provider_home.join(pattern);
        let Ok(paths) = glob::glob(&full.to_string_lossy()) else {
            continue;
        };
        for entry in paths.flatten() {
            if !entry.is_file() {
                continue;
            }
            let Ok(rel) = entry.strip_prefix(&config.provider_home) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if let Ok(n) = count_jsonl_lines(&entry) {
                counts.insert(rel_str, n);
            }
        }
    }
    counts
}

pub(crate) fn read_jsonl_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading `{}`", path.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if name.ends_with(".zst") || name.ends_with(".zstd") {
        Ok(decode_zstd_frames(&bytes))
    } else {
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn decode_zstd_frames(mut cursor: &[u8]) -> String {
    let mut decoder = ruzstd::decoding::FrameDecoder::new();
    let mut out = Vec::new();
    while !cursor.is_empty() {
        match decoder.reset(&mut cursor) {
            Ok(()) => {}
            Err(ruzstd::decoding::errors::FrameDecoderError::ReadFrameHeaderError(
                ruzstd::decoding::errors::ReadFrameHeaderError::SkipFrame { length, .. },
            )) => {
                let skip = usize::try_from(length).unwrap_or(usize::MAX);
                if cursor.len() < skip {
                    break;
                }
                cursor = &cursor[skip..];
                continue;
            }
            Err(_) => break,
        }
        let mut frame_buf = Vec::new();
        let mut ok = true;
        while !decoder.is_finished() {
            if decoder
                .decode_blocks(
                    &mut cursor,
                    ruzstd::decoding::BlockDecodingStrategy::UptoBytes(1024 * 1024),
                )
                .is_err()
                || decoder.collect_to_writer(&mut frame_buf).is_err()
            {
                ok = false;
                break;
            }
        }
        while ok && decoder.can_collect() > 0 {
            if decoder.collect_to_writer(&mut frame_buf).is_err() {
                ok = false;
                break;
            }
        }
        if !ok {
            break;
        }
        if let Some(expected) = decoder.get_checksum_from_data()
            && decoder.get_calculated_checksum() != Some(expected)
        {
            break;
        }
        out.extend_from_slice(&frame_buf);
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn count_jsonl_lines(path: &Path) -> Result<usize> {
    let text = read_jsonl_text(path)?;
    Ok(text.lines().filter(|line| !line.trim().is_empty()).count())
}

fn snapshot_watched_files(
    config: &RecorderConfig,
    seq: u64,
    force_all: bool,
) -> Result<(Vec<String>, BTreeMap<String, String>)> {
    let hashes_path = config.raw_dir.join(".hashes.json");
    let mut hashes: BTreeMap<String, String> = fs::read_to_string(&hashes_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    let mut saved = Vec::new();
    let mut sqlite_snaps = BTreeMap::new();

    for spec in &config.snapshot_files {
        let root_dir = config.root_path(spec.root);
        let tag = path_root_tag(spec.root);
        let full = root_dir.join(&spec.glob);
        let Ok(paths) = glob::glob(&full.to_string_lossy()) else {
            continue;
        };
        for entry in paths.flatten() {
            if !entry.is_file() {
                continue;
            }
            let Ok(rel) = entry.strip_prefix(root_dir) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let key = format!("{tag}:{rel_str}");
            let rel_dest = format!("snapshots/seq-{seq:04}/{tag}/{rel_str}");
            let dest = config.raw_dir.join(&rel_dest);

            match spec.kind {
                SnapshotFileKind::Sqlite => {
                    if backup_sqlite_file(&entry, &dest).is_ok() {
                        let digest = sha256_bytes(&fs::read(&dest).unwrap_or_default());
                        if !force_all && hashes.get(&key) == Some(&digest) {
                            let _ = fs::remove_file(&dest);
                        } else {
                            hashes.insert(key.clone(), digest);
                            sqlite_snaps.insert(key, rel_dest);
                        }
                    }
                }
                SnapshotFileKind::File => {
                    let Ok(bytes) = fs::read(&entry) else {
                        continue;
                    };
                    let digest = sha256_bytes(&bytes);
                    if !force_all && hashes.get(&key) == Some(&digest) {
                        continue;
                    }
                    if let Some(parent) = dest.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    fs::write(&dest, &bytes)?;
                    hashes.insert(key, digest);
                    saved.push(rel_dest);
                }
            }
        }
    }

    fs::write(&hashes_path, serde_json::to_string(&hashes)?)?;
    Ok((saved, sqlite_snaps))
}

pub(crate) fn backup_sqlite_file(src_path: &Path, dst_path: &Path) -> Result<()> {
    if let Some(parent) = dst_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let src = Connection::open_with_flags(
        src_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening sqlite `{}` for backup", src_path.display()))?;
    let mut dst = Connection::open(dst_path)
        .with_context(|| format!("creating sqlite backup `{}`", dst_path.display()))?;
    let backup = Backup::new(&src, &mut dst)?;
    backup.run_to_completion(128, Duration::from_millis(10), None)?;
    Ok(())
}

fn should_skip_mcp_invocation(forwarded: &[String]) -> bool {
    forwarded.first().map(String::as_str) == Some("mcp")
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x28, 0xB5, 0x2F, 0xFD, 0x20, payload.len() as u8];
        let block_hdr = ((payload.len() as u32) << 3) | 1;
        frame.extend_from_slice(&block_hdr.to_le_bytes()[..3]);
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn read_jsonl_text_decodes_concatenated_zstd_frames_and_tolerates_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.v4.jsonl.zstd");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&raw_zstd_frame(b"{\"seq\":1,\"type\":\"header\"}\n"));
        bytes.extend_from_slice(&raw_zstd_frame(b"{\"seq\":2,\"type\":\"turn/end\"}\n"));
        bytes.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, 0x20, 0x20, 0x01]);
        fs::write(&path, &bytes).unwrap();

        let decoded = read_jsonl_text(&path).unwrap();
        let lines: Vec<&str> = decoded.lines().collect();
        assert_eq!(
            lines,
            vec![
                "{\"seq\":1,\"type\":\"header\"}",
                "{\"seq\":2,\"type\":\"turn/end\"}",
            ]
        );
    }

    #[test]
    fn mcp_invocations_bypass_recording_even_when_forwarding() {
        assert!(should_skip_mcp_invocation(&[
            "mcp".to_owned(),
            "serve".to_owned(),
            "--launch-env".to_owned(),
        ]));
        assert!(!should_skip_mcp_invocation(&[
            "hooks".to_owned(),
            "feed".to_owned(),
            "--source".to_owned(),
            "antigravity".to_owned(),
        ]));
    }

    #[test]
    fn current_seq_under_concurrent_next_seq_never_reads_zero_or_regresses() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let raw_dir = dir.path().to_path_buf();
        {
            let lock = open_lock(&raw_dir).unwrap();
            lock.lock().unwrap();
            assert_eq!(next_seq(&raw_dir).unwrap(), 1);
        }

        let start_barrier = Arc::new(Barrier::new(2));
        let stop = Arc::new(AtomicBool::new(false));
        let writer_done = Arc::new(AtomicBool::new(false));
        let concurrent_reads = Arc::new(AtomicUsize::new(0));

        let reader_barrier = Arc::clone(&start_barrier);
        let reader_stop = Arc::clone(&stop);
        let reader_writer_done = Arc::clone(&writer_done);
        let reader_concurrent = Arc::clone(&concurrent_reads);
        let reader_dir = raw_dir.clone();
        let reader = std::thread::spawn(move || {
            let mut last = 1u64;
            let mut total_reads = 0usize;
            reader_barrier.wait();
            while !reader_stop.load(Ordering::Acquire) {
                let observed = current_seq(&reader_dir);
                assert!(
                    observed >= last,
                    "current_seq regressed or saw truncated file: last={last}, observed={observed}"
                );
                last = observed;
                total_reads += 1;
                if !reader_writer_done.load(Ordering::Acquire) {
                    reader_concurrent.fetch_add(1, Ordering::AcqRel);
                }
            }
            total_reads
        });

        start_barrier.wait();
        for expected in 2..=300u64 {
            let lock = open_lock(&raw_dir).unwrap();
            lock.lock().unwrap();
            let actual = next_seq(&raw_dir).unwrap();
            assert_eq!(actual, expected);
            drop(lock);
            if expected == 150 {
                let wait_until = std::time::Instant::now() + Duration::from_secs(2);
                while concurrent_reads.load(Ordering::Acquire) == 0
                    && std::time::Instant::now() < wait_until
                {
                    std::thread::yield_now();
                }
            }
        }
        writer_done.store(true, Ordering::Release);
        stop.store(true, Ordering::Release);
        let total_reads = reader.join().unwrap();
        assert!(total_reads > 0, "reader must perform at least one read");
        assert!(
            concurrent_reads.load(Ordering::Acquire) > 0,
            "reader must observe concurrent reads while writer updates .seq"
        );
        assert_eq!(current_seq(&raw_dir), 300);
    }

    #[test]
    fn classify_invocation_maps_grok_and_statusline_events() {
        let argv = vec![
            "hooks".to_owned(),
            "feed".to_owned(),
            "--source".to_owned(),
            "grok".to_owned(),
        ];
        assert_eq!(
            classify_invocation(&argv, &json!({"hookEventName": "stop_cancelled"})),
            ("hook".to_owned(), Some("StopCancelled".to_owned()))
        );
        let status_argv = vec![
            "statusline".to_owned(),
            "--source".to_owned(),
            "claude".to_owned(),
        ];
        assert_eq!(
            classify_invocation(&status_argv, &json!({"state": "working"})),
            ("statusline".to_owned(), None)
        );
    }
}
