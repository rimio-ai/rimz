use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agents::{LaunchPreset, PermissionMode, Runtime};
use crate::config::tiers::ModelTier;
use crate::config::{HarnessRefusal, Isolation};
use crate::harness::budget::BudgetSpec;
use crate::ids::LoginName;

pub fn normalized_preset_value(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SeatRequestError {
    #[error(transparent)]
    Harness(#[from] HarnessRefusal),
    #[error("{0}")]
    Conflict(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SeatRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "harness_serde"
    )]
    pub harness: Option<Runtime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<LoginName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Isolation>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "budget_serde"
    )]
    pub budget: Option<BudgetSpec>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::utils::time::duration_serde::optional"
    )]
    pub timeout: Option<Duration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct SeatChoices {
    pub profile: Option<String>,
    pub harness: Option<Runtime>,
    pub model: Option<String>,
    pub tier: Option<ModelTier>,
    pub effort: Option<String>,
    pub account: Option<LoginName>,
    pub mode: Option<PermissionMode>,
    pub isolation: Option<Isolation>,
    pub budget: Option<BudgetSpec>,
    pub timeout: Option<Duration>,
    pub max_turns: Option<u32>,
    pub fast: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchKnobs {
    pub auto_compact: Option<String>,
    pub system_prompt_file: Option<PathBuf>,
    pub append_system_prompt_files: Vec<PathBuf>,
    pub passthrough: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct LaunchOverrides {
    pub login: Option<LoginName>,
    pub mode: Option<PermissionMode>,
    pub tier: Option<ModelTier>,
    pub harness: Option<Runtime>,
    pub preset: LaunchPreset,
    pub isolation: Option<Isolation>,
    pub passthrough: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SeatInputs {
    pub(crate) spec: Option<String>,
    pub(crate) overrides: LaunchOverrides,
    pub(crate) budget: Option<BudgetSpec>,
    pub(crate) max_turns: Option<u32>,
    pub(crate) timeout: Option<Duration>,
}

impl SeatRequest {
    pub fn for_profile(profile: impl Into<String>) -> Self {
        Self {
            profile: Some(profile.into()),
            ..Self::default()
        }
    }

    pub fn from_choices(choices: SeatChoices) -> Result<Self, SeatRequestError> {
        let model = normalized_preset_value(choices.model.as_deref());
        let effort = normalized_preset_value(choices.effort.as_deref());
        if let Some(harness) = choices.harness {
            HarnessRefusal::check_pin(harness)?;
        }
        crate::config::engine::check_tier_model_conflict(model.as_deref(), choices.tier)
            .map_err(SeatRequestError::Conflict)?;
        Ok(Self {
            profile: choices.profile,
            harness: choices.harness,
            model: choices.tier.map(|tier| tier.to_string()).or(model),
            effort,
            account: choices.account,
            mode: choices.mode,
            isolation: choices.isolation,
            budget: choices.budget,
            timeout: choices.timeout,
            max_turns: choices.max_turns,
            fast: choices.fast,
        })
    }

    pub(crate) fn to_seat_inputs(&self) -> SeatInputs {
        self.to_seat_inputs_with_knobs(None)
    }

    pub(crate) fn to_seat_inputs_with_knobs(&self, knobs: Option<&LaunchKnobs>) -> SeatInputs {
        let normalized_model = normalized_preset_value(self.model.as_deref());
        let (tier, model) = match normalized_model {
            Some(raw) => match ModelTier::from_model(&raw) {
                Some(tier) => (Some(tier), None),
                None => (None, Some(raw)),
            },
            None => (None, None),
        };
        let effort = normalized_preset_value(self.effort.as_deref());
        let (auto_compact, system_prompt_file, append_system_prompt_files, passthrough) =
            match knobs {
                Some(knobs) => (
                    knobs.auto_compact.clone(),
                    knobs.system_prompt_file.clone(),
                    knobs.append_system_prompt_files.clone(),
                    knobs.passthrough.clone(),
                ),
                None => (None, None, Vec::new(), Vec::new()),
            };
        SeatInputs {
            spec: self.profile.clone(),
            overrides: LaunchOverrides {
                login: self.account.clone(),
                mode: self.mode,
                tier,
                harness: self.harness,
                preset: LaunchPreset {
                    model,
                    effort,
                    auto_compact,
                    system_prompt_file,
                    append_system_prompt_files,
                    fast: self.fast,
                },
                isolation: self.isolation,
                passthrough,
            },
            budget: self.budget,
            max_turns: self.max_turns,
            timeout: self.timeout,
        }
    }
}

mod harness_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::agents::{Runtime, resolve_optional_harness};

    pub(super) fn serialize<S: Serializer>(
        value: &Option<Runtime>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(runtime) => serializer.serialize_str(runtime.name()),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Runtime>, D::Error> {
        let raw = Option::<String>::deserialize(deserializer)?;
        resolve_optional_harness(raw.as_deref()).map_err(serde::de::Error::custom)
    }
}

mod budget_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::agents::BudgetWindow;
    use crate::harness::budget::BudgetSpec;

    pub(super) fn serialize<S: Serializer>(
        value: &Option<BudgetSpec>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let Some(spec) = value else {
            return serializer.serialize_none();
        };
        let suffix = match spec.window {
            BudgetWindow::Session => "",
            BudgetWindow::Day => "/day",
            BudgetWindow::Turn => {
                return Err(serde::ser::Error::custom(
                    "budget window `/turn` cannot be serialized in a seat request",
                ));
            }
            BudgetWindow::Month => {
                return Err(serde::ser::Error::custom(
                    "budget window `/month` cannot be serialized in a seat request",
                ));
            }
        };
        serializer.serialize_str(&format!("${}{suffix}", spec.cap_usd))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<BudgetSpec>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|raw| raw.parse::<BudgetSpec>().map_err(serde::de::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{BudgetWindow, resolve_harness};

    #[test]
    fn seat_request_round_trips_and_refuses_unknown_fields() {
        let empty = SeatRequest::default();
        assert_eq!(serde_json::to_string(&empty).unwrap(), "{}");
        assert_eq!(serde_json::from_str::<SeatRequest>("{}").unwrap(), empty);

        let full = SeatRequest {
            profile: Some("planner".to_owned()),
            harness: Some(resolve_harness("opencode-mini").unwrap()),
            model: Some("senior".to_owned()),
            effort: Some("high".to_owned()),
            account: Some("work".parse().unwrap()),
            mode: Some(PermissionMode::AutoApprove),
            isolation: Some(Isolation::Scoped),
            budget: Some("20/day".parse().unwrap()),
            timeout: Some(Duration::from_secs(90 * 60)),
            max_turns: Some(12),
            fast: Some(true),
        };
        let value = serde_json::to_value(&full).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "profile": "planner",
                "harness": "opencode-mini",
                "model": "senior",
                "effort": "high",
                "account": "work",
                "mode": "auto-approve",
                "isolation": "scoped",
                "budget": "$20/day",
                "timeout": "90m",
                "maxTurns": 12,
                "fast": true,
            })
        );
        let decoded: SeatRequest = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, full);

        for (raw_budget, expected_usd, expected_window) in [
            ("5", 5.0, BudgetWindow::Session),
            ("$4.50", 4.5, BudgetWindow::Session),
            ("20/day", 20.0, BudgetWindow::Day),
        ] {
            let parsed: SeatRequest =
                serde_json::from_value(serde_json::json!({ "budget": raw_budget })).unwrap();
            assert_eq!(
                parsed.budget,
                Some(BudgetSpec {
                    cap_usd: expected_usd,
                    window: expected_window,
                })
            );
        }

        let unknown = serde_json::from_str::<SeatRequest>(r#"{"profile":"claude","bogus":1}"#)
            .expect_err("unknown fields must be rejected");
        assert!(unknown.to_string().contains("unknown field"), "{unknown}");

        let bad_harness = serde_json::from_str::<SeatRequest>(r#"{"harness":"not-a-harness"}"#)
            .expect_err("unknown harness must be rejected");
        assert!(
            bad_harness.to_string().contains("unknown harness"),
            "{bad_harness}"
        );
    }

    #[test]
    fn seat_request_refuses_to_serialize_turn_and_month_budgets() {
        for window in [BudgetWindow::Turn, BudgetWindow::Month] {
            let request = SeatRequest {
                budget: Some(BudgetSpec {
                    cap_usd: 5.0,
                    window,
                }),
                ..SeatRequest::default()
            };
            let err = serde_json::to_string(&request)
                .expect_err("non-parseable budget windows must refuse to serialize");
            assert!(err.to_string().contains("budget window"), "{err}");
        }
    }

    #[test]
    fn from_choices_collapses_tier_and_refuses_conflicts() {
        let both = SeatRequest::from_choices(SeatChoices {
            profile: Some("claude".to_owned()),
            model: Some("opus".to_owned()),
            tier: Some(ModelTier::Senior),
            ..SeatChoices::default()
        })
        .expect_err("both tier and model must refuse");
        assert_eq!(both.to_string(), "choose one of --tier and --model");

        for raw in ["senior", "  senior  "] {
            let tier_in_model = SeatRequest::from_choices(SeatChoices {
                profile: Some("claude".to_owned()),
                model: Some(raw.to_owned()),
                ..SeatChoices::default()
            })
            .expect_err("tier name in model must refuse");
            assert_eq!(tier_in_model.to_string(), "use `--tier senior`");
        }

        let droid_err = SeatRequest::from_choices(SeatChoices {
            profile: Some("claude".to_owned()),
            harness: Some(resolve_harness("droid").unwrap()),
            model: Some("senior".to_owned()),
            ..SeatChoices::default()
        })
        .expect_err("no-model harness pin must refuse ahead of conflict");
        assert!(matches!(
            droid_err,
            SeatRequestError::Harness(HarnessRefusal::NoModelSupport { .. })
        ));
        let as_anyhow = anyhow::Error::from(droid_err);
        assert!(matches!(
            as_anyhow.downcast_ref::<SeatRequestError>(),
            Some(SeatRequestError::Harness(
                HarnessRefusal::NoModelSupport { .. }
            ))
        ));

        let collapsed = SeatRequest::from_choices(SeatChoices {
            profile: Some("claude".to_owned()),
            model: Some("   ".to_owned()),
            tier: Some(ModelTier::Senior),
            effort: Some(" high ".to_owned()),
            ..SeatChoices::default()
        })
        .expect("blank model with tier must collapse cleanly");
        assert_eq!(collapsed.model.as_deref(), Some("senior"));
        assert_eq!(collapsed.effort.as_deref(), Some("high"));

        let inputs = collapsed.to_seat_inputs();
        assert_eq!(inputs.spec.as_deref(), Some("claude"));
        assert_eq!(inputs.overrides.tier, Some(ModelTier::Senior));
        assert_eq!(inputs.overrides.preset.model, None);
        assert_eq!(inputs.overrides.preset.effort.as_deref(), Some("high"));

        let named_model = SeatRequest::from_choices(SeatChoices {
            profile: Some("claude".to_owned()),
            model: Some(" opus ".to_owned()),
            ..SeatChoices::default()
        })
        .unwrap();
        assert_eq!(named_model.model.as_deref(), Some("opus"));
        let model_inputs = named_model.to_seat_inputs();
        assert_eq!(model_inputs.overrides.tier, None);
        assert_eq!(model_inputs.overrides.preset.model.as_deref(), Some("opus"));
    }

    #[test]
    fn preset_values_trim_and_drop_blanks() {
        assert_eq!(
            normalized_preset_value(Some(" gpt-5 ")),
            Some("gpt-5".to_owned())
        );
        assert_eq!(normalized_preset_value(Some("  ")), None);
        assert_eq!(normalized_preset_value(None), None);
    }
}
