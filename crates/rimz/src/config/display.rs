use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};

pub(super) const DEFAULT_REFRESH_MS: u16 = 100;

pub(super) const MIN_REFRESH_MS: u16 = 16;

pub(super) const MAX_REFRESH_MS: u16 = 1_000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScrollbarMode {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PixelMode {
    #[default]
    Auto,
    Off,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderTabsMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl ProviderTabsMode {
    pub(crate) fn tabs(self, count: usize) -> bool {
        match self {
            ProviderTabsMode::Auto => count >= 3,
            ProviderTabsMode::Always => count > 1,
            ProviderTabsMode::Never => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CardDensityMode {
    #[default]
    Auto,
    Expanded,
    Compact,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct DisplayConfig {
    pub refresh_ms: u16,
    pub pixel: PixelMode,
    pub max_provider_blocks: usize,
    pub provider_tabs: ProviderTabsMode,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub provider_list: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_percent: Option<u16>,
    pub max_cols: NonZeroU16,
    pub max_percent: u16,
    pub scrollbar: ScrollbarMode,
    pub card_density: CardDensityMode,
    pub stale_after_secs: u64,
    pub context_meter: ContextMeterConfig,
    pub budget_bar: BudgetBarConfig,
    pub highlight_steps: HighlightStepsConfig,
    #[serde(skip_serializing_if = "PopupConfig::is_default")]
    pub popup: PopupConfig,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            refresh_ms: DEFAULT_REFRESH_MS,
            pixel: PixelMode::default(),
            max_provider_blocks: 3,
            provider_tabs: ProviderTabsMode::default(),
            provider_list: Vec::new(),
            width_percent: None,
            max_cols: const { NonZeroU16::new(72).unwrap() },
            max_percent: 50,
            scrollbar: ScrollbarMode::default(),
            card_density: CardDensityMode::default(),
            stale_after_secs: 86400,
            context_meter: ContextMeterConfig::default(),
            budget_bar: BudgetBarConfig::default(),
            highlight_steps: HighlightStepsConfig::default(),
            popup: PopupConfig::default(),
        }
    }
}

impl DisplayConfig {
    pub fn resolved_refresh_ms(&self) -> u16 {
        self.refresh_ms.clamp(MIN_REFRESH_MS, MAX_REFRESH_MS)
    }

    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ContextMeterConfig {
    pub scale: ContextMeterScale,
    pub log_scale: bool,
    pub green: ContextBand,
    pub yellow: ContextBand,
    pub amber: ContextBand,
    pub red: ContextBand,
}

impl Default for ContextMeterConfig {
    fn default() -> Self {
        Self {
            scale: ContextMeterScale::Compaction,
            log_scale: true,
            green: ContextBand {
                percent: 50,
                tokens: 128_000,
            },
            yellow: ContextBand {
                percent: 70,
                tokens: 192_000,
            },
            amber: ContextBand {
                percent: 80,
                tokens: 256_000,
            },
            red: ContextBand {
                percent: 90,
                tokens: 384_000,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ContextMeterScale {
    Compaction,
    Window,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ContextBand {
    pub percent: u8,
    pub tokens: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct BudgetBarConfig {
    pub yellow: u8,
    pub amber: u8,
    pub red: u8,
    pub burn_rate: BudgetBurnRateConfig,
}

impl Default for BudgetBarConfig {
    fn default() -> Self {
        Self {
            yellow: 50,
            amber: 25,
            red: 10,
            burn_rate: BudgetBurnRateConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct BudgetBurnRateConfig {
    pub green: u16,
    pub deep_green: u16,
    pub yellow: u16,
    pub amber: u16,
    pub red: u16,
}

impl Default for BudgetBurnRateConfig {
    fn default() -> Self {
        Self {
            green: 67,
            deep_green: 33,
            yellow: 100,
            amber: 150,
            red: 200,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct HighlightStepsConfig {
    pub band: u8,
    pub wash: u8,
    pub indexed: u8,
}

impl Default for HighlightStepsConfig {
    fn default() -> Self {
        Self {
            band: 5,
            wash: 1,
            indexed: 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct PopupConfig {
    pub width_percent: u16,
    pub height_percent: u16,
    pub max_cols: u16,
    pub max_rows: u16,
}

impl Default for PopupConfig {
    fn default() -> Self {
        Self {
            width_percent: 60,
            height_percent: 50,
            max_cols: 160,
            max_rows: 40,
        }
    }
}

impl PopupConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}
