//! Typed launch draft for `rimz agents launch`: a query lexed as POSIX shell words (`$'…'`
//! included), parsed through the real launch grammar, rendered back as one canonical command,
//! and previewed as the single agent it resolves to. The palette's entry into the launch
//! grammar (`cli/AGENTS.md`, "Command boundaries").

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::path::Path;

use clap::{ArgAction, CommandFactory, FromArgMatches};

use super::{AgentLaunchArgs, LaunchOverrideArgs, explain, launch_resolve};
use crate::cli::{GlobalFlags, rewrite_passthrough_unknown_arg_tip_for_target};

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

const TEAM_MODELED_ARG_IDS: &[&str] = &["name", "prompt", "worktree", "bg"];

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
    /// Timestamp that preview reads account availability against instead of the wall clock.
    pub(in crate::cli) now: jiff::Timestamp,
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
        match self {
            Self::Finalize(warning) => warning.short_at(now),
            Self::AccountUnavailable {
                login,
                reason,
                checked_at,
            } => Some(match reason {
                rimz::agents::TierSkipReason::LoggedOut => match checked_at {
                    Some(at) => format!(
                        "{login} is logged out (checked {} ago)",
                        rimz::theme::fmt::age_short(*at, now)
                    ),
                    None => format!("{login} is logged out"),
                },
                rimz::agents::TierSkipReason::Exhausted { until: Some(until) } => format!(
                    "{login} is out until {}",
                    rimz::theme::fmt::local_clock(*until, now, &jiff::tz::TimeZone::system())
                ),
                rimz::agents::TierSkipReason::Exhausted { until: None } => {
                    format!("{login} is exhausted")
                }
                rimz::agents::TierSkipReason::DailyCap { window, .. } => {
                    let label = if *window == Some(rimz::agents::BudgetWindow::Month) {
                        "monthly"
                    } else {
                        "daily"
                    };
                    format!("{login} is at its {label} cap")
                }
            }),
            Self::ModelMayRefuseEffort { model, effort } => {
                Some(format!("{model} may refuse effort {effort}"))
            }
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
    #[error("{reason}")]
    Failed {
        /// Short outermost error message suitable for narrow UI surfaces.
        reason: String,
        /// Remaining error chain (paths and underlying causes) when present.
        detail: Option<String>,
    },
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
    /// Effort the launch would run at without an explicit `--effort` flag (equal to
    /// [`Self::effort`] when no `--effort` is given).
    pub(in crate::cli) effort_baseline: Option<String>,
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

        with_draft_launch_command(|cmd| {
            let scanned = scan_launch_tokens(&words, false, cmd);
            if has_mid_query_lone_hyphen(&words, &scanned) {
                return DraftParse::Error("- is not a launch flag".to_owned());
            }
            let pending_flag = trailing_strict_flag_prefix(&words, &scanned, cmd);

            let mut matches = match try_parse_draft_matches(cmd, tail) {
                Ok(matches) => matches,
                Err(err) => {
                    return classify_clap_error(err, cmd, tail, pending_flag).into_draft_parse();
                }
            };
            if let Some(flag) = pending_flag {
                return DraftParse::Pending(Pending::Flag(flag.to_owned()));
            }

            let extras = extract_unmodelled_flags(cmd, &matches, MODELED_ARG_IDS);

            let parsed = match DraftLaunchCli::from_arg_matches_mut(&mut matches) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return classify_clap_error(err, cmd, tail, pending_flag).into_draft_parse();
                }
            };

            if let Some(flag) = parsed.global.first_set_flag() {
                return DraftParse::Error(format!(
                    "{flag} cannot run from the palette; run it in a shell"
                ));
            }

            let args = parsed.launch;
            if let Some(refusal) = popup_refusal(&args) {
                return DraftParse::Error(refusal.to_owned());
            }

            DraftParse::Ready(Self { args, extras })
        })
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
        let slots = self.slots();
        let mut argv = vec![
            "agents".to_owned(),
            "explain".to_owned(),
            slots.spec.to_owned(),
        ];

        if let Some(model) = slots.model {
            push_flag_value(&mut argv, "--model", model, false);
        } else if let Some(tier) = slots.tier {
            argv.push("--tier".to_owned());
            argv.push(tier.to_string());
        }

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

        if let Some(account) = &self.args.overrides.account {
            push_flag_value(&mut argv, "--account", account.as_str(), false);
        }
        if let Some(isolation) = self.args.overrides.isolation {
            argv.push("--isolation".to_owned());
            argv.push(isolation.to_string());
        }
        if let Some(path) = &self.args.overrides.system_prompt_file {
            push_flag_value(
                &mut argv,
                "--system-prompt-file",
                &path.to_string_lossy(),
                false,
            );
        }
        for path in &self.args.overrides.append_system_prompt_files {
            push_flag_value(
                &mut argv,
                "--append-system-prompt-file",
                &path.to_string_lossy(),
                false,
            );
        }
        if let Some(budget) = self.args.cohort.budget {
            argv.push("--budget".to_owned());
            match budget.window {
                rimz::agents::BudgetWindow::Day => argv.push(format!("{}/day", budget.cap_usd)),
                _ => argv.push(budget.cap_usd.to_string()),
            }
        }
        if self.args.subagent_profile {
            argv.push("--subagent-profile".to_owned());
        }

        if !self.args.overrides.passthrough.is_empty() {
            argv.push("--".to_owned());
            argv.extend(self.args.overrides.passthrough.iter().cloned());
        }

        argv
    }

    /// The one agent this draft resolves to, through the shared layout resolver with the inputs
    /// the launch itself passes, so a refusal here is one the launch would raise.
    pub(in crate::cli) fn preview(
        &self,
        ctx: &PreviewContext<'_>,
    ) -> std::result::Result<ResolutionPreview, PreviewError> {
        let spec = self.spec();
        let scope = if self.args.subagent_profile {
            rimz::harness::plan::check_subagent_profile_spec(
                ctx.effective,
                &ctx.machine.agents.commands,
                Some(spec),
                rimz::harness::plan::EmbeddedAdmission::None,
            )
            .map_err(classify_resolver_error)?;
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
        let worktree_name = match self.slots().place {
            Some(DraftPlace::Worktree { name, .. }) => Some(name),
            _ => None,
        };
        preview_single_agent(
            ctx,
            scope,
            spec,
            self.args.prompt(),
            &overrides,
            self.args.cohort.budget,
            self.args.max_turns,
            lane,
            self.args.name.is_some(),
            worktree_name,
        )
    }

    fn spec(&self) -> &str {
        self.args
            .spec
            .as_deref()
            .expect("required launch-spec group guarantees a spec on every Ready draft")
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared single-agent preview inputs mirror resolve_finalized_layout"
)]
fn preview_single_agent(
    ctx: &PreviewContext<'_>,
    scope: rimz::config::effective::ProfileScope,
    spec: &str,
    prompt: Option<&str>,
    overrides: &LaunchOverrideArgs,
    budget: Option<rimz::harness::budget::BudgetSpec>,
    max_turns: Option<u32>,
    lane: Option<&rimz::ids::LaneName>,
    enforce_name_cardinality: bool,
    worktree_name: Option<&str>,
) -> std::result::Result<ResolutionPreview, PreviewError> {
    let finalized = launch_resolve::resolve_finalized_layout_at(
        ctx.snapshot,
        ctx.machine,
        ctx.effective,
        scope,
        Some(spec),
        prompt,
        overrides,
        budget,
        max_turns,
        lane,
        enforce_name_cardinality,
        ctx.room,
        rimz::harness::plan::EmbeddedAdmission::None,
        ctx.now,
    )
    .map_err(classify_resolver_error)?;
    let cell = explain::single_agent_cell(&finalized.resolved.layout, spec, "preview describes")
        .map_err(failed_preview_error)?;

    let explicit_login = cell
        .launch
        .login
        .as_ref()
        .map(|name| {
            rimz::agents::session_login(&cell.kind, Some(name), &ctx.machine.accounts)
                .map_err(|err| PreviewError::Refused(err.to_string()))
        })
        .transpose()?;

    let model = cell.launch.model.clone();
    let model_source = cell.tuning.model.clone().filter(|_| model.is_some());
    let effort = cell.launch.effort.clone();
    let effort_source = cell.tuning.effort.clone().filter(|_| effort.is_some());
    let effort_asked = effort_asked_from_warnings(&finalized.warnings);
    let effort_baseline =
        if rimz::harness::plan::normalized_preset_value(overrides.effort.as_deref()).is_some() {
            let mut baseline_overrides = overrides.clone();
            baseline_overrides.effort = None;
            launch_resolve::resolve_finalized_layout_at(
                ctx.snapshot,
                ctx.machine,
                ctx.effective,
                scope,
                Some(spec),
                prompt,
                &baseline_overrides,
                budget,
                max_turns,
                lane,
                enforce_name_cardinality,
                ctx.room,
                rimz::harness::plan::EmbeddedAdmission::None,
                ctx.now,
            )
            .ok()
            .and_then(|baseline| {
                explain::single_agent_cell(&baseline.resolved.layout, spec, "preview describes")
                    .ok()
                    .and_then(|cell| cell.launch.effort.clone())
            })
        } else {
            effort.clone()
        };

    let mode = preview_mode_for_cell(cell, &finalized.warnings);
    let fast = preview_fast_for_cell(cell);
    let mut warnings: Vec<PreviewWarning> = finalized
        .warnings
        .into_iter()
        .map(PreviewWarning::Finalize)
        .collect();

    let account = if let Some((runtime, state)) = ctx.room {
        let (login, layer) = match explicit_login {
            Some(login) => (login.key(), AccountLayer::Flag),
            None => {
                let room = rimz::agents::room_accounts(
                    &state.workspace_record,
                    ctx.repo_root.or(Some(ctx.cwd)),
                    ctx.machine,
                )
                .map_err(failed_preview_error)?;
                let account = room.account(&cell.kind).map_err(failed_preview_error)?;
                (
                    rimz::ids::LoginKey {
                        kind: cell.kind.clone(),
                        name: account.name,
                    },
                    AccountLayer::from(account.source),
                )
            }
        };
        let availability = rimz::harness::plan::LaunchAvailability::read_account(
            runtime,
            state,
            ctx.machine,
            login.clone(),
            ctx.now,
        )
        .map_err(failed_preview_error)?;
        let check = availability.check_account(&login.kind, &login.name, model.as_deref());
        if let rimz::harness::plan::CachedAccountStatus::Unavailable(reason) = &check.status {
            warnings.push(PreviewWarning::AccountUnavailable {
                login: login.clone(),
                reason: reason.clone(),
                checked_at: check.checked_at,
            });
        }
        Some(PreviewAccount {
            login,
            layer,
            status: check.status,
            checked_at: check.checked_at,
        })
    } else {
        None
    };

    if let (Some(model), Some(effort)) = (&model, &effort) {
        let catalog_effort = rimz::agents::ModelCatalog::effort_for(
            ctx.machine,
            ctx.room.map(|(runtime, _)| runtime),
            account.as_ref().map(|account| &account.login),
            cell.kind.as_str(),
            model,
        );
        if catalog_effort.may_refuse(effort) {
            warnings.push(PreviewWarning::ModelMayRefuseEffort {
                model: model.clone(),
                effort: effort.clone(),
            });
        }
    }

    let place = match (worktree_name, ctx.repo_root) {
        (Some(name), Some(repo_root)) if !name.trim().is_empty() => {
            rimz::worktree::classify_named(repo_root, &ctx.machine.agents.worktree, name.trim())
                .ok()
        }
        _ => None,
    };

    Ok(ResolutionPreview {
        provider: cell.kind.clone(),
        model,
        model_source,
        tier: cell.launch.tier.as_deref().cloned(),
        effort,
        effort_source,
        effort_asked,
        effort_baseline,
        account,
        mode,
        fast,
        place,
        warnings,
    })
}

fn classify_resolver_error(err: anyhow::Error) -> PreviewError {
    if err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| io_err.kind() != std::io::ErrorKind::NotFound)
    }) {
        failed_preview_error(err)
    } else {
        PreviewError::Refused(crate::cli::render::error_line(&err))
    }
}

fn failed_preview_error(err: impl Into<anyhow::Error>) -> PreviewError {
    let err = err.into();
    let reason = err.to_string();
    let rest: Vec<String> = err.chain().skip(1).map(ToString::to_string).collect();
    let detail = (!rest.is_empty()).then(|| rest.join(": "));
    PreviewError::Failed { reason, detail }
}

fn effort_asked_from_warnings(
    warnings: &[rimz::harness::plan::LaunchFinalizeWarning],
) -> Option<String> {
    use rimz::agents::definition::SkippedPresetField;
    use rimz::harness::plan::LaunchFinalizeWarning;

    warnings.iter().find_map(|warning| match warning {
        LaunchFinalizeWarning::SkippedField { field, .. } => match field {
            SkippedPresetField::EffortLowered { value, .. }
            | SkippedPresetField::Effort { value, .. }
            | SkippedPresetField::EffortNeedsModel(value)
            | SkippedPresetField::EffortNeedsModelSwitch(value) => Some(value.clone()),
            SkippedPresetField::Fast { .. }
            | SkippedPresetField::FastOff { .. }
            | SkippedPresetField::AutoCompact(_)
            | SkippedPresetField::CodeMode => None,
        },
        _ => None,
    })
}

fn preview_mode_for_cell(
    cell: &rimz::harness::spec::AgentCell,
    warnings: &[rimz::harness::plan::LaunchFinalizeWarning],
) -> Option<PreviewMode> {
    use rimz::harness::plan::LaunchFinalizeWarning;

    let source = cell.tuning.mode.clone();
    for warning in warnings {
        match warning {
            LaunchFinalizeWarning::PermissionModeRemapped {
                requested,
                effective,
                ..
            } => {
                return Some(PreviewMode {
                    requested: *requested,
                    effective: *effective,
                    source,
                });
            }
            LaunchFinalizeWarning::AutoApproveRunsAsYolo { .. } => {
                return Some(PreviewMode {
                    requested: rimz::agents::PermissionMode::AutoApprove,
                    effective: rimz::agents::PermissionMode::Yolo,
                    source,
                });
            }
            _ => {}
        }
    }
    cell.launch.mode.map(|effective| PreviewMode {
        requested: effective,
        effective,
        source,
    })
}

fn preview_fast_for_cell(cell: &rimz::harness::spec::AgentCell) -> Option<PreviewFast> {
    let adapter = rimz::agents::find_definition(&cell.kind)?;
    Some(match adapter.spec().launch.presets.fast {
        rimz::agents::definition::FastSwitch::Unsupported { .. } => PreviewFast {
            state: PreviewFastState::Unsupported,
            source: None,
        },
        rimz::agents::definition::FastSwitch::Args { .. }
        | rimz::agents::definition::FastSwitch::ExtensionEnv => PreviewFast {
            state: if cell.launch.fast == Some(true) {
                PreviewFastState::On
            } else {
                PreviewFastState::Off
            },
            source: cell
                .tuning
                .fast
                .clone()
                .filter(|_| cell.launch.fast.is_some()),
        },
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TeamBudget(rimz::harness::budget::BudgetSpec);

impl Eq for TeamBudget {}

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
    isolation: Option<rimz::config::Isolation>,
    budget: Option<TeamBudget>,
    channel: Option<String>,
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

impl TeamSlot {
    fn from_arg_id(id: &str) -> Option<Self> {
        match id {
            "worktree" => Some(Self::Place),
            "bg" => Some(Self::Background),
            "prompt" => Some(Self::Prompt),
            _ => None,
        }
    }
}

impl TeamDraft {
    /// Parse a team launch query (optionally prefixed with `rimz teams [launch]`) through the real
    /// `rimz teams launch` clap grammar. Global flags and `--continue` are refused as in
    /// [`LaunchDraft::parse`], and per-agent flags refuse with the team-specific explanation.
    pub(in crate::cli) fn parse(query: &str) -> TeamDraftParse {
        let lexed = lex_spanned(query);
        if let Some(err) = lexed.error {
            return match err {
                LexError::UnclosedQuote => TeamDraftParse::Pending(Pending::Quote),
                LexError::TrailingBackslash => {
                    TeamDraftParse::Error("trailing backslash".to_owned())
                }
                LexError::InteriorNul => {
                    TeamDraftParse::Error("NUL byte is not allowed".to_owned())
                }
            };
        }
        let words = lexed.words;
        let tail = &words[team_prefix_len(&words)..];

        with_draft_team_launch_command(|cmd| {
            let scanned = scan_team_tokens(&words, false, cmd);
            if has_mid_query_team_lone_hyphen(&words, &scanned) {
                return TeamDraftParse::Error("- is not a launch flag".to_owned());
            }
            let pending_flag = trailing_strict_team_flag_prefix(&words, &scanned, cmd);

            let matches = match cmd.try_get_matches_from_mut(tail.iter().map(AsRef::as_ref)) {
                Ok(matches) => matches,
                Err(err) => {
                    return classify_team_clap_error(err, cmd, tail, pending_flag);
                }
            };
            if let Some(flag) = pending_flag {
                return TeamDraftParse::Pending(Pending::Flag(flag.to_owned()));
            }

            let global = match GlobalFlags::from_arg_matches(&matches) {
                Ok(global) => global,
                Err(err) => return classify_team_clap_error(err, cmd, tail, pending_flag),
            };
            if let Some(flag) = global.first_set_flag() {
                return TeamDraftParse::Error(format!(
                    "{flag} cannot run from the palette; run it in a shell"
                ));
            }
            if matches.get_flag("continue_cohort") {
                return TeamDraftParse::Error(
                    "--continue cannot run from the palette; run it in a shell".to_owned(),
                );
            }

            let raw_name = matches
                .get_one::<String>("name")
                .expect("required `teams launch` positional `name` is present on match");
            let place = matches.get_one::<String>("worktree").cloned();
            let channel = matches.get_one::<String>("channel").cloned();
            let (team, lane) = match split_team_target(raw_name, place.is_some(), channel.is_some())
            {
                Ok(parts) => parts,
                Err(message) => return TeamDraftParse::Error(escape_control_chars(&message)),
            };

            let bg = matches.get_flag("bg");
            let prompt = matches.get_one::<String>("prompt").cloned();
            let isolation = matches
                .get_one::<rimz::config::Isolation>("isolation")
                .copied();
            let budget = matches
                .get_one::<rimz::harness::budget::BudgetSpec>("budget")
                .copied()
                .map(TeamBudget);
            let extras = extract_unmodelled_flags(cmd, &matches, TEAM_MODELED_ARG_IDS);

            TeamDraftParse::Ready(Self {
                team,
                lane,
                place,
                bg,
                prompt,
                extras,
                isolation,
                budget,
                channel,
            })
        })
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
        let mut argv = vec!["teams".to_owned(), "launch".to_owned()];
        let target = match self.lane.as_deref() {
            Some(lane) => format!("{}#{lane}", self.team),
            None => self.team.clone(),
        };
        let target_starts_with_hyphen = target.starts_with('-');
        if !target_starts_with_hyphen {
            argv.push(target.clone());
        }
        let bare_worktree_before_prompt = self.place.as_deref() == Some("")
            && !self.bg
            && self.extras.is_empty()
            && !target_starts_with_hyphen
            && self
                .prompt
                .as_deref()
                .is_some_and(|prompt| !prompt.starts_with('-'));
        if let Some(name) = self.place.as_deref() {
            if name.is_empty() {
                if bare_worktree_before_prompt {
                    argv.push("--worktree=".to_owned());
                } else {
                    argv.push("-w".to_owned());
                }
            } else if name.starts_with('-') {
                argv.push(format!("--worktree={name}"));
            } else {
                argv.push("-w".to_owned());
                argv.push(name.to_owned());
            }
        }
        if self.bg {
            argv.push("--bg".to_owned());
        }
        argv.extend(self.extras.iter().cloned());
        if target_starts_with_hyphen {
            argv.push("--".to_owned());
            argv.push(target);
            if let Some(prompt) = &self.prompt {
                argv.push(prompt.clone());
            }
        } else if let Some(prompt) = &self.prompt {
            if prompt.starts_with('-') {
                argv.push("--".to_owned());
            }
            argv.push(prompt.clone());
        }
        argv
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
        let Some(team) = ctx.effective.teams.0.get(&self.team) else {
            return Vec::new();
        };
        team.roles
            .iter()
            .map(|binding| TeamSeat {
                role: binding.role.clone(),
                is_leader: team.leader.as_deref() == Some(binding.role.as_str()),
            })
            .collect()
    }

    /// Resolve one seat (`<team>.<role>`) through the shared single-agent preview pipeline.
    pub(in crate::cli) fn preview_seat(
        &self,
        role: &str,
        ctx: &PreviewContext<'_>,
    ) -> std::result::Result<ResolutionPreview, PreviewError> {
        if !ctx.effective.teams.0.contains_key(&self.team) {
            let reason = ctx
                .effective
                .definition_failure_for(&self.team)
                .unwrap_or_else(|| format!("unknown team `{}`", self.team));
            return Err(PreviewError::Refused(reason));
        }
        if role.contains([',', '+']) {
            return Err(PreviewError::Refused(format!(
                "unknown role `{role}` in team `{}`",
                self.team
            )));
        }
        let spec = format!("{}.{role}", self.team);
        let overrides = LaunchOverrideArgs {
            isolation: self.isolation,
            ..Default::default()
        };
        let channel_lane = self.channel.as_deref().map(rimz::ids::LaneName::dashed);
        let lane = channel_lane.as_ref().or(ctx.lane);
        let worktree_name = self.place.as_deref().or(self.lane.as_deref());
        preview_single_agent(
            ctx,
            rimz::config::effective::ProfileScope::Agents,
            &spec,
            None,
            &overrides,
            self.budget.map(|budget| budget.0),
            None,
            lane,
            false,
            worktree_name,
        )
    }

    /// Canonical argv starting at `agents` (`["agents", "explain", "<team>.<role>", ...]`),
    /// unquoted, for explaining one seat of this team with plan-relevant flags carried on this
    /// draft.
    pub(in crate::cli) fn seat_explain_argv(&self, role: &str) -> Vec<String> {
        let mut argv = vec![
            "agents".to_owned(),
            "explain".to_owned(),
            format!("{}.{role}", self.team),
        ];
        if let Some(isolation) = self.isolation {
            argv.push("--isolation".to_owned());
            argv.push(isolation.to_string());
        }
        if let Some(budget) = self.budget {
            argv.push("--budget".to_owned());
            match budget.0.window {
                rimz::agents::BudgetWindow::Day => argv.push(format!("{}/day", budget.0.cap_usd)),
                _ => argv.push(budget.0.cap_usd.to_string()),
            }
        }
        argv
    }
}

/// Replace, append, or remove `slot`'s tokens in a team launch `query` while preserving every
/// byte outside `slot`'s own tokens, matching [`set_flag`]'s editing contract for
/// `rimz teams launch`.
pub(in crate::cli) fn set_team_flag(query: &str, slot: TeamSlot, value: Option<&str>) -> String {
    let lexed = lex_spanned(query);
    let words = &lexed.words;
    let scanned =
        with_draft_team_launch_command(|cmd| scan_team_tokens(words, lexed.unterminated, cmd));

    match slot {
        TeamSlot::Prompt => set_team_prompt(query, words, &scanned, value),
        TeamSlot::Place | TeamSlot::Background => {
            set_team_flag_slot(query, words, &scanned, slot, value)
        }
    }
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

#[derive(Debug, clap::Parser)]
#[command(
    bin_name = "rimz agents launch",
    no_binary_name = true,
    color = clap::ColorChoice::Never,
    group = clap::ArgGroup::new("launch-spec")
        .required(true)
        .args(["spec"])
)]
struct DraftLaunchCli {
    #[command(flatten)]
    launch: Box<AgentLaunchArgs>,
    #[command(flatten)]
    global: GlobalFlags,
}

fn build_draft_launch_command() -> clap::Command {
    let mut cmd = <DraftLaunchCli as CommandFactory>::command();
    cmd.build();
    cmd
}

fn with_draft_launch_command<R>(f: impl FnOnce(&mut clap::Command) -> R) -> R {
    thread_local! {
        static CMD: RefCell<clap::Command> = RefCell::new(build_draft_launch_command());
    }
    CMD.with_borrow_mut(f)
}

fn build_draft_team_launch_command() -> clap::Command {
    let mut cli = <crate::cli::Cli as CommandFactory>::command();
    cli.build();
    let mut cmd = cli
        .find_subcommand("teams")
        .and_then(|teams| teams.find_subcommand("launch"))
        .expect("Cli defines `teams launch`")
        .clone()
        .bin_name("rimz teams launch")
        .no_binary_name(true)
        .color(clap::ColorChoice::Never);
    cmd.build();
    cmd
}

fn with_draft_team_launch_command<R>(f: impl FnOnce(&mut clap::Command) -> R) -> R {
    thread_local! {
        static CMD: RefCell<clap::Command> = RefCell::new(build_draft_team_launch_command());
    }
    CMD.with_borrow_mut(f)
}

fn team_prefix_len<T: AsRef<str>>(words: &[T]) -> usize {
    match words {
        [first, second, third, ..]
            if first.as_ref() == "rimz"
                && second.as_ref() == "teams"
                && third.as_ref() == "launch" =>
        {
            3
        }
        [first, second, ..] if first.as_ref() == "rimz" && second.as_ref() == "teams" => 2,
        _ => 0,
    }
}

fn split_team_target(
    raw_name: &str,
    has_worktree: bool,
    has_channel: bool,
) -> std::result::Result<(String, Option<String>), String> {
    if raw_name.trim().is_empty() {
        return Err("expected a team name".to_owned());
    }
    let Some((team, lane)) = raw_name.split_once('#') else {
        return Ok((raw_name.to_owned(), None));
    };
    if team.trim().is_empty() {
        return Err(format!("expected a team name before `#` in `{raw_name}`"));
    }
    if lane.is_empty() {
        return Err(format!(
            "expected a worktree or lane after `#` in `{raw_name}`"
        ));
    }
    if has_worktree {
        return Err(
            "worktree given twice; use either `team#worktree` or `-w/--worktree`".to_owned(),
        );
    }
    if has_channel {
        return Err("--channel cannot be used with team#worktree addressing".to_owned());
    }
    Ok((team.to_owned(), Some(lane.to_owned())))
}

fn try_parse_draft_matches(
    cmd: &mut clap::Command,
    tail: &[SpannedWord],
) -> std::result::Result<clap::ArgMatches, clap::Error> {
    cmd.try_get_matches_from_mut(tail.iter().map(AsRef::as_ref))
        .map_err(|err| rewrite_passthrough_unknown_arg_tip_for_target(cmd, err))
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
    modeled_ids: &[&str],
) -> Vec<String> {
    let mut entries: Vec<(usize, Vec<String>)> = Vec::new();
    for id in launch_matches.ids() {
        if launch_matches.value_source(id.as_str()) != Some(clap::parser::ValueSource::CommandLine)
        {
            continue;
        }
        if modeled_ids.contains(&id.as_str()) {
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

enum ClapErrorOutcome {
    Pending(Pending),
    Error(String),
}

impl ClapErrorOutcome {
    fn into_draft_parse(self) -> DraftParse {
        match self {
            Self::Pending(pending) => DraftParse::Pending(pending),
            Self::Error(message) => DraftParse::Error(message),
        }
    }

    fn into_team_draft_parse(self) -> TeamDraftParse {
        match self {
            Self::Pending(pending) => TeamDraftParse::Pending(pending),
            Self::Error(message) => TeamDraftParse::Error(message),
        }
    }
}

fn classify_clap_error(
    err: clap::Error,
    cmd: &mut clap::Command,
    tail: &[SpannedWord],
    pending_flag: Option<&str>,
) -> ClapErrorOutcome {
    match classify_clap_error_raw(err, cmd, tail, pending_flag) {
        ClapErrorOutcome::Error(message) => ClapErrorOutcome::Error(escape_control_chars(&message)),
        other => other,
    }
}

fn classify_team_clap_error(
    err: clap::Error,
    cmd: &mut clap::Command,
    tail: &[SpannedWord],
    pending_flag: Option<&str>,
) -> TeamDraftParse {
    use clap::error::{ContextKind, ContextValue, ErrorKind};

    if err.kind() == ErrorKind::UnknownArgument
        && let Some(ContextValue::String(invalid_arg)) = err.get(ContextKind::InvalidArg)
        && pending_flag != Some(invalid_arg.as_str())
        && !cmd
            .get_arguments()
            .any(|arg| arg.is_hide_set() && arg.to_string() == *invalid_arg)
        && let Some(message) = per_agent_flag_refusal(invalid_arg, tail, cmd)
    {
        return TeamDraftParse::Error(escape_control_chars(&message));
    }
    classify_clap_error(err, cmd, tail, pending_flag).into_team_draft_parse()
}

fn flag_display_token(invalid_arg: &str, arg: &clap::Arg) -> String {
    if invalid_arg.starts_with("--") {
        invalid_arg
            .split_once('=')
            .map_or(invalid_arg, |(flag, _)| flag)
            .to_owned()
    } else if let Some(short) = arg.get_short() {
        format!("-{short}")
    } else {
        invalid_arg.to_owned()
    }
}

fn per_agent_flag_thing(arg: &clap::Arg) -> &'static str {
    match Slot::from_arg_id(arg.get_id().as_str()) {
        Some(Slot::Model) => "models",
        Some(Slot::Tier) => "tiers",
        Some(Slot::Harness) => "harnesses",
        Some(Slot::Effort) => "efforts",
        Some(Slot::Fast) => "fast settings",
        Some(Slot::Mode) => "modes",
        Some(Slot::Name) => "names",
        Some(Slot::Placement) => "panes",
        Some(Slot::Prompt) => "prompts",
        Some(Slot::Place | Slot::Background) | None => "settings",
    }
}

fn extract_team_name_for_error<'a>(
    tail: &'a [SpannedWord],
    team_cmd: &clap::Command,
    agent_cmd: &clap::Command,
) -> Option<&'a str> {
    let mut after_eoo = false;
    let mut i = 0;
    while i < tail.len() {
        let token = &tail[i];
        let word = token.word.as_str();
        if !after_eoo {
            if word == "--" {
                after_eoo = true;
                i += 1;
                continue;
            }
            if word != "-" && word.starts_with('-') {
                let matched =
                    match_flag_token(team_cmd, word).or_else(|| match_flag_token(agent_cmd, word));
                if let Some((arg, has_inline_value)) = matched {
                    let (_, max_values) = arg_value_bounds(arg);
                    let mut consumed = 0;
                    if !has_inline_value && !arg.is_require_equals_set() {
                        while consumed < max_values
                            && i + 1 + consumed < tail.len()
                            && !tail[i + 1 + consumed].standalone_backslash
                            && (arg.is_allow_hyphen_values_set()
                                || is_value_token(&tail[i + 1 + consumed].word))
                        {
                            consumed += 1;
                        }
                    }
                    i += 1 + consumed;
                } else {
                    i += 1;
                }
                continue;
            }
        }
        if token.standalone_backslash || (word == "-" && !token.quoted && !after_eoo) {
            i += 1;
            continue;
        }
        let team = word.split_once('#').map_or(word, |(team, _)| team);
        return (!team.trim().is_empty()).then_some(team);
    }
    None
}

fn per_agent_flag_refusal(
    invalid_arg: &str,
    tail: &[SpannedWord],
    team_cmd: &clap::Command,
) -> Option<String> {
    if !invalid_arg.starts_with('-') {
        return None;
    }
    with_draft_launch_command(|agent_cmd| {
        let (arg, _) = match_flag_token(agent_cmd, invalid_arg)?;
        if !is_launch_flag_arg(arg) || arg.is_global_set() {
            return None;
        }
        let flag = flag_display_token(invalid_arg, arg);
        if find_arg_by_flag(team_cmd, &flag).is_some() {
            return None;
        }
        let thing = per_agent_flag_thing(arg);
        let team = extract_team_name_for_error(tail, team_cmd, agent_cmd);
        Some(match team {
            Some(team) => format!("{flag} is per agent; {team}'s seats keep their own {thing}"),
            None => format!("{flag} is per agent; team seats keep their own {thing}"),
        })
    })
}

fn classify_clap_error_raw(
    err: clap::Error,
    cmd: &mut clap::Command,
    tail: &[SpannedWord],
    pending_flag: Option<&str>,
) -> ClapErrorOutcome {
    use clap::error::{ContextKind, ContextValue, ErrorKind};

    match err.kind() {
        ErrorKind::DisplayHelp => {
            let token = if tail.iter().any(|word| word.word == "-h") {
                "-h"
            } else {
                "--help"
            };
            ClapErrorOutcome::Error(format!("{token} is not a launch flag"))
        }
        ErrorKind::UnknownArgument => {
            let Some(ContextValue::String(invalid_arg)) = err.get(ContextKind::InvalidArg) else {
                return ClapErrorOutcome::Error(flatten_clap_error(&err));
            };
            if pending_flag == Some(invalid_arg.as_str())
                && !matches!(
                    reparse_prefix(cmd, tail),
                    Some(Err(prefix_err))
                        if prefix_err.kind() == ErrorKind::UnknownArgument
                            && matches!(
                                prefix_err.get(ContextKind::InvalidArg),
                                Some(ContextValue::String(prior)) if prior == invalid_arg
                            )
                )
            {
                return ClapErrorOutcome::Pending(Pending::Flag(invalid_arg.clone()));
            }
            let is_retired_hidden = cmd
                .get_arguments()
                .any(|arg| arg.is_hide_set() && arg.to_string() == *invalid_arg);
            if is_retired_hidden {
                return ClapErrorOutcome::Error(flatten_clap_error(&err));
            }
            if !invalid_arg.starts_with('-') {
                return ClapErrorOutcome::Error(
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
            ClapErrorOutcome::Error(msg)
        }
        ErrorKind::ArgumentConflict => {
            if let Some(flag) = pending_flag
                && !matches!(
                    reparse_prefix(cmd, tail),
                    Some(Err(prefix_err)) if prefix_err.kind() == ErrorKind::ArgumentConflict
                )
            {
                return ClapErrorOutcome::Pending(Pending::Flag(flag.to_owned()));
            }
            let invalid = context_arg_label(err.get(ContextKind::InvalidArg));
            let prior = context_arg_label(err.get(ContextKind::PriorArg));
            match (invalid, prior) {
                (Some(invalid), Some(prior)) if invalid != prior => {
                    ClapErrorOutcome::Error(format!("{invalid} and {prior} conflict: keep one"))
                }
                _ => ClapErrorOutcome::Error(flatten_clap_error(&err)),
            }
        }
        ErrorKind::MissingRequiredArgument => {
            if let Some(flag) = pending_flag {
                return ClapErrorOutcome::Pending(Pending::Flag(flag.to_owned()));
            }
            ClapErrorOutcome::Error(flatten_clap_error(&err))
        }
        ErrorKind::InvalidValue => {
            if let Some(flag) = missing_value_flag(&err) {
                if let Some(typed) = trailing_flag_matching(cmd, flag, tail) {
                    return ClapErrorOutcome::Pending(Pending::Value(typed.to_owned()));
                }
                return ClapErrorOutcome::Error(format!("{flag} needs a value"));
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
                return ClapErrorOutcome::Error(format!(
                    "{flag}: '{val}' is not one of {}",
                    valid.join(", ")
                ));
            }

            ClapErrorOutcome::Error(flatten_clap_error(&err))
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
                && is_hidden_arg(cmd, flag)
            {
                return ClapErrorOutcome::Error(reason.unwrap_or_else(|| flatten_clap_error(&err)));
            }
            match (invalid_arg, invalid_val, reason) {
                (Some(flag), Some(val), Some(reason)) if !reason.is_empty() => {
                    ClapErrorOutcome::Error(format!("{flag}: '{val}': {reason}"))
                }
                _ => ClapErrorOutcome::Error(flatten_clap_error(&err)),
            }
        }
        _ => ClapErrorOutcome::Error(flatten_clap_error(&err)),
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
    cmd: &mut clap::Command,
    tail: &[SpannedWord],
) -> Option<std::result::Result<clap::ArgMatches, clap::Error>> {
    let (_, prefix) = tail.split_last()?;
    Some(try_parse_draft_matches(cmd, prefix))
}

/// Return the final token of `tail` as typed when it is the token missing a value for
/// `canonical_flag`: it spells that flag (bare or with a trailing `=`), and re-parsing without it
/// no longer fails with a missing value for the same flag.
fn trailing_flag_matching<'a>(
    cmd: &mut clap::Command,
    canonical_flag: &str,
    tail: &'a [SpannedWord],
) -> Option<&'a str> {
    let last = tail.last()?.word.as_str();
    let expected_id = find_arg_by_flag(cmd, canonical_flag)?.get_id().clone();
    let bare = last.strip_suffix('=').unwrap_or(last);
    if find_arg_by_flag(cmd, bare)?.get_id() != &expected_id {
        return None;
    }
    if let Some(Err(err)) = reparse_prefix(cmd, tail)
        && let Some(prefix_flag) = missing_value_flag(&err)
        && find_arg_by_flag(cmd, prefix_flag).map(clap::Arg::get_id) == Some(&expected_id)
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
    let scanned =
        with_draft_launch_command(|cmd| scan_launch_tokens(words, lexed.unterminated, cmd));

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

struct ScannedTeamItem {
    first_idx: usize,
    last_idx: usize,
    slot: Option<TeamSlot>,
    dangling_value_flag: bool,
    bare_worktree: bool,
    unterminated: bool,
    after_end_of_options: bool,
}

struct ScannedTeam {
    items: Vec<ScannedTeamItem>,
    team_idx: Option<usize>,
    end_of_options_idx: Option<usize>,
}

fn scan_team_tokens(
    words: &[SpannedWord],
    has_lex_error: bool,
    team_cmd: &clap::Command,
) -> ScannedTeam {
    let prefix_len = team_prefix_len(words);
    let last_word_idx = words.len().saturating_sub(1);
    let is_unterminated = |idx: usize| has_lex_error && idx == last_word_idx;

    let mut items = Vec::new();
    let mut team_idx = None;
    let mut end_of_options_idx = None;
    let mut after_end_of_options = false;
    let mut i = prefix_len;

    while i < words.len() {
        let token = &words[i];
        let word = token.word.as_str();

        if !after_end_of_options {
            if word == "--" {
                end_of_options_idx = Some(i);
                after_end_of_options = true;
                i += 1;
                continue;
            }

            if word == "-" && !token.quoted {
                items.push(ScannedTeamItem {
                    first_idx: i,
                    last_idx: i,
                    slot: None,
                    dangling_value_flag: false,
                    bare_worktree: false,
                    unterminated: is_unterminated(i),
                    after_end_of_options: false,
                });
                i += 1;
                continue;
            }

            if word != "-" && word.starts_with('-') {
                if let Some((arg, has_inline_value)) = match_flag_token(team_cmd, word) {
                    let slot = TeamSlot::from_arg_id(arg.get_id().as_str());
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
                    let bare_worktree = arg.get_id() == "worktree"
                        && !has_inline_value
                        && !arg.is_require_equals_set()
                        && min_values == 0
                        && consumed < max_values;
                    items.push(ScannedTeamItem {
                        first_idx: i,
                        last_idx,
                        slot,
                        dangling_value_flag,
                        bare_worktree,
                        unterminated: is_unterminated(last_idx),
                        after_end_of_options: false,
                    });
                    i = last_idx + 1;
                } else {
                    items.push(ScannedTeamItem {
                        first_idx: i,
                        last_idx: i,
                        slot: None,
                        dangling_value_flag: false,
                        bare_worktree: false,
                        unterminated: is_unterminated(i),
                        after_end_of_options: false,
                    });
                    i += 1;
                }
                continue;
            }
        }

        let slot = if token.standalone_backslash {
            None
        } else if team_idx.is_none() && (after_end_of_options || prefix_len > 0 || i == 0) {
            team_idx = Some(i);
            None
        } else {
            Some(TeamSlot::Prompt)
        };
        items.push(ScannedTeamItem {
            first_idx: i,
            last_idx: i,
            slot,
            dangling_value_flag: false,
            bare_worktree: false,
            unterminated: is_unterminated(i),
            after_end_of_options,
        });
        i += 1;
    }

    ScannedTeam {
        items,
        team_idx,
        end_of_options_idx,
    }
}

fn has_mid_query_team_lone_hyphen(words: &[SpannedWord], scanned: &ScannedTeam) -> bool {
    let Some(last_idx) = words.len().checked_sub(1) else {
        return false;
    };
    scanned.items.iter().any(|item| {
        !item.after_end_of_options
            && item.first_idx == item.last_idx
            && item.first_idx < last_idx
            && words[item.first_idx].word == "-"
            && !words[item.first_idx].quoted
    })
}

fn trailing_strict_team_flag_prefix<'a>(
    words: &'a [SpannedWord],
    scanned: &ScannedTeam,
    team_cmd: &clap::Command,
) -> Option<&'a str> {
    if words.len() <= team_prefix_len(words) {
        return None;
    }
    let last_idx = words.len() - 1;
    let last = &words[last_idx];
    let last_word = last.word.as_str();
    if last.quoted && last_word == "-" {
        return None;
    }
    if !is_strict_flag_prefix(team_cmd, last_word) {
        return None;
    }
    let in_flag_position = if scanned.end_of_options_idx == Some(last_idx) {
        !scanned
            .items
            .last()
            .is_some_and(|item| item.dangling_value_flag)
    } else if scanned.end_of_options_idx.is_some() {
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

fn strip_team_lane_edit(
    query: &str,
    words: &[SpannedWord],
    team_idx: Option<usize>,
) -> Option<(usize, usize, String)> {
    let idx = team_idx?;
    let token = &words[idx];
    let (team, _) = token.word.split_once('#')?;
    if !token.quoted && query.get(token.start..token.end) == Some(token.word.as_str()) {
        Some((token.start + team.len(), token.end, String::new()))
    } else if team.is_empty() {
        Some((token.start, token.end, String::new()))
    } else {
        Some((token.start, token.end, quote_word(team)))
    }
}

fn apply_edits(query: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    if edits.is_empty() {
        return query.to_owned();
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

fn team_flag_insert_before(words: &[SpannedWord], scanned: &ScannedTeam) -> usize {
    let mut item_end = scanned.items.len();
    while item_end > 0
        && (scanned.items[item_end - 1].after_end_of_options
            || scanned.items[item_end - 1].unterminated
            || scanned.items[item_end - 1].dangling_value_flag)
    {
        item_end -= 1;
    }
    if item_end < scanned.items.len() && !scanned.items[item_end].after_end_of_options {
        scanned.items[item_end].first_idx
    } else {
        scanned.end_of_options_idx.unwrap_or(words.len())
    }
}

fn push_insert_edit(
    edits: &mut Vec<(usize, usize, String)>,
    query: &str,
    words: &[SpannedWord],
    insert_before: usize,
    text: String,
) {
    if insert_before > 0 {
        let pos = words[insert_before - 1].end;
        edits.push((pos, pos, format!(" {text}")));
    } else if !words.is_empty() {
        let pos = words[0].start;
        edits.push((pos, pos, format!("{text} ")));
    } else {
        let pos = query.len();
        edits.push((pos, pos, text));
    }
}

fn cut_range_for_word_span(
    words: &[SpannedWord],
    survives: &[bool],
    first_idx: usize,
    last_idx: usize,
) -> (usize, usize) {
    let has_surviving_before = survives[..first_idx].iter().any(|&s| s);
    if has_surviving_before {
        (words[first_idx - 1].end, words[last_idx].end)
    } else if last_idx + 1 < words.len() {
        (words[first_idx].start, words[last_idx + 1].start)
    } else {
        (words[first_idx].start, words[last_idx].end)
    }
}

fn set_team_flag_slot(
    query: &str,
    words: &[SpannedWord],
    scanned: &ScannedTeam,
    slot: TeamSlot,
    value: Option<&str>,
) -> String {
    let replacement = value.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });
    let matched: Vec<usize> = scanned
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| (item.slot == Some(slot)).then_some(idx))
        .collect();
    let lane_edit = (slot == TeamSlot::Place)
        .then(|| strip_team_lane_edit(query, words, scanned.team_idx))
        .flatten();

    if matched.is_empty() {
        let mut edits = Vec::new();
        if let Some(edit) = lane_edit {
            edits.push(edit);
        }
        if let Some(mut text) = replacement {
            let insert_before = team_flag_insert_before(words, scanned);
            if slot == TeamSlot::Place
                && insert_before < words.len()
                && !words[insert_before].standalone_backslash
                && is_value_token(&words[insert_before].word)
            {
                guard_bare_worktree(&mut text);
            }
            push_insert_edit(&mut edits, query, words, insert_before, text);
        }
        return apply_edits(query, edits);
    }

    let remove_start = usize::from(replacement.is_some());
    let mut survives = vec![true; words.len()];
    for &item_idx in &matched[remove_start..] {
        let item = &scanned.items[item_idx];
        for slot_survives in &mut survives[item.first_idx..=item.last_idx] {
            *slot_survives = false;
        }
    }

    let mut edits: Vec<(usize, usize, String)> = Vec::with_capacity(matched.len() + 1);
    if let Some(edit) = lane_edit {
        edits.push(edit);
    }
    let replaced_item_idx = replacement.as_ref().map(|_| matched[0]);
    if let Some(mut text) = replacement {
        let first = &scanned.items[matched[0]];
        if slot == TeamSlot::Place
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
        let (cut_start, cut_end) =
            cut_range_for_word_span(words, &survives, item.first_idx, item.last_idx);
        edits.push((cut_start, cut_end, String::new()));
    }

    apply_edits(query, edits)
}

fn set_team_prompt(
    query: &str,
    words: &[SpannedWord],
    scanned: &ScannedTeam,
    value: Option<&str>,
) -> String {
    let matched: Vec<usize> = scanned
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| (item.slot == Some(TeamSlot::Prompt)).then_some(idx))
        .collect();
    let eoo_is_prompt_only = scanned.end_of_options_idx.is_some_and(|eoo| {
        scanned.team_idx.is_some_and(|team_idx| team_idx < eoo)
            && !matched.is_empty()
            && ((eoo + 1)..words.len()).all(|word_idx| {
                matched.iter().any(|&item_idx| {
                    let item = &scanned.items[item_idx];
                    item.first_idx <= word_idx && word_idx <= item.last_idx
                })
            })
    });

    if matched.is_empty() {
        let Some(raw) = value else {
            return query.to_owned();
        };
        let needs_separator = raw.starts_with('-');
        let quoted = quote_word(raw);
        let mut edits = Vec::new();

        if let Some(eoo) = scanned.end_of_options_idx
            && eoo + 1 < words.len()
        {
            push_insert_edit(&mut edits, query, words, words.len(), quoted);
            return apply_edits(query, edits);
        }

        let insert_before = team_flag_insert_before(words, scanned);
        if !needs_separator
            && insert_before > 0
            && let Some(prev_item) = scanned
                .items
                .iter()
                .find(|item| item.last_idx == insert_before - 1)
            && prev_item.bare_worktree
        {
            edits.push((
                words[prev_item.first_idx].start,
                words[prev_item.last_idx].end,
                "--worktree=".to_owned(),
            ));
        }
        let text = if needs_separator && scanned.end_of_options_idx.is_none() {
            format!("-- {quoted}")
        } else {
            quoted
        };
        push_insert_edit(&mut edits, query, words, insert_before, text);
        return apply_edits(query, edits);
    }

    let first = &scanned.items[matched[0]];
    let mut survives = vec![true; words.len()];
    let mut edits: Vec<(usize, usize, String)> = Vec::new();

    match value {
        None => {
            for &item_idx in &matched {
                let item = &scanned.items[item_idx];
                for s in &mut survives[item.first_idx..=item.last_idx] {
                    *s = false;
                }
            }
            if eoo_is_prompt_only && let Some(eoo) = scanned.end_of_options_idx {
                survives[eoo] = false;
                let last_idx =
                    scanned.items[*matched.last().expect("matched is non-empty")].last_idx;
                let (cut_start, cut_end) = cut_range_for_word_span(words, &survives, eoo, last_idx);
                edits.push((cut_start, cut_end, String::new()));
            } else {
                for &item_idx in &matched {
                    let item = &scanned.items[item_idx];
                    let (cut_start, cut_end) =
                        cut_range_for_word_span(words, &survives, item.first_idx, item.last_idx);
                    edits.push((cut_start, cut_end, String::new()));
                }
            }
        }
        Some(raw) => {
            let needs_separator = raw.starts_with('-');
            let quoted = quote_word(raw);
            let relocate_after_flags = !first.after_end_of_options
                && needs_separator
                && ((first.last_idx + 1)..words.len()).any(|idx| {
                    !matched[1..].iter().any(|&item_idx| {
                        let item = &scanned.items[item_idx];
                        item.first_idx <= idx && idx <= item.last_idx
                    })
                });

            if relocate_after_flags {
                for &item_idx in &matched {
                    let item = &scanned.items[item_idx];
                    for s in &mut survives[item.first_idx..=item.last_idx] {
                        *s = false;
                    }
                    let (cut_start, cut_end) =
                        cut_range_for_word_span(words, &survives, item.first_idx, item.last_idx);
                    edits.push((cut_start, cut_end, String::new()));
                }
                let insert_before = team_flag_insert_before(words, scanned);
                let text = if scanned.end_of_options_idx.is_none() {
                    format!("-- {quoted}")
                } else {
                    quoted
                };
                push_insert_edit(&mut edits, query, words, insert_before, text);
            } else {
                for &item_idx in &matched[1..] {
                    let item = &scanned.items[item_idx];
                    for s in &mut survives[item.first_idx..=item.last_idx] {
                        *s = false;
                    }
                }
                if first.after_end_of_options && !needs_separator && eoo_is_prompt_only {
                    let eoo = scanned
                        .end_of_options_idx
                        .expect("after_end_of_options implies end_of_options_idx");
                    survives[eoo] = false;
                    if let Some(prev_item) = scanned
                        .items
                        .iter()
                        .find(|item| survives[item.first_idx] && item.last_idx + 1 == eoo)
                        && prev_item.bare_worktree
                    {
                        edits.push((
                            words[prev_item.first_idx].start,
                            words[prev_item.last_idx].end,
                            "--worktree=".to_owned(),
                        ));
                    }
                    edits.push((words[eoo].start, words[first.last_idx].end, quoted));
                } else if !first.after_end_of_options && needs_separator {
                    edits.push((
                        words[first.first_idx].start,
                        words[first.last_idx].end,
                        format!("-- {quoted}"),
                    ));
                } else {
                    edits.push((
                        words[first.first_idx].start,
                        words[first.last_idx].end,
                        quoted,
                    ));
                }
                for &item_idx in &matched[1..] {
                    let item = &scanned.items[item_idx];
                    let (cut_start, cut_end) =
                        cut_range_for_word_span(words, &survives, item.first_idx, item.last_idx);
                    edits.push((cut_start, cut_end, String::new()));
                }
            }
        }
    }

    for item in &scanned.items {
        if !survives[item.first_idx] || !item.bare_worktree {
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

    apply_edits(query, edits)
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
