use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::{AccountHistory, AccountsConfig};
use crate::ids::{AgentKind, LoginKey, LoginName, RoomLogins};
use crate::utils::path::normalize_path_lexical;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoginErr {
    #[error(
        "unknown {kind} account `{name}`; configured: {}; run `rimz accounts add {kind} {name}`",
        render_names(configured)
    )]
    Unknown {
        kind: AgentKind,
        name: LoginName,
        configured: Vec<LoginName>,
    },
    #[error("{kind} has no named accounts; only `default` is available")]
    Unsupported { kind: AgentKind },
    #[error(transparent)]
    Config(#[from] LoginConfigErr),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoginConfigErr {
    #[error(
        "`accounts.{kind}.default` is reserved for the provider's own home; remove it and declare another name"
    )]
    ReservedName { kind: AgentKind },
    #[error("`accounts.{kind}.{name}.home` must be an absolute path, not `{home}`")]
    RelativeHome {
        kind: AgentKind,
        name: LoginName,
        home: PathBuf,
    },
    #[error(
        "`accounts.{kind}.{name}.home` is `{home}`; provider home lists split on `,` and Claude reads a trailing `projects` as its transcript folder, so choose a directory without either"
    )]
    AmbiguousHome {
        kind: AgentKind,
        name: LoginName,
        home: PathBuf,
    },
    #[error(
        "`accounts.{kind}.{name}.home` is `{home}`, already used by `accounts.{kind}.{first}`; give each account its own directory"
    )]
    DuplicateHome {
        kind: AgentKind,
        name: LoginName,
        first: LoginName,
        home: PathBuf,
    },
    #[error(
        "`accounts.{kind}.{name}.home` is `{home}`, the provider's own home; that one is already the `default` account"
    )]
    NativeHome {
        kind: AgentKind,
        name: LoginName,
        home: PathBuf,
    },
    #[error(
        "`{env_key}` is exported as `{home}`, the home of {kind} account `{name}`; select named accounts through RimZ instead of exporting their homes; unset `{env_key}` and run `rimz accounts use --global {kind} {name}` for new rooms and rooms following the machine default"
    )]
    ExportedHome {
        kind: AgentKind,
        name: LoginName,
        env_key: &'static str,
        home: PathBuf,
    },
}

fn render_names(names: &[LoginName]) -> String {
    names
        .iter()
        .map(LoginName::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderLogin {
    kind: AgentKind,
    name: LoginName,
    declared: Arc<[PathBuf]>,
    home: Option<NamedHome>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NamedHome {
    path: PathBuf,
    env_key: &'static str,
    shared: bool,
}

impl ProviderLogin {
    pub fn default_for(kind: AgentKind) -> Self {
        Self {
            kind,
            name: LoginName::default_login(),
            declared: Arc::default(),
            home: None,
        }
    }

    pub fn named(kind: AgentKind, name: LoginName, home: PathBuf) -> Result<Self, LoginErr> {
        if name.is_default() {
            return Err(LoginConfigErr::ReservedName { kind }.into());
        }
        let env_key = AccountsConfig::default()
            .named(&kind)
            .and_then(|_| config_home_env_key(&kind))
            .ok_or_else(|| LoginErr::Unsupported { kind: kind.clone() })?;
        Ok(Self {
            kind,
            name,
            declared: [home.clone()].into(),
            home: Some(NamedHome {
                path: home,
                env_key,
                shared: false,
            }),
        })
    }

    pub fn kind(&self) -> &AgentKind {
        &self.kind
    }

    pub fn name(&self) -> &LoginName {
        &self.name
    }

    pub fn key(&self) -> LoginKey {
        LoginKey::new(self.kind.clone(), self.name.clone())
    }

    pub fn pool(&self) -> LoginKey {
        if self.shares_history() {
            LoginKey::default_for(self.kind.clone())
        } else {
            self.key()
        }
    }

    pub fn is_default(&self) -> bool {
        self.home.is_none()
    }

    pub fn stamp(&self) -> Option<LoginName> {
        (!self.is_default()).then(|| self.name.clone())
    }

    pub fn home(&self) -> Option<&Path> {
        self.home.as_ref().map(|home| home.path.as_path())
    }

    pub fn shares_history(&self) -> bool {
        self.home.as_ref().is_some_and(|home| home.shared)
    }

    pub fn local_sessions(
        &self,
        adapter: &super::AgentDefinition,
        workspaces: &[&Path],
        ambient: &BTreeMap<String, String>,
    ) -> Vec<super::LocalSessionObservation> {
        let login = self.stamp();
        let mut observations = adapter.discover_local_sessions(workspaces, &self.env(ambient));
        for observation in &mut observations {
            observation.login.clone_from(&login);
        }
        observations
    }

    pub(crate) fn pane_sessions(
        &self,
        adapter: &super::AgentDefinition,
        demand: &[super::session::PaneSessionDemand],
        ambient: &BTreeMap<String, String>,
    ) -> Vec<super::LocalSessionObservation> {
        let login = self.stamp();
        let mut observations = adapter
            .discover_pane_sessions(demand, &self.env(ambient), jiff::Timestamp::now())
            .unwrap_or_default();
        for observation in &mut observations {
            observation.login.clone_from(&login);
        }
        observations
    }

    pub fn locate_session(
        &self,
        adapter: &super::AgentDefinition,
        session_id: &crate::ids::AgentSessionId,
        ambient: &BTreeMap<String, String>,
    ) -> super::session::LocalSessionLookup {
        let mut found = adapter.locate_session(session_id, &self.env(ambient));
        if let super::session::LocalSessionLookup::Found(observation) = &mut found {
            observation.login = self.stamp();
        }
        found
    }

    pub fn env(&self, ambient: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut env = self.native_ambient(ambient);
        let overrides = self.overrides(ambient);
        if self.home.is_some() {
            if let Some(env_key) = config_home_env_key(&self.kind) {
                env.remove(env_key);
            }
            if let Some(env_key) = shared_login_home_env_key(&self.kind) {
                env.remove(env_key);
            }
            if let Some(adapter) = crate::agents::find_definition(self.kind.as_str()) {
                for env_key in adapter.named_login_unset_env_keys() {
                    env.remove(*env_key);
                }
            }
        }
        env.extend(overrides);
        env
    }

    pub fn overrides(&self, ambient: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let Some(home) = &self.home else {
            return BTreeMap::new();
        };
        let adapter = crate::agents::find_definition(self.kind.as_str());
        let mut overrides = BTreeMap::from([(
            home.env_key.to_owned(),
            home.path.to_string_lossy().into_owned(),
        )]);
        let databases = adapter
            .filter(|_| home.shared)
            .and_then(|adapter| adapter.shared_database_home_env_key())
            .filter(|key| ambient.get(*key).is_none_or(String::is_empty));
        if let Some((key, default)) = databases.zip(self.default_home(ambient)) {
            overrides.insert(key.to_owned(), default.to_string_lossy().into_owned());
        }
        overrides
    }

    fn native_ambient(&self, ambient: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut native = ambient.clone();
        if let Some(env_key) = config_home_env_key(&self.kind)
            && self
                .declared
                .iter()
                .any(|declared| exports_home(&self.kind, env_key, declared, ambient))
        {
            native.remove(env_key);
        }
        if let Some(env_key) = shared_login_home_env_key(&self.kind)
            && self
                .declared
                .iter()
                .any(|declared| exports_path(env_key, declared, ambient))
        {
            native.remove(env_key);
        }
        native
    }

    pub fn default_home(&self, ambient: &BTreeMap<String, String>) -> Option<PathBuf> {
        Self::default_for(self.kind.clone()).home_dir(&self.native_ambient(ambient))
    }

    pub fn home_dir(&self, ambient: &BTreeMap<String, String>) -> Option<PathBuf> {
        crate::agents::find_definition(self.kind.as_str())?.config_home(&self.env(ambient))
    }

    pub fn check_exported_home(
        &self,
        ambient: &BTreeMap<String, String>,
    ) -> Result<(), LoginConfigErr> {
        let Some(home) = self.home() else {
            return Ok(());
        };
        if let Some(env_key) = config_home_env_key(&self.kind)
            && exports_home(&self.kind, env_key, home, ambient)
        {
            return Err(LoginConfigErr::ExportedHome {
                kind: self.kind.clone(),
                name: self.name.clone(),
                env_key,
                home: home.to_path_buf(),
            });
        }
        if let Some(env_key) = shared_login_home_env_key(&self.kind)
            && exports_path(env_key, home, ambient)
        {
            return Err(LoginConfigErr::ExportedHome {
                kind: self.kind.clone(),
                name: self.name.clone(),
                env_key,
                home: home.to_path_buf(),
            });
        }
        Ok(())
    }
}

fn exports_home(
    kind: &AgentKind,
    env_key: &str,
    home: &Path,
    ambient: &BTreeMap<String, String>,
) -> bool {
    if !ambient.get(env_key).is_some_and(|value| !value.is_empty()) {
        return false;
    }
    ProviderLogin::default_for(kind.clone())
        .home_dir(ambient)
        .is_some_and(|path| super::skills::same_dir(&path, home))
}

fn exports_path(env_key: &str, home: &Path, ambient: &BTreeMap<String, String>) -> bool {
    ambient
        .get(env_key)
        .filter(|value| !value.is_empty())
        .is_some_and(|value| super::skills::same_dir(Path::new(value), home))
}

fn config_home_env_key(kind: &AgentKind) -> Option<&'static str> {
    let adapter = crate::agents::find_definition(kind.as_str())?;
    if !adapter.supports_named_logins() {
        return None;
    }
    match adapter.config_home_env_keys() {
        [key] => Some(key),
        _ => None,
    }
}

fn shared_login_home_env_key(kind: &AgentKind) -> Option<&'static str> {
    let adapter = crate::agents::find_definition(kind.as_str())?;
    adapter
        .supports_named_logins()
        .then(|| adapter.shared_login_home_env_key())
        .flatten()
}

fn expand_tilde(raw: &Path, home: Option<&Path>) -> PathBuf {
    match (home, raw.strip_prefix("~")) {
        (Some(home), Ok(rest)) if rest.as_os_str().is_empty() => home.to_owned(),
        (Some(home), Ok(rest)) => home.join(rest),
        _ => raw.to_owned(),
    }
}

fn default_named_home(kind: &AgentKind, name: &LoginName) -> PathBuf {
    crate::disk::paths::accounts_dir()
        .join(kind.as_str())
        .join(name.as_str())
}

#[derive(Clone, Debug, Default)]
pub struct LoginCatalog {
    logins: BTreeMap<LoginKey, ProviderLogin>,
    account_kinds: BTreeSet<AgentKind>,
    broken: BTreeMap<AgentKind, LoginConfigErr>,
}

impl LoginCatalog {
    fn for_kind(accounts: &AccountsConfig, kind: &AgentKind) -> Result<Self, LoginConfigErr> {
        let mut accounts = accounts.clone();
        for other in super::known_kinds()
            .map(AgentKind::new_unchecked)
            .filter(|other| other != kind)
        {
            if let Some(named) = accounts.named_mut(&other) {
                named.clear();
            }
        }
        Self::from_config(&accounts)
    }

    pub fn room_view(accounts: &AccountsConfig) -> (Self, BTreeMap<AgentKind, LoginConfigErr>) {
        let mut result = Self::default();
        let mut errors = BTreeMap::new();
        for kind in super::known_kinds().map(AgentKind::new_unchecked) {
            let catalog = match Self::for_kind(accounts, &kind) {
                Ok(catalog) => catalog,
                Err(error) => {
                    errors.insert(kind, error);
                    continue;
                }
            };
            result.logins.extend(
                catalog
                    .logins
                    .into_iter()
                    .filter(|(key, _)| key.kind == kind),
            );
            result.account_kinds.extend(catalog.account_kinds);
        }
        result.broken.clone_from(&errors);
        (result, errors)
    }

    pub fn from_config(accounts: &AccountsConfig) -> Result<Self, LoginConfigErr> {
        Self::from_config_under(
            accounts,
            crate::utils::env::var_os("HOME")
                .map(PathBuf::from)
                .as_deref(),
        )
    }

    fn from_config_under(
        accounts: &AccountsConfig,
        home: Option<&Path>,
    ) -> Result<Self, LoginConfigErr> {
        let mut logins = BTreeMap::new();
        let mut account_kinds = BTreeSet::new();
        for kind in crate::agents::known_kinds().map(AgentKind::new_unchecked) {
            let key = LoginKey::default_for(kind.clone());
            logins.insert(key, ProviderLogin::default_for(kind.clone()));
            let Some(declared) = accounts.named(&kind) else {
                continue;
            };
            account_kinds.insert(kind.clone());
            let native = native_home(&kind, home).map(|path| normalize_path_lexical(&path));
            let mut claimed: BTreeMap<PathBuf, LoginName> = BTreeMap::new();
            for (name, account) in declared {
                if name.is_default() {
                    return Err(LoginConfigErr::ReservedName { kind });
                }
                let declared_home = account
                    .home
                    .as_deref()
                    .map(|declared| expand_tilde(declared, home))
                    .unwrap_or_else(|| default_named_home(&kind, name));
                if !declared_home.is_absolute() {
                    return Err(LoginConfigErr::RelativeHome {
                        kind,
                        name: name.clone(),
                        home: declared_home,
                    });
                }
                let normalized = normalize_path_lexical(&declared_home);
                if normalized.to_string_lossy().contains(',')
                    || normalized
                        .file_name()
                        .is_some_and(|last| last == "projects")
                {
                    return Err(LoginConfigErr::AmbiguousHome {
                        kind,
                        name: name.clone(),
                        home: declared_home,
                    });
                }
                if native.as_ref() == Some(&normalized) {
                    return Err(LoginConfigErr::NativeHome {
                        kind,
                        name: name.clone(),
                        home: declared_home,
                    });
                }
                if let Some(first) = claimed.get(&normalized) {
                    return Err(LoginConfigErr::DuplicateHome {
                        kind,
                        name: name.clone(),
                        first: first.clone(),
                        home: declared_home,
                    });
                }
                claimed.insert(normalized, name.clone());
                // accounts.named only yields kinds with a single home override env key.
                let mut login = ProviderLogin::named(kind.clone(), name.clone(), declared_home)
                    .expect("named accounts are configurable only for kinds with a home override");
                if account.history.effective_for(&kind) != AccountHistory::Standalone
                    && let Some(home) = &mut login.home
                {
                    home.shared = true;
                    if let Some(env_key) = shared_login_home_env_key(&kind) {
                        home.env_key = env_key;
                    }
                }
                logins.insert(login.key(), login);
            }
            let declared: Arc<[PathBuf]> = claimed.into_keys().collect();
            for login in logins.values_mut().filter(|login| login.kind == kind) {
                login.declared = Arc::clone(&declared);
            }
        }
        Ok(Self {
            logins,
            account_kinds,
            broken: BTreeMap::new(),
        })
    }

    pub fn select_machine(
        &self,
        kind: &AgentKind,
        name: &LoginName,
    ) -> Result<ProviderLogin, BirthLoginErr> {
        let path = crate::config::MachineConfig::config_path();
        self.select(kind, name).map_err(|source| match source {
            LoginErr::Unknown {
                kind,
                name,
                configured,
            } => BirthLoginErr::MachineUnknown {
                kind,
                name,
                configured,
                path,
            },
            LoginErr::Unsupported { kind } => BirthLoginErr::MachineUnsupported {
                kind,
                name: name.clone(),
                path,
            },
            LoginErr::Config(_) => source.into(),
        })
    }

    pub fn select(&self, kind: &AgentKind, name: &LoginName) -> Result<ProviderLogin, LoginErr> {
        self.logins
            .get(&LoginKey::new(kind.clone(), name.clone()))
            .cloned()
            .ok_or_else(|| {
                if let Some(error) = self.broken.get(kind) {
                    error.clone().into()
                } else if name.is_default() || !self.account_kinds.contains(kind) {
                    LoginErr::Unsupported { kind: kind.clone() }
                } else {
                    LoginErr::Unknown {
                        kind: kind.clone(),
                        name: name.clone(),
                        configured: self.names(kind),
                    }
                }
            })
    }

    fn native_ambient(
        &self,
        kind: &AgentKind,
        ambient: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        self.logins
            .values()
            .find(|login| login.kind() == kind && !login.is_default())
            .map_or_else(|| ambient.clone(), |login| login.native_ambient(ambient))
    }

    pub fn pool(&self, login: &LoginKey) -> LoginKey {
        self.logins
            .get(login)
            .map_or_else(|| login.clone(), ProviderLogin::pool)
    }

    pub fn all(&self) -> impl Iterator<Item = &ProviderLogin> {
        self.logins.values()
    }

    fn names(&self, kind: &AgentKind) -> Vec<LoginName> {
        self.logins
            .values()
            .filter(|login| login.kind() == kind)
            .map(|login| login.name().clone())
            .collect()
    }
}

pub(super) fn home_fix(kind: &AgentKind, name: &LoginName) -> String {
    if name.is_default() {
        format!("rimz hooks install {kind}")
    } else {
        format!("rimz accounts add {kind} {name}")
    }
}

fn started_as(env_key: Option<&str>, home: &Path, kind: &AgentKind) -> String {
    env_key.map_or_else(String::new, |env_key| {
        format!(", started as `{env_key}={} {kind}`", home.display())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Ready,
    LoginUnknown,
    HomeMissing,
    HooksMissing,
    HooksUntrusted,
    HooksDisabled,
    LoggedOut,
    Unavailable,
}

impl AccountStatus {
    pub fn of(problem: Option<&BirthLoginErr>) -> Self {
        match problem {
            None => Self::Ready,
            Some(BirthLoginErr::MissingHome { .. }) => Self::HomeMissing,
            Some(BirthLoginErr::HooksMissing { .. }) => Self::HooksMissing,
            Some(BirthLoginErr::HooksUntrusted { .. }) => Self::HooksUntrusted,
            Some(BirthLoginErr::HooksDisabled { .. }) => Self::HooksDisabled,
            Some(
                BirthLoginErr::Login(_)
                | BirthLoginErr::MachineUnknown { .. }
                | BirthLoginErr::MachineUnsupported { .. },
            ) => Self::Unavailable,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::LoginUnknown => "login unknown",
            Self::HomeMissing => "home missing",
            Self::HooksMissing => "hooks missing",
            Self::HooksUntrusted => "hooks untrusted",
            Self::HooksDisabled => "hooks disabled",
            Self::LoggedOut => "logged out",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BirthLoginErr {
    #[error(
        "unknown {kind} account `{name}` selected by [accounts.use] in {path}; configured: {}; run `rimz accounts add {kind} {name}` or `rimz accounts use --global {kind} default`",
        render_names(configured)
    )]
    MachineUnknown {
        kind: AgentKind,
        name: LoginName,
        configured: Vec<LoginName>,
        path: PathBuf,
    },
    #[error(
        "[accounts.use] in {path} selects {kind} account `{name}`, but {kind} has no named accounts; run `rimz accounts use --global {kind} default`"
    )]
    MachineUnsupported {
        kind: AgentKind,
        name: LoginName,
        path: PathBuf,
    },
    #[error(transparent)]
    Login(#[from] LoginErr),
    #[error(
        "{kind} account `{name}` home `{}` is not a directory; run `{}`",
        home.display(),
        home_fix(kind, name)
    )]
    MissingHome {
        kind: AgentKind,
        name: LoginName,
        home: PathBuf,
    },
    #[error(
        "RimZ hooks are missing for {kind} account `{name}` at `{}`; run `{}`",
        home.display(),
        home_fix(kind, name)
    )]
    HooksMissing {
        kind: AgentKind,
        name: LoginName,
        home: PathBuf,
    },
    #[error(
        "RimZ hooks for {kind} account `{name}` at `{}` are untrusted ({hooks}); {fix}{}",
        home.display(),
        started_as(*env_key, home, kind)
    )]
    HooksUntrusted {
        kind: AgentKind,
        name: LoginName,
        home: Box<PathBuf>,
        env_key: Option<&'static str>,
        hooks: Box<str>,
        fix: Box<str>,
        choice: Option<&'static str>,
    },
    #[error("{kind} account `{name}` cannot run RimZ hooks: {reason}; {fix}")]
    HooksDisabled {
        kind: AgentKind,
        name: LoginName,
        reason: Box<str>,
        fix: Box<str>,
    },
}

impl BirthLoginErr {
    pub fn repair(&self) -> String {
        match self {
            Self::MissingHome { kind, name, .. } | Self::HooksMissing { kind, name, .. } => {
                format!("run {}", home_fix(kind, name))
            }
            Self::HooksUntrusted { fix, .. } | Self::HooksDisabled { fix, .. } => fix.to_string(),
            _ => self.to_string(),
        }
    }
}

impl ProviderLogin {
    pub fn preflight(&self, ambient: &BTreeMap<String, String>) -> Result<(), BirthLoginErr> {
        if self.is_default() {
            return Ok(());
        }
        self.health(ambient)
    }

    pub fn health(&self, ambient: &BTreeMap<String, String>) -> Result<(), BirthLoginErr> {
        let Some(adapter) = crate::agents::find_definition(&self.kind) else {
            return Ok(());
        };
        let env = self.env(ambient);
        let kind = self.kind.clone();
        let name = self.name.clone();
        if self.home().is_none()
            && let Some((reason, fix)) = adapter.invalid_config_home(&env)
        {
            return Err(BirthLoginErr::HooksDisabled {
                kind,
                name,
                reason: reason.into(),
                fix: fix.into(),
            });
        }
        let Some(path) = self
            .home()
            .map(Path::to_path_buf)
            .or_else(|| adapter.config_home(&env))
        else {
            return Ok(());
        };
        if !path.is_dir() {
            return Err(BirthLoginErr::MissingHome {
                kind,
                name,
                home: path,
            });
        }
        match crate::agents::preflight_hooks(adapter, &env, crate::agents::TurnLifecycleNeed::None)
        {
            Ok(()) | Err(crate::agents::HookPreflightErr::TurnLifecycleUnsupported { .. }) => {
                Ok(())
            }
            Err(crate::agents::HookPreflightErr::HooksMissing) => {
                Err(BirthLoginErr::HooksMissing {
                    kind,
                    name,
                    home: adapter.config_home(&env).unwrap_or(path),
                })
            }
            Err(crate::agents::HookPreflightErr::HooksUntrusted { hooks, fix }) => {
                Err(BirthLoginErr::HooksUntrusted {
                    kind,
                    name,
                    home: Box::new(path),
                    env_key: self.home.as_ref().map(|home| home.env_key),
                    hooks: hooks.into(),
                    fix: fix.into(),
                    choice: adapter.hook_trust_choice(),
                })
            }
            Err(crate::agents::HookPreflightErr::HooksDisabled { reason, fix }) => {
                Err(BirthLoginErr::HooksDisabled {
                    kind,
                    name,
                    reason: reason.into(),
                    fix: fix.into(),
                })
            }
        }
    }
}

pub fn ambient_env() -> BTreeMap<String, String> {
    crate::utils::env::snapshot()
}

pub type ProviderHomeLogin = (
    LoginKey,
    &'static super::AgentDefinition,
    BTreeMap<String, String>,
);

pub fn provider_home_logins(
    accounts: &AccountsConfig,
) -> (Vec<ProviderHomeLogin>, Option<LoginConfigErr>) {
    let ambient = ambient_env();
    let (logins, config_err) = match LoginCatalog::from_config(accounts) {
        Ok(catalog) => (catalog.all().cloned().collect::<Vec<_>>(), None),
        Err(err) => (
            super::known_kinds()
                .map(|kind| ProviderLogin::default_for(AgentKind::new_unchecked(kind)))
                .collect(),
            Some(err),
        ),
    };
    let logins = logins
        .into_iter()
        .filter_map(|login| {
            let adapter = super::find_definition(login.kind().as_str())?;
            let login_env = login.env(&ambient);
            Some((login.key(), adapter, login_env))
        })
        .collect();
    (logins, config_err)
}

pub fn session_login(
    kind: &AgentKind,
    login: Option<&LoginName>,
    accounts: &AccountsConfig,
) -> Result<ProviderLogin, RoomLoginErr> {
    let Some(name) = login.filter(|name| !name.is_default()) else {
        return Ok(LoginCatalog::for_kind(accounts, kind)
            .ok()
            .and_then(|catalog| catalog.select(kind, &LoginName::default_login()).ok())
            .unwrap_or_else(|| ProviderLogin::default_for(kind.clone())));
    };
    Ok(LoginCatalog::for_kind(accounts, kind)?.select(kind, name)?)
}

pub fn session_login_env(
    kind: &AgentKind,
    login: Option<&LoginName>,
) -> Result<BTreeMap<String, String>, RoomLoginErr> {
    let ambient = ambient_env();
    crate::config::AccountsConfig::with_lenient(|accounts| {
        Ok(session_login(kind, login, accounts)?.env(&ambient))
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RoomLoginErr {
    #[error(transparent)]
    Record(#[from] Box<crate::workspace::record::WorkspaceRecordErr>),
    #[error(transparent)]
    Config(#[from] LoginConfigErr),
    #[error(transparent)]
    Login(#[from] LoginErr),
    #[error(transparent)]
    Birth(#[from] Box<BirthLoginErr>),
    #[error(transparent)]
    Core(#[from] Box<crate::config::ConfigErr>),
    #[error(transparent)]
    Trust(#[from] Box<crate::trust::TrustErr>),
    #[error(transparent)]
    Blocked(#[from] crate::trust::HeldItemRefusal),
    #[error(transparent)]
    Resolution(Arc<RoomLoginErr>),
}

impl RoomLoginErr {
    fn resolution(mut error: Arc<Self>) -> Self {
        while let Self::Resolution(inner) = error.as_ref() {
            error = inner.clone();
        }
        Self::Resolution(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginSource {
    Pinned,
    Project,
    Machine,
    Provider,
}

impl std::fmt::Display for LoginSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Pinned => "pinned",
            Self::Project => "project default",
            Self::Machine => "machine default",
            Self::Provider => "provider default",
        })
    }
}

#[derive(Clone, Debug)]
pub struct RoomAccount {
    pub name: LoginName,
    pub source: LoginSource,
}

#[derive(Clone, Debug, Default)]
pub struct RoomAccounts {
    outcomes: BTreeMap<AgentKind, Result<RoomAccount, Arc<RoomLoginErr>>>,
    pins: RoomLogins,
    inherited_error: Option<Arc<RoomLoginErr>>,
    project: Option<crate::trust::ProjectLogins>,
}

impl RoomAccounts {
    pub(crate) fn machine(machine: &crate::config::MachineConfig) -> Self {
        resolve_accounts(&RoomLogins::new(), None, machine)
    }

    pub(crate) fn unavailable(error: RoomLoginErr) -> Self {
        let error = Arc::new(error);
        Self {
            outcomes: super::known_kinds()
                .map(|kind| (AgentKind::new_unchecked(kind), Err(error.clone())))
                .collect(),
            pins: RoomLogins::new(),
            inherited_error: Some(error),
            project: None,
        }
    }

    pub fn kinds(&self) -> impl Iterator<Item = &AgentKind> {
        self.outcomes.keys()
    }

    pub(crate) fn project(&self) -> Option<&crate::trust::ProjectLogins> {
        self.project.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn from_layers(
        pins: &RoomLogins,
        project: crate::trust::ProjectLogins,
        machine: &crate::config::MachineConfig,
    ) -> Self {
        resolve_account_layers(pins, Ok(project), machine)
    }

    pub fn account(&self, kind: &AgentKind) -> Result<RoomAccount, RoomLoginErr> {
        match self.outcomes.get(kind) {
            Some(Ok(account)) => Ok(account.clone()),
            Some(Err(error)) => Err(RoomLoginErr::resolution(error.clone())),
            None => {
                if let Some(error) = &self.inherited_error {
                    return Err(RoomLoginErr::resolution(error.clone()));
                }
                Ok(RoomAccount {
                    name: LoginName::default_login(),
                    source: LoginSource::Provider,
                })
            }
        }
    }

    pub fn name(&self, kind: &AgentKind) -> Result<LoginName, RoomLoginErr> {
        self.account(kind).map(|account| account.name)
    }

    pub(crate) fn non_room_account<'a>(&self, login: &'a ProviderLogin) -> Option<&'a LoginName> {
        (self.name(login.kind()).ok().as_ref() != Some(login.name())).then_some(login.name())
    }

    pub fn source(&self, kind: &AgentKind) -> Result<LoginSource, RoomLoginErr> {
        self.account(kind).map(|account| account.source)
    }

    pub fn pin(&self, kind: &AgentKind) -> Option<&LoginName> {
        self.pins.get(kind)
    }

    pub fn pinned_names(&self) -> RoomLogins {
        self.pins.clone()
    }

    pub fn login(
        &self,
        kind: &AgentKind,
        accounts: &AccountsConfig,
    ) -> Result<ProviderLogin, RoomLoginErr> {
        session_login(kind, Some(&self.name(kind)?), accounts)
    }
}

impl From<RoomLogins> for RoomAccounts {
    fn from(pins: RoomLogins) -> Self {
        Self {
            outcomes: pins
                .iter()
                .map(|(kind, name)| {
                    (
                        kind.clone(),
                        Ok(RoomAccount {
                            name: name.clone(),
                            source: LoginSource::Pinned,
                        }),
                    )
                })
                .collect(),
            pins,
            inherited_error: None,
            project: None,
        }
    }
}

pub fn resolve_room_accounts(
    pins: &RoomLogins,
    project_root: &Path,
    machine: &crate::config::MachineConfig,
) -> RoomAccounts {
    resolve_accounts(pins, Some(project_root), machine)
}

fn resolve_accounts(
    pins: &RoomLogins,
    project_root: Option<&Path>,
    machine: &crate::config::MachineConfig,
) -> RoomAccounts {
    let project = if super::known_kinds()
        .map(AgentKind::new_unchecked)
        .chain(machine.accounts.use_accounts.keys().cloned())
        .any(|kind| !pins.contains_key(&kind))
    {
        project_root
            .map(crate::trust::project_logins)
            .transpose()
            .map(Option::unwrap_or_default)
            .map_err(|error| Arc::new(RoomLoginErr::Trust(Box::new(error))))
    } else {
        Ok(crate::trust::ProjectLogins::default())
    };
    resolve_account_layers(pins, project, machine)
}

fn resolve_account_layers(
    pins: &RoomLogins,
    project: Result<crate::trust::ProjectLogins, Arc<RoomLoginErr>>,
    machine: &crate::config::MachineConfig,
) -> RoomAccounts {
    let mut kinds: BTreeSet<_> = super::known_kinds()
        .map(AgentKind::new_unchecked)
        .filter(|kind| machine.accounts.named(kind).is_some())
        .chain(pins.keys().cloned())
        .chain(machine.accounts.use_accounts.keys().cloned())
        .collect();
    if let Ok(project) = &project {
        kinds.extend(project.entries.keys().cloned());
    }
    let core_error = machine
        .require_readable_core("resolve this room's account")
        .err()
        .map(|error| Arc::new(RoomLoginErr::Core(Box::new(error))));
    let inherited_error = core_error
        .clone()
        .or_else(|| project.as_ref().err().cloned());
    let outcomes = kinds
        .into_iter()
        .map(|kind| {
            let resolved = (|| -> Result<RoomAccount, RoomLoginErr> {
                if pins.get(&kind).is_some_and(LoginName::is_default) {
                    return Ok(RoomAccount {
                        name: LoginName::default_login(),
                        source: LoginSource::Pinned,
                    });
                }
                let error = if pins.contains_key(&kind) {
                    &core_error
                } else {
                    &inherited_error
                };
                if let Some(error) = error {
                    return Err(RoomLoginErr::resolution(error.clone()));
                }
                let (name, source) = if let Some(name) = pins.get(&kind) {
                    (name.clone(), LoginSource::Pinned)
                } else if let Ok(project) = &project
                    && let Some(entry) = project.entries.get(&kind)
                {
                    match entry {
                        crate::trust::ProjectLoginEntry::Apply(name) => {
                            (name.clone(), LoginSource::Project)
                        }
                        crate::trust::ProjectLoginEntry::Held(refusal) => {
                            return Err(RoomLoginErr::Blocked(refusal.clone()));
                        }
                        crate::trust::ProjectLoginEntry::Invalid { path, detail } => {
                            return Err(RoomLoginErr::Trust(Box::new(
                                crate::trust::TrustErr::ConfigParse {
                                    path: path.clone(),
                                    diagnosis: Box::new(
                                        crate::config::ConfigFileDiagnosis::spanless(path, detail),
                                    ),
                                },
                            )));
                        }
                    }
                } else if let Some(name) = machine.accounts.use_accounts.get(&kind) {
                    (name.clone(), LoginSource::Machine)
                } else {
                    (LoginName::default_login(), LoginSource::Provider)
                };
                if !name.is_default() {
                    let catalog = LoginCatalog::for_kind(&machine.accounts, &kind)?;
                    if source == LoginSource::Machine {
                        catalog.select_machine(&kind, &name).map_err(Box::new)?;
                    } else {
                        catalog.select(&kind, &name)?;
                    }
                }
                Ok(RoomAccount { name, source })
            })()
            .map_err(Arc::new);
            (kind, resolved)
        })
        .collect();
    RoomAccounts {
        outcomes,
        pins: pins.clone(),
        inherited_error,
        project: project.ok(),
    }
}

fn live_login_keys(agents: &[super::AgentState]) -> impl Iterator<Item = LoginKey> + '_ {
    agents
        .iter()
        .filter(|agent| agent.ended_at.is_none() && !agent.is_provider_subagent())
        .map(super::AgentState::login_key)
}

pub fn room_accounts(
    record: &Path,
    project_root: Option<&Path>,
    machine: &crate::config::MachineConfig,
) -> Result<RoomAccounts, RoomLoginErr> {
    match crate::workspace::record::read_optional(record).map_err(Box::new)? {
        Some(record) => Ok(resolve_room_accounts(
            &record.pins,
            &record.project_root,
            machine,
        )),
        None => Ok(resolve_accounts(&RoomLogins::new(), project_root, machine)),
    }
}

#[derive(Clone, Debug)]
pub struct RoomLoginSet {
    selection: Option<RoomAccounts>,
    catalog: Option<LoginCatalog>,
    ambient: BTreeMap<String, String>,
    live_logins: BTreeSet<LoginKey>,
}

impl RoomLoginSet {
    pub fn with_agents(mut self, agents: &[super::AgentState]) -> Self {
        self.live_logins = live_login_keys(agents).collect();
        self
    }

    pub(crate) fn in_use(&self, kind: &str) -> Vec<ProviderLogin> {
        let mut logins = BTreeMap::new();
        if let Some(login) = self.default_login(kind) {
            logins.insert(login.key(), login);
        }
        for key in self
            .live_logins
            .iter()
            .filter(|key| key.kind.as_str() == kind)
        {
            if let Some(login) = self.resolve_login(&key.kind, &key.name) {
                logins.insert(key.clone(), login);
            }
        }
        logins.into_values().collect()
    }

    pub fn declared(&self, kind: &str) -> Vec<ProviderLogin> {
        self.catalog
            .iter()
            .flat_map(LoginCatalog::all)
            .filter(|login| login.kind().as_str() == kind)
            .cloned()
            .collect()
    }

    pub(crate) fn keys_in_use(&self) -> BTreeSet<LoginKey> {
        self.kinds()
            .flat_map(|kind| self.in_use(kind.as_str()))
            .map(|login| login.key())
            .collect()
    }

    pub(crate) fn current_keys(&self) -> BTreeSet<LoginKey> {
        self.kinds()
            .filter_map(|kind| self.default_key(kind.as_str()))
            .collect()
    }

    fn kinds(&self) -> impl Iterator<Item = AgentKind> + '_ {
        super::known_kinds()
            .map(AgentKind::new_unchecked)
            .chain(self.live_logins.iter().map(|key| key.kind.clone()))
            .chain(
                self.selection
                    .iter()
                    .flat_map(|selection| selection.outcomes.keys().cloned()),
            )
    }

    pub fn new(
        selection: Option<RoomAccounts>,
        catalog: Option<LoginCatalog>,
        ambient: BTreeMap<String, String>,
    ) -> Self {
        Self {
            selection,
            catalog,
            ambient,
            live_logins: BTreeSet::new(),
        }
    }

    pub fn resolve(
        record: &Path,
        project_root: Option<&Path>,
        machine: &crate::config::MachineConfig,
    ) -> Self {
        Self::new(
            room_accounts(record, project_root, machine).ok(),
            Some(LoginCatalog::room_view(&machine.accounts).0),
            ambient_env(),
        )
    }

    pub fn for_runtime(runtime: &crate::RuntimePaths) -> Self {
        let Ok(paths) = crate::StatePaths::for_workspace(runtime.workspace_id.clone()) else {
            return Self::new(None, None, ambient_env());
        };
        Self::resolve(
            &paths.workspace_record,
            None,
            &crate::config::MachineConfig::load_lenient(),
        )
    }

    pub fn native() -> Self {
        Self::new(Some(RoomAccounts::default()), None, ambient_env())
    }

    fn resolve_login(&self, kind: &AgentKind, name: &LoginName) -> Option<ProviderLogin> {
        let selected = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.select(kind, name).ok());
        if name.is_default() {
            Some(selected.unwrap_or_else(|| ProviderLogin::default_for(kind.clone())))
        } else {
            selected
        }
    }

    pub fn default_login(&self, kind: &str) -> Option<ProviderLogin> {
        let kind = AgentKind::new_unchecked(kind);
        let name = self.selection.as_ref()?.name(&kind).ok()?;
        self.resolve_login(&kind, &name)
    }

    pub fn default_key(&self, kind: &str) -> Option<LoginKey> {
        self.default_login(kind).map(|login| login.key())
    }

    pub(crate) fn pool(&self, login: &LoginKey) -> LoginKey {
        self.catalog
            .as_ref()
            .map_or_else(|| login.clone(), |catalog| catalog.pool(login))
    }

    pub fn env(&self, login: &ProviderLogin) -> BTreeMap<String, String> {
        if login.is_default()
            && let Some(catalog) = &self.catalog
        {
            return login.env(&catalog.native_ambient(login.kind(), &self.ambient));
        }
        login.env(&self.ambient)
    }
}

pub fn room_account(
    record: &Path,
    machine: &crate::config::MachineConfig,
    kind: &AgentKind,
) -> Result<ProviderLogin, RoomLoginErr> {
    room_accounts(record, None, machine)?.login(kind, &machine.accounts)
}

fn native_home(kind: &AgentKind, home: Option<&Path>) -> Option<PathBuf> {
    let adapter = crate::agents::find_definition(kind.as_str())?;
    let env = home
        .map(|home| BTreeMap::from([("HOME".to_owned(), home.to_string_lossy().into_owned())]))
        .unwrap_or_default();
    adapter.config_home(&env)
}

#[cfg(test)]
mod tests;
