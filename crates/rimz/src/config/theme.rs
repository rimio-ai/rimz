use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{
    DisplayConfig, PetsConfig, ThemeAnimationsConfig, ThemeColor, ThemeGlyphsConfig, ThemeMode,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ThemeStyle {
    Default,
    Modern,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ThemeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<ThemeStyle>,
    #[serde(skip_serializing_if = "is_default_theme_mode")]
    pub mode: ThemeMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colors: Option<InlinePalette>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub good: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warn: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caution: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alarm: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cool: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub faint: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<ThemeColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_bg: Option<ThemeColor>,
    #[serde(default, skip_serializing_if = "DisplayConfig::is_unset")]
    pub display: DisplayConfig,
    #[serde(skip_serializing_if = "ThemeGlyphsConfig::is_unset")]
    pub glyphs: ThemeGlyphsConfig,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ThemeProviderStyle>,
    #[serde(skip_serializing_if = "ThemeAnimationsConfig::is_unset")]
    pub animations: ThemeAnimationsConfig,
    #[serde(default, skip_serializing_if = "PetsConfig::is_default")]
    pub pets: PetsConfig,
}

impl ThemeConfig {
    pub fn load_lenient() -> Self {
        Self::load_lenient_from(&super::MachineConfig::theme_path())
    }

    pub(super) fn load_lenient_from(path: &std::path::Path) -> Self {
        super::recover_parsed(
            path,
            super::parse_theme_text_collecting,
            &mut super::ConfigNotices::default(),
        )
        .value
    }

    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }

    pub fn effective_theme_mode(&self) -> ThemeMode {
        match self.mode {
            ThemeMode::Auto => match self.style {
                Some(ThemeStyle::Modern) => ThemeMode::Truecolor,
                _ => ThemeMode::Auto,
            },
            explicit => explicit,
        }
    }

    pub fn glyph_set_source(&self) -> Option<&str> {
        self.glyphs.set.as_deref().or(match self.style {
            Some(ThemeStyle::Modern) => Some("nerd_font"),
            _ => None,
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct InlinePalette {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary: Option<InlinePrimaryColors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normal: Option<InlineAnsiColors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright: Option<InlineAnsiColors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<InlineCursorColors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<InlineSelectionColors>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct InlinePrimaryColors {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct InlineSelectionColors {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct InlineCursorColors {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct InlineAnsiColors {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub red: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub green: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yellow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magenta: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cyan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ThemeProviderStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ascii_art: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<ThemeColor>,
}

fn is_default_theme_mode(mode: &ThemeMode) -> bool {
    *mode == ThemeMode::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_lenient_from_reads_theme_file_and_falls_back_on_missing_or_broken() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("theme.toml");
        assert_eq!(
            ThemeConfig::load_lenient_from(&path),
            ThemeConfig::default()
        );

        std::fs::write(
            &path,
            "[theme]\nstyle = \"modern\"\nscheme = \"Catppuccin Mocha\"\n[colors.primary]\nbackground = \"#111111\"\nforeground = \"#eeeeee\"\n",
        )
        .expect("write valid theme");
        let loaded = ThemeConfig::load_lenient_from(&path);
        assert_eq!(loaded.style, Some(ThemeStyle::Modern));
        assert_eq!(loaded.scheme.as_deref(), Some("Catppuccin Mocha"));
        assert_eq!(
            loaded
                .colors
                .as_ref()
                .and_then(|c| c.primary.as_ref())
                .and_then(|p| p.background.as_deref()),
            Some("#111111")
        );

        std::fs::write(&path, "[theme\nbroken toml = ").expect("write malformed theme");
        assert_eq!(
            ThemeConfig::load_lenient_from(&path),
            ThemeConfig::default()
        );
    }
}
