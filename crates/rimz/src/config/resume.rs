use serde::{Deserialize, Serialize};
use std::time::Duration;

const DEFAULT_AUTO_CONTINUE_TEXT: &str = "continue";

const DEFAULT_AUTO_CONTINUE_BACKOFF_SECS: [u64; 2] = [180, 300];

const DEFAULT_AUTO_CONTINUE_MAX_RETRIES: u32 = 12;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ResumeConfig {
    pub on_rebirth: bool,
    pub max: usize,
    pub auto_continue: bool,
    pub auto_continue_backoff_secs: Vec<u64>,
    pub auto_continue_max_retries: u32,
    pub auto_continue_text: String,
}

const DEFAULT_RESUME_MAX: usize = 128;

impl Default for ResumeConfig {
    fn default() -> Self {
        Self {
            on_rebirth: true,
            max: DEFAULT_RESUME_MAX,
            auto_continue: false,
            auto_continue_backoff_secs: DEFAULT_AUTO_CONTINUE_BACKOFF_SECS.to_vec(),
            auto_continue_max_retries: DEFAULT_AUTO_CONTINUE_MAX_RETRIES,
            auto_continue_text: DEFAULT_AUTO_CONTINUE_TEXT.to_owned(),
        }
    }
}

impl ResumeConfig {
    pub(crate) fn auto_continue_backoff(&self, retries: u32) -> Duration {
        let backoff_secs = &self.auto_continue_backoff_secs;
        let idx = (retries as usize).min(backoff_secs.len().saturating_sub(1));
        let [.., fallback] = DEFAULT_AUTO_CONTINUE_BACKOFF_SECS;
        Duration::from_secs(backoff_secs.get(idx).copied().unwrap_or(fallback))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overload_backoff_expands_then_repeats_the_last_step() {
        let mut config = ResumeConfig {
            auto_continue_backoff_secs: vec![60, 120, 180],
            ..ResumeConfig::default()
        };
        assert_eq!(config.auto_continue_backoff(0).as_secs(), 60);
        assert_eq!(config.auto_continue_backoff(1).as_secs(), 120);
        assert_eq!(config.auto_continue_backoff(2).as_secs(), 180);
        assert_eq!(config.auto_continue_backoff(9).as_secs(), 180);
        config.auto_continue_backoff_secs.clear();
        assert_eq!(config.auto_continue_backoff(0).as_secs(), 300);
    }

    #[test]
    fn default_resume_ceiling_is_128() {
        assert_eq!(ResumeConfig::default().max, 128);
    }
}
