use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::utils::time::{DurationUnit, parse_duration_units};

const DEFAULT_MIN_GAIN: &str = "72h";

const MIN_GAIN_UNITS: &[DurationUnit] = &[
    DurationUnit::Second,
    DurationUnit::Minute,
    DurationUnit::Hour,
    DurationUnit::Day,
];

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpendOrder {
    #[default]
    CreditsFirst,
    ResetsFirst,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RedeemLevel {
    #[default]
    Rescue,
    Gain,
    Paced,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AutoRedeemConfig {
    pub level: RedeemLevel,
    pub min_gain: String,
    pub spend_order: SpendOrder,
    #[serde(flatten)]
    pub(crate) providers: BTreeMap<String, ProviderRedeem>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct ProviderRedeem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) level: Option<RedeemLevel>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_min_gain"
    )]
    min_gain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) spend_order: Option<SpendOrder>,
}

impl Default for AutoRedeemConfig {
    fn default() -> Self {
        Self {
            level: RedeemLevel::default(),
            min_gain: DEFAULT_MIN_GAIN.to_owned(),
            spend_order: SpendOrder::default(),
            providers: BTreeMap::new(),
        }
    }
}

impl AutoRedeemConfig {
    pub(crate) fn min_gain_for(&self, provider: Option<&ProviderRedeem>) -> Duration {
        let min_gain = provider
            .and_then(|provider| provider.min_gain.as_deref())
            .unwrap_or(&self.min_gain);
        parse_min_gain(min_gain).unwrap_or_else(|_| default_min_gain())
    }
}

impl<'de> Deserialize<'de> for AutoRedeemConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Table;

        impl<'de> Visitor<'de> for Table {
            type Value = AutoRedeemConfig;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("the [harness.auto_redeem] table")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut config = AutoRedeemConfig::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "level" => config.level = map.next_value()?,
                        "min_gain" => {
                            let raw = map.next_value::<String>()?;
                            parse_min_gain(&raw).map_err(serde::de::Error::custom)?;
                            config.min_gain = raw;
                        }
                        "spend_order" => config.spend_order = map.next_value()?,
                        kind if crate::agents::known_kinds().any(|known| known == kind) => {
                            let provider = map.next_value()?;
                            config.providers.insert(key, provider);
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(config)
            }
        }

        deserializer.deserialize_map(Table)
    }
}

fn deserialize_optional_min_gain<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    parse_min_gain(&raw).map_err(serde::de::Error::custom)?;
    Ok(Some(raw))
}

fn default_min_gain() -> Duration {
    // 72h in MIN_GAIN_UNITS; every_provider_defaults_to_rescue_with_a_72h_gain_and_credits_first.
    parse_min_gain(DEFAULT_MIN_GAIN).expect("DEFAULT_MIN_GAIN must be a supported duration")
}

pub(super) fn parse_min_gain(value: &str) -> Result<Duration, String> {
    let duration = parse_duration_units(value, MIN_GAIN_UNITS).map_err(|err| err.to_string())?;
    if duration.is_zero() {
        return Err("must be greater than zero".to_owned());
    }
    Ok(duration)
}

#[cfg(test)]
mod tests;
