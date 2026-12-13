use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RemoteControlConfig {
    #[serde(flatten)]
    enabled: BTreeMap<String, bool>,
}

impl Default for RemoteControlConfig {
    fn default() -> Self {
        Self {
            enabled: [("claude".to_owned(), false), ("codex".to_owned(), false)]
                .into_iter()
                .collect(),
        }
    }
}

impl RemoteControlConfig {
    pub fn enabled_for(&self, kind: &str) -> bool {
        self.enabled.get(kind).copied().unwrap_or(false)
    }

    pub fn without<'a>(&self, kinds: impl IntoIterator<Item = &'a str>) -> Self {
        let mut config = self.clone();
        for kind in kinds {
            if let Some(enabled) = config.enabled.get_mut(kind) {
                *enabled = false;
            }
        }
        config
    }
}

impl<'de> Deserialize<'de> for RemoteControlConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            #[serde(flatten)]
            values: BTreeMap<String, serde_json::Value>,
        }

        let wire = Wire::deserialize(deserializer)?;
        let mut config = Self::default();
        for (kind, value) in wire.values {
            let known = crate::agents::find_definition(&kind).is_some();
            let Some(enabled) = value.as_bool() else {
                if known {
                    return Err(serde::de::Error::custom(format!(
                        "remote-control agent kind `{kind}` must be a boolean (true or false)"
                    )));
                }
                continue;
            };
            if !known {
                return Err(serde::de::Error::custom(format!(
                    "unknown remote-control agent kind `{kind}`"
                )));
            }
            config.enabled.insert(kind, enabled);
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_boolean_toggle_keys_and_ignores_extension_values() {
        let config: RemoteControlConfig =
            toml::from_str("claude = true\ncapacity = 16").expect("known toggle");
        assert!(config.enabled_for("claude"));
        assert!(!config.enabled_for("capacity"));

        let error = toml::from_str::<RemoteControlConfig>("future_agent = true")
            .expect_err("unknown toggle must fail");
        assert!(error.to_string().contains("future_agent"));
    }
}
