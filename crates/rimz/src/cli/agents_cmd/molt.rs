//! CLI input and receipt for the calling agent's fresh-session swap.

use super::*;
use rimz::harness::ancestry::resolve_caller;
use rimz::launcher::molt::{MoltErr, MoltOverrides, MoltSource};

#[derive(Debug, Args)]
pub(super) struct MoltArgs {
    /// Context and instructions for the fresh session.
    #[arg(value_name = "NOTE")]
    note: Option<String>,
    /// Read the note from stdin; an inline instruction goes first.
    #[arg(long)]
    pub(super) stdin: bool,
    /// Harness for the fresh session (name, alias, or launch variant); requires `--model` and
    /// refuses no-model harnesses (`droid`, `deepseek`).
    #[arg(long, value_name = "HARNESS", value_parser = rimz::agents::resolve_harness)]
    harness: Option<rimz::agents::Runtime>,
    #[command(flatten)]
    _retired_agent: crate::cli::RetiredAgentFlagArg,
    /// Model for the fresh session (switches to that model's provider; Pi/OpenCode profiles keep
    /// their harness).
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,
    /// Reasoning effort for the fresh session (provider-specific levels).
    #[arg(long, value_name = "LEVEL")]
    effort: Option<String>,
    /// Keep this session open until it has rested this long after its turn ends (`3m`);
    /// by default it closes when the turn ends.
    #[arg(long, value_name = "REST", value_parser = rimz::utils::time::parse_compact_duration)]
    when_idle: Option<std::time::Duration>,
}

pub(super) fn run_molt(args: MoltArgs, globals: &GlobalFlags) -> Result<()> {
    let ctx = match Ctx::open(globals) {
        Ok(ctx) => ctx,
        Err(_) if resolve_caller(&[]).is_none() => return Err(molt_error(MoltErr::OutsideAgent)),
        Err(error) => return Err(error),
    };
    let source = MoltSource::resolve(&ctx.store).map_err(molt_error)?;
    let piped = if args.stdin {
        crate::cli::send::read_stdin_prompt()?
    } else {
        None
    };
    let note = crate::cli::send::combine_text_prompt(args.note.as_deref(), piped.as_deref())
        .ok_or_else(|| molt_error(MoltErr::EmptyNote))?;
    let molted = source
        .launch(
            &ctx.workspace,
            ctx.mux(),
            &crate::cli::machine_config(),
            note,
            MoltOverrides {
                harness: args.harness,
                model: args.model,
                effort: args.effort,
            },
            |notice| writeln!(crate::cli::render::err(), "{notice}"),
        )
        .map_err(|failure| molt_error(failure.error))?;
    let mut out = crate::cli::render::out();
    // The replacement has bound, so a receipt that fails to print still lets
    // the replaced session go.
    let rest = args.when_idle.unwrap_or_default();
    let receipt = writeln!(out, "{}", receipt(&molted.handle, molted.name(), rest))
        .and_then(|()| out.flush());
    molted.close_when_rested(rest, |notice| {
        writeln!(crate::cli::render::err(), "{notice}")
    });
    Ok(receipt?)
}

fn receipt(handle: &str, name: Option<&str>, rest: std::time::Duration) -> String {
    let closes = if rest.is_zero() {
        "when this turn ends".to_owned()
    } else {
        format!(
            "after {} idle once this turn ends",
            rimz::harness::schedule::arm::duration_label(rest)
        )
    };
    format!(
        "molted {} into a fresh session beside this one; this session closes {closes}\nnext: rimz agents show {handle}",
        rimz::address::handle_with_name(handle, name)
    )
}

/// The hidden helper a replaced session's turn-end hook spawns to close it once rested.
pub(super) fn run_molt_close(request: rimz::launcher::molt::MoltCloseRequest) -> Result<()> {
    let ctx = Ctx::for_workspace(request.workspace_id.clone(), None)?;
    rimz::launcher::molt::close_rested(&ctx.workspace, &ctx.store, &request)
}

fn molt_error(error: MoltErr) -> anyhow::Error {
    match error {
        MoltErr::OutsideAgent | MoltErr::EmptyNote => UsageError::new(error.to_string()).into(),
        MoltErr::Other(error) => crate::cli::render::rewrite_harness_refusal_without_tier(error),
        error => error.into(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn receipt_names_a_differing_name_in_prose_and_keeps_the_command_bare() {
        assert_eq!(
            super::receipt("@coder", Some("round-binder"), std::time::Duration::ZERO),
            "molted @coder (@round-binder) into a fresh session beside this one; this session closes when this turn ends\nnext: rimz agents show @coder"
        );
        assert_eq!(
            super::receipt("@coder", Some("coder"), std::time::Duration::ZERO),
            "molted @coder into a fresh session beside this one; this session closes when this turn ends\nnext: rimz agents show @coder"
        );
    }

    #[test]
    fn molt_error_renders_harness_refusals_without_tier_advice() {
        use rimz::config::{HarnessRefusal, HarnessTargetKind, HarnessTargetModel};
        use rimz::harness::plan::{LaunchFinalizeError, ResolveLaunchError};
        use rimz::harness::spec::LayoutErr;
        use rimz::launcher::molt::MoltErr;

        let claude = rimz::agents::find_runtime("claude").expect("claude");
        let codex = rimz::agents::find_runtime("codex").expect("codex");
        let deepseek = rimz::agents::find_runtime("deepseek").expect("deepseek");
        let cases = [
            (
                "needs model",
                anyhow::Error::from(ResolveLaunchError::Layout(LayoutErr::Harness(Box::new(
                    HarnessRefusal::NeedsModel {
                        harness: codex,
                        target_kind: HarnessTargetKind::AgentProfile,
                        target_name: "worker".to_owned(),
                        runtime_kind: "claude".to_owned(),
                        moves_with_model: true,
                        model: HarnessTargetModel::Named {
                            model: "opus".to_owned(),
                            provider_kind: Some("claude"),
                        },
                    },
                )))),
                "Agent profile `worker` runs `opus`, a Claude model; `--harness` alone does not \
                 change the model. Pass the `--model` you want; it moves `worker` to that model's \
                 provider. Add `--harness` only to run that model through another provider's plan.",
            ),
            (
                "plain fallback",
                anyhow::Error::from(ResolveLaunchError::Layout(LayoutErr::Harness(Box::new(
                    HarnessRefusal::NeedsModelPlain { harness: codex },
                )))),
                "Harness `codex` alone does not change the model; pass the `--model` you want \
                 with it, or drop `--harness`.",
            ),
            (
                "no model support",
                anyhow::Error::from(ResolveLaunchError::Layout(LayoutErr::Harness(Box::new(
                    HarnessRefusal::NoModelSupport { harness: deepseek },
                )))),
                "Harness `deepseek` takes no model, so `--harness` cannot pin it; launch \
                 `deepseek` by name instead.",
            ),
            (
                "incompatible model",
                anyhow::Error::from(LaunchFinalizeError::IncompatibleHarnessModel(
                    HarnessRefusal::IncompatibleModel {
                        harness: claude,
                        model: "neon".to_owned(),
                        model_kind: "antigravity",
                    },
                )),
                "`neon` is an Antigravity model, and harness `claude` cannot run it; pass a \
                 Claude `--model` or drop `--harness`.",
            ),
        ];

        for (label, inner, want) in cases {
            let err = super::molt_error(MoltErr::Other(inner));
            let line = crate::cli::render::error_line(&err);
            assert_eq!(line, want, "{label}");
            assert!(!line.contains("--tier"), "{label}: {line}");
            let report =
                crate::cli::render::format_report_for_test(&err, &["rimz", "agents", "molt"]);
            assert_eq!(report, format!("error: {want}\n"), "{label}");
        }

        // Non-harness errors keep their concrete type so Blocker/UsageError rendering survives.
        let blocker = rimz::blocker::Blocker::new("blocked");
        let preserved = super::molt_error(MoltErr::Other(anyhow::Error::from(blocker)));
        assert!(preserved.downcast_ref::<rimz::blocker::Blocker>().is_some());
    }
}
