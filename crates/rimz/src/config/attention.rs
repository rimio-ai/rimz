use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

/// `[agents.attention]`: timing knobs for the attention projection. The values
/// are per-machine display/routing preferences, never store truth.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct AttentionConfig {
    /// Seconds of silence an active-time span may accrue before it pauses.
    /// This bounds the work estimate independently of attention escalation.
    pub active_grace_secs: NonZeroU32,
    /// Seconds a `running` agent may record no completed tool or turn activity
    /// before the sidebar projects it to the actionable `!` attention bucket.
    pub stalled_after_secs: NonZeroU32,
    /// Seconds an unfinished resting team stage may go without member activity or a stage flip
    /// before the sidebar marks its owner stalled.
    pub stage_stalled_after_secs: NonZeroU32,
    /// Seconds a `running` agent's turn may go without a model request, on a provider that
    /// records request starts, before the sidebar projects it to the actionable `?` bucket.
    pub no_request_after_secs: NonZeroU32,
    /// Consecutive identical tool calls before the sidebar annotates the card.
    pub tool_repeat_warn_after: NonZeroU32,
    /// Consecutive identical tool calls before the sidebar routes attention.
    pub tool_repeat_attention_after: NonZeroU32,
    /// Seconds a calm or parked row may record no activity before the sidebar
    /// sinks it beneath hot work. Asks and failures stay hot while alive.
    /// Defaults to one hour.
    pub inactive_after_secs: NonZeroU32,
    /// Seconds a calm or parked row may record no activity before the sidebar parks it in the
    /// archive partition, below hot and warm work. Values at or below
    /// `inactive_after_secs` are lifted at projection time because this is a
    /// display preference, not a store invariant.
    pub archive_after_secs: NonZeroU32,
}

impl AttentionConfig {
    /// Read only the typed core machine file, without definitions, theme, or loop files.
    /// A missing or broken core falls back to the same defaults as a full lenient load.
    /// Shares the core-only memo's TTL and the full load's bounded quiet-stamp guard.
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
