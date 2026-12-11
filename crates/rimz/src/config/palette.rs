//! Palette launch combination key and tolerant `[[palette.pins]]` config parsing.

use std::fmt;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::agents::definition::PermissionMode;
use crate::config::tiers::ModelTier;

/// Unvalidated inputs for constructing a [`CombinationKey`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CombinationFields {
    pub profile: String,
    pub model: Option<String>,
    pub tier: Option<ModelTier>,
    pub harness: Option<String>,
    pub effort: Option<String>,
    pub fast: Option<bool>,
    pub mode: Option<PermissionMode>,
}

/// Validation failure when constructing or decoding a [`CombinationKey`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CombinationKeyErr {
    #[error("profile cannot be empty")]
    EmptyProfile,
    #[error("cannot set both `model` and `tier`")]
    ModelAndTier,
    #[error("`{field}` cannot be empty")]
    EmptyField { field: &'static str },
    #[error("`mode` must be `ask`, `auto-approve`, or `yolo` (got `{mode}`)")]
    UnsupportedMode { mode: PermissionMode },
}

/// Canonical key for one launch combination ("how", never "what for").
///
/// Absent optional fields mean the profile's default. Construction and deserialization enforce
/// non-empty `profile`, mutual exclusion of `model` and `tier`, non-empty optional string fields,
/// and `mode` restricted to `ask`, `auto-approve`, or `yolo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CombinationKey {
    profile: String,
    model: Option<String>,
    tier: Option<ModelTier>,
    harness: Option<String>,
    effort: Option<String>,
    fast: Option<bool>,
    mode: Option<PermissionMode>,
}

impl CombinationKey {
    pub fn new(fields: CombinationFields) -> Result<Self, CombinationKeyErr> {
        if fields.profile.trim().is_empty() {
            return Err(CombinationKeyErr::EmptyProfile);
        }
        if fields.model.is_some() && fields.tier.is_some() {
            return Err(CombinationKeyErr::ModelAndTier);
        }
        for (field, value) in [
            ("model", fields.model.as_deref()),
            ("harness", fields.harness.as_deref()),
            ("effort", fields.effort.as_deref()),
        ] {
            if value.is_some_and(|raw| raw.trim().is_empty()) {
                return Err(CombinationKeyErr::EmptyField { field });
            }
        }
        if let Some(mode) = fields.mode
            && !is_allowed_mode(mode)
        {
            return Err(CombinationKeyErr::UnsupportedMode { mode });
        }
        Ok(Self {
            profile: fields.profile,
            model: fields.model,
            tier: fields.tier,
            harness: fields.harness,
            effort: fields.effort,
            fast: fields.fast,
            mode: fields.mode,
        })
    }

    pub fn for_profile(profile: impl Into<String>) -> Result<Self, CombinationKeyErr> {
        Self::new(CombinationFields {
            profile: profile.into(),
            ..CombinationFields::default()
        })
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn tier(&self) -> Option<ModelTier> {
        self.tier
    }

    pub fn harness(&self) -> Option<&str> {
        self.harness.as_deref()
    }

    pub fn effort(&self) -> Option<&str> {
        self.effort.as_deref()
    }

    pub fn fast(&self) -> Option<bool> {
        self.fast
    }

    pub fn mode(&self) -> Option<PermissionMode> {
        self.mode
    }

    /// Stable human-readable label: profile then each explicit field in canonical flag order,
    /// joined by ` · `. Used for recents tie-breaking and palette notices.
    pub fn display_text(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(6);
        parts.push(self.profile.clone());
        if let Some(model) = &self.model {
            parts.push(model.clone());
        } else if let Some(tier) = self.tier {
            parts.push(tier.to_string());
        }
        if let Some(harness) = &self.harness {
            parts.push(harness.clone());
        }
        if let Some(effort) = &self.effort {
            parts.push(effort.clone());
        }
        if let Some(fast) = self.fast {
            parts.push(if fast { "fast" } else { "no-fast" }.to_owned());
        }
        if let Some(mode) = self.mode {
            parts.push(mode.to_string());
        }
        parts.join(" · ")
    }
}

const fn is_allowed_mode(mode: PermissionMode) -> bool {
    matches!(
        mode,
        PermissionMode::Ask | PermissionMode::AutoApprove | PermissionMode::Yolo
    )
}

impl fmt::Display for CombinationKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_text())
    }
}

impl Hash for CombinationKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.profile.hash(state);
        self.model.hash(state);
        self.tier.map(|tier| tier.to_string()).hash(state);
        self.harness.hash(state);
        self.effort.hash(state);
        self.fast.hash(state);
        self.mode.map(PermissionMode::rank).hash(state);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCombinationKey {
    profile: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    tier: Option<ModelTier>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    fast: Option<bool>,
    #[serde(default)]
    mode: Option<PermissionMode>,
}

impl<'de> Deserialize<'de> for CombinationKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawCombinationKey::deserialize(deserializer)?;
        Self::new(CombinationFields {
            profile: raw.profile,
            model: raw.model,
            tier: raw.tier,
            harness: raw.harness,
            effort: raw.effort,
            fast: raw.fast,
            mode: raw.mode,
        })
        .map_err(serde::de::Error::custom)
    }
}

/// One pin row that could not be loaded (structural error or unknown profile).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinNotice {
    /// 1-based row index in `[[palette.pins]]`.
    pub index: usize,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PalettePins {
    valid: Vec<CombinationKey>,
    valid_indices: Vec<usize>,
    invalid: Vec<PinNotice>,
}

impl PalettePins {
    fn is_empty(&self) -> bool {
        self.valid.is_empty()
    }

    fn from_toml_value(raw: toml::Value) -> Self {
        let mut out = Self::default();
        let toml::Value::Array(items) = raw else {
            out.invalid.push(PinNotice {
                index: 1,
                reason: "`palette.pins` must be an array of tables".to_owned(),
            });
            return out;
        };
        for (offset, item) in items.into_iter().enumerate() {
            let index = offset + 1;
            match decode_pin_value(item) {
                Ok(key) => {
                    out.valid.push(key);
                    out.valid_indices.push(index);
                }
                Err(reason) => out.invalid.push(PinNotice { index, reason }),
            }
        }
        out
    }
}

impl Serialize for PalettePins {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.valid.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PalettePins {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = toml::Value::deserialize(deserializer)?;
        Ok(Self::from_toml_value(value))
    }
}

const fn default_prompt_history() -> bool {
    true
}

/// `[palette]` settings in machine `config.toml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct PaletteConfig {
    #[serde(default = "default_prompt_history")]
    pub prompt_history: bool,
    #[serde(default, skip_serializing_if = "PalettePins::is_empty")]
    pins: PalettePins,
}

impl Default for PaletteConfig {
    fn default() -> Self {
        Self {
            prompt_history: default_prompt_history(),
            pins: PalettePins::default(),
        }
    }
}

impl PaletteConfig {
    pub fn is_empty(&self) -> bool {
        self.prompt_history && self.pins.is_empty()
    }

    pub fn pins(&self) -> &[CombinationKey] {
        &self.pins.valid
    }

    pub fn invalid_pins(&self) -> &[PinNotice] {
        &self.pins.invalid
    }

    /// Valid pins paired with their 1-based row index in `[[palette.pins]]`.
    pub fn indexed_pins(&self) -> impl Iterator<Item = (usize, &CombinationKey)> {
        self.pins
            .valid_indices
            .iter()
            .copied()
            .zip(self.pins.valid.iter())
    }
}

pub(super) fn decode_pin_value(raw: toml::Value) -> Result<CombinationKey, String> {
    let toml::Value::Table(mut table) = raw else {
        return Err("pin entry must be a table".to_owned());
    };
    for key in table.keys() {
        if !matches!(
            key.as_str(),
            "profile" | "model" | "tier" | "harness" | "effort" | "fast" | "mode"
        ) {
            return Err(format!("unknown field `{key}`"));
        }
    }
    let profile = match table.remove("profile") {
        None => return Err("missing required `profile`".to_owned()),
        Some(toml::Value::String(s)) => s,
        Some(_) => return Err("`profile` must be a string".to_owned()),
    };
    let model = take_optional_string(&mut table, "model")?;
    let tier = match take_optional_string(&mut table, "tier")? {
        None => None,
        Some(raw) => Some(raw.parse::<ModelTier>().map_err(|_| {
            format!("invalid `tier` `{raw}`: expected intern, junior, senior, or principal")
        })?),
    };
    let harness = match take_optional_string(&mut table, "harness")? {
        None => None,
        Some(raw) if raw.trim().is_empty() => {
            return Err(CombinationKeyErr::EmptyField { field: "harness" }.to_string());
        }
        Some(raw) => Some(
            crate::agents::resolve_harness(&raw)
                .map_err(|_| format!("unknown harness `{}`", raw.trim()))?
                .name()
                .to_owned(),
        ),
    };
    let effort = take_optional_string(&mut table, "effort")?;
    let fast = match table.remove("fast") {
        None => None,
        Some(toml::Value::Boolean(b)) => Some(b),
        Some(_) => return Err("`fast` must be a boolean".to_owned()),
    };
    let mode = match take_optional_string(&mut table, "mode")? {
        None => None,
        Some(raw) => Some(raw.parse::<PermissionMode>().map_err(|_| {
            format!("`mode` must be `ask`, `auto-approve`, or `yolo` (got `{raw}`)")
        })?),
    };
    CombinationKey::new(CombinationFields {
        profile,
        model,
        tier,
        harness,
        effort,
        fast,
        mode,
    })
    .map_err(|err| err.to_string())
}

fn take_optional_string(
    table: &mut toml::Table,
    field: &'static str,
) -> Result<Option<String>, String> {
    match table.remove(field) {
        None => Ok(None),
        Some(toml::Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("`{field}` must be a string")),
    }
}

#[cfg(test)]
mod tests;
