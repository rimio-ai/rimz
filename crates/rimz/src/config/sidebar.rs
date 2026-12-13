use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

const DEFAULT_AFK_AFTER_SECS: u32 = 15 * 60;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct SidebarConfig {
    pub spend_window: crate::agents::spending::SpendWindowMode,
    pub focus_key: String,
    pub zoom_key: String,
    pub afk_after_secs: NonZeroU32,
}

impl Default for SidebarConfig {
    fn default() -> Self {
        Self {
            spend_window: Default::default(),
            focus_key: "Alt+p".to_owned(),
            zoom_key: "Alt+g".to_owned(),
            afk_after_secs: NonZeroU32::new(DEFAULT_AFK_AFTER_SECS)
                .expect("non-zero default afk window"),
        }
    }
}

impl SidebarConfig {
    pub(crate) fn key_label(key: &str) -> Option<&str> {
        let key = key.trim();
        if key.is_empty() || key.eq_ignore_ascii_case("off") || key.eq_ignore_ascii_case("none") {
            return None;
        }
        Some(key)
    }

    pub(crate) fn afk_after_ms(&self) -> u64 {
        u64::from(self.afk_after_secs.get()) * 1_000
    }
}
