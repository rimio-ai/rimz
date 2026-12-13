use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct SentryConfig {
    pub dsn: Option<String>,
    pub environment: Option<String>,
}

#[cfg(feature = "sentry")]
impl SentryConfig {
    pub(crate) fn load_lenient(path: &std::path::Path) -> Self {
        super::recover_parsed(
            path,
            super::parse_core_text_collecting,
            &mut super::ConfigNotices::default(),
        )
        .value
        .sentry
    }
}
