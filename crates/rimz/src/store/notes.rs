use std::{
    fs, io,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic;

#[derive(Debug, Deserialize)]
pub(crate) struct Manifest {
    pub created_at: Timestamp,
    pub checkout: PathBuf,
    pub team: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct Worktree {
    pub name: String,
    pub branch: String,
    pub base_branch: Option<String>,
    pub from_pr: Option<u64>,
    pub repo_root: PathBuf,
}

#[derive(Serialize)]
struct WrittenManifest<'a> {
    version: u32,
    created_at: Timestamp,
    checkout: &'a Path,
    kind: &'static str,
    team: &'a str,
    #[serde(flatten)]
    worktree: Option<&'a Worktree>,
}

#[derive(Deserialize)]
struct TeamOnly {
    team: String,
}

#[derive(Debug, Default)]
pub(crate) struct RunFolders {
    pub runs: Vec<PathBuf>,
    pub dates: Vec<PathBuf>,
}

impl Manifest {
    pub(crate) fn read(run: &Path) -> io::Result<Self> {
        read_manifest(run, true)
    }
}

pub(crate) fn read_team(run: &Path) -> io::Result<String> {
    read_manifest::<TeamOnly>(run, false).map(|manifest| manifest.team)
}

fn read_manifest<T: serde::de::DeserializeOwned>(
    run: &Path,
    require_version: bool,
) -> io::Result<T> {
    let bytes = fs::read(run.join("run.json"))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let fields = value.as_object().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "notes manifest must be an object",
        )
    })?;
    match fields.get("version") {
        Some(version) if matches!(version.as_u64(), Some(1 | 2)) => {}
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown notes manifest version",
            ));
        }
        None if require_version => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing notes manifest version",
            ));
        }
        None => {}
    }
    let is_team = match fields.get("kind") {
        Some(kind) => kind == "team",
        None => fields.get("version").is_none_or(|version| version == 1),
    };
    if !is_team {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown notes manifest kind",
        ));
    }
    serde_json::from_value(value).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(crate) fn allocate(
    paths: &crate::StatePaths,
    team: &str,
    worktree: Option<&Worktree>,
    checkout: &Path,
    created_at: Timestamp,
) -> io::Result<PathBuf> {
    let mut manifest = serde_json::to_vec_pretty(&WrittenManifest {
        version: 2,
        created_at,
        checkout,
        kind: "team",
        team,
        worktree,
    })
    .map_err(|error| io::Error::other(atomic::AtomicErr::Json(error)))?;
    manifest.push(b'\n');
    let lane = run_component(&checkout.file_name().unwrap_or_default().to_string_lossy());
    let date = PathBuf::from(created_at.strftime("%Y%m%d").to_string());
    let base = format!(
        "{}-{}-{lane}",
        created_at.strftime("%H%M%SZ"),
        run_component(team)
    );
    let (relative, run) = claim_run(paths, &date, &base, |run| fs::create_dir(run))?;
    let write = atomic::write_bytes_atomically(&run.join("run.json"), &manifest)
        .and_then(|()| atomic::sync_dir(&paths.team_notes_dir.join(&date)));
    if let Err(error) = write {
        let _ = fs::remove_dir_all(&run);
        return Err(io::Error::other(error));
    }
    Ok(relative)
}

pub(crate) fn migrate_legacy(paths: &crate::StatePaths, run: &Path) -> io::Result<Option<PathBuf>> {
    let Some((stamp, rest)) = run
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split_once('-'))
        .filter(|(_, rest)| !rest.is_empty())
    else {
        return Ok(None);
    };
    let Ok(created_at) = jiff::civil::DateTime::strptime("%Y%m%dT%H%M%SZ", stamp) else {
        return Ok(None);
    };
    let date = PathBuf::from(created_at.strftime("%Y%m%d").to_string());
    let base = format!("{}-{rest}", created_at.strftime("%H%M%SZ"));
    atomic::sync_tree(run).map_err(io::Error::other)?;
    let (_, moved) = claim_run(paths, &date, &base, |destination| {
        publish_legacy_run(run, destination)
    })?;
    atomic::sync_dir(&paths.team_notes_dir).map_err(io::Error::other)?;
    Ok(Some(moved))
}

fn publish_legacy_run(run: &Path, destination: &Path) -> io::Result<()> {
    atomic::publish_staged_no_replace(run, destination).map_err(|error| match error {
        atomic::AtomicErr::Exists { .. } => io::Error::from(io::ErrorKind::AlreadyExists),
        atomic::AtomicErr::Io { path, source } => {
            io::Error::new(source.kind(), atomic::AtomicErr::Io { path, source })
        }
        error => io::Error::other(error),
    })
}

fn claim_run(
    paths: &crate::StatePaths,
    date: &Path,
    base: &str,
    mut claim: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<(PathBuf, PathBuf)> {
    let date_dir = paths.team_notes_dir.join(date);
    let create_date_dir =
        || atomic::create_dir_all_mode(&date_dir, 0o700).map_err(io::Error::other);
    create_date_dir()?;
    let mut suffix = 1;
    let mut recreated_date = false;
    loop {
        let relative = date.join(if suffix == 1 {
            base.to_owned()
        } else {
            format!("{base}-{suffix}")
        });
        let run = paths.team_notes_dir.join(&relative);
        match claim(&run) {
            Ok(()) => return Ok((relative, run)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => suffix += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !recreated_date => {
                create_date_dir()?;
                recreated_date = true;
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn is_date_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.len() == 8 && jiff::civil::Date::strptime("%Y%m%d", name).is_ok())
}

pub(crate) fn enumerate(root: &Path) -> io::Result<RunFolders> {
    let mut folders = RunFolders::default();
    for path in directories(root)? {
        if is_date_dir(&path) {
            folders.runs.extend(directories(&path)?);
            folders.dates.push(path);
        } else {
            folders.runs.push(path);
        }
    }
    folders.runs.sort();
    Ok(folders)
}

fn directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if !metadata.is_dir() => return Ok(Vec::new()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    read_subdirectories(root)
}

fn read_subdirectories(root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut directories = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => directories.push(entry.path()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    directories.sort();
    Ok(directories)
}

fn run_component(value: &str) -> String {
    let value: String = value
        .chars()
        .take(80)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let value = value.trim_matches('-');
    if value.is_empty() {
        "run".to_owned()
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests;
