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
    pub(super) fn unsupported_kind_message(kind: &str) -> Option<String> {
        match crate::agents::find_definition(kind) {
            Some(definition) => {
                let spec = definition.spec();
                let capable = spec.capabilities.remote_control.pane_sessions
                    || spec.capabilities.remote_control.background_sessions;
                if spec.kind == kind && capable {
                    None
                } else if spec.kind != kind && capable {
                    Some(format!(
                        "remote-control agent kind `{kind}` is an alias; use `{}` instead",
                        spec.kind
                    ))
                } else if spec.kind != kind {
                    Some(format!(
                        "agent kind `{kind}` (`{}`) does not support remote control",
                        spec.kind
                    ))
                } else {
                    Some(format!(
                        "agent kind `{kind}` does not support remote control"
                    ))
                }
            }
            None => Some(format!("unknown remote-control agent kind `{kind}`")),
        }
    }

    pub(super) fn supports_kind(kind: &str) -> bool {
        Self::unsupported_kind_message(kind).is_none()
    }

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
            if let Some(message) = Self::unsupported_kind_message(&kind) {
                return Err(serde::de::Error::custom(message));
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
        assert!(
            error
                .to_string()
                .contains("unknown remote-control agent kind `future_agent`"),
            "{error}"
        );

        for unsupported in [
            "pi = true",
            "pi = false",
            "amp = true",
            "antigravity = true",
        ] {
            let error = toml::from_str::<RemoteControlConfig>(unsupported)
                .expect_err("unsupported remote-control toggle must fail");
            let message = error.to_string();
            assert!(
                message.contains("does not support remote control") && !message.contains("unknown"),
                "unexpected error for {unsupported}: {message}"
            );
        }

        for (alias, canonical) in [("agy = true", "antigravity"), ("mcode = true", "minimax")] {
            let unsupported_alias = toml::from_str::<RemoteControlConfig>(alias)
                .expect_err("unsupported alias remote-control toggle must fail");
            let message = unsupported_alias.to_string();
            assert!(
                message.contains("does not support remote control")
                    && message.contains(canonical)
                    && !message.contains("unknown"),
                "unexpected error for {alias}: {message}"
            );
        }

        for bad_type in [
            "claude = \"yes\"",
            "pi = \"yes\"",
            "agy = \"true\"",
            "mcode = \"true\"",
        ] {
            let error = toml::from_str::<RemoteControlConfig>(bad_type)
                .expect_err("non-boolean value on registered kind must fail");
            assert!(
                error.to_string().contains("must be a boolean"),
                "unexpected error for {bad_type}: {error}"
            );
        }
    }
}
