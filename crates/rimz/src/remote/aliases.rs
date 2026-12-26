use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::ConfigFileDiagnosis;
use crate::disk::atomic;
use crate::disk::paths::rimz_home;
use crate::ids::MuxName;
use crate::remote::{RemoteTarget, RemoteTargetError};

const REMOTE_FILE: &str = "remote.toml";
const REMOTE_TEMPLATE: &str = include_str!("../config/templates/remote.template.toml");
const ALIAS_NAME_MAX_LEN: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum AliasErr {
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot load {path} — the file has a TOML error")]
    Parse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error("serializing remote aliases: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("writing remote aliases: {0}")]
    Atomic(#[from] atomic::AtomicErr),
    #[error("remote alias `{0}` already exists")]
    DuplicateName(String),
    #[error(
        "remote alias `{name}` is defined more than once in {path}; remove or rename one `[[remote]]` entry in that file"
    )]
    DuplicateInFile { path: PathBuf, name: String },
    #[error("remote alias `{0}` does not exist")]
    NotFound(String),
    #[error(
        "invalid remote alias name `{0}`; use 1..={max} ASCII alphanumeric, `-`, or `_` characters, starting with an alphanumeric or `_`",
        max = ALIAS_NAME_MAX_LEN
    )]
    InvalidName(String),
    #[error(transparent)]
    InvalidTarget(#[from] RemoteTargetError),
}

type Result<T> = std::result::Result<T, AliasErr>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteAlias {
    pub name: String,
    pub target: String,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub reconnect: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub resume: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mux: Option<MuxName>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_forward: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteAliases {
    #[serde(default, rename = "remote")]
    entries: Vec<RemoteAlias>,
}

impl RemoteAliases {
    pub fn load() -> Result<Self> {
        Self::load_from(&Self::config_path())
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::config_path())
    }

    pub fn config_path() -> PathBuf {
        rimz_home().join(REMOTE_FILE)
    }

    pub fn ensure_template() -> Result<bool> {
        let path = Self::config_path();
        Self::ensure_template_at(&path)
    }

    fn ensure_template_at(path: &Path) -> Result<bool> {
        if path.exists() {
            return Ok(false);
        }
        atomic::write_bytes_atomically(path, REMOTE_TEMPLATE.as_bytes())?;
        Ok(true)
    }

    fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let parsed: Self = toml::from_str(&text).map_err(|source| AliasErr::Parse {
                    path: path.to_path_buf(),
                    diagnosis: Box::new(ConfigFileDiagnosis::from_toml_de(path, &text, &source)),
                })?;
                Ok(parsed
                    .validated(|name| AliasErr::DuplicateInFile {
                        path: path.to_path_buf(),
                        name,
                    })?
                    .sorted())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(AliasErr::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        let sorted = self.clone().validated(AliasErr::DuplicateName)?.sorted();
        let text = toml::to_string_pretty(&sorted)?;
        atomic::write_bytes_atomically(path, text.as_bytes())?;
        Ok(())
    }

    pub fn entries(&self) -> &[RemoteAlias] {
        &self.entries
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.iter().any(|entry| entry.name == name)
    }

    pub fn get(&self, name: &str) -> Option<&RemoteAlias> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    pub fn add(&mut self, entry: RemoteAlias) -> Result<()> {
        validate_name(&entry.name)?;
        RemoteTarget::parse(&entry.target)?;
        if self.contains(&entry.name) {
            return Err(AliasErr::DuplicateName(entry.name));
        }
        self.entries.push(entry);
        self.entries.sort_by(sort_key);
        Ok(())
    }

    pub fn update(&mut self, entry: RemoteAlias) -> Result<()> {
        validate_name(&entry.name)?;
        RemoteTarget::parse(&entry.target)?;
        let slot = self
            .entries
            .iter_mut()
            .find(|existing| existing.name == entry.name)
            .ok_or_else(|| AliasErr::NotFound(entry.name.clone()))?;
        *slot = entry;
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Result<RemoteAlias> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.name == name)
            .ok_or_else(|| AliasErr::NotFound(name.to_owned()))?;
        Ok(self.entries.remove(index))
    }

    pub fn rename(&mut self, old: &str, new: String) -> Result<()> {
        validate_name(&new)?;
        if self.contains(&new) {
            return Err(AliasErr::DuplicateName(new));
        }
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.name == old)
            .ok_or_else(|| AliasErr::NotFound(old.to_owned()))?;
        entry.name = new;
        self.entries.sort_by(sort_key);
        Ok(())
    }

    fn sorted(mut self) -> Self {
        self.entries.sort_by(sort_key);
        self
    }

    fn validated(self, duplicate: impl FnOnce(String) -> AliasErr) -> Result<Self> {
        let mut seen = HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            validate_name(&entry.name)?;
            if !seen.insert(entry.name.as_str()) {
                return Err(duplicate(entry.name.clone()));
            }
        }
        Ok(self)
    }
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > ALIAS_NAME_MAX_LEN
        || name.starts_with('-')
        || name
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
    {
        return Err(AliasErr::InvalidName(name.to_owned()));
    }
    Ok(())
}

fn sort_key(a: &RemoteAlias, b: &RemoteAlias) -> std::cmp::Ordering {
    a.name.cmp(&b.name)
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn alias(name: &str, target: &str) -> RemoteAlias {
        RemoteAlias {
            name: name.to_owned(),
            target: target.to_owned(),
            reconnect: true,
            resume: true,
            mux: None,
            auto_forward: true,
        }
    }

    #[test]
    fn template_and_missing_file_contract() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        let list = RemoteAliases::load_from(&path).unwrap();
        assert!(list.entries().is_empty());

        let template_path = dir.path().join("home").join("remote.toml");
        assert!(RemoteAliases::ensure_template_at(&template_path).unwrap());
        assert_eq!(
            std::fs::read_to_string(&template_path).unwrap(),
            REMOTE_TEMPLATE
        );
        std::fs::write(
            &template_path,
            "[[remote]]\nname = \"dev\"\ntarget = \"dev-box:app\"\n",
        )
        .unwrap();
        assert!(!RemoteAliases::ensure_template_at(&template_path).unwrap());
        assert!(
            RemoteAliases::load_from(&template_path)
                .unwrap()
                .contains("dev")
        );

        let list: RemoteAliases = toml::from_str(REMOTE_TEMPLATE).unwrap();
        assert!(list.entries().is_empty());

        let uncommented = REMOTE_TEMPLATE
            .lines()
            .map(|line| line.strip_prefix("## ").unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        let list: RemoteAliases = toml::from_str(&uncommented).unwrap();
        let entry = list.get("prod").unwrap();
        assert_eq!(entry.target, "agent@prod-box:query-engine");
        assert!(entry.reconnect);
        assert!(entry.resume);
        assert_eq!(entry.mux, Some(MuxName::Tmux));
        assert!(!entry.auto_forward);
    }

    #[test]
    fn positive_resume_round_trips_and_old_or_unknown_keys_refuse() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        let base = "[[remote]]\nname = 'dev'\ntarget = 'dev-box:room'\n";
        std::fs::write(&path, format!("{base}resume = false\n")).unwrap();
        let aliases = RemoteAliases::load_from(&path).unwrap();
        aliases.save_to(&path).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("resume = false")
        );
        assert_eq!(
            serde_json::to_value(aliases.get("dev").unwrap()).unwrap()["resume"],
            false
        );
        for key in ["no_resume", "resuem"] {
            std::fs::write(&path, format!("{base}{key} = true\n")).unwrap();
            let error = RemoteAliases::load_from(&path).expect_err("unknown alias key must refuse");
            assert!(
                std::error::Error::source(&error)
                    .unwrap()
                    .to_string()
                    .contains(key)
            );
        }
    }

    #[test]
    fn unknown_top_level_keys_refuse_load() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        for (key, body) in [
            (
                "remotes",
                "[[remotes]]\nname = 'dev'\ntarget = 'dev-box:room'\n",
            ),
            ("default_host", "default_host = 'dev-box'\n"),
        ] {
            std::fs::write(&path, body).unwrap();
            let error =
                RemoteAliases::load_from(&path).expect_err("unknown top-level key must refuse");
            assert!(
                matches!(error, AliasErr::Parse { .. }),
                "expected Parse error for `{key}`, got {error:?}"
            );
            assert!(
                std::error::Error::source(&error)
                    .unwrap()
                    .to_string()
                    .contains(key),
                "diagnosis for `{key}` should name the unknown field"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        }
    }

    #[test]
    fn toml_round_trip_defaults_and_sorting() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        let mut list = RemoteAliases::default();
        list.add(alias("prod", "prod-box:query-engine")).unwrap();
        let mut dev = alias("dev", "dev-box:query-engine");
        dev.reconnect = false;
        dev.auto_forward = false;
        list.add(dev).unwrap();
        list.save_to(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("reconnect = true"), "{text}");
        assert!(!text.contains("resume = true"), "{text}");
        assert!(!text.contains("mux ="), "{text}");
        assert!(text.contains("reconnect = false"), "{text}");
        assert!(text.contains("auto_forward = false"), "{text}");

        let reloaded = RemoteAliases::load_from(&path).unwrap();
        let names: Vec<&str> = reloaded
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["dev", "prod"]);
        assert!(!reloaded.get("dev").unwrap().reconnect);
        assert!(reloaded.get("prod").unwrap().reconnect);

        let parsed: RemoteAliases = toml::from_str(
            r#"
            [[remote]]
            name = "prod"
            target = "prod-box:query-engine"
            "#,
        )
        .unwrap();
        let entry = parsed.get("prod").unwrap();
        assert!(entry.reconnect);
        assert!(entry.resume);
        assert_eq!(entry.mux, None);
        assert!(entry.auto_forward);
    }

    #[test]
    fn mutations_enforce_crud_contract() {
        let mut list = RemoteAliases::default();
        list.add(alias("prod", "prod-box:query-engine")).unwrap();
        let err = list
            .add(alias("prod", "other-box:query-engine"))
            .unwrap_err();
        assert!(matches!(err, AliasErr::DuplicateName(_)));

        list.update(alias("prod", "prod-box:other-engine")).unwrap();
        let entries = list.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].target, "prod-box:other-engine");

        let err = list
            .update(alias("missing", "prod-box:query-engine"))
            .unwrap_err();
        assert!(matches!(err, AliasErr::NotFound(_)));

        let remove = list.remove("missing").unwrap_err();
        assert!(matches!(remove, AliasErr::NotFound(_)));
        let rename = list.rename("missing", "new".to_owned()).unwrap_err();
        assert!(matches!(rename, AliasErr::NotFound(_)));

        list.add(alias("dev", "dev-box:query-engine")).unwrap();
        let err = list.rename("dev", "prod".to_owned()).unwrap_err();
        assert!(matches!(err, AliasErr::DuplicateName(_)));

        let removed = list.remove("dev").unwrap();
        assert_eq!(removed, alias("dev", "dev-box:query-engine"));
        assert!(!list.contains("dev"));
        assert!(list.contains("prod"));
    }

    #[test]
    fn validation_rejects_invalid_names_and_targets() {
        let mut list = RemoteAliases::default();
        let long = "a".repeat(ALIAS_NAME_MAX_LEN + 1);
        for name in [
            "",
            "host:path",
            "has space",
            "has\ttab",
            "has\nnewline",
            "--print",
            long.as_str(),
        ] {
            assert!(
                matches!(
                    list.add(alias(name, "prod-box:query-engine")).unwrap_err(),
                    AliasErr::InvalidName(_)
                ),
                "`{name}` must be rejected",
            );
        }
        list.add(alias("prod", "prod-box:query-engine")).unwrap();
        assert!(matches!(
            list.rename("prod", "host:path".to_owned()).unwrap_err(),
            AliasErr::InvalidName(_)
        ));

        assert!(matches!(
            RemoteAliases::default()
                .add(alias("prod", "prod-box"))
                .unwrap_err(),
            AliasErr::InvalidTarget(_)
        ));
        assert!(matches!(
            list.update(alias("prod", "prod-box")).unwrap_err(),
            AliasErr::InvalidTarget(_)
        ));

        let dir = tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        std::fs::write(
            &path,
            r#"
            [[remote]]
            name = "bad\tname"
            target = "prod-box:query-engine"
            "#,
        )
        .unwrap();

        let err = RemoteAliases::load_from(&path).unwrap_err();

        assert!(matches!(err, AliasErr::InvalidName(_)));
    }

    #[test]
    fn duplicate_names_refuse_load_and_save() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("remote.toml");
        std::fs::write(
            &path,
            concat!(
                "[[remote]]\nname = \"dev\"\ntarget = \"first-box:app\"\n",
                "[[remote]]\nname = \"dev\"\ntarget = \"second-box:app\"\n",
            ),
        )
        .unwrap();
        let err = RemoteAliases::load_from(&path).expect_err("duplicate names must refuse load");
        assert!(
            matches!(
                err,
                AliasErr::DuplicateInFile {
                    path: ref err_path,
                    ref name,
                } if err_path == &path && name == "dev"
            ),
            "expected DuplicateInFile for dev at {}, got {err:?}",
            path.display()
        );
        let message = err.to_string();
        assert!(
            message.contains("`dev`")
                && message.contains("defined more than once")
                && message.contains(&path.display().to_string())
                && message.contains("remove or rename"),
            "load duplicate error should name alias, file, and fix: {message}"
        );

        let save_path = dir.path().join("saved.toml");
        let dup = RemoteAliases {
            entries: vec![
                alias("dev", "first-box:app"),
                alias("dev", "second-box:app"),
            ],
        };
        let err = dup
            .save_to(&save_path)
            .expect_err("duplicate names must refuse save");
        assert!(
            matches!(err, AliasErr::DuplicateName(ref name) if name == "dev"),
            "expected DuplicateName(\"dev\"), got {err:?}"
        );
        assert!(
            err.to_string().contains("already exists"),
            "save duplicate error: {err}"
        );
        assert!(!save_path.exists());
    }
}
