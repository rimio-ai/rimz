use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

use super::{PaletteRole, parse_hex};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ThemeAnimationsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<UnreadEffect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redeem_breath: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub working: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub compacting: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub delegating: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub idle: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub success: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub paused: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub sleeping: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub waiting: Option<AnimationSpec>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spec",
        skip_serializing_if = "Option::is_none"
    )]
    pub failed: Option<AnimationSpec>,
}

impl ThemeAnimationsConfig {
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }

    pub fn get(&self, role: AnimationRole) -> Option<&AnimationSpec> {
        match role {
            AnimationRole::Thinking => self.thinking.as_ref(),
            AnimationRole::Working => self.working.as_ref(),
            AnimationRole::Compacting => self.compacting.as_ref(),
            AnimationRole::Delegating => self.delegating.as_ref(),
            AnimationRole::Idle => self.idle.as_ref(),
            AnimationRole::Success => self.success.as_ref(),
            AnimationRole::Paused => self.paused.as_ref(),
            AnimationRole::Sleeping => self.sleeping.as_ref(),
            AnimationRole::Waiting => self.waiting.as_ref(),
            AnimationRole::Failed => self.failed.as_ref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum AnimationRole {
    Thinking,
    Working,
    Compacting,
    Delegating,
    Idle,
    Success,
    Paused,
    Sleeping,
    Waiting,
    Failed,
}

impl AnimationRole {
    pub const ALL: &'static [Self] = &[
        Self::Thinking,
        Self::Working,
        Self::Compacting,
        Self::Delegating,
        Self::Idle,
        Self::Success,
        Self::Paused,
        Self::Sleeping,
        Self::Waiting,
        Self::Failed,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub(crate) const fn config_key(self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::Working => "working",
            Self::Compacting => "compacting",
            Self::Delegating => "delegating",
            Self::Idle => "idle",
            Self::Success => "success",
            Self::Paused => "paused",
            Self::Sleeping => "sleeping",
            Self::Waiting => "waiting",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct AnimationSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<AnimationFrames>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<AnimationColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<AnimationEffect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<AnimationSpeed>,
}

fn deserialize_optional_spec<'de, D>(deserializer: D) -> Result<Option<AnimationSpec>, D::Error>
where
    D: Deserializer<'de>,
{
    let spec = AnimationSpec::deserialize(deserializer)?;
    Ok((spec != AnimationSpec::default()).then_some(spec))
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AnimationFrames(Vec<String>);

impl AnimationFrames {
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    fn parse(frames: Vec<String>) -> Result<Self, String> {
        if frames.is_empty() {
            return Err("animation frames must not be empty".to_owned());
        }
        for frame in &frames {
            validate_single_cell(frame).map_err(|err| format!("animation frames {err}"))?;
        }
        Ok(Self(frames))
    }
}

fn validate_cell_width(value: &str, max_cells: usize, expected: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("must not contain empty glyphs".to_owned());
    }
    if value.chars().any(crate::packs::breaks_line) {
        return Err(format!(
            "must not contain control characters; got `{}`",
            crate::packs::one_line(value)
        ));
    }
    let width = unicode_width::UnicodeWidthStr::width(value);
    if !(1..=max_cells).contains(&width) {
        return Err(format!(
            "must occupy {expected}; `{value}` is {width} cells"
        ));
    }
    Ok(())
}

fn validate_single_cell(value: &str) -> Result<(), String> {
    validate_cell_width(value, 1, "exactly one terminal cell")
}

pub(super) fn validate_glyph_cells(value: &str) -> Result<(), String> {
    validate_cell_width(value, 2, "one or two terminal cells")
}

impl<'de> Deserialize<'de> for AnimationFrames {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawFrames {
            String(String),
            Array(Vec<String>),
        }

        let frames = match RawFrames::deserialize(deserializer)? {
            RawFrames::String(value) => value.chars().map(|ch| ch.to_string()).collect(),
            RawFrames::Array(values) => values,
        };
        Self::parse(frames).map_err(de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationColor {
    Good,
    Warn,
    Caution,
    Alarm,
    Accent,
    Cool,
    Meta,
    Body,
    Muted,
    Faint,
    Clay,
    Role(PaletteRole),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl AnimationColor {
    fn parse_name(value: &str) -> Option<Self> {
        match value {
            "good" => Some(Self::Good),
            "warn" => Some(Self::Warn),
            "caution" => Some(Self::Caution),
            "alarm" => Some(Self::Alarm),
            "accent" => Some(Self::Accent),
            "cool" => Some(Self::Cool),
            "meta" => Some(Self::Meta),
            "body" => Some(Self::Body),
            "muted" => Some(Self::Muted),
            "faint" => Some(Self::Faint),
            "clay" => Some(Self::Clay),
            _ => PaletteRole::parse(value).map(Self::Role),
        }
    }
}

impl Serialize for AnimationColor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Good => serializer.serialize_str("good"),
            Self::Warn => serializer.serialize_str("warn"),
            Self::Caution => serializer.serialize_str("caution"),
            Self::Alarm => serializer.serialize_str("alarm"),
            Self::Accent => serializer.serialize_str("accent"),
            Self::Cool => serializer.serialize_str("cool"),
            Self::Meta => serializer.serialize_str("meta"),
            Self::Body => serializer.serialize_str("body"),
            Self::Muted => serializer.serialize_str("muted"),
            Self::Faint => serializer.serialize_str("faint"),
            Self::Clay => serializer.serialize_str("clay"),
            Self::Role(role) => serializer.serialize_str(role.name()),
            Self::Indexed(index) => serializer.serialize_u8(*index),
            Self::Rgb(red, green, blue) => {
                serializer.serialize_str(&format!("#{red:02x}{green:02x}{blue:02x}"))
            }
        }
    }
}

impl<'de> Deserialize<'de> for AnimationColor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ColorVisitor;

        impl Visitor<'_> for ColorVisitor {
            type Value = AnimationColor;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a lowercase color name, #rrggbb hex color, or 256-color index")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                if let Some(color) = AnimationColor::parse_name(value) {
                    return Ok(color);
                }
                if value.starts_with('#') {
                    return parse_hex(value)
                        .map(|(red, green, blue)| AnimationColor::Rgb(red, green, blue))
                        .map_err(E::custom);
                }
                Err(E::custom(format!(
                    "unknown animation color `{value}`; expected semantic slot, palette role, clay, #rrggbb, or 0-255"
                )))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                u8::try_from(value)
                    .map(AnimationColor::Indexed)
                    .map_err(|_| E::custom("animation color index must be in 0..=255"))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                u8::try_from(value)
                    .map(AnimationColor::Indexed)
                    .map_err(|_| E::custom("animation color index must be in 0..=255"))
            }
        }

        deserializer.deserialize_any(ColorVisitor)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AnimationEffect {
    Static,
    Breathe,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UnreadEffect {
    #[default]
    Shimmer,
    Bright,
    Blink,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AnimationSpeed {
    Slow,
    Normal,
    Fast,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_frames_split_per_unicode_scalar() {
        let frames = toml::from_str::<FrameWrap>("value = \"⠁⠂⠄⡀\"")
            .expect("frame wrap")
            .value;
        assert_eq!(frames.as_slice(), ["⠁", "⠂", "⠄", "⡀"]);
    }

    #[test]
    fn array_frames_keep_multi_codepoint_glyphs() {
        let parsed: FrameWrap =
            toml::from_str("value = [\"⏸︎\", \"✓\"]").expect("array frames parse");
        assert_eq!(parsed.value.as_slice(), ["⏸︎", "✓"]);
    }

    #[test]
    fn frames_reject_empty_input() {
        assert!(toml::from_str::<FrameWrap>("value = \"\"").is_err());
        assert!(toml::from_str::<FrameWrap>("value = []").is_err());
        assert!(toml::from_str::<FrameWrap>("value = [\"\"]").is_err());
    }

    #[test]
    fn frames_reject_non_single_cell_glyphs() {
        assert!(toml::from_str::<FrameWrap>("value = [\"...\"]").is_err());
        assert!(toml::from_str::<FrameWrap>("value = [\"   \"]").is_err());
        assert!(toml::from_str::<FrameWrap>("value = [\"🚀\"]").is_err());
        assert!(toml::from_str::<FrameWrap>("value = [\"\\u0301\"]").is_err());
    }

    #[test]
    fn color_accepts_names_and_indexes() {
        let named: ColorWrap = toml::from_str("value = \"clay\"").expect("named color");
        assert_eq!(named.value, AnimationColor::Clay);
        let caution: ColorWrap = toml::from_str("value = \"caution\"").expect("caution color");
        assert_eq!(caution.value, AnimationColor::Caution);
        let indexed: ColorWrap = toml::from_str("value = 173").expect("indexed color");
        assert_eq!(indexed.value, AnimationColor::Indexed(173));
        let rgb: ColorWrap = toml::from_str("value = \"#2FB1D1\"").expect("rgb color");
        assert_eq!(rgb.value, AnimationColor::Rgb(0x2f, 0xb1, 0xd1));
    }

    #[test]
    fn color_rejects_unknown_or_out_of_range_values() {
        assert!(toml::from_str::<ColorWrap>("value = \"orange\"").is_err());
        assert!(toml::from_str::<ColorWrap>("value = 300").is_err());
        assert!(toml::from_str::<ColorWrap>("value = -1").is_err());
    }

    #[test]
    fn animation_color_json_round_trips_every_variant() {
        let mut cases = vec![
            (AnimationColor::Good, serde_json::json!("good")),
            (AnimationColor::Warn, serde_json::json!("warn")),
            (AnimationColor::Caution, serde_json::json!("caution")),
            (AnimationColor::Alarm, serde_json::json!("alarm")),
            (AnimationColor::Accent, serde_json::json!("accent")),
            (AnimationColor::Cool, serde_json::json!("cool")),
            (AnimationColor::Meta, serde_json::json!("meta")),
            (AnimationColor::Body, serde_json::json!("body")),
            (AnimationColor::Muted, serde_json::json!("muted")),
            (AnimationColor::Faint, serde_json::json!("faint")),
            (AnimationColor::Clay, serde_json::json!("clay")),
            (AnimationColor::Indexed(173), serde_json::json!(173)),
            (
                AnimationColor::Rgb(0x2f, 0xb1, 0xd1),
                serde_json::json!("#2fb1d1"),
            ),
        ];
        for role in [
            PaletteRole::Background,
            PaletteRole::Foreground,
            PaletteRole::Red,
            PaletteRole::Green,
            PaletteRole::Yellow,
            PaletteRole::Blue,
            PaletteRole::Magenta,
            PaletteRole::Cyan,
            PaletteRole::BrightBlue,
        ] {
            cases.push((AnimationColor::Role(role), serde_json::json!(role.name())));
        }
        for (color, expected_json) in cases {
            let encoded = serde_json::to_value(color).unwrap();
            assert_eq!(encoded, expected_json, "serialize {color:?}");
            let decoded: AnimationColor = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, color, "round-trip {color:?}");
        }
    }

    #[test]
    fn effect_and_speed_parse_lowercase_values() {
        let parsed: SpecWrap =
            toml::from_str("value = { effect = \"breathe\", speed = \"fast\" }").expect("spec");
        assert_eq!(parsed.value.effect, Some(AnimationEffect::Breathe));
        assert_eq!(parsed.value.speed, Some(AnimationSpeed::Fast));
        assert!(toml::from_str::<SpecWrap>("value = { effect = \"blink\" }").is_err());
        assert!(toml::from_str::<SpecWrap>("value = { effect = \"pulse\" }").is_err());
        assert!(toml::from_str::<SpecWrap>("value = { speed = \"instant\" }").is_err());
    }

    #[test]
    fn partial_specs_and_unset_config_round_trip() {
        let config: ThemeAnimationsConfig =
            toml::from_str("[thinking]\nframes = \"ab\"\n").expect("config");
        assert!(!config.is_unset());
        let thinking = config.thinking.expect("thinking override");
        assert_eq!(
            thinking.frames.expect("frames").as_slice(),
            ["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(thinking.color, None);
        assert!(ThemeAnimationsConfig::default().is_unset());
    }

    #[test]
    fn unread_effect_parses_each_mode_and_defaults_to_shimmer() {
        for (value, expected) in [
            ("shimmer", UnreadEffect::Shimmer),
            ("bright", UnreadEffect::Bright),
            ("blink", UnreadEffect::Blink),
        ] {
            let config: ThemeAnimationsConfig =
                toml::from_str(&format!("unread = \"{value}\"\n")).expect("config");
            assert_eq!(config.unread, Some(expected));
            assert!(!config.is_unset());
        }
        assert_eq!(UnreadEffect::default(), UnreadEffect::Shimmer);
        assert_eq!(ThemeAnimationsConfig::default().unread, None);
    }

    #[test]
    fn redeem_breath_is_an_optional_switch_that_defaults_on() {
        assert_eq!(ThemeAnimationsConfig::default().redeem_breath, None);
        let off: ThemeAnimationsConfig = toml::from_str("redeem_breath = false\n").expect("config");
        assert_eq!(off.redeem_breath, Some(false));
        assert!(!off.is_unset());
        assert!(
            toml::to_string(&off)
                .expect("serialize")
                .contains("redeem_breath = false")
        );
        assert!(
            !toml::to_string(&ThemeAnimationsConfig::default())
                .expect("serialize")
                .contains("redeem_breath"),
            "an unset switch is not written"
        );
    }

    #[test]
    fn unread_effect_rejects_unknown_value() {
        assert!(toml::from_str::<ThemeAnimationsConfig>("unread = \"sparkle\"\n").is_err());
    }

    #[test]
    fn unset_unread_omits_the_key_on_serialize() {
        let toml = toml::to_string(&ThemeAnimationsConfig::default()).expect("serialize");
        assert!(
            !toml.contains("unread"),
            "unset unread is not written: {toml}"
        );
        let set = ThemeAnimationsConfig {
            unread: Some(UnreadEffect::Blink),
            ..ThemeAnimationsConfig::default()
        };
        assert!(
            toml::to_string(&set)
                .expect("serialize")
                .contains("unread = \"blink\"")
        );
    }

    #[test]
    fn attention_and_paused_roles_accept_multiple_frames() {
        assert!(toml::from_str::<ThemeAnimationsConfig>("[waiting]\nframes = \"?\"\n").is_ok());
        assert!(toml::from_str::<ThemeAnimationsConfig>("[failed]\nframes = \"!\"\n").is_ok());
        assert!(toml::from_str::<ThemeAnimationsConfig>("[paused]\nframes = [\"⏸︎\"]\n").is_ok());
        assert!(
            toml::from_str::<ThemeAnimationsConfig>("[failed]\nframes = [\"!\", \"?\"]\n").is_ok()
        );
        assert!(
            toml::from_str::<ThemeAnimationsConfig>("[paused]\nframes = [\"⏸︎\", \"○\"]\n").is_ok()
        );
    }

    #[test]
    fn empty_animation_role_table_stays_unset_while_preserving_unknown_keys() {
        let parsed: ThemeAnimationsConfig = toml::from_str("[thinking]\n").expect("empty table");
        assert!(
            parsed.is_unset(),
            "empty role table must stay unset: {parsed:?}"
        );
        assert_eq!(parsed.get(AnimationRole::Thinking), None);
        assert_eq!(toml::to_string(&parsed).expect("serialize"), "");

        let parsed = super::super::parse_theme_text_collecting(
            std::path::Path::new("theme.toml"),
            "[theme.animations.thinking]\nbogus = 1\n",
        )
        .expect("parse theme with unknown animation key");
        assert!(parsed.value.animations.is_unset());
        assert!(parsed.value.is_unset());
        assert_eq!(parsed.unknown_keys, vec!["theme.animations.thinking.bogus"]);
    }

    #[test]
    fn animation_frames_and_glyph_cells_reject_control_characters() {
        for bad in ["a\n", "a\r", "a\t", "a\u{001b}", "a\u{0085}", "a\u{2028}"] {
            let toml = format!("value = [{bad:?}]\n");
            let frame_err = toml::from_str::<FrameWrap>(&toml)
                .expect_err(&format!("frame {bad:?} must fail"))
                .to_string();
            assert!(!frame_err.contains('\u{001b}'), "{frame_err:?}");

            let glyph_err =
                validate_glyph_cells(bad).expect_err(&format!("glyph {bad:?} must fail"));
            assert!(
                !glyph_err.contains('\n')
                    && !glyph_err.contains('\r')
                    && !glyph_err.contains('\u{001b}'),
                "{glyph_err:?}"
            );
        }
    }

    #[derive(Debug, Deserialize)]
    struct FrameWrap {
        value: AnimationFrames,
    }

    #[derive(Deserialize)]
    struct ColorWrap {
        value: AnimationColor,
    }

    #[derive(Deserialize)]
    struct SpecWrap {
        value: AnimationSpec,
    }
}
