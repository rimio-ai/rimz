//! TokyoNight Night 16-colour palette plus the xterm 256-colour cube and grey ramp.

/// An sRGB colour triple.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rgb(pub(super) u8, pub(super) u8, pub(super) u8);

impl Rgb {
    pub(super) fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

// Source: crates/rimz/themes/alacritty/TokyoNight Night.toml.
pub(super) const DEFAULT_BG: Rgb = Rgb(0x1a, 0x1b, 0x26);
pub(super) const DEFAULT_FG: Rgb = Rgb(0xc0, 0xca, 0xf5);

// ANSI indices 0..=7 (normal) and 8..=15 (bright) from TokyoNight Night.toml.
const ANSI_16: [Rgb; 16] = [
    Rgb(0x15, 0x16, 0x1e),
    Rgb(0xf7, 0x76, 0x8e),
    Rgb(0x9e, 0xce, 0x6a),
    Rgb(0xe0, 0xaf, 0x68),
    Rgb(0x7a, 0xa2, 0xf7),
    Rgb(0xbb, 0x9a, 0xf7),
    Rgb(0x7d, 0xcf, 0xff),
    Rgb(0xa9, 0xb1, 0xd6),
    Rgb(0x41, 0x48, 0x68),
    Rgb(0xf7, 0x76, 0x8e),
    Rgb(0x9e, 0xce, 0x6a),
    Rgb(0xe0, 0xaf, 0x68),
    Rgb(0x7a, 0xa2, 0xf7),
    Rgb(0xbb, 0x9a, 0xf7),
    Rgb(0x7d, 0xcf, 0xff),
    Rgb(0xc0, 0xca, 0xf5),
];

/// Resolve an 8-bit SGR indexed colour (0..=15 TokyoNight Night, 16..=231 xterm
/// 6x6x6 cube, 232..=255 grey ramp).
pub(super) fn indexed_rgb(index: u8) -> Rgb {
    if index < 16 {
        return ANSI_16[usize::from(index)];
    }
    if index >= 232 {
        let level = 8 + (index - 232) * 10;
        return Rgb(level, level, level);
    }
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let offset = index - 16;
    let red = LEVELS[usize::from(offset / 36)];
    let green = LEVELS[usize::from((offset % 36) / 6)];
    let blue = LEVELS[usize::from(offset % 6)];
    Rgb(red, green, blue)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    #[test]
    fn palette_matches_tokyonight_night_and_xterm_256() {
        #[derive(serde::Deserialize)]
        struct AlacrittyTheme {
            colors: AlacrittyColors,
        }
        #[derive(serde::Deserialize)]
        struct AlacrittyColors {
            primary: AlacrittyPrimary,
            normal: AlacrittyAnsi8,
            bright: AlacrittyAnsi8,
        }
        #[derive(serde::Deserialize)]
        struct AlacrittyPrimary {
            background: String,
            foreground: String,
        }
        #[derive(serde::Deserialize)]
        struct AlacrittyAnsi8 {
            black: String,
            red: String,
            green: String,
            yellow: String,
            blue: String,
            magenta: String,
            cyan: String,
            white: String,
        }

        fn parse_hex_rgb(hex: &str) -> Rgb {
            let digits = hex
                .strip_prefix('#')
                .unwrap_or_else(|| panic!("expected #rrggbb color, got `{hex}`"));
            assert_eq!(digits.len(), 6, "expected 6 hex digits in `{hex}`");
            let r = u8::from_str_radix(&digits[0..2], 16).expect("red channel");
            let g = u8::from_str_radix(&digits[2..4], 16).expect("green channel");
            let b = u8::from_str_radix(&digits[4..6], 16).expect("blue channel");
            Rgb(r, g, b)
        }

        let theme_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/rimz/themes/alacritty/TokyoNight Night.toml");
        let raw = fs::read_to_string(&theme_path)
            .unwrap_or_else(|err| panic!("reading {}: {err}", theme_path.display()));
        let theme: AlacrittyTheme = toml::from_str(&raw)
            .unwrap_or_else(|err| panic!("parsing {}: {err}", theme_path.display()));

        assert_eq!(
            DEFAULT_BG,
            parse_hex_rgb(&theme.colors.primary.background),
            "DEFAULT_BG drifted from {}",
            theme_path.display()
        );
        assert_eq!(
            DEFAULT_FG,
            parse_hex_rgb(&theme.colors.primary.foreground),
            "DEFAULT_FG drifted from {}",
            theme_path.display()
        );
        let expected_16: Vec<Rgb> = [
            &theme.colors.normal.black,
            &theme.colors.normal.red,
            &theme.colors.normal.green,
            &theme.colors.normal.yellow,
            &theme.colors.normal.blue,
            &theme.colors.normal.magenta,
            &theme.colors.normal.cyan,
            &theme.colors.normal.white,
            &theme.colors.bright.black,
            &theme.colors.bright.red,
            &theme.colors.bright.green,
            &theme.colors.bright.yellow,
            &theme.colors.bright.blue,
            &theme.colors.bright.magenta,
            &theme.colors.bright.cyan,
            &theme.colors.bright.white,
        ]
        .into_iter()
        .map(|hex| parse_hex_rgb(hex))
        .collect();
        let actual_16: Vec<Rgb> = (0..16).map(indexed_rgb).collect();
        assert_eq!(
            actual_16,
            expected_16,
            "ANSI_16 drifted from {}",
            theme_path.display()
        );
        assert_eq!(
            [
                indexed_rgb(16),
                indexed_rgb(196),
                indexed_rgb(231),
                indexed_rgb(232),
                indexed_rgb(255),
            ],
            [
                Rgb(0, 0, 0),
                Rgb(255, 0, 0),
                Rgb(255, 255, 255),
                Rgb(8, 8, 8),
                Rgb(238, 238, 238),
            ]
        );
    }
}
