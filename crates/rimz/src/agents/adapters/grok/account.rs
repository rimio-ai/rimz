use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::agents::account::{AccountProbe, AccountProbeError, file_mtime_ms};
use crate::agents::{AccountUsageIdentity, AgentAccount, ProviderAccountScope};

const CURSOR_SESSION_RECORD: &str = "cursor::session";
const ACCOUNT_KEY_DOMAIN: &[u8] = b"rimz/grok-account-key/v1";
const INPUTS_STAMP_DOMAIN: &[u8] = b"rimz/grok-account-inputs/v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AuthMode {
    #[serde(alias = "grok")]
    WebLogin,
    Oidc,
    External,
    ApiKey,
    #[default]
    #[serde(other)]
    Unknown,
}

impl AuthMode {
    const fn is_session(self) -> bool {
        matches!(self, Self::Oidc | Self::External)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AuthRecord {
    auth_mode: AuthMode,
    create_time: Option<String>,
    user_id: String,
    email: Option<String>,
    first_name: Option<String>,
    last_name: Option<String>,
    principal_type: Option<String>,
    principal_id: Option<String>,
    team_id: Option<String>,
    team_name: Option<String>,
    organization_id: Option<String>,
    organization_name: Option<String>,
    expires_at: Option<String>,
    #[serde(rename = "key", deserialize_with = "deserialize_secret_presence")]
    has_key: bool,
    #[serde(
        rename = "refresh_token",
        deserialize_with = "deserialize_secret_presence"
    )]
    has_refresh_token: bool,
}

fn deserialize_secret_presence<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value.is_some_and(|value| !value.trim().is_empty()))
}

impl AuthRecord {
    fn created_at(&self) -> Option<Timestamp> {
        self.create_time.as_deref()?.parse().ok()
    }

    fn usable(&self, now: Timestamp, api_key_auth_disabled: bool) -> bool {
        if !self.has_key
            || matches!(self.auth_mode, AuthMode::Unknown | AuthMode::WebLogin)
            || (api_key_auth_disabled && self.auth_mode == AuthMode::ApiKey)
        {
            return false;
        }
        let expired = self
            .expires_at
            .as_deref()
            .and_then(|value| value.parse::<Timestamp>().ok())
            .or_else(|| {
                self.created_at()?
                    .checked_add(SignedDuration::from_hours(30 * 24))
                    .ok()
            })
            .is_some_and(|expires| expires <= now);
        !expired || self.has_refresh_token
    }

    fn priority_rank(&self, scope: &str) -> u8 {
        match (self.auth_mode.is_session(), scope == CURSOR_SESSION_RECORD) {
            (true, true) => 2,
            (true, false) => 1,
            (false, _) => 0,
        }
    }

    fn account_id(&self) -> Option<String> {
        non_empty(&self.user_id)
            .or_else(|| self.principal_id.as_deref().and_then(non_empty))
            .or_else(|| self.team_id.as_deref().and_then(non_empty))
            .or_else(|| self.organization_id.as_deref().and_then(non_empty))
            .map(ToOwned::to_owned)
    }

    fn usage_identity(&self, scope: &str, mtime_ms: Option<u64>) -> AccountUsageIdentity {
        AccountUsageIdentity {
            scope: ProviderAccountScope::KindWide,
            account_key: Some(account_key(scope, self)),
            credentials_stamp: mtime_ms,
        }
    }

    fn account(&self, scope: &str, mtime_ms: Option<u64>) -> AgentAccount {
        let display_name = [self.first_name.as_deref(), self.last_name.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let provider_label = [
            self.team_name.as_deref(),
            self.organization_name.as_deref(),
            self.email.as_deref(),
            Some(display_name.as_str()),
            self.principal_type.as_deref(),
            Some(scope),
        ]
        .into_iter()
        .flatten()
        .find_map(non_empty);
        let account_id = self.account_id();
        let is_session = self.auth_mode.is_session();
        let (plan, account_key) = if is_session {
            (None, Some(account_key(scope, self)))
        } else {
            (Some("API key".to_owned()), None)
        };
        AgentAccount {
            profile_fingerprint: None,
            scope: ProviderAccountScope::KindWide,
            plan,
            account_id,
            account_key,
            metered: Some(is_session),
            version: None,
            sub_provider: provider_label.map(ToOwned::to_owned),
            credentials_updated_at_ms: mtime_ms,
            ..Default::default()
        }
    }
}

pub(super) enum SessionSelection {
    Session(AccountUsageIdentity),
    NoSession,
    Unreadable,
}

enum FileSelection {
    Selected {
        scope: String,
        record: Box<AuthRecord>,
        mtime_ms: Option<u64>,
    },
    Empty,
    Error(AccountProbeError),
}

fn non_empty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

fn env_var_present(login_env: &BTreeMap<String, String>, key: &str) -> bool {
    login_env.get(key).is_some_and(|value| !value.is_empty())
}

fn api_key_auth_disabled(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "off" | "no"
        )
    })
}

fn account_key(scope: &str, record: &AuthRecord) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ACCOUNT_KEY_DOMAIN);
    hasher.update([0]);
    hasher.update(scope.as_bytes());
    hasher.update([0]);
    if let Some(id) = record.account_id() {
        hasher.update(id.as_bytes());
    } else {
        hasher.update([0]);
        for field in [
            record.email.as_deref(),
            record.team_name.as_deref(),
            record.organization_name.as_deref(),
            record.first_name.as_deref(),
            record.last_name.as_deref(),
            record.principal_type.as_deref(),
            record.create_time.as_deref(),
        ] {
            if let Some(value) = field.and_then(non_empty) {
                hasher.update([1]);
                hasher.update((value.len() as u64).to_le_bytes());
                hasher.update(value.as_bytes());
            } else {
                hasher.update([0]);
            }
        }
    }
    hex::encode(hasher.finalize())
}

fn read_selected_record(
    path: Option<&Path>,
    disable_api_keys: bool,
    now: Timestamp,
) -> FileSelection {
    let Some(path) = path else {
        return FileSelection::Empty;
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return FileSelection::Empty,
        Err(_) => return FileSelection::Error(AccountProbeError::ReadFailed),
    };
    let records: BTreeMap<String, AuthRecord> = match serde_json::from_slice(&bytes) {
        Ok(records) => records,
        Err(_) => return FileSelection::Error(AccountProbeError::UnparseableOutput),
    };
    let mut usable = records
        .into_iter()
        .filter(|(_, record)| record.usable(now, disable_api_keys))
        .collect::<Vec<_>>();
    usable.sort_by(|(scope_a, a), (scope_b, b)| {
        b.priority_rank(scope_b)
            .cmp(&a.priority_rank(scope_a))
            .then_with(|| b.created_at().cmp(&a.created_at()))
            .then_with(|| scope_a.cmp(scope_b))
    });
    match usable.into_iter().next() {
        Some((scope, record)) => FileSelection::Selected {
            scope,
            record: Box::new(record),
            mtime_ms: file_mtime_ms(path),
        },
        None => FileSelection::Empty,
    }
}

pub(super) fn probe(login_env: &BTreeMap<String, String>) -> AccountProbe {
    probe_at(
        super::paths::auth_path(login_env).as_deref(),
        env_var_present(login_env, "XAI_API_KEY")
            || env_var_present(login_env, "GROK_CODE_XAI_API_KEY"),
        login_env
            .get("GROK_DISABLE_API_KEY_AUTH")
            .map(String::as_str),
        crate::agents::account::probe_now(),
    )
}

pub(super) fn select_session(
    login_env: &BTreeMap<String, String>,
    now: Timestamp,
) -> SessionSelection {
    let disable_api_keys = api_key_auth_disabled(
        login_env
            .get("GROK_DISABLE_API_KEY_AUTH")
            .map(String::as_str),
    );
    match read_selected_record(
        super::paths::auth_path(login_env).as_deref(),
        disable_api_keys,
        now,
    ) {
        FileSelection::Selected {
            scope,
            record,
            mtime_ms,
        } if record.auth_mode.is_session() => {
            SessionSelection::Session(record.usage_identity(&scope, mtime_ms))
        }
        FileSelection::Selected { .. } | FileSelection::Empty => SessionSelection::NoSession,
        FileSelection::Error(_) => SessionSelection::Unreadable,
    }
}

pub(super) fn inputs_stamp(login_env: &BTreeMap<String, String>) -> Option<u64> {
    let auth = super::paths::auth_path(login_env);
    let xai_api_key_present = env_var_present(login_env, "XAI_API_KEY");
    let grok_code_api_key_present = env_var_present(login_env, "GROK_CODE_XAI_API_KEY");
    let disable_api_keys = api_key_auth_disabled(
        login_env
            .get("GROK_DISABLE_API_KEY_AUTH")
            .map(String::as_str),
    );
    let mut hasher = Sha256::new();
    hasher.update(INPUTS_STAMP_DOMAIN);
    match auth.as_deref() {
        Some(path) => {
            hasher.update([1]);
            let bytes = path.as_os_str().as_encoded_bytes();
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
            match std::fs::metadata(path) {
                Ok(meta) => {
                    hasher.update([1, u8::from(meta.is_file())]);
                    hasher.update(meta.len().to_le_bytes());
                    let mtime_nanos = meta
                        .modified()
                        .ok()
                        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
                        .map_or(0, |since| since.as_nanos());
                    hasher.update(mtime_nanos.to_le_bytes());
                }
                Err(_) => hasher.update([0]),
            }
        }
        None => hasher.update([0]),
    }
    hasher.update([
        u8::from(xai_api_key_present),
        u8::from(grok_code_api_key_present),
        u8::from(disable_api_keys),
    ]);
    let digest = hasher.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    Some(u64::from_le_bytes(bytes))
}

fn probe_at(
    path: Option<&Path>,
    api_key_present: bool,
    disable_api_key_auth: Option<&str>,
    now: Timestamp,
) -> AccountProbe {
    let disable_api_keys = api_key_auth_disabled(disable_api_key_auth);
    match read_selected_record(path, disable_api_keys, now) {
        FileSelection::Selected {
            scope,
            record,
            mtime_ms,
        } => return AccountProbe::Found(record.account(&scope, mtime_ms)),
        FileSelection::Error(error) => return AccountProbe::Unavailable(error),
        FileSelection::Empty => {}
    }
    if api_key_present && !disable_api_keys {
        return AccountProbe::Found(AgentAccount {
            scope: ProviderAccountScope::KindWide,
            plan: Some("API key".to_owned()),
            metered: Some(false),
            ..AgentAccount::default()
        });
    }
    AccountProbe::LoggedOut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_login_wins_and_secrets_never_enter_debug_projection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let sentinel_key = "SECRET-KEY-SENTINEL";
        let sentinel_refresh = "SECRET-REFRESH-SENTINEL";
        let raw = format!(
            r#"{{
                "z-api": {{"key":"{sentinel_key}","auth_mode":"api_key","create_time":"2026-01-03T00:00:00Z"}},
                "a-session": {{"key":"session-token","refresh_token":"{sentinel_refresh}","auth_mode":"oidc","create_time":"2026-01-01T00:00:00Z","expires_at":"2025-01-01T00:00:00Z","user_id":"user-1","email":"dev@example.com"}}
            }}"#
        );
        std::fs::write(&path, &raw).unwrap();
        let records: BTreeMap<String, AuthRecord> = serde_json::from_str(&raw).unwrap();
        let now = "2026-01-05T00:00:00Z".parse().unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("session account expected");
        };
        let rendered = format!("{records:?} {account:?}");
        assert_eq!(account.account_id.as_deref(), Some("user-1"));
        assert_eq!(account.sub_provider.as_deref(), Some("dev@example.com"));
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(true));
        assert!(account.account_key.is_some());
        assert!(!rendered.contains(sentinel_key));
        assert!(!rendered.contains(sentinel_refresh));
        assert!(!rendered.contains("session-token"));
    }

    #[test]
    fn cursor_session_beats_newer_xai_session_and_unusable_falls_through() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let now = "2026-07-20T00:00:00Z".parse().unwrap();

        std::fs::write(
            &path,
            r#"{
                "cursor::session": {
                    "key": "cursor-secret",
                    "refresh_token": "cursor-refresh",
                    "auth_mode": "oidc",
                    "create_time": "2026-07-01T00:00:00Z",
                    "expires_at": "2026-08-01T00:00:00Z",
                    "user_id": "cursor-user",
                    "email": "cursor@example.com"
                },
                "https://auth.x.ai::u2": {
                    "key": "xai-secret",
                    "refresh_token": "xai-refresh",
                    "auth_mode": "oidc",
                    "create_time": "2026-07-15T00:00:00Z",
                    "expires_at": "2026-08-15T00:00:00Z",
                    "user_id": "xai-user",
                    "email": "xai@example.com"
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("cursor::session expected");
        };
        assert_eq!(account.account_id.as_deref(), Some("cursor-user"));
        assert_eq!(account.sub_provider.as_deref(), Some("cursor@example.com"));
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(true));

        std::fs::write(
            &path,
            r#"{
                "cursor::session": {
                    "key": "cursor-secret",
                    "refresh_token": "cursor-refresh",
                    "auth_mode": "oidc",
                    "create_time": "2026-07-01T00:00:00Z",
                    "expires_at": "2026-07-10T00:00:00Z",
                    "user_id": "cursor-user"
                },
                "https://auth.x.ai::u2": {
                    "key": "xai-secret",
                    "auth_mode": "oidc",
                    "create_time": "2026-07-15T00:00:00Z",
                    "expires_at": "2026-08-15T00:00:00Z",
                    "user_id": "xai-user"
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("refreshable cursor::session expected");
        };
        assert_eq!(account.account_id.as_deref(), Some("cursor-user"));
        assert_eq!(account.plan, None);

        std::fs::write(
            &path,
            r#"{
                "cursor::session": {
                    "key": "cursor-secret",
                    "auth_mode": "oidc",
                    "create_time": "2026-07-01T00:00:00Z",
                    "expires_at": "2026-07-10T00:00:00Z",
                    "user_id": "cursor-user"
                },
                "https://auth.x.ai::u2": {
                    "key": "xai-secret",
                    "auth_mode": "external",
                    "create_time": "2026-07-15T00:00:00Z",
                    "expires_at": "2026-08-15T00:00:00Z",
                    "user_id": "xai-user"
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("fallback session expected");
        };
        assert_eq!(account.account_id.as_deref(), Some("xai-user"));
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(true));

        std::fs::write(
            &path,
            r#"{
                "cursor::session": {
                    "key": "api-secret",
                    "auth_mode": "api_key",
                    "create_time": "2026-07-19T00:00:00Z",
                    "user_id": "api-user"
                },
                "https://auth.x.ai::u2": {
                    "key": "xai-secret",
                    "auth_mode": "oidc",
                    "create_time": "2026-07-15T00:00:00Z",
                    "expires_at": "2026-08-15T00:00:00Z",
                    "user_id": "xai-user"
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("session must beat api_key under cursor::session");
        };
        assert_eq!(account.account_id.as_deref(), Some("xai-user"));
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(true));

        std::fs::write(
            &path,
            r#"{
                "xai::api_key": {
                    "key": "stored-key",
                    "auth_mode": "api_key",
                    "create_time": "2026-07-19T00:00:00Z",
                    "user_id": "stored-api-user"
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), true, None, now) else {
            panic!("stored API key expected");
        };
        assert_eq!(account.account_id.as_deref(), Some("stored-api-user"));
        assert_eq!(account.plan.as_deref(), Some("API key"));
        assert_eq!(account.metered, Some(false));
        assert_eq!(account.account_key, None);

        let dir_path = dir.path().join("auth-dir");
        std::fs::create_dir(&dir_path).unwrap();
        assert!(matches!(
            probe_at(Some(&dir_path), true, None, now),
            AccountProbe::Unavailable(AccountProbeError::ReadFailed)
        ));
    }

    #[test]
    fn inputs_stamp_moves_on_auth_file_and_env_flips_without_reading_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let auth_path = dir.path().join("auth.json");
        let mut env = BTreeMap::from([(
            "GROK_HOME".to_owned(),
            dir.path().to_string_lossy().into_owned(),
        )]);

        let absent = inputs_stamp(&env).expect("stamp expected");
        assert_eq!(inputs_stamp(&env), Some(absent), "equal inputs stay equal");

        std::fs::write(&auth_path, r#"{"a":1}"#).unwrap();
        let created = inputs_stamp(&env).expect("stamp after create");
        assert_ne!(created, absent, "creating auth.json must move stamp");

        std::fs::write(&auth_path, r#"{"cursor::session":{"auth_mode":"oidc"}}"#).unwrap();
        let rewritten = inputs_stamp(&env).expect("stamp after rewrite");
        assert_ne!(rewritten, created, "rewriting auth.json must move stamp");

        std::fs::remove_file(&auth_path).unwrap();
        let deleted = inputs_stamp(&env).expect("stamp after delete");
        assert_eq!(deleted, absent, "deleting auth.json restores absent stamp");

        env.insert("XAI_API_KEY".to_owned(), "secret-a".to_owned());
        let with_xai = inputs_stamp(&env).expect("stamp with XAI_API_KEY");
        assert_ne!(with_xai, absent, "setting XAI_API_KEY must move stamp");

        env.insert("XAI_API_KEY".to_owned(), "secret-b".to_owned());
        assert_eq!(
            inputs_stamp(&env),
            Some(with_xai),
            "raw secret value must not enter stamp"
        );

        env.insert("GROK_CODE_XAI_API_KEY".to_owned(), "code-secret".to_owned());
        let with_code = inputs_stamp(&env).expect("stamp with GROK_CODE_XAI_API_KEY");
        assert_ne!(
            with_code, with_xai,
            "setting GROK_CODE_XAI_API_KEY must move stamp"
        );

        env.insert("GROK_DISABLE_API_KEY_AUTH".to_owned(), "0".to_owned());
        assert_eq!(
            inputs_stamp(&env),
            Some(with_code),
            "falsy GROK_DISABLE_API_KEY_AUTH keeps enabled class"
        );
        env.insert("GROK_DISABLE_API_KEY_AUTH".to_owned(), "false".to_owned());
        assert_eq!(
            inputs_stamp(&env),
            Some(with_code),
            "equivalent falsy spelling keeps stamp equal"
        );
        env.insert("GROK_DISABLE_API_KEY_AUTH".to_owned(), "1".to_owned());
        let disabled = inputs_stamp(&env).expect("stamp when disabled");
        assert_ne!(
            disabled, with_code,
            "enabling GROK_DISABLE_API_KEY_AUTH must move stamp"
        );
    }

    #[test]
    fn file_probe_is_deterministic_and_malformed_auth_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            r#"{
                "z-api":{"key":"api-secret","auth_mode":"api_key","create_time":"2026-07-10T00:00:00Z"},
                "a-session":{"key":"session-secret","auth_mode":"oidc","create_time":"2026-07-01T00:00:00Z","refresh_token":"refresh-secret","user_id":"user-1"}
            }"#,
        )
        .unwrap();
        let now = "2026-07-20T00:00:00Z".parse().unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("session account expected");
        };
        assert_eq!(account.account_id.as_deref(), Some("user-1"));
        assert_eq!(account.metered, Some(true));

        std::fs::write(&path, "{").unwrap();
        assert!(matches!(
            probe_at(Some(&path), true, None, now),
            AccountProbe::Unavailable(AccountProbeError::UnparseableOutput)
        ));
        std::fs::remove_file(&path).unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), true, None, now) else {
            panic!("environment API key fallback expected");
        };
        assert_eq!(account.metered, Some(false));
    }

    #[test]
    fn web_login_is_not_a_usable_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            r#"{"web":{"auth_mode":"web_login","key":"obsolete","refresh_token":"obsolete"}}"#,
        )
        .unwrap();
        let now = Timestamp::now();
        assert!(matches!(
            probe_at(Some(&path), false, None, now),
            AccountProbe::LoggedOut
        ));
        let AccountProbe::Found(account) = probe_at(Some(&path), true, None, now) else {
            panic!("API key fallback")
        };
        assert_eq!(account.plan.as_deref(), Some("API key"));
    }

    #[test]
    fn environment_lockdown_disables_api_key_logins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let now = Timestamp::now();
        for stored in [false, true] {
            if stored {
                std::fs::write(&path, r#"{"k":{"auth_mode":"api_key","key":"x"}}"#).unwrap();
            }
            for value in ["1", "true", "YES", "on", "anything", " true "] {
                assert!(
                    matches!(
                        probe_at(Some(&path), !stored, Some(value), now),
                        AccountProbe::LoggedOut
                    ),
                    "{value}"
                );
            }
            for value in ["", "0", "FALSE", "off", "no", " false "] {
                assert!(
                    matches!(
                        probe_at(Some(&path), !stored, Some(value), now),
                        AccountProbe::Found(_)
                    ),
                    "{value}"
                );
            }
        }
        std::fs::write(&path, r#"{"s":{"auth_mode":"oidc","key":"x"}}"#).unwrap();
        assert!(matches!(
            probe_at(Some(&path), false, Some("1"), now),
            AccountProbe::Found(_)
        ));
    }

    #[test]
    fn blank_label_fields_fall_through_to_next_non_empty_label() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let now = "2026-07-20T00:00:00Z".parse().unwrap();

        std::fs::write(
            &path,
            r#"{
                "cursor::session": {
                    "key": "session-secret",
                    "auth_mode": "oidc",
                    "user_id": "u1",
                    "team_name": "   ",
                    "organization_name": "Acme Corp",
                    "email": "dev@example.com"
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("session account expected");
        };
        assert_eq!(account.sub_provider.as_deref(), Some("Acme Corp"));

        std::fs::write(
            &path,
            r#"{
                "cursor::session": {
                    "key": "session-secret",
                    "auth_mode": "oidc",
                    "user_id": "u1",
                    "team_name": "",
                    "organization_name": "  ",
                    "email": "   ",
                    "first_name": "Ada",
                    "last_name": "Lovelace"
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("session account expected");
        };
        assert_eq!(account.sub_provider.as_deref(), Some("Ada Lovelace"));

        std::fs::write(
            &path,
            r#"{
                "cursor::session": {
                    "key": "session-secret",
                    "auth_mode": "oidc",
                    "user_id": "u1",
                    "email": "",
                    "principal_type": "   "
                }
            }"#,
        )
        .unwrap();
        let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
            panic!("session account expected");
        };
        assert_eq!(account.sub_provider.as_deref(), Some("cursor::session"));
    }

    #[test]
    fn idless_session_logins_derive_distinct_account_keys_from_identity_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let now = "2026-07-20T00:00:00Z".parse().unwrap();

        let env = BTreeMap::from([(
            "GROK_AUTH_PATH".to_owned(),
            path.to_string_lossy().into_owned(),
        )]);
        let probe_key = |body: &str| {
            std::fs::write(&path, body).unwrap();
            let AccountProbe::Found(account) = probe_at(Some(&path), false, None, now) else {
                panic!("session account expected");
            };
            let SessionSelection::Session(identity) = select_session(&env, now) else {
                panic!("session selection expected");
            };
            assert_eq!(account.account_key, identity.account_key);
            account.account_key.expect("session account_key")
        };

        let alice = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","email":"alice@example.test"}}"#,
        );
        let bob = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","email":"bob@example.test"}}"#,
        );
        assert_ne!(
            alice, bob,
            "distinct id-less emails must not share account_key"
        );

        let team_a = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","team_name":"Team A"}}"#,
        );
        let team_b = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","team_name":"Team B"}}"#,
        );
        assert_ne!(
            team_a, team_b,
            "distinct id-less teams must not share account_key"
        );

        let created_a = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","create_time":"2026-07-10T00:00:00Z"}}"#,
        );
        let created_b = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","create_time":"2026-07-11T00:00:00Z"}}"#,
        );
        assert_ne!(
            created_a, created_b,
            "distinct id-less creation times must not share account_key"
        );

        let with_id_a = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","user_id":"u-1","email":"a@example.test"}}"#,
        );
        let with_id_b = probe_key(
            r#"{"cursor::session":{"key":"tok","auth_mode":"oidc","user_id":"u-1","email":"b@example.test"}}"#,
        );
        assert_eq!(
            with_id_a, with_id_b,
            "same user_id keeps stable account_key across email updates"
        );
    }
}
