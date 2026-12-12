use serde::{Deserialize, Deserializer, Serialize, de};

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct MiddlewareConfig {
    pub launch: Vec<String>,
}

impl<'de> Deserialize<'de> for MiddlewareConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let toml::Value::Table(mut fields) = toml::Value::deserialize(deserializer)? else {
            return Err(de::Error::custom("middleware must be a [middleware] table"));
        };
        let launch = fields
            .remove("launch")
            .map(parse_launch_list::<D::Error>)
            .transpose()?
            .unwrap_or_default();
        if let Some(key) = fields.keys().next() {
            return Err(de::Error::custom(format!(
                "unknown key `middleware.{key}`; only `middleware.launch` is valid"
            )));
        }
        Ok(Self { launch })
    }
}

fn parse_launch_list<E: de::Error>(value: toml::Value) -> Result<Vec<String>, E> {
    let toml::Value::Array(items) = value else {
        return Err(de::Error::custom(
            "middleware.launch must be a list of file stems",
        ));
    };
    items
        .into_iter()
        .map(|item| {
            let toml::Value::String(stem) = item else {
                return Err(de::Error::custom(
                    "middleware.launch entries must be strings",
                ));
            };
            if stem.trim().is_empty() {
                return Err(de::Error::custom(
                    "middleware.launch entries cannot be empty",
                ));
            }
            if stem.contains('/') || stem.contains('\\') {
                return Err(de::Error::custom(format!(
                    "middleware.launch entry `{stem}` cannot contain a path separator"
                )));
            }
            Ok(stem)
        })
        .collect()
}
