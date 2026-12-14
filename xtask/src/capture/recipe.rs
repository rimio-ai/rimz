use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recipe {
    pub(crate) adapter: String,
    pub(crate) display_name: String,
    pub(crate) citation_doc: String,
    #[serde(default)]
    pub(crate) default_citation_anchors: Vec<String>,
    #[serde(default)]
    pub(crate) dry_run_only: bool,
    pub(crate) binary: BinarySpec,
    pub(crate) isolation: IsolationSpec,
    pub(crate) credentials: CredentialsSpec,
    pub(crate) hooks: HooksSpec,
    pub(crate) drive: DriveSpec,
    pub(crate) builder: BuilderSpec,
    #[serde(default)]
    pub(crate) scenarios: Vec<ScenarioRecipe>,
    #[serde(default)]
    pub(crate) skip: Vec<SkipRecipe>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BinarySpec {
    pub(crate) program: String,
    #[serde(default)]
    pub(crate) search_paths: Vec<String>,
    #[serde(default = "default_version_args")]
    pub(crate) version_args: Vec<String>,
    #[serde(default)]
    pub(crate) engine_program: Option<String>,
    #[serde(default)]
    pub(crate) engine_version_args: Vec<String>,
}

fn default_version_args() -> Vec<String> {
    vec!["--version".to_owned()]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScratchRootKind {
    #[default]
    Tmp,
    NonTmp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PathRoot {
    #[default]
    ProviderHome,
    Home,
    Workspace,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeedFileSpec {
    #[serde(default)]
    pub(crate) root: PathRoot,
    pub(crate) path: String,
    pub(crate) content: String,
    #[serde(default)]
    pub(crate) mode: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IsolationSpec {
    #[serde(default)]
    pub(crate) provider_home_rel: Option<String>,
    #[serde(default)]
    pub(crate) provider_home_env: Option<String>,
    #[serde(default)]
    pub(crate) scratch_root: ScratchRootKind,
    #[serde(default)]
    pub(crate) base_env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) unset_env: Vec<String>,
    #[serde(default)]
    pub(crate) init_git: bool,
    #[serde(default)]
    pub(crate) seed_files: Vec<SeedFileSpec>,
    #[serde(default)]
    pub(crate) trust_file: Option<TrustFileSpec>,
    #[serde(default)]
    pub(crate) config_root: PathRoot,
    #[serde(default)]
    pub(crate) config_path: Option<String>,
    #[serde(default)]
    pub(crate) real_home_leak_dirs: Vec<String>,
    #[serde(default)]
    pub(crate) leak_ignore_dirs: Vec<String>,
    #[serde(default)]
    pub(crate) leak_ignore_files: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TrustFileSpec {
    #[serde(default)]
    pub(crate) root: PathRoot,
    pub(crate) path: String,
    pub(crate) template: String,
    #[serde(default)]
    pub(crate) mode: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CredentialMode {
    #[default]
    None,
    EnvPathInPlace,
    SqliteCredentialScrubRefresh,
    CopyFile,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CredentialsSpec {
    #[serde(default)]
    pub(crate) env_var: Option<String>,
    #[serde(default)]
    pub(crate) mode: CredentialMode,
    #[serde(default)]
    pub(crate) target_env: Option<String>,
    #[serde(default)]
    pub(crate) db_rel_path: Option<String>,
    #[serde(default)]
    pub(crate) init_commands: Vec<Vec<String>>,
    #[serde(default)]
    pub(crate) table: Option<String>,
    #[serde(default)]
    pub(crate) scrub_json_fields: Vec<String>,
    #[serde(default)]
    pub(crate) scrub_placeholder: Option<String>,
    #[serde(default)]
    pub(crate) dest_root: PathRoot,
    #[serde(default)]
    pub(crate) dest_rel_path: Option<String>,
    #[serde(default)]
    pub(crate) forbid_rotation: bool,
    #[serde(default = "default_true")]
    pub(crate) forbid_logout: bool,
    #[serde(default)]
    pub(crate) forbidden_scratch_files: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HookRouteKind {
    #[default]
    None,
    PathShim,
    RimzBinEnv,
    IngressTail,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SnapshotFileKind {
    #[default]
    File,
    Transcript,
    SessionFile,
    Sqlite,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SnapshotSpec {
    #[serde(default)]
    pub(crate) root: PathRoot,
    pub(crate) glob: String,
    #[serde(default)]
    pub(crate) kind: SnapshotFileKind,
    #[serde(default)]
    pub(crate) credential: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HooksSpec {
    #[serde(default)]
    pub(crate) install_command: Vec<String>,
    #[serde(default)]
    pub(crate) route: HookRouteKind,
    #[serde(default)]
    pub(crate) forward_to_rimz: bool,
    #[serde(default)]
    pub(crate) extra_env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) shim_name: Option<String>,
    #[serde(default)]
    pub(crate) expected_installed_files: Vec<String>,
    #[serde(default)]
    pub(crate) snapshot_files: Vec<SnapshotSpec>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DriveSpec {
    #[serde(default = "default_cols")]
    pub(crate) cols: u16,
    #[serde(default = "default_rows")]
    pub(crate) rows: u16,
    #[serde(default)]
    pub(crate) default_args: Vec<String>,
    #[serde(default = "default_exit_hold_ms")]
    pub(crate) exit_hold_ms: u64,
    #[serde(default)]
    pub(crate) ready_hook: Option<String>,
    #[serde(default)]
    pub(crate) ready_pane: Option<String>,
    #[serde(default = "default_ready_timeout_secs")]
    pub(crate) ready_timeout_secs: u64,
    #[serde(default = "default_settle_ms")]
    pub(crate) ready_settle_ms: u64,
    #[serde(default)]
    pub(crate) quit_text: Option<String>,
    #[serde(default)]
    pub(crate) quit_keys: Vec<String>,
    #[serde(default)]
    pub(crate) dry_run_args: Option<Vec<String>>,
    #[serde(default = "default_dry_run_timeout_secs")]
    pub(crate) dry_run_timeout_secs: u64,
}

fn default_cols() -> u16 {
    120
}

fn default_rows() -> u16 {
    35
}

fn default_exit_hold_ms() -> u64 {
    1000
}

fn default_ready_timeout_secs() -> u64 {
    45
}

fn default_settle_ms() -> u64 {
    500
}

fn default_dry_run_timeout_secs() -> u64 {
    15
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TranscriptChannelKind {
    #[default]
    Transcript,
    SessionFile,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SqliteBuilderSpec {
    #[serde(default)]
    pub(crate) root: PathRoot,
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) include_tables: Vec<String>,
    #[serde(default)]
    pub(crate) credential_table: Option<String>,
    #[serde(default)]
    pub(crate) json_columns: Vec<String>,
    #[serde(default)]
    pub(crate) workspace_literal_columns: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuilderSpec {
    #[serde(default = "default_sample_workspace")]
    pub(crate) workspace: String,
    #[serde(default)]
    pub(crate) transcript_globs: Vec<String>,
    #[serde(default)]
    pub(crate) transcript_channel: TranscriptChannelKind,
    #[serde(default)]
    pub(crate) file_globs: Vec<String>,
    #[serde(default)]
    pub(crate) sqlite_files: Vec<SqliteBuilderSpec>,
    #[serde(default)]
    pub(crate) dedup_statusline: bool,
    #[serde(default)]
    pub(crate) keep_prompts: bool,
    #[serde(default)]
    pub(crate) id_prefixes: Vec<String>,
    #[serde(default)]
    pub(crate) workspace_slug_replace: bool,
    #[serde(default)]
    pub(crate) workspace_literal_fields: Vec<String>,
    #[serde(default)]
    pub(crate) provider_home_path_fields: Vec<String>,
}

fn default_sample_workspace() -> String {
    "/workspace/sample".to_owned()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScenarioMode {
    #[default]
    Tmux,
    Headless,
    StaticFiles,
    Probe,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScenarioRecipe {
    pub(crate) slug: String,
    #[serde(default = "default_true")]
    pub(crate) requires_credentials: bool,
    #[serde(default)]
    pub(crate) real_login: bool,
    #[serde(default)]
    pub(crate) mode: ScenarioMode,
    #[serde(default)]
    pub(crate) citation_anchors: Vec<String>,
    #[serde(default)]
    pub(crate) citation_note: Option<String>,
    #[serde(default)]
    pub(crate) install_hooks: Option<bool>,
    #[serde(default)]
    pub(crate) trusted: Option<bool>,
    #[serde(default)]
    pub(crate) permission_mode: Option<String>,
    #[serde(default)]
    pub(crate) scratch_root: Option<ScratchRootKind>,
    #[serde(default)]
    pub(crate) init_git: Option<bool>,
    #[serde(default)]
    pub(crate) extra_args: Vec<String>,
    #[serde(default)]
    pub(crate) replace_default_args: bool,
    #[serde(default)]
    pub(crate) extra_env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) config_append: Option<String>,
    #[serde(default)]
    pub(crate) config_json_merge: Option<toml::Value>,
    #[serde(default)]
    pub(crate) workspace_files: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) seed_files: Vec<SeedFileSpec>,
    #[serde(default)]
    pub(crate) extra_workspaces: Vec<String>,
    #[serde(default)]
    pub(crate) include_sqlite: bool,
    #[serde(default)]
    pub(crate) keep_credential: bool,
    #[serde(default)]
    pub(crate) db_workspace: Option<String>,
    #[serde(default)]
    pub(crate) other_workspace: Option<String>,
    #[serde(default)]
    pub(crate) steps: Vec<StepAction>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkipRecipe {
    pub(crate) slug: String,
    pub(crate) reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum StepAction {
    Start {
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        replace_default_args: bool,
    },
    Restart {
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        replace_default_args: bool,
    },
    RunHeadless {
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default = "default_step_timeout_secs")]
        timeout_secs: u64,
    },
    SendText {
        text: String,
        #[serde(default = "default_true")]
        submit: bool,
        #[serde(default = "default_submit_delay_ms")]
        delay_ms: u64,
        #[serde(default = "default_true")]
        record_prompt: bool,
    },
    SendKeys {
        keys: Vec<String>,
    },
    WaitHook {
        event: String,
        #[serde(default = "default_min_count")]
        min_count: usize,
        #[serde(default)]
        after_last: bool,
        #[serde(default)]
        contains: Option<String>,
        #[serde(default = "default_step_timeout_secs")]
        timeout_secs: u64,
    },
    WaitStatusline {
        #[serde(default)]
        contains: Option<String>,
        #[serde(default)]
        after_last: bool,
        #[serde(default = "default_step_timeout_secs")]
        timeout_secs: u64,
    },
    WaitPane {
        contains: String,
        #[serde(default = "default_pane_timeout_secs")]
        timeout_secs: u64,
    },
    WaitFile {
        #[serde(default)]
        root: PathRoot,
        glob: String,
        #[serde(default = "default_pane_timeout_secs")]
        timeout_secs: u64,
    },
    WaitSqlite {
        #[serde(default)]
        root: PathRoot,
        path: String,
        sql: String,
        #[serde(default = "default_pane_timeout_secs")]
        timeout_secs: u64,
    },
    WaitExit {
        #[serde(default = "default_exit_timeout_secs")]
        timeout_secs: u64,
    },
    Sleep {
        ms: u64,
    },
    Snapshot {
        label: String,
    },
    CapturePane {
        label: String,
    },
    WriteFile {
        #[serde(default)]
        root: PathRoot,
        path: String,
        content: String,
        #[serde(default)]
        mode: Option<u32>,
    },
    RemoveFile {
        #[serde(default)]
        root: PathRoot,
        path: String,
    },
    Kill {
        #[serde(default = "default_kill_signal")]
        signal: String,
    },
    HttpProbe {
        url: String,
        #[serde(default)]
        org_header: Option<String>,
        #[serde(default)]
        status_date_keys: Vec<String>,
        #[serde(default = "default_http_timeout_secs")]
        timeout_secs: u64,
    },
    SubprocessProbe {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default = "default_pane_timeout_secs")]
        timeout_secs: u64,
    },
    StageRedactedAuth {
        #[serde(default)]
        root: PathRoot,
        path: String,
        content: String,
    },
    SnapshotCredentialFreeDb {
        label: String,
    },
    TruncateAfter,
}

fn default_step_timeout_secs() -> u64 {
    90
}

fn default_pane_timeout_secs() -> u64 {
    30
}

fn default_exit_timeout_secs() -> u64 {
    20
}

fn default_submit_delay_ms() -> u64 {
    200
}

fn default_min_count() -> usize {
    1
}

fn default_kill_signal() -> String {
    "SIGKILL".to_owned()
}

fn default_http_timeout_secs() -> u64 {
    10
}

impl Recipe {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        let recipe: Self = toml::from_str(raw)?;
        recipe.validate()?;
        Ok(recipe)
    }

    pub(crate) fn load_for_adapter(root: &Path, adapter: &str) -> Result<Self> {
        let path = Self::recipes_dir(root).join(format!("{adapter}.toml"));
        let raw = std::fs::read_to_string(&path).map_err(|err| {
            anyhow::anyhow!(
                "loading capture recipe `{}` for adapter `{adapter}`: {err}",
                path.display()
            )
        })?;
        let recipe = Self::parse(&raw)
            .map_err(|err| anyhow::anyhow!("parsing `{}`: {err:#}", path.display()))?;
        if recipe.adapter != adapter {
            bail!(
                "recipe `{}` declares adapter `{}` instead of `{adapter}`",
                path.display(),
                recipe.adapter
            );
        }
        Ok(recipe)
    }

    pub(crate) fn recipes_dir(root: &Path) -> PathBuf {
        root.join("xtask/recipes")
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.adapter.is_empty()
            || !self
                .adapter
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            bail!("invalid adapter name `{}`", self.adapter);
        }
        if self.display_name.trim().is_empty() {
            bail!("recipe `display_name` must not be empty");
        }
        if self.citation_doc.trim().is_empty() {
            bail!("recipe `citation_doc` must not be empty");
        }
        if self.binary.program.trim().is_empty() {
            bail!("recipe `binary.program` must not be empty");
        }
        if self.credentials.mode != CredentialMode::None {
            if self
                .credentials
                .env_var
                .as_deref()
                .is_none_or(|v| v.trim().is_empty())
            {
                bail!("credentials.env_var must be set when credentials.mode != none");
            }
            if !self.credentials.forbid_logout {
                bail!("credentials.forbid_logout must remain true");
            }
        }
        let default_refs: Vec<&str> = self.drive.default_args.iter().map(String::as_str).collect();
        ensure_no_logout(
            self.credentials.forbid_logout,
            "drive.default_args",
            &default_refs,
        )?;
        if let Some(dry_args) = &self.drive.dry_run_args {
            let dry_refs: Vec<&str> = dry_args.iter().map(String::as_str).collect();
            ensure_no_logout(
                self.credentials.forbid_logout,
                "drive.dry_run_args",
                &dry_refs,
            )?;
        }
        if let Some(quit_text) = self.drive.quit_text.as_deref() {
            let mut quit_guard = LogoutLineGuard::new(self.credentials.forbid_logout);
            quit_guard.push_text("drive.quit_text", quit_text, true)?;
        }
        if !self.drive.quit_keys.is_empty() {
            let mut quit_guard = LogoutLineGuard::new(self.credentials.forbid_logout);
            quit_guard.push_keys("drive.quit_keys", &self.drive.quit_keys)?;
        }
        let mut seen = BTreeSet::new();
        for scenario in &self.scenarios {
            if !is_safe_slug(&scenario.slug) {
                bail!(
                    "invalid scenario slug `{}` (expected single path segment `[a-z0-9_-]+`)",
                    scenario.slug
                );
            }
            if !seen.insert(scenario.slug.as_str()) {
                bail!("duplicate scenario slug `{}`", scenario.slug);
            }
            if scenario.requires_credentials
                && !scenario.real_login
                && scenario.steps.iter().any(|step| {
                    matches!(
                        step,
                        StepAction::HttpProbe { .. } | StepAction::SubprocessProbe { .. }
                    )
                })
            {
                bail!(
                    "scenario `{}` runs a probe with requires_credentials=true and must declare real_login = true",
                    scenario.slug
                );
            }
            let extra_refs: Vec<&str> = scenario.extra_args.iter().map(String::as_str).collect();
            ensure_no_logout(
                self.credentials.forbid_logout,
                &format!("scenario `{}` extra_args", scenario.slug),
                &extra_refs,
            )?;
            let mut line_guard = LogoutLineGuard::new(self.credentials.forbid_logout);
            for step in &scenario.steps {
                match step {
                    StepAction::Kill { .. } => {
                        line_guard.reset();
                    }
                    StepAction::SendText { text, submit, .. } => {
                        line_guard.push_text(
                            &format!("scenario `{}` send_text", scenario.slug),
                            text,
                            *submit,
                        )?;
                    }
                    StepAction::SendKeys { keys } => {
                        line_guard
                            .push_keys(&format!("scenario `{}` send_keys", scenario.slug), keys)?;
                    }
                    StepAction::Start { args, .. } => {
                        line_guard.reset();
                        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        ensure_no_logout(
                            self.credentials.forbid_logout,
                            &format!("scenario `{}` start", scenario.slug),
                            &refs,
                        )?;
                    }
                    StepAction::Restart { args, .. } => {
                        line_guard.reset();
                        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        ensure_no_logout(
                            self.credentials.forbid_logout,
                            &format!("scenario `{}` restart", scenario.slug),
                            &refs,
                        )?;
                    }
                    StepAction::RunHeadless { args, .. } => {
                        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        ensure_no_logout(
                            self.credentials.forbid_logout,
                            &format!("scenario `{}` run_headless", scenario.slug),
                            &refs,
                        )?;
                    }
                    StepAction::SubprocessProbe { program, args, .. } => {
                        let mut refs = vec![program.as_str()];
                        refs.extend(args.iter().map(String::as_str));
                        ensure_no_logout(
                            self.credentials.forbid_logout,
                            &format!("scenario `{}` subprocess_probe", scenario.slug),
                            &refs,
                        )?;
                    }
                    _ => {}
                }
            }
        }
        for skip in &self.skip {
            if !is_safe_slug(&skip.slug) {
                bail!(
                    "invalid skip slug `{}` (expected single path segment `[a-z0-9_-]+`)",
                    skip.slug
                );
            }
            if skip.reason.trim().is_empty() {
                bail!("skip `{}` must include a non-empty reason", skip.slug);
            }
            if !seen.insert(skip.slug.as_str()) {
                bail!("duplicate slug `{}` in skip list", skip.slug);
            }
        }
        Ok(())
    }

    pub(crate) fn find_scenario(&self, slug: &str) -> Option<&ScenarioRecipe> {
        self.scenarios.iter().find(|s| s.slug == slug)
    }

    pub(crate) fn find_skip(&self, slug: &str) -> Option<&SkipRecipe> {
        self.skip.iter().find(|s| s.slug == slug)
    }
}

pub(crate) fn is_safe_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub(crate) fn ensure_no_logout(forbid_logout: bool, context: &str, items: &[&str]) -> Result<()> {
    if !forbid_logout {
        return Ok(());
    }
    for item in items {
        if item.to_ascii_lowercase().contains("logout") {
            bail!("{context} attempts logout while credentials.forbid_logout is true");
        }
    }
    Ok(())
}

pub(crate) struct LogoutLineGuard {
    forbid_logout: bool,
    pending: String,
}

impl LogoutLineGuard {
    pub(crate) fn new(forbid_logout: bool) -> Self {
        Self {
            forbid_logout,
            pending: String::new(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.pending.clear();
    }

    pub(crate) fn push_text(&mut self, context: &str, text: &str, submit: bool) -> Result<()> {
        if !self.forbid_logout {
            return Ok(());
        }
        let mut parts = text.split(['\r', '\n']).peekable();
        while let Some(part) = parts.next() {
            self.pending.push_str(part);
            self.check_pending(context)?;
            if parts.peek().is_some() {
                self.pending.clear();
            }
        }
        if submit {
            self.pending.clear();
        }
        Ok(())
    }

    pub(crate) fn push_keys(&mut self, context: &str, keys: &[String]) -> Result<()> {
        if !self.forbid_logout {
            return Ok(());
        }
        for key in keys {
            if key.to_ascii_lowercase().contains("logout") {
                bail!("{context} attempts logout while credentials.forbid_logout is true");
            }
            match key.as_str() {
                "Enter" | "C-m" | "C-j" => {
                    self.check_pending(context)?;
                    self.pending.clear();
                }
                "C-c" | "C-u" => {
                    self.pending.clear();
                }
                "Space" => {
                    self.pending.push(' ');
                    self.check_pending(context)?;
                }
                "BSpace" => {
                    self.pending.pop();
                }
                "Tab" | "BTab" | "Escape" | "Up" | "Down" | "Left" | "Right" => {}
                other if other.starts_with("C-") || other.starts_with("M-") => {}
                other => {
                    self.pending.push_str(other);
                    self.check_pending(context)?;
                }
            }
        }
        Ok(())
    }

    fn check_pending(&self, context: &str) -> Result<()> {
        if self.pending.to_ascii_lowercase().contains("logout") {
            bail!("{context} attempts logout while credentials.forbid_logout is true");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_in_recipes_parse_and_validate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask crate has workspace root parent");
        let dir = Recipe::recipes_dir(root);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("xtask/recipes directory must exist")
            .map(|entry| entry.expect("read dir entry").path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("toml"))
            .collect();
        files.sort();
        assert!(
            files.len() >= 2,
            "expected at least grok.toml and opencode.toml in {}",
            dir.display()
        );
        for path in files {
            let raw = std::fs::read_to_string(&path).expect("read recipe file");
            let recipe = Recipe::parse(&raw)
                .unwrap_or_else(|err| panic!("failed to parse {}: {err:#}", path.display()));
            recipe
                .validate()
                .unwrap_or_else(|err| panic!("invalid recipe {}: {err:#}", path.display()));
            assert!(
                !recipe.scenarios.is_empty(),
                "{} must define scenarios",
                path.display()
            );
        }
    }

    #[test]
    fn duplicate_slug_across_scenarios_and_skip_is_rejected() {
        let raw = r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"

[[skip]]
slug = "turn_ends"
reason = "duplicate"
"#;
        let err = Recipe::parse(raw).unwrap_err();
        assert!(
            err.to_string().contains("duplicate"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn forbid_logout_rejects_send_keys_restart_and_args() {
        for bad_fragment in [
            r#"[[scenarios]]
slug = "turn_ends"
extra_args = ["logout"]"#,
            r#"[[scenarios]]
slug = "turn_ends"
steps = [{ action = "restart", args = ["auth", "logout"] }]"#,
            r#"[[scenarios]]
slug = "turn_ends"
steps = [{ action = "send_keys", keys = ["/", "l", "o", "g", "o", "u", "t", "Enter"] }]"#,
            r#"[[scenarios]]
slug = "turn_ends"
real_login = true
steps = [{ action = "subprocess_probe", program = "demo", args = ["logout"] }]"#,
            r#"[[scenarios]]
slug = "turn_ends"
steps = [{ action = "run_headless", args = ["logout"] }]"#,
        ] {
            let raw = format!(
                r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]

[credentials]
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "env_path_in_place"
target_env = "DEMO_AUTH"
forbid_logout = true

[hooks]
route = "none"

[drive]

[builder]

{bad_fragment}
"#
            );
            let err = Recipe::parse(&raw).unwrap_err();
            assert!(
                err.to_string().to_ascii_lowercase().contains("logout"),
                "expected logout rejection for:\n{bad_fragment}\ngot: {err:#}"
            );
        }
    }

    #[test]
    fn rejects_path_traversal_scenario_and_skip_slugs() {
        for bad_slug in ["../escape", "a/b", "a\\b", "..", "."] {
            let raw = format!(
                r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "{bad_slug}"
"#
            );
            assert!(
                Recipe::parse(&raw).is_err(),
                "slug `{bad_slug}` must be rejected"
            );
        }
    }

    #[test]
    fn forbid_logout_tracks_submitted_lines_across_steps_and_resets_on_enter() {
        let wrap = |steps_toml: &str| {
            format!(
                r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]

[credentials]
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "env_path_in_place"
target_env = "DEMO_AUTH"
forbid_logout = true

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
steps = [
{steps_toml}
]
"#
            )
        };

        for bad in [
            r#"  { action = "send_text", text = "/log", submit = false },
  { action = "send_text", text = "out", submit = true },"#,
            r#"  { action = "send_keys", keys = ["/", "l", "o", "g"] },
  { action = "sleep", ms = 100 },
  { action = "send_keys", keys = ["o", "u", "t", "Enter"] },"#,
            r#"  { action = "send_text", text = "/log", submit = false },
  { action = "send_keys", keys = ["o", "u", "t", "Enter"] },"#,
        ] {
            let err = Recipe::parse(&wrap(bad)).unwrap_err();
            assert!(
                err.to_string().to_ascii_lowercase().contains("logout"),
                "split logout across steps must be rejected:\n{bad}\ngot: {err:#}"
            );
        }

        let separate_lines = r#"  { action = "send_keys", keys = ["b", "l", "o", "g", "Enter", "o", "u", "t", "p", "u", "t", "Enter"] },"#;
        Recipe::parse(&wrap(separate_lines))
            .expect("words split across Enter submit boundaries must not trigger logout guard");
    }
}
