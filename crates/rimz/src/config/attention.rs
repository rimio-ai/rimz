use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct AttentionConfig {
    pub active_grace_secs: NonZeroU32,
    pub stalled_after_secs: NonZeroU32,
    pub stage_stalled_after_secs: NonZeroU32,
    pub no_request_after_secs: NonZeroU32,
    pub tool_repeat_warn_after: NonZeroU32,
    pub tool_repeat_attention_after: NonZeroU32,
    pub inactive_after_secs: NonZeroU32,
    pub archive_after_secs: NonZeroU32,
}

impl AttentionConfig {
    pub fn load_lenient() -> Self {
        Self::load_lenient_from(&super::MachineConfig::config_path())
    }

    pub(super) fn load_lenient_from(path: &std::path::Path) -> Self {
        super::read_core_lenient(path).agents.attention
    }
}

impl Default for AttentionConfig {
    fn default() -> Self {
        Self {
            active_grace_secs: const { NonZeroU32::new(3 * 60).unwrap() },
            stalled_after_secs: const { NonZeroU32::new(15 * 60).unwrap() },
            stage_stalled_after_secs: const { NonZeroU32::new(20 * 60).unwrap() },
            no_request_after_secs: const { NonZeroU32::new(60).unwrap() },
            tool_repeat_warn_after: const { NonZeroU32::new(3).unwrap() },
            tool_repeat_attention_after: const { NonZeroU32::new(20).unwrap() },
            inactive_after_secs: const {
                NonZeroU32::new(crate::agents::ATTENTION_AGE_CEILING_SECS as u32).unwrap()
            },
            archive_after_secs: const { NonZeroU32::new(24 * 60 * 60).unwrap() },
        }
    }
}
