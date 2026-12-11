//! Typed launch draft for `rimz agents launch`: a query lexed as POSIX shell words (`$'…'`
//! included), parsed through the real launch grammar, rendered back as one canonical command,
//! and previewed as the single agent it resolves to. The palette's entry into the launch
//! grammar (`cli/AGENTS.md`, "Command boundaries").

use std::borrow::Cow;
use std::fmt::{self, Write as _};
use std::path::Path;
use std::sync::OnceLock;

use clap::{ArgAction, CommandFactory, FromArgMatches};

use super::{AgentLaunchArgs, AgentsSubcmd, LaunchOverrideArgs, explain, launch_resolve};
use crate::cli::{Cli, Subcmd, try_parse_cli_matches_from};

/// Clap argument ids [`LaunchDraft::argv`] renders in fixed slots. Every other argument given
/// on the command line is carried in typed order by `extras`.
const MODELED_ARG_IDS: &[&str] = &[
    "spec",
    "prompt",
    "prompt_flag",
    "model",
    "tier",
    "harness",
    "effort",
    "fast",
    "no_fast",
    "ask",
    "auto_approve",
    "yolo",
    "worktree",
    "from_trunk",
    "cwd",
    "name",
    "new_tab",
    "new_pane",
    "bg",
    "passthrough",
];

/// Parsed, palette-runnable `rimz agents launch` command, preserving absent vs explicit
/// flags and unmodelled launch flags in typed order.
#[derive(Debug, PartialEq)]
pub(in crate::cli) struct LaunchDraft {
    args: Box<AgentLaunchArgs>,
    extras: Vec<String>,
}

/// Outcome of parsing a launch query through the real `rimz agents launch` grammar.
#[derive(Debug, PartialEq)]
pub(in crate::cli) enum DraftParse {
    Ready(LaunchDraft),
    Pending(Pending),
    Error(String),
}

/// An incomplete query that is not yet an error while typing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Pending {
    /// The last token is a value-taking flag still waiting for its value, spelled as typed.
    Value(String),
    /// The last token is a strict prefix of a launch flag, spelled as typed.
    Flag(String),
    /// A single, double, or `$'…'` quote is still open.
    Quote,
}

/// Explicit checkout slot on a [`LaunchDraft`]: `-w [NAME]` (with optional `--from-trunk`) or
/// `--cwd <DIR>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) enum DraftPlace<'a> {
    /// `-w` / `--worktree`; an empty `name` requests a generated worktree name.
    Worktree { name: &'a str, from_trunk: bool },
    /// `--cwd <DIR>`.
    Cwd(&'a Path),
}

/// Typed borrowed view of a [`LaunchDraft`]'s modelled slots and unmodelled extra flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) struct DraftSlots<'a> {
    pub(in crate::cli) spec: &'a str,
    pub(in crate::cli) model: Option<&'a str>,
    pub(in crate::cli) tier: Option<rimz::config::tiers::ModelTier>,
    pub(in crate::cli) harness: Option<rimz::agents::Runtime>,
    pub(in crate::cli) effort: Option<&'a str>,
    pub(in crate::cli) fast: Option<bool>,
    pub(in crate::cli) mode: Option<rimz::agents::PermissionMode>,
    pub(in crate::cli) place: Option<DraftPlace<'a>>,
    pub(in crate::cli) placement: Option<rimz::launcher::placement::Placement>,
    pub(in crate::cli) bg: bool,
    pub(in crate::cli) name: Option<&'a str>,
    pub(in crate::cli) prompt: Option<&'a str>,
    pub(in crate::cli) extras: &'a [String],
}

/// One editable launch slot targeted by [`set_flag`].
///
/// Value slots (`Model`, `Tier`, `Harness`, `Effort`, `Name`, `Prompt`) take the raw value string
/// and [`set_flag`] quotes it with [`quote_word`] (using `--flag=value` for a leading hyphen).
/// Flag slots (`Fast`, `Mode`, `Place`, `Placement`, `Background`) take the slot's flags as query
/// text, written as given; callers quote any names or paths inside them with [`quote_word`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::cli) enum Slot {
    /// Tokens: `--model`. Raw value string (for example `"opus"`, `"opus[1m]"`).
    Model,
    /// Tokens: `--tier`. Raw tier name (for example `"senior"`).
    Tier,
    /// Tokens: `--harness`. Raw harness name or alias (for example `"claude"`).
    Harness,
    /// Tokens: `--effort`. Raw effort level (for example `"high"`).
    Effort,
    /// Tokens: `--fast`, `--no-fast`. Query flag text (`"--fast"` or `"--no-fast"`).
    Fast,
    /// Tokens: `--ask`, `--auto-approve`, `--yolo`. Query flag text (`"--ask"`, `"--auto-approve"`,
    /// or `"--yolo"`).
    Mode,
    /// Tokens: `-w` / `--worktree`, `--from-trunk`, `--cwd`. Query flag text (for example `"-w"`,
    /// `"-w palette-m --from-trunk"`, or `"--cwd /path"`).
    Place,
    /// Tokens: `--new-tab`, `--new-pane`. Query flag text (`"--new-tab"` or `"--new-pane"`).
    Placement,
    /// Tokens: `--bg`. Query flag text (`"--bg"`).
    Background,
    /// Tokens: `-n` / `--name`. Raw agent name (for example `"lead"`); rendered as `-n` or
    /// `--name=…` for a leading hyphen.
    Name,
    /// Tokens: `--prompt` and any positional `PROMPT` bare word. Raw prompt text; rendered as
    /// `--prompt …` (or `--prompt=…` for a leading hyphen).
    Prompt,
}

impl Slot {
    fn from_arg_id(id: &str) -> Option<Self> {
        match id {
            "model" => Some(Self::Model),
            "tier" => Some(Self::Tier),
            "harness" => Some(Self::Harness),
            "effort" => Some(Self::Effort),
            "fast" | "no_fast" => Some(Self::Fast),
            "ask" | "auto_approve" | "yolo" => Some(Self::Mode),
            "worktree" | "from_trunk" | "cwd" => Some(Self::Place),
            "new_tab" | "new_pane" => Some(Self::Placement),
            "bg" => Some(Self::Background),
            "name" => Some(Self::Name),
            "prompt" | "prompt_flag" => Some(Self::Prompt),
            _ => None,
        }
    }

    fn format_value(self, raw: &str) -> Option<String> {
        match self {
            Self::Model => Some(format_flag_value("--model", "--model", raw)),
            Self::Tier => Some(format_flag_value("--tier", "--tier", raw)),
            Self::Harness => Some(format_flag_value("--harness", "--harness", raw)),
            Self::Effort => Some(format_flag_value("--effort", "--effort", raw)),
            Self::Name => Some(format_flag_value("-n", "--name", raw)),
            Self::Prompt => Some(format_flag_value("--prompt", "--prompt", raw)),
            Self::Fast | Self::Mode | Self::Place | Self::Placement | Self::Background => {
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
        }
    }
}

/// Already-loaded inputs for [`LaunchDraft::preview`] and [`TeamDraft::preview_seat`].
#[derive(Clone, Copy)]
pub(in crate::cli) struct PreviewContext<'a> {
    pub(in crate::cli) snapshot: Option<&'a rimz::store::snapshot::SidebarSnapshot>,
    pub(in crate::cli) machine: &'a rimz::config::MachineConfig,
    pub(in crate::cli) effective: &'a rimz::config::effective::LaunchAgents,
    pub(in crate::cli) room: Option<(&'a rimz::RuntimePaths, &'a rimz::StatePaths)>,
    pub(in crate::cli) lane: Option<&'a rimz::ids::LaneName>,
    pub(in crate::cli) cwd: &'a Path,
    /// Git repository root the launch would use to classify explicit `-w <name>` worktree targets
    /// (paired with `machine.agents.worktree`); `None` outside a repo or when worktree
    /// classification is skipped.
    pub(in crate::cli) repo_root: Option<&'a Path>,
}

/// Configuration layer that selected [`PreviewAccount::login`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) enum AccountLayer {
    /// Explicit `--account <NAME>` launch flag.
    Flag,
    /// Room-level account pin.
    RoomPin,
    /// Trusted project configuration default.
    Project,
    /// Machine configuration default.
    Machine,
    /// Provider fallback (`default`).
    ProviderDefault,
}

impl From<rimz::agents::LoginSource> for AccountLayer {
    fn from(source: rimz::agents::LoginSource) -> Self {
        match source {
            rimz::agents::LoginSource::Pinned => Self::RoomPin,
            rimz::agents::LoginSource::Project => Self::Project,
            rimz::agents::LoginSource::Machine => Self::Machine,
            rimz::agents::LoginSource::Provider => Self::ProviderDefault,
        }
    }
}

/// Prospective account that will run a previewed agent, with its selection layer and cached launch
/// availability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct PreviewAccount {
    /// Provider and login name (`provider@login`).
    pub(in crate::cli) login: rimz::ids::LoginKey,
    /// Layer that selected `login`.
    pub(in crate::cli) layer: AccountLayer,
    /// Cached availability of `login`, computed with and without `--account`.
    pub(in crate::cli) status: rimz::harness::plan::CachedAccountStatus,
    /// When the accounts cache probe behind `status` ran, if a cached login record existed.
    pub(in crate::cli) checked_at: Option<jiff::Timestamp>,
}

/// Resolved permission posture for a previewed launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct PreviewMode {
    /// Mode requested by a launch flag, profile, role, or launch default before provider
    /// remapping.
    pub(in crate::cli) requested: rimz::agents::PermissionMode,
    /// Mode the provider will actually run in after remapping (equals `requested` when supported
    /// directly).
    pub(in crate::cli) effective: rimz::agents::PermissionMode,
    /// Where `requested` came from (`Flag(..)`, `Profile(..)`, `Role(..)`, or a kind base);
    /// `None` when the provider default applies.
    pub(in crate::cli) source: Option<rimz::harness::spec::TuningSource>,
}

/// Effective fast-mode state of a previewed launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) enum PreviewFastState {
    /// Fast mode will be enabled for this launch.
    On,
    /// Fast mode is supported on this provider and will be off.
    Off,
    /// This provider does not support RimZ's fast launch switch (`not on <provider>`).
    Unsupported,
}

/// Resolved fast-mode outcome and provenance for a previewed launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct PreviewFast {
    /// Whether fast mode is on, off, or unsupported on [`ResolutionPreview::provider`].
    pub(in crate::cli) state: PreviewFastState,
    /// Where the fast setting came from (`Flag("--fast")`, `Flag("--no-fast")`, `Profile(..)`,
    /// `Role(..)`, `Target(..)`, or a kind base); `None` when unset or unsupported.
    pub(in crate::cli) source: Option<rimz::harness::spec::TuningSource>,
}

/// One warning surfaced by [`LaunchDraft::preview`] or [`TeamDraft::preview_seat`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum PreviewWarning {
    /// Warning emitted by the shared launch finalizer.
    Finalize(rimz::harness::plan::LaunchFinalizeWarning),
    /// The resolved final account is logged out, rate-limited, or at its spend cap in local caches.
    AccountUnavailable {
        /// Account that will run the agent (`provider@login`).
        login: rimz::ids::LoginKey,
        /// Cached reason the account is unavailable (`LoggedOut`, `Exhausted`, or `DailyCap`).
        reason: rimz::agents::TierSkipReason,
        /// When the accounts cache last checked `login`, if known.
        checked_at: Option<jiff::Timestamp>,
    },
    /// The model catalog marks the resolved effort as accepted by RimZ yet possibly refused by the
    /// model at runtime.
    ModelMayRefuseEffort {
        /// Resolved model spelling shown to the user.
        model: String,
        /// Resolved effort level that the model may refuse.
        effort: String,
    },
}

impl PreviewWarning {
    /// Form row this warning applies to, or `None` when it names no row and belongs in the plan
    /// view's overflow count.
    pub(in crate::cli) fn row(&self) -> Option<rimz::harness::plan::WarningRow> {
        match self {
            Self::Finalize(warning) => warning.row(),
            Self::AccountUnavailable { .. } => Some(rimz::harness::plan::WarningRow::Account),
            Self::ModelMayRefuseEffort { .. } => Some(rimz::harness::plan::WarningRow::Effort),
        }
    }

    /// Short one-line summary for the palette warning list evaluated against `now` (used for
    /// relative ages in cached-account warnings), or `None` when the warning renders no row-list
    /// entry.
    pub(in crate::cli) fn short(&self, now: jiff::Timestamp) -> Option<String> {
        let _ = now;
        match self {
            Self::Finalize(warning) => warning.short(),
            Self::AccountUnavailable { .. } | Self::ModelMayRefuseEffort { .. } => None,
        }
    }
}

impl fmt::Display for PreviewWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Finalize(warning) => write!(formatter, "{warning}"),
            Self::AccountUnavailable { login, reason, .. } => {
                write!(formatter, "warning: {login}: {reason}")
            }
            Self::ModelMayRefuseEffort { model, effort } => {
                write!(formatter, "warning: {model} may refuse effort {effort}")
            }
        }
    }
}

/// Failure producing a [`ResolutionPreview`], splitting refusals that block launch from preview
/// failures where the launch itself may still succeed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(in crate::cli) enum PreviewError {
    /// The shared launch resolver refused this draft; a real launch would refuse with the same
    /// message.
    #[error("{0}")]
    Refused(String),
    /// Resolution failed without proving the launch would refuse (for example an I/O error or
    /// unreadable preview-only cache); the caller may warn and still allow launching.
    #[error("{0}")]
    Failed(String),
}

/// Single-seat resolution preview produced without sandbox preflight, plan compilation, or I/O
/// writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct ResolutionPreview {
    pub(in crate::cli) provider: rimz::ids::AgentKind,
    pub(in crate::cli) model: Option<String>,
    /// Where [`Self::model`] came from (`Flag("--model")`, `Flag("--tier")`, `Profile(..)`,
    /// `Role(..)`, or a kind base); `None` when the provider default applies or no model is set.
    pub(in crate::cli) model_source: Option<rimz::harness::spec::TuningSource>,
    pub(in crate::cli) tier: Option<rimz::agents::TierStamp>,
    pub(in crate::cli) effort: Option<String>,
    pub(in crate::cli) effort_source: Option<rimz::harness::spec::TuningSource>,
    /// Effort level originally requested when the resolver lowered or dropped it (for example
    /// `"max"` when lowered to `"xhigh"`); `None` when the requested effort ran unchanged or no
    /// effort was requested.
    pub(in crate::cli) effort_asked: Option<String>,
    /// Prospective account that will run the agent, its selection layer, and its cached status;
    /// `None` when no room context was provided or the account could not be read.
    pub(in crate::cli) account: Option<PreviewAccount>,
    /// Resolved permission mode (requested, effective, and source); `None` when unset.
    pub(in crate::cli) mode: Option<PreviewMode>,
    /// Resolved fast-mode state (`On`, `Off`, or `Unsupported`) and provenance; `None` when
    /// unknown.
    pub(in crate::cli) fast: Option<PreviewFast>,
    /// Classification of an explicit `-w <name>` target (`New`, `Managed`, or `Unmanaged`);
    /// `None` when the draft does not name a worktree or [`PreviewContext::repo_root`] is `None`.
    pub(in crate::cli) place: Option<rimz::worktree::WorktreeClass>,
    pub(in crate::cli) warnings: Vec<PreviewWarning>,
}

/// Lexing failure reported alongside partial token spans from [`lex_spanned`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum LexError {
    UnclosedQuote,
    TrailingBackslash,
    InteriorNul,
}

impl LaunchDraft {
    /// Parse a launch query (optionally prefixed with `rimz agents [launch]`) through the real
    /// `rimz agents launch` clap grammar.
    pub(in crate::cli) fn parse(query: &str) -> DraftParse {
        let lexed = lex_spanned(query);
        if let Some(err) = lexed.error {
            return match err {
                LexError::UnclosedQuote => DraftParse::Pending(Pending::Quote),
                LexError::TrailingBackslash => DraftParse::Error("trailing backslash".to_owned()),
                LexError::InteriorNul => DraftParse::Error("NUL byte is not allowed".to_owned()),
            };
        }
        let words = lexed.words;
        let tail = &words[launch_prefix_len(&words)..];
        let argv = ["rimz", "agents", "launch"]
            .into_iter()
            .chain(tail.iter().map(AsRef::as_ref));

        let built = cli_command();
        let launch_cmd = launch_subcommand(built);
        let scanned = scan_launch_tokens(&words, false, launch_cmd);
        if has_mid_query_lone_hyphen(&words, &scanned) {
            return DraftParse::Error("- is not a launch flag".to_owned());
        }
        let pending_flag = trailing_strict_flag_prefix(&words, &scanned, launch_cmd);

        let mut matches = match try_parse_cli_matches_from(built.clone(), argv) {
            Ok(matches) => matches,
            Err(err) => {
                return classify_clap_error(err, built, launch_cmd, tail, pending_flag);
            }
        };
        if let Some(flag) = pending_flag {
            return DraftParse::Pending(Pending::Flag(flag.to_owned()));
        }

        let extras = matches
            .subcommand_matches("agents")
            .and_then(|agents| agents.subcommand_matches("launch"))
            .map(|launch| extract_unmodelled_flags(launch_cmd, launch))
            .unwrap_or_default();

        let cli = match Cli::from_arg_matches_mut(&mut matches) {
            Ok(cli) => cli,
            Err(err) => {
                return classify_clap_error(err, built, launch_cmd, tail, pending_flag);
            }
        };

        if let Some(flag) = cli.global.first_set_flag() {
            return DraftParse::Error(format!(
                "{flag} cannot run from the palette; run it in a shell"
            ));
        }

        let Some(Subcmd::Agents(agents)) = cli.subcommand else {
            return DraftParse::Error("query did not parse as a launch".to_owned());
        };
        let Some(AgentsSubcmd::Launch(args)) = agents.command else {
            return DraftParse::Error("query did not parse as a launch".to_owned());
        };

        if let Some(refusal) = popup_refusal(&args) {
            return DraftParse::Error(refusal.to_owned());
        }

        DraftParse::Ready(Self { args, extras })
    }

    /// Typed borrowed view of every modelled slot and the unmodelled extra flags.
    pub(in crate::cli) fn slots(&self) -> DraftSlots<'_> {
        let mode = if self.args.overrides.ask {
            Some(rimz::agents::PermissionMode::Ask)
        } else if self.args.overrides.auto_approve {
            Some(rimz::agents::PermissionMode::AutoApprove)
        } else if self.args.overrides.yolo {
            Some(rimz::agents::PermissionMode::Yolo)
        } else {
            None
        };
        let place = if let Some(name) = self.args.cohort.worktree.as_deref() {
            Some(DraftPlace::Worktree {
                name,
                from_trunk: self.args.from_trunk,
            })
        } else {
            self.args.cwd.as_deref().map(DraftPlace::Cwd)
        };
        let placement = if self.args.cohort.new_tab {
            Some(rimz::launcher::placement::Placement::NewTab)
        } else if self.args.new_pane {
            Some(rimz::launcher::placement::Placement::NewPane)
        } else {
            None
        };

        DraftSlots {
            spec: self.spec(),
            model: self.args.overrides.model.as_deref(),
            tier: self.args.overrides.tier,
            harness: self.args.overrides.harness,
            effort: self.args.overrides.effort.as_deref(),
            fast: self.args.overrides.fast_override(),
            mode,
            place,
            placement,
            bg: self.args.cohort.bg,
            name: self.args.name.as_deref(),
            prompt: self.args.prompt(),
            extras: &self.extras,
        }
    }

    /// Canonical argv starting at `agents`, unquoted. The order is fixed so the same draft
    /// always reads the same: spec, `--model` or `--tier`, `--harness`, `--effort`, fast,
    /// permission mode, where (`-w` then `--from-trunk`, or `--cwd`), `-n`, placement then
    /// `--bg`, every other flag as typed, `--prompt` last among the flags so they stay readable
    /// when the line is cut, then the `--` passthrough. A value starting with `-` takes the `=`
    /// form so the grammar reads it back as a value.
    pub(in crate::cli) fn argv(&self) -> Vec<String> {
        let slots = self.slots();
        let mut argv = vec![
            "agents".to_owned(),
            "launch".to_owned(),
            slots.spec.to_owned(),
        ];

        if let Some(model) = slots.model {
            push_flag_value(&mut argv, "--model", model, false);
        } else if let Some(tier) = slots.tier {
            argv.push("--tier".to_owned());
            argv.push(tier.to_string());
        }

        // The typed value keeps no alias, so an alias renders as the runtime's own name.
        if let Some(harness) = slots.harness {
            argv.push("--harness".to_owned());
            argv.push(harness.name().to_owned());
        }

        if let Some(effort) = slots.effort {
            push_flag_value(&mut argv, "--effort", effort, false);
        }

        match slots.fast {
            Some(true) => argv.push("--fast".to_owned()),
            Some(false) => argv.push("--no-fast".to_owned()),
            None => {}
        }

        match slots.mode {
            Some(rimz::agents::PermissionMode::Ask) => argv.push("--ask".to_owned()),
            Some(rimz::agents::PermissionMode::AutoApprove) => {
                argv.push("--auto-approve".to_owned());
            }
            Some(rimz::agents::PermissionMode::Yolo) => argv.push("--yolo".to_owned()),
            Some(rimz::agents::PermissionMode::Auto | rimz::agents::PermissionMode::Plan)
            | None => {}
        }

        match slots.place {
            Some(DraftPlace::Worktree { name, from_trunk }) => {
                if name.is_empty() {
                    argv.push("-w".to_owned());
                } else if name.starts_with('-') {
                    argv.push(format!("--worktree={name}"));
                } else {
                    argv.push("-w".to_owned());
                    argv.push(name.to_owned());
                }
                if from_trunk {
                    argv.push("--from-trunk".to_owned());
                }
            }
            Some(DraftPlace::Cwd(cwd)) => {
                push_flag_value(&mut argv, "--cwd", &cwd.to_string_lossy(), false);
            }
            None => {}
        }

        if let Some(name) = slots.name {
            if name.starts_with('-') {
                argv.push(format!("--name={name}"));
            } else {
                argv.push("-n".to_owned());
                argv.push(name.to_owned());
            }
        }

        match slots.placement {
            Some(rimz::launcher::placement::Placement::NewTab) => {
                argv.push("--new-tab".to_owned());
            }
            Some(rimz::launcher::placement::Placement::NewPane) => {
                argv.push("--new-pane".to_owned());
            }
            Some(rimz::launcher::placement::Placement::SamePane) | None => {}
        }
        if slots.bg {
            argv.push("--bg".to_owned());
        }

        argv.extend(slots.extras.iter().cloned());

        if let Some(prompt) = slots.prompt {
            push_flag_value(&mut argv, "--prompt", prompt, false);
        }

        if !self.args.overrides.passthrough.is_empty() {
            argv.push("--".to_owned());
            argv.extend(self.args.overrides.passthrough.iter().cloned());
        }

        argv
    }

    /// Copy-pasteable `rimz agents launch …` shell command line quoted for bash and zsh.
    pub(in crate::cli) fn command_line(&self) -> String {
        let mut line = String::from("rimz");
        for arg in self.argv() {
            line.push(' ');
            line.push_str(&quote_word(&arg));
        }
        line
    }

    /// Canonical argv starting at `agents` (`["agents", "explain", ...]`), unquoted, for
    /// `rimz agents explain`: this draft's launch argv minus flags that do not affect a plan
    /// (where, name, open/placement/bg, prompt, and cohort-only flags).
    pub(in crate::cli) fn explain_argv(&self) -> Vec<String> {
        vec![
            "agents".to_owned(),
            "explain".to_owned(),
            self.spec().to_owned(),
        ]
    }

    /// The one agent this draft resolves to, through the shared layout resolver with the inputs
    /// the launch itself passes, so a refusal here is one the launch would raise.
    pub(in crate::cli) fn preview(
        &self,
        ctx: &PreviewContext<'_>,
    ) -> std::result::Result<ResolutionPreview, PreviewError> {
        let _ = ctx.repo_root;
        let to_preview_err = |err: anyhow::Error| PreviewError::Refused(err.to_string());
        let spec = self.spec();
        let scope = if self.args.subagent_profile {
            rimz::harness::plan::check_subagent_profile_spec(
                ctx.effective,
                &ctx.machine.agents.commands,
                Some(spec),
                rimz::harness::plan::EmbeddedAdmission::None,
            )
            .map_err(to_preview_err)?;
            rimz::config::effective::ProfileScope::Subagents
        } else {
            rimz::config::effective::ProfileScope::Agents
        };
        let channel_lane = self
            .args
            .cohort
            .channel
            .as_deref()
            .map(rimz::ids::LaneName::dashed);
        let lane = channel_lane
            .as_ref()
            .or(ctx.lane)
            .filter(|_| !self.args.subagent_profile);

        let overrides = overrides_with_cwd(&self.args.overrides, ctx.cwd);
        let finalized = launch_resolve::resolve_finalized_layout(
            ctx.snapshot,
            ctx.machine,
            ctx.effective,
            scope,
            Some(spec),
            self.args.prompt(),
            &overrides,
            self.args.cohort.budget,
            self.args.max_turns,
            lane,
            self.args.name.is_some(),
            ctx.room,
            rimz::harness::plan::EmbeddedAdmission::None,
        )
        .map_err(to_preview_err)?;
        let cell =
            explain::single_agent_cell(&finalized.resolved.layout, spec, "preview describes")
                .map_err(to_preview_err)?;
        let effort = cell.launch.effort.clone();
        // Match `ExplainReport::new`: a tuning source applies only while its value is planned.
        let effort_source = cell.tuning.effort.clone().filter(|_| effort.is_some());

        Ok(ResolutionPreview {
            provider: cell.kind.clone(),
            model: cell.launch.model.clone(),
            model_source: None,
            tier: cell.launch.tier.as_deref().cloned(),
            effort,
            effort_source,
            effort_asked: None,
            account: None,
            mode: None,
            fast: None,
            place: None,
            warnings: finalized
                .warnings
                .into_iter()
                .map(PreviewWarning::Finalize)
                .collect(),
        })
    }

    fn spec(&self) -> &str {
        self.args
            .spec
            .as_deref()
            .expect("required launch-spec group guarantees a spec on every Ready draft")
    }
}

/// Parsed, palette-runnable `rimz teams launch` command, preserving absent vs explicit team flags
/// and unmodelled cohort (`also`) flags in typed order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct TeamDraft {
    team: String,
    lane: Option<String>,
    place: Option<String>,
    bg: bool,
    prompt: Option<String>,
    extras: Vec<String>,
}

/// Outcome of parsing a team launch query through the real `rimz teams launch` grammar.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::cli) enum TeamDraftParse {
    Ready(TeamDraft),
    Pending(Pending),
    Error(String),
}

/// Typed borrowed view of a [`TeamDraft`]'s modelled slots and unmodelled extra (`also`) flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::cli) struct TeamDraftSlots<'a> {
    /// Configured team name (before any `#lane` suffix).
    pub(in crate::cli) team: &'a str,
    /// Explicit `#lane` suffix attached to `TEAM#LANE`, if any.
    pub(in crate::cli) lane: Option<&'a str>,
    /// Explicit `-w` / `--worktree` name; `Some("")` requests a generated worktree name, and
    /// `None` launches in the room checkout (or under [`Self::lane`] / `--channel`).
    pub(in crate::cli) place: Option<&'a str>,
    /// Whether `--bg` (stay here without focusing the new team tab) was set.
    pub(in crate::cli) bg: bool,
    /// Positional prompt delivered to the team's configured leader, if set.
    pub(in crate::cli) prompt: Option<&'a str>,
    /// Unmodelled `rimz teams launch` flags (`--budget`, `--timeout`, `--isolation`, `--report`,
    /// `--description`, `--existing`, `--channel`, `--new-tab`) in typed order.
    pub(in crate::cli) extras: &'a [String],
}

/// One editable team-launch slot targeted by [`set_team_flag`].
///
/// `Prompt` takes raw prompt text and [`set_team_flag`] quotes it with [`quote_word`].
/// `Place` and `Background` take query flag text (`"-w"`, `"-w feat"`, or `"--bg"`), written as
/// given, matching [`Slot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::cli) enum TeamSlot {
    /// Tokens: `-w` / `--worktree` (and any `#lane` suffix on the team name). Query flag text.
    Place,
    /// Tokens: `--bg`. Query flag text (`"--bg"`).
    Background,
    /// Positional `PROMPT` delivered to the team's leader. Raw prompt text.
    Prompt,
}

/// One configured seat of a team, returned by [`TeamDraft::seats`] from config alone (no layout
/// resolution or I/O).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct TeamSeat {
    /// Role name within the team (for example `"coder"`).
    pub(in crate::cli) role: String,
    /// Whether this seat is the team's leader (receives the team's prompt).
    pub(in crate::cli) is_leader: bool,
}

impl TeamDraft {
    /// Parse a team launch query (optionally prefixed with `rimz teams [launch]`) through the real
    /// `rimz teams launch` clap grammar. Global flags and `--continue` are refused as in
    /// [`LaunchDraft::parse`], and per-agent flags refuse with the team-specific explanation.
    pub(in crate::cli) fn parse(query: &str) -> TeamDraftParse {
        let _ = query;
        TeamDraftParse::Error("team draft parsing is not implemented yet".to_owned())
    }

    /// Typed borrowed view of every modelled team slot and unmodelled extra (`also`) flags.
    pub(in crate::cli) fn slots(&self) -> TeamDraftSlots<'_> {
        TeamDraftSlots {
            team: &self.team,
            lane: self.lane.as_deref(),
            place: self.place.as_deref(),
            bg: self.bg,
            prompt: self.prompt.as_deref(),
            extras: &self.extras,
        }
    }

    /// Canonical argv starting at `teams` (`["teams", "launch", ...]`), unquoted.
    pub(in crate::cli) fn argv(&self) -> Vec<String> {
        vec!["teams".to_owned(), "launch".to_owned(), self.team.clone()]
    }

    /// Copy-pasteable `rimz teams launch …` shell command line quoted for bash and zsh.
    pub(in crate::cli) fn command_line(&self) -> String {
        let mut line = String::from("rimz");
        for arg in self.argv() {
            line.push(' ');
            line.push_str(&quote_word(&arg));
        }
        line
    }

    /// Configured seats of this team in definition order, with the leader marked; reads only
    /// config from `ctx.effective.teams` without resolving layouts or performing I/O.
    pub(in crate::cli) fn seats(&self, ctx: &PreviewContext<'_>) -> Vec<TeamSeat> {
        let _ = ctx;
        Vec::new()
    }

    /// Resolve one seat (`<team>.<role>`) through the shared single-agent preview pipeline.
    pub(in crate::cli) fn preview_seat(
        &self,
        role: &str,
        ctx: &PreviewContext<'_>,
    ) -> std::result::Result<ResolutionPreview, PreviewError> {
        let _ = (role, ctx);
        Err(PreviewError::Failed(
            "team seat preview is not implemented yet".to_owned(),
        ))
    }

    /// Canonical argv starting at `agents` (`["agents", "explain", "<team>.<role>", ...]`),
    /// unquoted, for explaining one seat of this team with plan-relevant flags carried on this
    /// draft.
    pub(in crate::cli) fn seat_explain_argv(&self, role: &str) -> Vec<String> {
        vec![
            "agents".to_owned(),
            "explain".to_owned(),
            format!("{}.{role}", self.team),
        ]
    }
}

/// Replace, append, or remove `slot`'s tokens in a team launch `query` while preserving every
/// byte outside `slot`'s own tokens, matching [`set_flag`]'s editing contract for
/// `rimz teams launch`.
pub(in crate::cli) fn set_team_flag(query: &str, slot: TeamSlot, value: Option<&str>) -> String {
    let _ = (slot, value);
    query.to_owned()
}

/// Resolve relative prompt-file paths against `cwd` before calling the layout resolver. Absolute
/// paths stay unchanged so `sandbox::map_caller_path` keeps the launch's own reading.
fn overrides_with_cwd<'a>(
    overrides: &'a LaunchOverrideArgs,
    cwd: &Path,
) -> Cow<'a, LaunchOverrideArgs> {
    let needs_resolve = overrides
        .system_prompt_file
        .as_deref()
        .is_some_and(Path::is_relative)
        || overrides
            .append_system_prompt_files
            .iter()
            .any(|path| path.is_relative());
    if !needs_resolve {
        return Cow::Borrowed(overrides);
    }
    let mut resolved = overrides.clone();
    if let Some(path) = resolved.system_prompt_file.as_mut()
        && path.is_relative()
    {
        *path = cwd.join(&*path);
    }
    for path in &mut resolved.append_system_prompt_files {
        if path.is_relative() {
            *path = cwd.join(&*path);
        }
    }
    Cow::Owned(resolved)
}

fn cli_command() -> &'static clap::Command {
    static CMD: OnceLock<clap::Command> = OnceLock::new();
    CMD.get_or_init(|| {
        let mut cmd = <Cli as CommandFactory>::command().color(clap::ColorChoice::Never);
        cmd.build();
        cmd
    })
}

fn launch_subcommand(cli: &clap::Command) -> &clap::Command {
    cli.find_subcommand("agents")
        .and_then(|agents| agents.find_subcommand("launch"))
        .expect("Cli defines `agents launch`")
}

fn launch_prefix_len<T: AsRef<str>>(words: &[T]) -> usize {
    match words {
        [first, second, third, ..]
            if first.as_ref() == "rimz"
                && second.as_ref() == "agents"
                && third.as_ref() == "launch" =>
        {
            3
        }
        [first, second, ..] if first.as_ref() == "rimz" && second.as_ref() == "agents" => 2,
        _ => 0,
    }
}

fn popup_refusal(args: &AgentLaunchArgs) -> Option<&'static str> {
    if args.print {
        return Some("-p starts a supervised run; run it in a shell");
    }
    if args.stay == Some(rimz::harness::block::Stay::TurnEnd) {
        return Some("--stay false starts a supervised run; run it in a shell");
    }
    if args.stdin {
        return Some("--stdin cannot run from the palette; run it in a shell");
    }
    if args.input_format.is_some() {
        return Some("--input-format cannot run from the palette; run it in a shell");
    }
    if args.resume.is_some() {
        return Some("--resume cannot run from the palette; run it in a shell");
    }
    if args.cohort.continue_cohort {
        return Some("--continue cannot run from the palette; run it in a shell");
    }
    if args.keep {
        return Some("--keep cannot run from the palette; run it in a shell");
    }
    if args.max_turns.is_some() {
        return Some("--max-turns cannot run from the palette; run it in a shell");
    }
    None
}

fn push_flag_value(argv: &mut Vec<String>, flag: &str, value: &str, require_equals: bool) {
    if require_equals || value.starts_with('-') {
        argv.push(format!("{flag}={value}"));
    } else {
        argv.push(flag.to_owned());
        argv.push(value.to_owned());
    }
}

fn format_flag_value(flag: &str, long_flag: &str, value: &str) -> String {
    if value.starts_with('-') {
        quote_word(&format!("{long_flag}={value}"))
    } else {
        format!("{flag} {}", quote_word(value))
    }
}

fn extract_unmodelled_flags(
    launch_cmd: &clap::Command,
    launch_matches: &clap::ArgMatches,
) -> Vec<String> {
    let mut entries: Vec<(usize, Vec<String>)> = Vec::new();
    for id in launch_matches.ids() {
        if launch_matches.value_source(id.as_str()) != Some(clap::parser::ValueSource::CommandLine)
        {
            continue;
        }
        if MODELED_ARG_IDS.contains(&id.as_str()) {
            continue;
        }
        let Some(arg) = launch_cmd.get_arguments().find(|arg| arg.get_id() == id) else {
            continue;
        };
        let Some(flag) = arg
            .get_long()
            .map(|long| format!("--{long}"))
            .or_else(|| arg.get_short().map(|short| format!("-{short}")))
        else {
            continue;
        };

        match arg.get_action() {
            ArgAction::SetTrue | ArgAction::SetFalse => {
                let index = launch_matches.index_of(id.as_str()).unwrap_or(usize::MAX);
                entries.push((index, vec![flag]));
            }
            ArgAction::Count => {
                let indices: Vec<usize> = launch_matches
                    .indices_of(id.as_str())
                    .into_iter()
                    .flatten()
                    .collect();
                for index in indices {
                    entries.push((index, vec![flag.clone()]));
                }
            }
            ArgAction::Set | ArgAction::Append => {
                let Some(occurrences) = launch_matches.get_raw_occurrences(id.as_str()) else {
                    continue;
                };
                let mut indices = launch_matches.indices_of(id.as_str()).into_iter().flatten();
                let require_equals = arg.is_require_equals_set();
                for occ in occurrences {
                    let values: Vec<String> =
                        occ.map(|raw| raw.to_string_lossy().into_owned()).collect();
                    let first_index = indices.next().unwrap_or(usize::MAX);
                    for _ in 1..values.len() {
                        let _ = indices.next();
                    }
                    let mut words = Vec::with_capacity(values.len() + 1);
                    match values.as_slice() {
                        [] => words.push(flag.clone()),
                        [value] => push_flag_value(&mut words, &flag, value, require_equals),
                        [first, rest @ ..] => {
                            push_flag_value(&mut words, &flag, first, require_equals);
                            words.extend(rest.iter().cloned());
                        }
                    }
                    entries.push((first_index, words));
                }
            }
            _ => {}
        }
    }
    entries.sort_by_key(|(index, _)| *index);
    entries.into_iter().flat_map(|(_, words)| words).collect()
}

fn classify_clap_error(
    err: clap::Error,
    built: &clap::Command,
    launch_cmd: &clap::Command,
    tail: &[SpannedWord],
    pending_flag: Option<&str>,
) -> DraftParse {
    match classify_clap_error_raw(err, built, launch_cmd, tail, pending_flag) {
        DraftParse::Error(message) => DraftParse::Error(escape_control_chars(&message)),
        other => other,
    }
}

fn classify_clap_error_raw(
    err: clap::Error,
    built: &clap::Command,
    launch_cmd: &clap::Command,
    tail: &[SpannedWord],
    pending_flag: Option<&str>,
) -> DraftParse {
    use clap::error::{ContextKind, ContextValue, ErrorKind};

    match err.kind() {
        ErrorKind::DisplayHelp => {
            let token = if tail.iter().any(|word| word.word == "-h") {
                "-h"
            } else {
                "--help"
            };
            DraftParse::Error(format!("{token} is not a launch flag"))
        }
        ErrorKind::UnknownArgument => {
            let Some(ContextValue::String(invalid_arg)) = err.get(ContextKind::InvalidArg) else {
                return DraftParse::Error(flatten_clap_error(&err));
            };
            if pending_flag == Some(invalid_arg.as_str())
                && !matches!(
                    reparse_prefix(built, tail),
                    Some(Err(prefix_err))
                        if prefix_err.kind() == ErrorKind::UnknownArgument
                            && matches!(
                                prefix_err.get(ContextKind::InvalidArg),
                                Some(ContextValue::String(prior)) if prior == invalid_arg
                            )
                )
            {
                return DraftParse::Pending(Pending::Flag(invalid_arg.clone()));
            }
            // Hidden retired flags (`--from-pr`, `--fresh`, `--detach`) carry replacement tips
            // through `UnknownArgumentValueParser::suggest`; clap populates `InvalidArg` with the
            // arg's display label, whereas an unknown flag carries the user's raw token.
            let is_retired_hidden = launch_cmd
                .get_arguments()
                .any(|arg| arg.is_hide_set() && arg.to_string() == *invalid_arg);
            if is_retired_hidden {
                return DraftParse::Error(flatten_clap_error(&err));
            }
            if !invalid_arg.starts_with('-') {
                return DraftParse::Error(
                    "quote a prompt of several words, or press ⇧⇥".to_owned(),
                );
            }
            let suggestion = match err.get(ContextKind::SuggestedArg) {
                Some(ContextValue::String(suggested)) => Some(suggested.as_str()),
                Some(ContextValue::Strings(suggested)) => suggested.first().map(String::as_str),
                _ => None,
            };
            let msg = match suggestion {
                Some(suggested) => {
                    format!("{invalid_arg} is not a launch flag: did you mean {suggested}?")
                }
                None => format!("{invalid_arg} is not a launch flag"),
            };
            DraftParse::Error(msg)
        }
        ErrorKind::ArgumentConflict => {
            if let Some(flag) = pending_flag
                && !matches!(
                    reparse_prefix(built, tail),
                    Some(Err(prefix_err)) if prefix_err.kind() == ErrorKind::ArgumentConflict
                )
            {
                return DraftParse::Pending(Pending::Flag(flag.to_owned()));
            }
            let invalid = context_arg_label(err.get(ContextKind::InvalidArg));
            let prior = context_arg_label(err.get(ContextKind::PriorArg));
            match (invalid, prior) {
                (Some(invalid), Some(prior)) if invalid != prior => {
                    DraftParse::Error(format!("{invalid} and {prior} conflict: keep one"))
                }
                _ => DraftParse::Error(flatten_clap_error(&err)),
            }
        }
        ErrorKind::MissingRequiredArgument => {
            if let Some(flag) = pending_flag {
                return DraftParse::Pending(Pending::Flag(flag.to_owned()));
            }
            DraftParse::Error(flatten_clap_error(&err))
        }
        ErrorKind::InvalidValue => {
            // A missing value reads as an empty one, with or without a list of valid values.
            if let Some(flag) = missing_value_flag(&err) {
                if let Some(typed) = trailing_flag_matching(built, launch_cmd, flag, tail) {
                    return DraftParse::Pending(Pending::Value(typed.to_owned()));
                }
                return DraftParse::Error(format!("{flag} needs a value"));
            }

            let invalid_arg = match err.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(arg)) => Some(arg.as_str()),
                _ => None,
            };
            let invalid_val = match err.get(ContextKind::InvalidValue) {
                Some(ContextValue::String(val)) => Some(val.as_str()),
                _ => None,
            };
            let valid_values = match err.get(ContextKind::ValidValue) {
                Some(ContextValue::Strings(vals)) if !vals.is_empty() => Some(vals.as_slice()),
                _ => None,
            };

            if let (Some(arg_label), Some(val), Some(valid)) =
                (invalid_arg, invalid_val, valid_values)
            {
                let flag = strip_value_placeholder(arg_label);
                return DraftParse::Error(format!(
                    "{flag}: '{val}' is not one of {}",
                    valid.join(", ")
                ));
            }

            DraftParse::Error(flatten_clap_error(&err))
        }
        ErrorKind::ValueValidation => {
            let invalid_arg = match err.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(arg)) => Some(strip_value_placeholder(arg)),
                _ => None,
            };
            let invalid_val = match err.get(ContextKind::InvalidValue) {
                Some(ContextValue::String(val)) => Some(val.as_str()),
                _ => None,
            };
            let reason =
                std::error::Error::source(&err).map(|src| collapse_whitespace(&src.to_string()));
            if let Some(flag) = invalid_arg
                && is_hidden_arg(launch_cmd, flag)
            {
                return DraftParse::Error(reason.unwrap_or_else(|| flatten_clap_error(&err)));
            }
            match (invalid_arg, invalid_val, reason) {
                (Some(flag), Some(val), Some(reason)) if !reason.is_empty() => {
                    DraftParse::Error(format!("{flag}: '{val}': {reason}"))
                }
                _ => DraftParse::Error(flatten_clap_error(&err)),
            }
        }
        _ => DraftParse::Error(flatten_clap_error(&err)),
    }
}

fn missing_value_flag(err: &clap::Error) -> Option<&str> {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    if err.kind() != ErrorKind::InvalidValue {
        return None;
    }
    let Some(ContextValue::String(val)) = err.get(ContextKind::InvalidValue) else {
        return None;
    };
    if !val.is_empty() {
        return None;
    }
    match err.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(arg)) => Some(strip_value_placeholder(arg)),
        _ => None,
    }
}

fn escape_control_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    out
}

fn find_arg_by_flag<'a>(cmd: &'a clap::Command, flag: &str) -> Option<&'a clap::Arg> {
    if let Some(long) = flag.strip_prefix("--") {
        cmd.get_arguments().find(|arg| arg.get_long() == Some(long))
    } else if let Some(short) = flag.strip_prefix('-')
        && short.chars().count() == 1
    {
        let ch = short.chars().next()?;
        cmd.get_arguments().find(|arg| arg.get_short() == Some(ch))
    } else {
        None
    }
}

fn is_hidden_arg(cmd: &clap::Command, flag: &str) -> bool {
    find_arg_by_flag(cmd, flag).is_some_and(clap::Arg::is_hide_set)
}

fn is_launch_flag_arg(arg: &clap::Arg) -> bool {
    !arg.is_hide_set()
        && !matches!(
            arg.get_action(),
            ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version
        )
}

/// Whether `token` starts with `-` and is a strict prefix of a visible launch flag spelling on
/// `cmd` (long or short; `-` and `--` included). Any complete flag spelling on `cmd` returns
/// `false` so it parses as itself even when it is also a prefix of another flag.
fn is_strict_flag_prefix(cmd: &clap::Command, token: &str) -> bool {
    if token == "-" {
        return cmd.get_arguments().any(|arg| {
            is_launch_flag_arg(arg) && (arg.get_long().is_some() || arg.get_short().is_some())
        });
    }
    let Some(rest) = token.strip_prefix("--") else {
        return false;
    };
    if find_arg_by_flag(cmd, token).is_some() {
        return false;
    }
    let mut has_strict = false;
    for long in cmd
        .get_arguments()
        .filter(|arg| is_launch_flag_arg(arg))
        .filter_map(clap::Arg::get_long_and_visible_aliases)
        .flatten()
    {
        if rest == long {
            return false;
        }
        if long.starts_with(rest) {
            has_strict = true;
        }
    }
    has_strict
}

/// Whether any non-final unquoted token in flag position (not consumed as a flag's value and not
/// after `--`) is a standalone `-`.
fn has_mid_query_lone_hyphen(words: &[SpannedWord], scanned: &ScannedLaunch) -> bool {
    let Some(last_idx) = words.len().checked_sub(1) else {
        return false;
    };
    scanned.items.iter().any(|item| {
        item.first_idx == item.last_idx
            && item.first_idx < last_idx
            && words[item.first_idx].word == "-"
            && !words[item.first_idx].quoted
    })
}

/// Return the final token of `words` when it sits in flag position (not a flag's value, not after
/// an earlier `--` separator, and not following a dangling value-taking flag) and is a strict
/// prefix of a visible launch flag spelling.
fn trailing_strict_flag_prefix<'a>(
    words: &'a [SpannedWord],
    scanned: &ScannedLaunch,
    launch_cmd: &clap::Command,
) -> Option<&'a str> {
    if words.len() <= launch_prefix_len(words) {
        return None;
    }
    let last_idx = words.len() - 1;
    let last = &words[last_idx];
    let last_word = last.word.as_str();
    if last.quoted && last_word == "-" {
        return None;
    }
    if !is_strict_flag_prefix(launch_cmd, last_word) {
        return None;
    }
    let in_flag_position = if scanned.passthrough_idx == Some(last_idx) {
        !scanned
            .items
            .last()
            .is_some_and(|item| item.dangling_value_flag)
    } else if scanned.passthrough_idx.is_some() {
        false
    } else {
        match scanned.items.as_slice() {
            [.., prev, last] => {
                last.first_idx == last_idx && last.last_idx == last_idx && !prev.dangling_value_flag
            }
            [last] => last.first_idx == last_idx && last.last_idx == last_idx,
            [] => false,
        }
    };
    in_flag_position.then_some(last_word)
}

fn reparse_prefix(
    built: &clap::Command,
    tail: &[SpannedWord],
) -> Option<std::result::Result<clap::ArgMatches, clap::Error>> {
    let (_, prefix) = tail.split_last()?;
    let prefix_argv = ["rimz", "agents", "launch"]
        .into_iter()
        .chain(prefix.iter().map(AsRef::as_ref));
    Some(try_parse_cli_matches_from(built.clone(), prefix_argv))
}

/// Return the final token of `tail` as typed when it is the token missing a value for
/// `canonical_flag`: it spells that flag (bare or with a trailing `=`), and re-parsing without it
/// no longer fails with a missing value for the same flag.
fn trailing_flag_matching<'a>(
    built: &clap::Command,
    launch_cmd: &clap::Command,
    canonical_flag: &str,
    tail: &'a [SpannedWord],
) -> Option<&'a str> {
    let last = tail.last()?.word.as_str();
    let expected = find_arg_by_flag(launch_cmd, canonical_flag)?;
    let bare = last.strip_suffix('=').unwrap_or(last);
    let actual = find_arg_by_flag(launch_cmd, bare)?;
    if expected.get_id() != actual.get_id() {
        return None;
    }
    if let Some(Err(err)) = reparse_prefix(built, tail)
        && let Some(prefix_flag) = missing_value_flag(&err)
        && find_arg_by_flag(launch_cmd, prefix_flag).map(clap::Arg::get_id)
            == Some(expected.get_id())
    {
        return None;
    }
    Some(last)
}

/// The flag of a clap argument label such as `--model <MODEL>` or `--report[=<true|false>]`.
fn strip_value_placeholder(label: &str) -> &str {
    label
        .split(|ch: char| ch.is_whitespace() || ch == '[' || ch == '=')
        .next()
        .unwrap_or(label)
}

fn context_arg_label(value: Option<&clap::error::ContextValue>) -> Option<String> {
    use clap::error::ContextValue;
    match value {
        Some(ContextValue::String(text)) => Some(strip_value_placeholder(text).to_owned()),
        Some(ContextValue::Strings(list)) if !list.is_empty() => Some(
            list.iter()
                .map(|item| strip_value_placeholder(item))
                .collect::<Vec<_>>()
                .join(", "),
        ),
        _ => None,
    }
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn flatten_clap_error(err: &clap::Error) -> String {
    let rendered = err.render().to_string();
    let mut parts: Vec<String> = Vec::new();
    let mut pending_colon = false;
    for raw_line in rendered.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("Usage:") || trimmed.starts_with("For more information") {
            break;
        }
        let cleaned = trimmed
            .strip_prefix("error: ")
            .or_else(|| trimmed.strip_prefix("tip: "))
            .unwrap_or(trimmed);
        if pending_colon && let Some(prev) = parts.last_mut() {
            prev.push(' ');
            prev.push_str(cleaned);
            pending_colon = false;
        } else {
            pending_colon = cleaned.ends_with(':');
            parts.push(cleaned.to_owned());
        }
    }
    if parts.is_empty() {
        collapse_whitespace(&rendered)
    } else {
        parts.join("; ")
    }
}

/// One shell-lexed word from [`lex_spanned`] together with its byte span in the source query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct SpannedWord {
    /// Decoded word text after stripping quotes and escapes.
    pub(in crate::cli) word: String,
    /// Inclusive byte offset where this word starts in the input.
    pub(in crate::cli) start: usize,
    /// Exclusive byte offset where this word ends in the input.
    pub(in crate::cli) end: usize,
    /// True only when a standalone trailing `\` (not attached to a word) ended the input.
    standalone_backslash: bool,
    quoted: bool,
}

impl AsRef<str> for SpannedWord {
    fn as_ref(&self) -> &str {
        &self.word
    }
}

/// Tokenized words and any lexing error returned by [`lex_spanned`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct SpannedLex {
    /// Lexed words in input order, including any trailing unterminated piece on error.
    pub(in crate::cli) words: Vec<SpannedWord>,
    /// Lexing error encountered at the end of the input, if any.
    pub(in crate::cli) error: Option<LexError>,
    unterminated: bool,
}

/// POSIX shell word lexer with `$'…'` ANSI-C quoting and literal word-leading `#`, returning each
/// word with its byte span in `input`. On an open quote or trailing backslash, the unterminated
/// trailing piece is recorded as the final entry with `end == input.len()` alongside `error`.
pub(in crate::cli) fn lex_spanned(input: &str) -> SpannedLex {
    enum State {
        Unquoted,
        SingleQuote,
        DoubleQuote,
        AnsiCQuote,
    }

    let finish_unterminated = |mut words: Vec<SpannedWord>,
                               word: String,
                               start: usize,
                               standalone_backslash: bool,
                               quoted: bool,
                               error: LexError| {
        words.push(SpannedWord {
            word,
            start,
            end: input.len(),
            standalone_backslash,
            quoted,
        });
        SpannedLex {
            words,
            error: Some(error),
            unterminated: true,
        }
    };

    let mut words = Vec::new();
    let mut current = String::new();
    let mut word_start: Option<usize> = None;
    let mut word_end = 0;
    let mut word_quoted = false;
    let mut state = State::Unquoted;
    let mut has_interior_nul = input.contains('\0');
    let mut chars = input.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        match state {
            State::Unquoted => match ch {
                ' ' | '\t' | '\n' | '\r' => {
                    if let Some(start) = word_start.take() {
                        words.push(SpannedWord {
                            word: std::mem::take(&mut current),
                            start,
                            end: word_end,
                            standalone_backslash: false,
                            quoted: std::mem::take(&mut word_quoted),
                        });
                    }
                }
                '\'' => {
                    word_start.get_or_insert(idx);
                    word_end = idx + 1;
                    word_quoted = true;
                    state = State::SingleQuote;
                }
                '"' => {
                    word_start.get_or_insert(idx);
                    word_end = idx + 1;
                    word_quoted = true;
                    state = State::DoubleQuote;
                }
                '$' if chars.peek().is_some_and(|&(_, next)| next == '\'') => {
                    let (quote_idx, _) = chars.next().expect("peeked single quote");
                    word_start.get_or_insert(idx);
                    word_end = quote_idx + 1;
                    word_quoted = true;
                    state = State::AnsiCQuote;
                }
                '\\' => match chars.next() {
                    Some((nl_idx, '\n')) => {
                        if word_start.is_some() {
                            word_end = nl_idx + 1;
                        }
                    }
                    Some((esc_idx, escaped)) => {
                        word_start.get_or_insert(idx);
                        word_end = esc_idx + escaped.len_utf8();
                        word_quoted = true;
                        current.push(escaped);
                    }
                    None => {
                        return finish_unterminated(
                            words,
                            current,
                            word_start.unwrap_or(idx),
                            word_start.is_none(),
                            word_quoted,
                            if has_interior_nul {
                                LexError::InteriorNul
                            } else {
                                LexError::TrailingBackslash
                            },
                        );
                    }
                },
                other => {
                    word_start.get_or_insert(idx);
                    word_end = idx + other.len_utf8();
                    current.push(other);
                }
            },
            State::SingleQuote => {
                word_end = idx + ch.len_utf8();
                if ch == '\'' {
                    state = State::Unquoted;
                } else {
                    current.push(ch);
                }
            }
            State::DoubleQuote => match ch {
                '"' => {
                    word_end = idx + 1;
                    state = State::Unquoted;
                }
                '\\' => match chars.next() {
                    Some((nl_idx, '\n')) => {
                        word_end = nl_idx + 1;
                    }
                    Some((esc_idx, escaped @ ('"' | '\\' | '$' | '`'))) => {
                        word_end = esc_idx + escaped.len_utf8();
                        current.push(escaped);
                    }
                    Some((esc_idx, other)) => {
                        word_end = esc_idx + other.len_utf8();
                        current.push('\\');
                        current.push(other);
                    }
                    None => break,
                },
                other => {
                    word_end = idx + other.len_utf8();
                    current.push(other);
                }
            },
            State::AnsiCQuote => match ch {
                '\'' => {
                    word_end = idx + 1;
                    has_interior_nul |= current.contains('\0');
                    state = State::Unquoted;
                }
                '\\' => match chars.next() {
                    Some((_, '\\')) => current.push('\\'),
                    Some((_, '\'')) => current.push('\''),
                    Some((_, '"')) => current.push('"'),
                    Some((_, '?')) => current.push('?'),
                    Some((_, 'a')) => current.push('\x07'),
                    Some((_, 'b')) => current.push('\x08'),
                    Some((_, 'e' | 'E')) => current.push('\x1b'),
                    Some((_, 'f')) => current.push('\x0c'),
                    Some((_, 'n')) => current.push('\n'),
                    Some((_, 'r')) => current.push('\r'),
                    Some((_, 't')) => current.push('\t'),
                    Some((_, 'v')) => current.push('\x0b'),
                    Some((_, 'x')) => match take_radix_digits(&mut chars, 16, 2) {
                        Some(byte) => current.push(char::from(byte as u8)),
                        None => {
                            current.push('\\');
                            current.push('x');
                        }
                    },
                    Some((_, d @ '0'..='7')) => {
                        let mut value = u32::from(d as u8 - b'0');
                        for _ in 0..2 {
                            let Some(&(_, next @ '0'..='7')) = chars.peek() else {
                                break;
                            };
                            let _ = chars.next();
                            value = value * 8 + u32::from(next as u8 - b'0');
                        }
                        current.push(char::from((value & 0xff) as u8));
                    }
                    Some((_, esc @ ('u' | 'U'))) => {
                        let max = if esc == 'u' { 4 } else { 8 };
                        match take_radix_digits(&mut chars, 16, max) {
                            Some(code) => {
                                current.push(
                                    char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER),
                                );
                            }
                            None => {
                                current.push('\\');
                                current.push(esc);
                            }
                        }
                    }
                    Some((_, 'c')) => match chars.peek().copied() {
                        None => break,
                        Some((_, '\'')) => {
                            current.push('\\');
                            current.push('c');
                        }
                        Some((_, next)) => {
                            let _ = chars.next();
                            if next == '\\' && chars.peek().is_some_and(|&(_, ch)| ch == '\\') {
                                let _ = chars.next();
                            }
                            let byte = if next == '?' {
                                0x7f
                            } else {
                                ((next as u32) & 0x1f) as u8
                            };
                            current.push(char::from(byte));
                        }
                    },
                    Some((_, other)) => {
                        current.push('\\');
                        current.push(other);
                    }
                    None => break,
                },
                other => current.push(other),
            },
        }
    }

    match state {
        State::Unquoted => {
            if let Some(start) = word_start {
                words.push(SpannedWord {
                    word: current,
                    start,
                    end: word_end,
                    standalone_backslash: false,
                    quoted: word_quoted,
                });
            }
            SpannedLex {
                words,
                error: has_interior_nul.then_some(LexError::InteriorNul),
                unterminated: false,
            }
        }
        State::SingleQuote | State::DoubleQuote | State::AnsiCQuote => {
            let start = word_start.expect("quote state sets word_start");
            let error = if has_interior_nul {
                LexError::InteriorNul
            } else {
                LexError::UnclosedQuote
            };
            finish_unterminated(words, current, start, false, true, error)
        }
    }
}

/// POSIX shell word lexer with `$'…'` ANSI-C quoting and literal word-leading `#`.
#[cfg(test)]
fn lex(input: &str) -> std::result::Result<Vec<String>, LexError> {
    let lexed = lex_spanned(input);
    if let Some(err) = lexed.error {
        return Err(err);
    }
    Ok(lexed.words.into_iter().map(|token| token.word).collect())
}

fn take_radix_digits(
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    radix: u32,
    max: usize,
) -> Option<u32> {
    let mut value = 0u32;
    let mut count = 0;
    while count < max {
        let Some(&(_, ch)) = chars.peek() else {
            break;
        };
        let Some(digit) = ch.to_digit(radix) else {
            break;
        };
        let _ = chars.next();
        value = value * radix + digit;
        count += 1;
    }
    (count > 0).then_some(value)
}

fn is_value_token(word: &str) -> bool {
    word == "-" || !word.starts_with('-')
}

fn arg_value_bounds(arg: &clap::Arg) -> (usize, usize) {
    if let Some(range) = arg.get_num_args() {
        (range.min_values(), range.max_values())
    } else if arg.get_action().takes_values() {
        (1, 1)
    } else {
        (0, 0)
    }
}

fn match_flag_token<'a>(cmd: &'a clap::Command, word: &str) -> Option<(&'a clap::Arg, bool)> {
    if word.starts_with("--") {
        let (flag, inline) = match word.split_once('=') {
            Some((flag, _)) => (flag, true),
            None => (word, false),
        };
        return find_arg_by_flag(cmd, flag).map(|arg| (arg, inline));
    }
    let rest = word.strip_prefix('-')?;
    let short = rest.chars().next()?;
    let arg = cmd
        .get_arguments()
        .find(|arg| arg.get_short() == Some(short))?;
    let tail = &rest[short.len_utf8()..];
    if tail.is_empty() {
        return Some((arg, false));
    }
    let (_, max_values) = arg_value_bounds(arg);
    if max_values > 0 && (!arg.is_require_equals_set() || tail.starts_with('=')) {
        return Some((arg, true));
    }
    None
}

struct ScannedItem {
    first_idx: usize,
    last_idx: usize,
    slot: Option<Slot>,
    dangling_value_flag: bool,
    bare_worktree: bool,
    unterminated: bool,
}

struct ScannedLaunch {
    items: Vec<ScannedItem>,
    passthrough_idx: Option<usize>,
}

/// Partition the launch tail (after any `rimz agents [launch]` prefix and before any `--`
/// separator) into logical flag/positional items using `launch_cmd`'s argument table.
fn scan_launch_tokens(
    words: &[SpannedWord],
    has_lex_error: bool,
    launch_cmd: &clap::Command,
) -> ScannedLaunch {
    let prefix_len = launch_prefix_len(words);
    let last_word_idx = words.len().saturating_sub(1);
    let is_unterminated = |idx: usize| has_lex_error && idx == last_word_idx;

    let mut items = Vec::new();
    let mut passthrough_idx = None;
    let mut seen_spec = false;
    let mut i = prefix_len;

    while i < words.len() {
        let token = &words[i];
        let word = token.word.as_str();

        if word == "--" {
            passthrough_idx = Some(i);
            break;
        }

        if word == "-" && !token.quoted {
            items.push(ScannedItem {
                first_idx: i,
                last_idx: i,
                slot: None,
                dangling_value_flag: false,
                bare_worktree: false,
                unterminated: is_unterminated(i),
            });
            i += 1;
            continue;
        }

        if word != "-" && word.starts_with('-') {
            if let Some((arg, has_inline_value)) = match_flag_token(launch_cmd, word) {
                let slot = Slot::from_arg_id(arg.get_id().as_str());
                let (min_values, max_values) = arg_value_bounds(arg);
                let mut consumed = 0;
                if !has_inline_value && !arg.is_require_equals_set() {
                    while consumed < max_values
                        && i + 1 + consumed < words.len()
                        && !words[i + 1 + consumed].standalone_backslash
                        && (arg.is_allow_hyphen_values_set()
                            || is_value_token(&words[i + 1 + consumed].word))
                    {
                        consumed += 1;
                    }
                }
                let last_idx = i + consumed;
                let dangling_value_flag =
                    !has_inline_value && consumed < min_values && !arg.is_require_equals_set();
                // `--worktree` (`-w`) is the only visible, non-`require_equals`, popup-allowed
                // launch flag with an optional value (`--report` requires `=`, `--resume` is
                // refused by the popup, and retired flags are hidden).
                let bare_worktree = arg.get_id() == "worktree"
                    && !has_inline_value
                    && !arg.is_require_equals_set()
                    && min_values == 0
                    && consumed < max_values;
                items.push(ScannedItem {
                    first_idx: i,
                    last_idx,
                    slot,
                    dangling_value_flag,
                    bare_worktree,
                    unterminated: is_unterminated(last_idx),
                });
                i = last_idx + 1;
            } else {
                items.push(ScannedItem {
                    first_idx: i,
                    last_idx: i,
                    slot: None,
                    dangling_value_flag: false,
                    bare_worktree: false,
                    unterminated: is_unterminated(i),
                });
                i += 1;
            }
            continue;
        }

        // Unprefixed: only token 0 is the filter word; prefixed command line: first positional.
        let slot = if token.standalone_backslash {
            None
        } else if !seen_spec && (prefix_len > 0 || i == 0) {
            seen_spec = true;
            None
        } else {
            Some(Slot::Prompt)
        };
        items.push(ScannedItem {
            first_idx: i,
            last_idx: i,
            slot,
            dangling_value_flag: false,
            bare_worktree: false,
            unterminated: is_unterminated(i),
        });
        i += 1;
    }

    ScannedLaunch {
        items,
        passthrough_idx,
    }
}

/// When `Slot::Place` ends on a bare `-w` or `--worktree` immediately before a value-shaped token
/// (for example a positional prompt), spell it `--worktree=` so clap does not swallow that token
/// as the worktree name.
fn guard_bare_worktree(text: &mut String) {
    let lexed = lex_spanned(text);
    if lexed.error.is_some() {
        return;
    }
    let Some(last) = lexed.words.last() else {
        return;
    };
    if last.word == "-w" || last.word == "--worktree" {
        text.replace_range(last.start..last.end, "--worktree=");
    }
}

/// Replace, append, or remove `slot`'s tokens in `query` while preserving every byte outside
/// `slot`'s own tokens, with two exceptions: the one separator added on append or taken on
/// removal, and a surviving bare `-w`/`--worktree` that a removal leaves next to a value-shaped
/// word, which is respelled `--worktree=` so it does not take that word as its name.
///
/// Works on any query, including pending, erroring, and `rimz agents [launch]`-prefixed queries.
/// With `Some`, replaces the first occurrence of `slot` in place and removes duplicates, or
/// appends before any `--` passthrough separator (and before any trailing unterminated token or
/// dangling value-taking flag). With `None`, removes all occurrences of `slot`.
pub(in crate::cli) fn set_flag(query: &str, slot: Slot, value: Option<&str>) -> String {
    let lexed = lex_spanned(query);
    let words = &lexed.words;
    let launch_cmd = launch_subcommand(cli_command());
    let scanned = scan_launch_tokens(words, lexed.unterminated, launch_cmd);

    let replacement = value.and_then(|raw| slot.format_value(raw));
    let matched: Vec<usize> = scanned
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| (item.slot == Some(slot)).then_some(idx))
        .collect();

    if matched.is_empty() {
        let Some(mut text) = replacement else {
            return query.to_owned();
        };
        let mut item_end = scanned.items.len();
        while item_end > 0
            && (scanned.items[item_end - 1].unterminated
                || scanned.items[item_end - 1].dangling_value_flag)
        {
            item_end -= 1;
        }
        let insert_before = if item_end < scanned.items.len() {
            scanned.items[item_end].first_idx
        } else {
            scanned.passthrough_idx.unwrap_or(words.len())
        };
        if slot == Slot::Place
            && insert_before < words.len()
            && !words[insert_before].standalone_backslash
            && is_value_token(&words[insert_before].word)
        {
            guard_bare_worktree(&mut text);
        }
        return if insert_before > 0 {
            let pos = words[insert_before - 1].end;
            format!("{} {text}{}", &query[..pos], &query[pos..])
        } else if !words.is_empty() {
            let pos = words[0].start;
            format!("{}{text} {}", &query[..pos], &query[pos..])
        } else {
            format!("{query}{text}")
        };
    }

    let remove_start = usize::from(replacement.is_some());
    let mut survives = vec![true; words.len()];
    for &item_idx in &matched[remove_start..] {
        let item = &scanned.items[item_idx];
        for slot_survives in &mut survives[item.first_idx..=item.last_idx] {
            *slot_survives = false;
        }
    }

    let mut edits: Vec<(usize, usize, String)> = Vec::with_capacity(matched.len());
    let replaced_item_idx = replacement.as_ref().map(|_| matched[0]);
    if let Some(mut text) = replacement {
        let first = &scanned.items[matched[0]];
        if slot == Slot::Place
            && let Some(next_idx) = ((first.last_idx + 1)..words.len()).find(|&idx| survives[idx])
            && !words[next_idx].standalone_backslash
            && is_value_token(&words[next_idx].word)
        {
            guard_bare_worktree(&mut text);
        }
        edits.push((
            words[first.first_idx].start,
            words[first.last_idx].end,
            text,
        ));
    }

    // After the cuts are known, any surviving bare `-w`/`--worktree` directly followed by a
    // surviving value-shaped word that a cut made adjacent is respelled `--worktree=` so clap
    // keeps it as a generated worktree instead of consuming the neighbour.
    for (item_idx, item) in scanned.items.iter().enumerate() {
        if replaced_item_idx == Some(item_idx) || !survives[item.first_idx] || !item.bare_worktree {
            continue;
        }
        if let Some(next_idx) = ((item.last_idx + 1)..words.len()).find(|&idx| survives[idx])
            && next_idx > item.last_idx + 1
            && !words[next_idx].standalone_backslash
            && is_value_token(&words[next_idx].word)
        {
            edits.push((
                words[item.first_idx].start,
                words[item.last_idx].end,
                "--worktree=".to_owned(),
            ));
        }
    }

    for &item_idx in &matched[remove_start..] {
        let item = &scanned.items[item_idx];
        let has_surviving_before = survives[..item.first_idx].iter().any(|&s| s);
        let (cut_start, cut_end) = if has_surviving_before {
            (words[item.first_idx - 1].end, words[item.last_idx].end)
        } else if item.last_idx + 1 < words.len() {
            (words[item.first_idx].start, words[item.last_idx + 1].start)
        } else {
            (words[item.first_idx].start, words[item.last_idx].end)
        };
        edits.push((cut_start, cut_end, String::new()));
    }

    edits.sort_by_key(|&(start, end, _)| (start, end));

    let mut out = String::with_capacity(query.len());
    let mut cursor = 0;
    for (start, end, text) in edits {
        out.push_str(&query[cursor..start]);
        out.push_str(&text);
        cursor = end;
    }
    out.push_str(&query[cursor..]);
    out
}

fn is_bare_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
        )
}

/// `#` (comment) is special only as a word's first character. `=` (zsh's `=command` path) is
/// special as a word's first character and, under zsh's `MAGIC_EQUAL_SUBST`, right after the
/// word's first `=` or any `:` following that `=`, so `a==ls`, `a=b:=ls`, and `--flag=-x:=ls` are
/// quoted. `~` is never bare because bash expands it after `=` in assignment-shaped arguments and
/// `MAGIC_EQUAL_SUBST` expands it after any `=`.
fn is_bare_word(word: &str) -> bool {
    let bytes = word.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    let command_after_first_equals = word
        .split_once('=')
        .is_some_and(|(_, after)| after.starts_with('=') || after.contains(":="));
    is_bare_byte(first)
        && first != b'='
        && !command_after_first_equals
        && rest.iter().all(|&byte| is_bare_byte(byte) || byte == b'#')
}

fn is_flag_prefix(prefix: &str) -> bool {
    let Some(rest) = prefix
        .strip_prefix("--")
        .or_else(|| prefix.strip_prefix('-'))
    else {
        return false;
    };
    !rest.is_empty()
        && rest.as_bytes()[0].is_ascii_alphanumeric()
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Quote one argv word so the line pastes into bash and zsh: bare where no shell would change
/// it, single-quoted otherwise, and `$'…'` when it holds an ASCII control character so the line
/// stays one line and carries no raw control bytes.
pub(in crate::cli) fn quote_word(word: &str) -> String {
    if let Some((flag, value)) = word.split_once('=')
        && is_flag_prefix(flag)
    {
        return format!("{flag}={}", quote_value(value, true));
    }
    quote_value(word, false)
}

fn quote_value(value: &str, after_equals: bool) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    if is_bare_word(value) && !(after_equals && value.contains(":=")) {
        return value.to_owned();
    }
    if value.bytes().any(|byte| byte.is_ascii_control()) {
        let mut out = String::with_capacity(value.len() + 3);
        out.push_str("$'");
        for ch in value.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\'' => out.push_str("\\'"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                ch if ch.is_ascii_control() => {
                    let _ = write!(out, "\\x{:02x}", ch as u8);
                }
                other => out.push(other),
            }
        }
        out.push('\'');
        return out;
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests;
