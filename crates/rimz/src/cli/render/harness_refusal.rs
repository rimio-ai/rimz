//! Surface-specific rendering for [`rimz::config::HarnessRefusal`].
//!
//! Domain code returns structured [`HarnessRefusal`] facts whose `Display` speaks in tool-field
//! terms (`harness`/`model`, no `tier`). This shared CLI-layer module finds the refusal across its
//! transparent wrappers on the error's cause chain and renders it through
//! [`HarnessRefusal::render`] in the calling surface's vocabulary: CLI flags (`--harness`,
//! `--model`, and `--tier` on commands that support tiers) or fanout task JSON keys (`harness`,
//! `model`, `tier`).

use rimz::config::{HarnessRefusal, HarnessRefusalSurface};
use rimz::harness::plan::{LaunchFinalizeError, ResolveLaunchError};
use rimz::harness::resume::PostureDegrade;
use rimz::harness::seat::SeatRequestError;
use rimz::harness::spec::LayoutErr;

pub(super) const CLI_SURFACE: HarnessRefusalSurface = HarnessRefusalSurface {
    harness: "`--harness`",
    model: "`--model`",
    tier: Some("`--tier`"),
};

pub(super) const CLI_NO_TIER_SURFACE: HarnessRefusalSurface = HarnessRefusalSurface {
    harness: "`--harness`",
    model: "`--model`",
    tier: None,
};

pub(super) const FANOUT_TASK_SURFACE: HarnessRefusalSurface = HarnessRefusalSurface {
    harness: "`harness`",
    model: "`model`",
    tier: Some("`tier`"),
};

/// Find a [`HarnessRefusal`] anywhere in `error`'s cause chain, reaching through transparent
/// `thiserror` wrappers that forward `source()` past the inner variant.
///
/// Trap: because those wrappers use `#[error(transparent)]`, a new transparent wrapper around
/// [`HarnessRefusal`] (or around one of the wrappers below) will silently fall back to tool-field
/// wording on CLI surfaces until it is added here.
pub(super) fn find_refusal(error: &anyhow::Error) -> Option<&HarnessRefusal> {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<rimz::launcher::MiddlewareError>()
            .is_some_and(rimz::launcher::MiddlewareError::is_refusal)
    }) {
        return None;
    }
    error.chain().find_map(|cause| {
        if let Some(refusal) = cause.downcast_ref::<HarnessRefusal>() {
            return Some(refusal);
        }
        if let Some(LayoutErr::Harness(refusal)) = cause.downcast_ref::<LayoutErr>() {
            return Some(refusal);
        }
        if let Some(ResolveLaunchError::Layout(LayoutErr::Harness(refusal))) =
            cause.downcast_ref::<ResolveLaunchError>()
        {
            return Some(refusal);
        }
        if let Some(LaunchFinalizeError::IncompatibleHarnessModel(refusal)) =
            cause.downcast_ref::<LaunchFinalizeError>()
        {
            return Some(refusal);
        }
        if let Some(PostureDegrade::IncompatibleHarness(refusal)) =
            cause.downcast_ref::<PostureDegrade>()
        {
            return Some(refusal);
        }
        if let Some(SeatRequestError::Harness(refusal)) = cause.downcast_ref::<SeatRequestError>() {
            return Some(refusal);
        }
        None
    })
}

pub(super) fn rewrite_messages(
    error: &anyhow::Error,
    surface: HarnessRefusalSurface,
) -> Vec<String> {
    let messages = rimz::utils::distinct_error_messages(error);
    let Some(refusal) = find_refusal(error) else {
        return messages;
    };
    let tool = refusal.to_string();
    let rendered = refusal.render(surface);
    messages
        .into_iter()
        .map(|message| {
            if message == tool {
                rendered.clone()
            } else {
                message.replace(&tool, &rendered)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use rimz::agents;
    use rimz::config::tiers::ModelTier;
    use rimz::config::{HarnessTargetKind, HarnessTargetModel};

    use super::*;

    fn rt(name: &str) -> agents::Runtime {
        agents::find_runtime(name).expect("registered runtime")
    }

    #[test]
    fn renders_every_harness_refusal_shape_in_cli_flag_terms() {
        let cases = [
            (
                "subagent named provider model",
                HarnessRefusal::NeedsModel {
                    harness: rt("claude"),
                    target_kind: HarnessTargetKind::SubagentProfile,
                    target_name: "advisor".to_owned(),
                    runtime_kind: "antigravity".to_owned(),
                    moves_with_model: true,
                    model: HarnessTargetModel::Named {
                        model: "neon".to_owned(),
                        provider_kind: Some("antigravity"),
                    },
                },
                "Subagent profile `advisor` runs `neon`, an Antigravity model; `--harness` alone \
                 does not change the model. Pass the `--model` or `--tier` you want; it moves \
                 `advisor` to that model's provider. Add `--harness` only to run that model \
                 through another provider's plan.",
                "Subagent profile `advisor` runs `neon`, an Antigravity model; `--harness` alone \
                 does not change the model. Pass the `--model` you want; it moves `advisor` to \
                 that model's provider. Add `--harness` only to run that model through another \
                 provider's plan.",
            ),
            (
                "pi profile with model",
                HarnessRefusal::NeedsModel {
                    harness: rt("claude"),
                    target_kind: HarnessTargetKind::SubagentProfile,
                    target_name: "x".to_owned(),
                    runtime_kind: "pi".to_owned(),
                    moves_with_model: false,
                    model: HarnessTargetModel::Named {
                        model: "opus".to_owned(),
                        provider_kind: Some("claude"),
                    },
                },
                "Subagent profile `x` runs `opus` on Pi, which keeps its own harness under any \
                 model; `--harness` alone does not change the model. Pass both `--harness` and \
                 the `--model` or `--tier` you want.",
                "Subagent profile `x` runs `opus` on Pi, which keeps its own harness under any \
                 model; `--harness` alone does not change the model. Pass both `--harness` and \
                 the `--model` you want.",
            ),
            (
                "inherit profile",
                HarnessRefusal::NeedsModel {
                    harness: rt("claude"),
                    target_kind: HarnessTargetKind::SubagentProfile,
                    target_name: "advisor".to_owned(),
                    runtime_kind: String::new(),
                    moves_with_model: true,
                    model: HarnessTargetModel::Inherit,
                },
                "Subagent profile `advisor` inherits your model; `--harness` alone does not \
                 change the model. Pass the `--model` or `--tier` you want; it moves `advisor` \
                 to that model's provider. Add `--harness` only to run that model through another \
                 provider's plan.",
                "Subagent profile `advisor` inherits your model; `--harness` alone does not \
                 change the model. Pass the `--model` you want; it moves `advisor` to that \
                 model's provider. Add `--harness` only to run that model through another \
                 provider's plan.",
            ),
            (
                "tier profile",
                HarnessRefusal::NeedsModel {
                    harness: rt("codex"),
                    target_kind: HarnessTargetKind::AgentProfile,
                    target_name: "worker".to_owned(),
                    runtime_kind: "claude".to_owned(),
                    moves_with_model: true,
                    model: HarnessTargetModel::Tier(ModelTier::Senior),
                },
                "Agent profile `worker` runs the senior tier; `--harness` alone does not change \
                 the model. Pass the `--model` or `--tier` you want; it moves `worker` to that \
                 model's provider. Add `--harness` only to run that model through another \
                 provider's plan.",
                "Agent profile `worker` runs the senior tier; `--harness` alone does not change \
                 the model. Pass the `--model` you want; it moves `worker` to that model's \
                 provider. Add `--harness` only to run that model through another provider's \
                 plan.",
            ),
            (
                "provider default",
                HarnessRefusal::NeedsModel {
                    harness: rt("codex"),
                    target_kind: HarnessTargetKind::BareHarness,
                    target_name: "claude".to_owned(),
                    runtime_kind: "claude".to_owned(),
                    moves_with_model: false,
                    model: HarnessTargetModel::ProviderDefault,
                },
                "`claude` runs Claude's default model; `--harness` alone does not change the \
                 model. Pass both `--harness` and the `--model` or `--tier` you want.",
                "`claude` runs Claude's default model; `--harness` alone does not change the \
                 model. Pass both `--harness` and the `--model` you want.",
            ),
            (
                "plain fallback",
                HarnessRefusal::NeedsModelPlain {
                    harness: rt("claude"),
                },
                "Harness `claude` alone does not change the model; pass the `--model` or `--tier` \
                 you want with it, or drop `--harness`.",
                "Harness `claude` alone does not change the model; pass the `--model` you want \
                 with it, or drop `--harness`.",
            ),
            (
                "no model support",
                HarnessRefusal::NoModelSupport {
                    harness: rt("droid"),
                },
                "Harness `droid` takes no model, so `--harness` cannot pin it; launch `droid` by \
                 name instead.",
                "Harness `droid` takes no model, so `--harness` cannot pin it; launch `droid` by \
                 name instead.",
            ),
            (
                "incompatible model",
                HarnessRefusal::IncompatibleModel {
                    harness: rt("claude"),
                    model: "neon".to_owned(),
                    model_kind: "antigravity",
                },
                "`neon` is an Antigravity model, and harness `claude` cannot run it; pass a \
                 Claude `--model` or `--tier`, or drop `--harness`.",
                "`neon` is an Antigravity model, and harness `claude` cannot run it; pass a \
                 Claude `--model` or drop `--harness`.",
            ),
        ];

        let actual: Vec<(&str, String, String)> = cases
            .iter()
            .map(|(label, refusal, _, _)| {
                (
                    *label,
                    refusal.render(CLI_SURFACE),
                    refusal.render(CLI_NO_TIER_SURFACE),
                )
            })
            .collect();
        let expected: Vec<(&str, String, String)> = cases
            .iter()
            .map(|(label, _, with_tier, without_tier)| {
                (*label, (*with_tier).to_owned(), (*without_tier).to_owned())
            })
            .collect();
        assert_eq!(actual, expected);

        // Fanout tasks use JSON field names (`harness`, `model`, `tier`), never `--` flags.
        let fanout_cases = [
            (
                "needs model",
                &cases[0].1,
                "Subagent profile `advisor` runs `neon`, an Antigravity model; `harness` alone \
                 does not change the model. Pass the `model` or `tier` you want; it moves \
                 `advisor` to that model's provider. Add `harness` only to run that model through \
                 another provider's plan.",
            ),
            (
                "plain fallback",
                &cases[5].1,
                "Harness `claude` alone does not change the model; pass the `model` or `tier` you \
                 want with it, or drop `harness`.",
            ),
            (
                "no model support",
                &cases[6].1,
                "Harness `droid` takes no model, so `harness` cannot pin it; launch `droid` by \
                 name instead.",
            ),
            (
                "incompatible model",
                &cases[7].1,
                "`neon` is an Antigravity model, and harness `claude` cannot run it; pass a \
                 Claude `model` or `tier`, or drop `harness`.",
            ),
        ];
        for (label, refusal, want) in fanout_cases {
            assert_eq!(refusal.render(FANOUT_TASK_SURFACE), want, "{label}");
        }
    }

    #[test]
    fn cli_report_rewrites_refusal_through_every_wrapper_chain() {
        let refusal = HarnessRefusal::IncompatibleModel {
            harness: rt("claude"),
            model: "neon".to_owned(),
            model_kind: "antigravity",
        };
        let tool = refusal.to_string();
        let want = refusal.render(CLI_SURFACE);
        let want_fanout = refusal.render(FANOUT_TASK_SURFACE);

        let wrapped = [
            ("direct", anyhow::Error::from(refusal.clone())),
            (
                "layout",
                anyhow::Error::from(LayoutErr::Harness(Box::new(refusal.clone()))),
            ),
            (
                "resolve_launch",
                anyhow::Error::from(ResolveLaunchError::Layout(LayoutErr::Harness(Box::new(
                    refusal.clone(),
                )))),
            ),
            (
                "finalize",
                anyhow::Error::from(LaunchFinalizeError::IncompatibleHarnessModel(
                    refusal.clone(),
                )),
            ),
            (
                "posture_degrade",
                anyhow::Error::from(PostureDegrade::IncompatibleHarness(refusal.clone())),
            ),
            (
                "seat_request",
                anyhow::Error::from(SeatRequestError::Harness(refusal.clone())),
            ),
        ];

        for (label, err) in wrapped {
            assert_eq!(
                format!("{err:#}"),
                tool,
                "{label}: {{:#}} must not duplicate"
            );
            assert_eq!(crate::cli::render::error_line(&err), want, "{label}");
            let fanout_err = crate::cli::render::rewrite_harness_refusal_for_fanout(err);
            assert_eq!(
                crate::cli::render::error_line(&fanout_err),
                want_fanout,
                "{label}: fanout rewrite must survive render::report without CLI flags"
            );
        }

        let with_ctx = anyhow::Error::from(ResolveLaunchError::Layout(LayoutErr::Harness(
            Box::new(refusal),
        )))
        .context("task 2");
        assert_eq!(
            crate::cli::render::error_line(&with_ctx),
            format!("task 2: {want}")
        );

        let fanout_ctx = crate::cli::render::rewrite_harness_refusal_for_fanout(with_ctx);
        assert_eq!(
            crate::cli::render::error_line(&fanout_ctx),
            format!("task 2: {want_fanout}")
        );

        // Non-harness errors pass through `rewrite_harness_refusal_for_fanout` with their type
        // intact.
        let blocker = rimz::blocker::Blocker::new("blocked");
        let passed =
            crate::cli::render::rewrite_harness_refusal_for_fanout(anyhow::Error::from(blocker));
        assert!(passed.downcast_ref::<rimz::blocker::Blocker>().is_some());
    }

    #[test]
    fn middleware_attributed_harness_refusal_keeps_request_field_wording() {
        let refusal = HarnessRefusal::IncompatibleModel {
            harness: rt("claude"),
            model: "neon".to_owned(),
            model_kind: "antigravity",
        };
        let tool = refusal.to_string();
        let attributed = anyhow::Error::new(rimz::launcher::MiddlewareError::refusal(
            anyhow::Error::from(refusal),
            vec![rimz::harness::middleware::MiddlewareChange {
                stem: "pin".to_owned(),
                file: std::path::PathBuf::from("/mw/pin.js"),
                fields: vec![rimz::harness::middleware::RequestField::Harness],
            }],
        ));
        let rendered = crate::cli::render::error_line(&attributed);
        assert!(
            rendered.contains(&tool)
                && !rendered.contains("--harness")
                && !rendered.contains("--model"),
            "middleware-attributed refusal must keep request-field wording: {rendered}"
        );
        assert!(
            rendered.contains("/mw/pin.js"),
            "middleware-attributed refusal must keep middleware file: {rendered}"
        );
    }
}
