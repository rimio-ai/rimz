use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use rimz::workspace::ResolvedWorkspace;
use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use crate::cli::agents_cmd::draft::quote_word;
use crate::cli::spinner::SPINNER_FRAMES;

use super::launch::provider_brand_key;
use super::model::{PendingLaunch, command_line};
use super::new_draft::{PREVIEW_FRESH_MAX_AGE, PreviewKey, PreviewRequest};
use super::ui::{
    PaletteTheme, ScrollState, StyledSeg, put_char, put_styled_segments, put_truncated,
    render_scroll_gutter, wrap_lines,
};
use super::{create_capture_file, read_captured_text};

pub(super) const PLAN_ARGV_FOLD_CHARS: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct ExplainProfile {
    pub(super) name: String,
    #[serde(default)]
    pub(super) chain: Vec<String>,
    #[serde(default)]
    pub(super) role: Option<String>,
    #[serde(default)]
    pub(super) team: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub(super) struct ExplainPromptSource {
    #[serde(default)]
    pub(super) bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub(super) struct ExplainPrompt {
    #[serde(default)]
    pub(super) sources: Vec<ExplainPromptSource>,
    #[serde(default)]
    pub(super) composed: Option<String>,
    #[serde(default)]
    pub(super) reminder: Option<String>,
    #[serde(default)]
    pub(super) reminder_delivered: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub(super) struct ExplainMount {
    #[serde(rename = "type", default)]
    pub(super) kind: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub(super) struct ExplainSandbox {
    #[serde(default)]
    pub(super) mounts: Vec<ExplainMount>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub(super) struct ExplainSkillLinks {
    #[serde(default)]
    pub(super) actions: Vec<serde_json::Value>,
    #[serde(default)]
    pub(super) shadowed: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct ExplainPlan {
    pub(super) isolation: String,
    #[serde(default)]
    pub(super) isolation_source: String,
    pub(super) target: String,
    pub(super) kind: String,
    #[serde(default)]
    pub(super) account: String,
    #[serde(default)]
    pub(super) cwd: String,
    #[serde(default)]
    pub(super) profile: Option<ExplainProfile>,
    #[serde(default)]
    pub(super) overrides: Vec<String>,
    #[serde(default)]
    pub(super) mode: Option<String>,
    #[serde(default)]
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) tier: Option<String>,
    #[serde(default)]
    pub(super) effort: Option<String>,
    #[serde(default)]
    pub(super) effort_source: Option<String>,
    #[serde(default)]
    pub(super) fast: Option<bool>,
    #[serde(default)]
    pub(super) fast_source: Option<String>,
    #[serde(default)]
    pub(super) code_mode: Option<bool>,
    #[serde(default)]
    pub(super) code_mode_source: Option<String>,
    #[serde(default)]
    pub(super) auto_compact: Option<u64>,
    #[serde(default)]
    pub(super) auto_compact_source: Option<String>,
    #[serde(default)]
    pub(super) budget: Option<String>,
    #[serde(default)]
    pub(super) program: String,
    #[serde(default)]
    pub(super) provider_argv: Vec<String>,
    #[serde(default)]
    pub(super) argv: Vec<String>,
    #[serde(default)]
    pub(super) prompt: ExplainPrompt,
    #[serde(default)]
    pub(super) sandbox: Option<ExplainSandbox>,
    #[serde(default)]
    pub(super) skill_links: Option<ExplainSkillLinks>,
    #[serde(default)]
    pub(super) warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlanTarget {
    pub(super) key: PreviewKey,
    pub(super) launch: PendingLaunch,
    pub(super) preview_request: PreviewRequest,
    pub(super) model_label: Option<String>,
    pub(super) explain_argv: Vec<String>,
    pub(super) explain_cwd: PathBuf,
    pub(super) prompt_bytes: Option<usize>,
    pub(super) preview_error_detail: Option<String>,
}

impl PlanTarget {
    pub(super) fn explain_command_line(&self) -> String {
        format!("$ {}", command_line(&self.explain_argv))
    }

    pub(super) fn explain_json_args(&self) -> Vec<String> {
        let mut args = self.explain_argv.clone();
        if let Some(pos) = args.iter().position(|arg| arg == "--") {
            args.insert(pos, "--json".to_owned());
        } else {
            args.push("--json".to_owned());
        }
        args
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PlanLoadState {
    Loading {
        started_at: Instant,
        frame: usize,
    },
    Loaded {
        plan: Box<ExplainPlan>,
        resolved_at: Instant,
    },
    Error {
        message: String,
        detail: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlanViewState {
    pub(super) target: PlanTarget,
    pub(super) load: PlanLoadState,
    pub(super) scroll: ScrollState,
    pub(super) last_total_lines: usize,
    pub(super) last_viewport_height: usize,
}

impl PlanViewState {
    pub(super) fn loading(target: PlanTarget, now: Instant) -> Self {
        Self {
            target,
            load: PlanLoadState::Loading {
                started_at: now,
                frame: 0,
            },
            scroll: ScrollState::default(),
            last_total_lines: 0,
            last_viewport_height: 0,
        }
    }

    pub(super) fn set_loaded(&mut self, plan: ExplainPlan, now: Instant) {
        self.load = PlanLoadState::Loaded {
            plan: Box::new(plan),
            resolved_at: now,
        };
        self.scroll = ScrollState::default();
    }

    pub(super) fn set_error(&mut self, message: String, detail: Option<String>) {
        self.load = PlanLoadState::Error { message, detail };
        self.scroll = ScrollState::default();
    }

    pub(super) fn is_loading(&self) -> bool {
        matches!(self.load, PlanLoadState::Loading { .. })
    }

    pub(super) fn is_error(&self) -> bool {
        matches!(self.load, PlanLoadState::Error { .. })
    }

    pub(super) fn can_launch(&self) -> bool {
        matches!(self.load, PlanLoadState::Loaded { .. })
    }

    pub(super) fn loaded_fresh_at(&self, now: Instant) -> bool {
        matches!(
            self.load,
            PlanLoadState::Loaded { resolved_at, .. }
                if now.saturating_duration_since(resolved_at) < PREVIEW_FRESH_MAX_AGE
        )
    }

    pub(super) fn tick_loading(&mut self, now: Instant) -> bool {
        let PlanLoadState::Loading { started_at, frame } = &mut self.load else {
            return false;
        };
        let tick_nanos = crate::cli::spinner::SPINNER_TICK.as_nanos().max(1);
        let spinner_len = crate::cli::spinner::SPINNER_FRAMES.len();
        let prev = *frame % spinner_len;
        let next = (now.saturating_duration_since(*started_at).as_nanos() / tick_nanos) as usize;
        *frame = next;
        next % spinner_len != prev
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExplainChildOutcome {
    Loaded(Box<ExplainPlan>),
    Failed {
        message: String,
        detail: Option<String>,
    },
}

pub(super) struct RunningExplain {
    child: Child,
    stdout: std::fs::File,
    stderr: std::fs::File,
}

impl RunningExplain {
    pub(super) fn spawn(
        program: &Path,
        workspace: &ResolvedWorkspace,
        target: &PlanTarget,
    ) -> Result<Self, String> {
        let cwd = if target.explain_cwd.is_dir() {
            target.explain_cwd.as_path()
        } else {
            workspace.project_root.as_path()
        };
        let mut command = super::child_command(program, workspace, &target.explain_json_args());
        command
            .current_dir(cwd)
            .env_remove("TMUX_PANE")
            .env_remove("ZELLIJ_PANE_ID");
        Self::spawn_command(command)
    }

    pub(super) fn spawn_command(mut command: Command) -> Result<Self, String> {
        let stdout = create_capture_file("explain-out").map_err(|err| err.to_string())?;
        let stdout_stdio = stdout.try_clone().map_err(|err| err.to_string())?;
        let stderr = create_capture_file("explain-err").map_err(|err| err.to_string())?;
        let stderr_stdio = stderr.try_clone().map_err(|err| err.to_string())?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_stdio))
            .stderr(Stdio::from(stderr_stdio));
        let child = command.spawn().map_err(|err| err.to_string())?;
        Ok(Self {
            child,
            stdout,
            stderr,
        })
    }

    pub(super) fn poll(&mut self) -> Option<ExplainChildOutcome> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    let stdout = read_captured_text(&mut self.stdout);
                    match serde_json::from_str::<ExplainPlan>(&stdout) {
                        Ok(plan) => Some(ExplainChildOutcome::Loaded(Box::new(plan))),
                        Err(err) => Some(ExplainChildOutcome::Failed {
                            message: format!("invalid explain JSON: {err}"),
                            detail: None,
                        }),
                    }
                } else {
                    let stderr = read_captured_text(&mut self.stderr);
                    let (message, detail) = split_explain_error(&stderr, status.code());
                    Some(ExplainChildOutcome::Failed { message, detail })
                }
            }
            Ok(None) => None,
            Err(err) => Some(ExplainChildOutcome::Failed {
                message: err.to_string(),
                detail: None,
            }),
        }
    }
}

impl Drop for RunningExplain {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn split_explain_error(stderr: &str, code: Option<i32>) -> (String, Option<String>) {
    let mut non_empty = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let Some(first) = non_empty.next() else {
        let message = match code {
            Some(code) => format!("exit {code}"),
            None => "terminated by signal".to_owned(),
        };
        return (message, None);
    };
    let message = first
        .strip_prefix("Error:")
        .or_else(|| first.strip_prefix("error:"))
        .map(str::trim)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(first)
        .to_owned();
    let rest: Vec<&str> = non_empty.collect();
    let detail = (!rest.is_empty()).then(|| rest.join("\n"));
    (message, detail)
}

const CLOSING_LINE: &str = "where, name, open and prompt do not change a plan";

pub(super) fn format_byte_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub(super) fn fold_provider_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if arg.chars().count() > PLAN_ARGV_FOLD_CHARS {
                format!("{{…{}}}", format_byte_size(arg.len() as u64))
            } else {
                quote_word(arg)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn find_subslice(haystack: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

fn program_basename(token: &str) -> &str {
    Path::new(token)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(token)
}

pub(super) fn summarize_wrapper_via(argv: &[String], provider_argv: &[String]) -> Option<String> {
    if argv.is_empty() || argv == provider_argv {
        return None;
    }
    let tail_start = find_subslice(argv, provider_argv).unwrap_or(argv.len());
    if let Some(bwrap_idx) = argv[..tail_start]
        .iter()
        .position(|tok| program_basename(tok) == "bwrap")
    {
        let bwrap_count = tail_start.saturating_sub(bwrap_idx);
        if bwrap_idx == 0 {
            return Some(format!("bwrap ({bwrap_count} values)"));
        }
        let prefix = &argv[..bwrap_idx];
        let shown: Vec<&str> = prefix
            .iter()
            .take(3)
            .enumerate()
            .map(|(idx, tok)| {
                if idx == 0 {
                    program_basename(tok)
                } else {
                    tok.as_str()
                }
            })
            .collect();
        let ellipsis = if prefix.len() > 3 { " …" } else { "" };
        return Some(format!(
            "{}{ellipsis} ({} values), then bwrap ({bwrap_count} values)",
            shown.join(" "),
            prefix.len()
        ));
    }
    let prog = program_basename(&argv[0]);
    let wrapper_count = if tail_start > 0 {
        tail_start
    } else {
        argv.len()
    };
    Some(format!("{prog} ({wrapper_count} values)"))
}

struct PlanLine {
    segments: Vec<(String, Style)>,
    right_align: bool,
}

impl PlanLine {
    fn blank() -> Self {
        Self {
            segments: Vec::new(),
            right_align: false,
        }
    }

    fn plain(text: String, style: Style) -> Self {
        Self {
            segments: vec![(text, style)],
            right_align: false,
        }
    }

    fn right_aligned(text: String, style: Style) -> Self {
        Self {
            segments: vec![(text, style)],
            right_align: true,
        }
    }
}

fn with_source(value: &str, source: Option<&str>) -> String {
    match source.filter(|src| !src.is_empty()) {
        Some(src) => format!("{value} ({src})"),
        None => value.to_owned(),
    }
}

fn fmt_bool_field(value: Option<bool>, source: Option<&str>) -> String {
    let base = match value {
        Some(true) => "on",
        Some(false) => "off",
        None => "auto",
    };
    with_source(base, source)
}

fn profile_chain_text(profile: &ExplainProfile) -> String {
    let mut chain = profile.chain.clone();
    if let (Some(team), Some(role)) = (profile.team.as_deref(), profile.role.as_deref()) {
        let qualified = format!("{team}.{role}");
        if chain.first().map(String::as_str) != Some(qualified.as_str()) {
            chain.insert(0, qualified);
        }
    }
    if chain.is_empty() {
        profile.name.clone()
    } else {
        chain.join(" ← ")
    }
}

fn kv_single_line(
    label: &str,
    label_w: usize,
    value: &str,
    value_style: Style,
    theme: &PaletteTheme,
) -> PlanLine {
    let padded = format!("  {label:<label_w$}");
    PlanLine {
        segments: vec![(padded, theme.muted()), (value.to_owned(), value_style)],
        right_align: false,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "two-column plan row takes left and right label-value pairs with independent styles"
)]
fn kv_two_col_line(
    left_label: &str,
    left_val: &str,
    left_style: Style,
    right_label: &str,
    right_val: &str,
    right_style: Style,
    left_col_w: usize,
    label_w: usize,
    theme: &PaletteTheme,
) -> PlanLine {
    let left_prefix = format!("  {left_label:<label_w$}");
    let left_prefix_w = UnicodeWidthStr::width(left_prefix.as_str());
    let val_budget = left_col_w.saturating_sub(left_prefix_w + 2);
    let fitted_left = if UnicodeWidthStr::width(left_val) <= val_budget {
        left_val.to_owned()
    } else if val_budget > 1 {
        let mut cut = super::ui::cut_to_width(left_val.chars(), val_budget - 1);
        cut.push('…');
        cut
    } else {
        String::new()
    };
    let used = left_prefix_w + UnicodeWidthStr::width(fitted_left.as_str());
    let gap = left_col_w.saturating_sub(used).max(2);
    let right_prefix = format!("{}{right_label:<label_w$}", " ".repeat(gap));
    PlanLine {
        segments: vec![
            (left_prefix, theme.muted()),
            (fitted_left, left_style),
            (right_prefix, theme.muted()),
            (right_val.to_owned(), right_style),
        ],
        right_align: false,
    }
}

fn prompt_summary_line(plan: &ExplainPlan, prompt_bytes: Option<usize>) -> String {
    let mut parts = Vec::new();
    let sys_bytes = plan.prompt.composed.as_ref().map_or_else(
        || plan.prompt.sources.iter().map(|src| src.bytes).sum(),
        |text| text.len() as u64,
    );
    if sys_bytes > 0 {
        parts.push(format!("system prompt {}", format_byte_size(sys_bytes)));
    } else {
        parts.push("no system prompt".to_owned());
    }
    if let Some(reminder) = plan.prompt.reminder.as_deref().filter(|r| !r.is_empty()) {
        if plan.prompt.reminder_delivered {
            parts.push(format!(
                "reminder {}",
                format_byte_size(reminder.len() as u64)
            ));
        } else {
            parts.push("reminder not delivered".to_owned());
        }
    }
    match prompt_bytes.filter(|&n| n > 0) {
        Some(n) => parts.push(format!("task prompt {}", format_byte_size(n as u64))),
        None => parts.push("no task prompt".to_owned()),
    }
    parts.join(" · ")
}

fn sandbox_summary_line(plan: &ExplainPlan) -> String {
    let mut parts = vec![plan.isolation.clone()];
    if let Some(sandbox) = &plan.sandbox {
        let binds = sandbox
            .mounts
            .iter()
            .filter(|mount| matches!(mount.kind.as_str(), "bind" | "ro-bind"))
            .count();
        if binds > 0 {
            let noun = if binds == 1 { "bind" } else { "binds" };
            parts.push(format!("{binds} {noun}"));
        }
    }
    if let Some(links) = &plan.skill_links {
        let count = links
            .actions
            .iter()
            .filter(|action| action.get("Link").is_some())
            .count();
        if count > 0 {
            let noun = if count == 1 {
                "skill link"
            } else {
                "skill links"
            };
            parts.push(format!("{count} {noun}"));
        }
    }
    parts.join(" · ")
}

fn build_plan_lines(
    plan: &ExplainPlan,
    prompt_bytes: Option<usize>,
    content_w: usize,
    wide: bool,
    theme: &PaletteTheme,
) -> Vec<PlanLine> {
    let mut lines = Vec::new();
    let model_text = plan.model.as_deref().unwrap_or("provider default");
    let header_subject = match plan.model.as_deref() {
        Some(model) => format!("{} on {model}", plan.target),
        None => plan.target.clone(),
    };
    let header_tail = if wide {
        format!("{header_subject}, as rimz agents explain resolves it now")
    } else {
        header_subject
    };
    lines.push(PlanLine {
        segments: vec![
            ("PLAN  ".to_owned(), theme.header()),
            (header_tail, theme.muted()),
        ],
        right_align: false,
    });

    let harness_style = provider_brand_key(&plan.kind)
        .map_or_else(|| theme.body(), |brand| theme.brand(&brand, false));
    let isolation_val = with_source(&plan.isolation, Some(&plan.isolation_source));
    let overrides_val = if plan.overrides.is_empty() {
        "none".to_owned()
    } else {
        plan.overrides.join(", ")
    };
    let effort_val = match plan.effort.as_deref() {
        Some(effort) => with_source(effort, plan.effort_source.as_deref()),
        None => "provider default".to_owned(),
    };
    let mode_val = plan
        .mode
        .as_deref()
        .unwrap_or("provider default")
        .to_owned();
    let fast_val = fmt_bool_field(plan.fast, plan.fast_source.as_deref());
    let code_mode_val = fmt_bool_field(plan.code_mode, plan.code_mode_source.as_deref());
    let budget_val = plan.budget.as_deref().unwrap_or("no cap").to_owned();
    let auto_compact_val = plan
        .auto_compact
        .map(|tokens| with_source(&tokens.to_string(), plan.auto_compact_source.as_deref()));

    if wide {
        lines.push(PlanLine::blank());
        let label_w = 14usize;
        let left_col_w = (content_w / 2).max(40).min(content_w);
        lines.push(kv_two_col_line(
            "target",
            &plan.target,
            theme.body(),
            "harness",
            &plan.kind,
            harness_style,
            left_col_w,
            label_w,
            theme,
        ));
        lines.push(kv_two_col_line(
            "account",
            &plan.account,
            theme.body(),
            "isolation",
            &isolation_val,
            theme.body(),
            left_col_w,
            label_w,
            theme,
        ));
        if let Some(profile) = &plan.profile {
            lines.push(kv_single_line(
                "profile",
                label_w,
                &profile_chain_text(profile),
                theme.body(),
                theme,
            ));
        }
        lines.push(kv_two_col_line(
            "model",
            model_text,
            theme.body(),
            "overrides",
            &overrides_val,
            theme.body(),
            left_col_w,
            label_w,
            theme,
        ));
        lines.push(kv_two_col_line(
            "effort",
            &effort_val,
            theme.body(),
            "mode",
            &mode_val,
            theme.body(),
            left_col_w,
            label_w,
            theme,
        ));
        lines.push(kv_two_col_line(
            "fast",
            &fast_val,
            theme.body(),
            "code-mode",
            &code_mode_val,
            theme.body(),
            left_col_w,
            label_w,
            theme,
        ));
        if let Some(compact) = auto_compact_val.as_deref() {
            lines.push(kv_two_col_line(
                "auto-compact",
                compact,
                theme.body(),
                "budget",
                &budget_val,
                theme.body(),
                left_col_w,
                label_w,
                theme,
            ));
        } else {
            lines.push(kv_single_line(
                "budget",
                label_w,
                &budget_val,
                theme.body(),
                theme,
            ));
        }
        lines.push(kv_single_line(
            "cwd",
            label_w,
            &plan.cwd,
            theme.body(),
            theme,
        ));
    } else {
        let label_w = 10usize;
        lines.push(kv_single_line(
            "harness",
            label_w,
            &plan.kind,
            harness_style,
            theme,
        ));
        lines.push(kv_single_line(
            "account",
            label_w,
            &plan.account,
            theme.body(),
            theme,
        ));
        lines.push(kv_single_line(
            "model",
            label_w,
            model_text,
            theme.body(),
            theme,
        ));
        lines.push(kv_single_line(
            "effort",
            label_w,
            &effort_val,
            theme.body(),
            theme,
        ));
        lines.push(kv_single_line(
            "mode",
            label_w,
            &mode_val,
            theme.body(),
            theme,
        ));
        lines.push(kv_single_line(
            "fast",
            label_w,
            &fast_val,
            theme.body(),
            theme,
        ));
        lines.push(kv_single_line(
            "overrides",
            label_w,
            &overrides_val,
            theme.body(),
            theme,
        ));
    }

    if !plan.warnings.is_empty() {
        if wide {
            lines.push(PlanLine::blank());
        }
        lines.push(PlanLine {
            segments: vec![
                ("WARNINGS  ".to_owned(), theme.header()),
                (plan.warnings.len().to_string(), theme.muted()),
            ],
            right_align: false,
        });
        let wrap_w = content_w.saturating_sub(2).max(1);
        for warning in &plan.warnings {
            let text = warning.strip_prefix("warning: ").unwrap_or(warning);
            let wrapped = wrap_lines(text, wrap_w);
            for (idx, chunk) in wrapped.into_iter().enumerate() {
                let prefix = if idx == 0 { "⚠ " } else { "  " };
                lines.push(PlanLine::plain(format!("{prefix}{chunk}"), theme.warn()));
            }
        }
    }

    if !wide {
        let label_w = 13usize;
        lines.push(kv_single_line(
            "target",
            label_w,
            &plan.target,
            theme.body(),
            theme,
        ));
        lines.push(kv_single_line(
            "isolation",
            label_w,
            &isolation_val,
            theme.body(),
            theme,
        ));
        if let Some(profile) = &plan.profile {
            lines.push(kv_single_line(
                "profile",
                label_w,
                &profile_chain_text(profile),
                theme.body(),
                theme,
            ));
        }
        lines.push(kv_single_line(
            "code-mode",
            label_w,
            &code_mode_val,
            theme.body(),
            theme,
        ));
        if let Some(compact) = auto_compact_val.as_deref() {
            lines.push(kv_single_line(
                "auto-compact",
                label_w,
                compact,
                theme.body(),
                theme,
            ));
        }
        lines.push(kv_single_line(
            "budget",
            label_w,
            &budget_val,
            theme.body(),
            theme,
        ));
        lines.push(kv_single_line(
            "cwd",
            label_w,
            &plan.cwd,
            theme.body(),
            theme,
        ));
    }

    if wide {
        lines.push(PlanLine::blank());
    }
    lines.push(PlanLine::plain("COMMAND".to_owned(), theme.header()));
    let cmd_label_w = 14usize;
    lines.push(kv_single_line(
        "program",
        cmd_label_w,
        &plan.program,
        theme.body(),
        theme,
    ));
    lines.push(kv_single_line(
        "provider argv",
        cmd_label_w,
        &fold_provider_argv(&plan.provider_argv),
        theme.body(),
        theme,
    ));
    if let Some(via) = summarize_wrapper_via(&plan.argv, &plan.provider_argv) {
        lines.push(kv_single_line(
            "via",
            cmd_label_w,
            &via,
            theme.body(),
            theme,
        ));
    }

    if wide {
        lines.push(PlanLine::blank());
    }
    lines.push(PlanLine {
        segments: vec![
            ("PROMPT  ".to_owned(), theme.header()),
            (prompt_summary_line(plan, prompt_bytes), theme.body()),
        ],
        right_align: false,
    });
    lines.push(PlanLine {
        segments: vec![
            ("SANDBOX  ".to_owned(), theme.header()),
            (sandbox_summary_line(plan), theme.body()),
        ],
        right_align: false,
    });

    lines
}

pub(super) fn render_plan_view(
    buf: &mut Buffer,
    area: Rect,
    plan_state: &mut PlanViewState,
    theme: &PaletteTheme,
) {
    if area.width < 4 || area.height == 0 {
        return;
    }
    let viewport = usize::from(area.height);
    plan_state.last_viewport_height = viewport;

    match &plan_state.load {
        PlanLoadState::Loading { frame, .. } => {
            plan_state.last_total_lines = 1;
            plan_state.scroll.offset = 0;
            let spinner = SPINNER_FRAMES[frame % SPINNER_FRAMES.len()];
            put_char(buf, area.x + 1, area.y, spinner, theme.accent());
            put_char(buf, area.x + 2, area.y, ' ', theme.body());
            put_truncated(
                buf,
                area.x + 3,
                area.y,
                usize::from(area.width.saturating_sub(4)),
                "resolving the plan…",
                theme.body(),
            );
        }
        PlanLoadState::Error { message, detail } => {
            let content_w = usize::from(area.width.saturating_sub(2)).max(1);
            let mut lines: Vec<(String, Style)> =
                wrap_lines(&format!("✗ explain failed: {message}"), content_w)
                    .into_iter()
                    .map(|line| (line, theme.alarm()))
                    .collect();
            let extra = detail
                .as_deref()
                .or(plan_state.target.preview_error_detail.as_deref())
                .map(str::trim)
                .filter(|text| !text.is_empty());
            if let Some(extra) = extra {
                lines.push((String::new(), theme.body()));
                lines.extend(
                    wrap_lines(extra, content_w)
                        .into_iter()
                        .map(|line| (line, theme.body())),
                );
            }
            plan_state.last_total_lines = lines.len();
            plan_state.scroll.clamp(lines.len(), viewport);
            for (row_idx, (line, style)) in lines
                .iter()
                .skip(plan_state.scroll.offset)
                .take(viewport)
                .enumerate()
            {
                if line.is_empty() {
                    continue;
                }
                put_truncated(
                    buf,
                    area.x + 1,
                    area.y + row_idx as u16,
                    content_w,
                    line,
                    *style,
                );
            }
            render_scroll_gutter(
                buf,
                area,
                plan_state.scroll.can_up(),
                plan_state.scroll.can_down(lines.len(), viewport),
                theme,
            );
        }
        PlanLoadState::Loaded { plan, .. } => {
            let wide = area.width >= 80;
            let content_w = usize::from(area.width.saturating_sub(3)).max(1);
            let mut lines =
                build_plan_lines(plan, plan_state.target.prompt_bytes, content_w, wide, theme);
            let closing = PlanLine::right_aligned(CLOSING_LINE.to_owned(), theme.muted());
            if lines.len() + 1 < viewport {
                let pad = viewport - lines.len() - 1;
                for _ in 0..pad {
                    lines.push(PlanLine::blank());
                }
            } else if wide {
                lines.push(PlanLine::blank());
            }
            lines.push(closing);

            let total = lines.len();
            plan_state.last_total_lines = total;
            plan_state.scroll.clamp(total, viewport);
            let visible = lines.iter().skip(plan_state.scroll.offset).take(viewport);
            for (row_idx, line) in visible.enumerate() {
                if line.segments.is_empty() {
                    continue;
                }
                let y = area.y + row_idx as u16;
                if line.right_align
                    && let Some((text, style)) = line.segments.first()
                {
                    let text_w = UnicodeWidthStr::width(text.as_str());
                    if text_w < content_w {
                        let rx = area.x + 1 + (content_w - text_w) as u16;
                        put_truncated(buf, rx, y, text_w, text, *style);
                    } else {
                        put_truncated(buf, area.x + 1, y, content_w, text, *style);
                    }
                } else {
                    let segs: Vec<StyledSeg<'_>> = line
                        .segments
                        .iter()
                        .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
                        .collect();
                    put_styled_segments(buf, area.x + 1, y, content_w, &segs, theme.body());
                }
            }
            render_scroll_gutter(
                buf,
                area,
                plan_state.scroll.can_up(),
                plan_state.scroll.can_down(total, viewport),
                theme,
            );
        }
    }
}
