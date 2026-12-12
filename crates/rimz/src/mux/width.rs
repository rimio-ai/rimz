use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};

use super::SplitDirection;

const AUTO_WIDTH_BREAKPOINT_COLS: u64 = 240;
const AUTO_WIDTH_NARROW_PERCENT: u16 = 25;
const AUTO_WIDTH_WIDE_PERCENT: u16 = 30;

pub(crate) const MIN_ADJUSTABLE_WIDTH: u16 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidthAdjust {
    Narrower,
    Wider,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidthStep {
    pub cols: u16,
    pub stop_step_cols: u16,
    pub exact: bool,
    pub view_cols: u16,
    pub fullscreen_active: Option<bool>,
}

impl WidthStep {
    pub(crate) fn adjustment_cols(self, dir: WidthAdjust) -> u16 {
        if dir == WidthAdjust::Narrower && !self.exact {
            self.stop_step_cols
        } else {
            self.cols
        }
    }
}

pub(crate) fn adjust_target_cols(
    base: u16,
    dir: WidthAdjust,
    step: WidthStep,
    min_cols: u16,
    max_cols: u16,
) -> Option<NonZeroU16> {
    let max_cols = max_cols.max(min_cols);
    match dir {
        WidthAdjust::Wider if base >= max_cols => None,
        WidthAdjust::Wider => NonZeroU16::new(base.saturating_add(step.cols).min(max_cols)),
        WidthAdjust::Narrower if base <= min_cols => None,
        WidthAdjust::Narrower => {
            NonZeroU16::new(base.saturating_sub(step.adjustment_cols(dir)).max(min_cols))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidthPercent {
    Fixed(u16),
    Auto,
}

impl WidthPercent {
    pub fn resolve(self, view_cols: Option<u64>) -> u16 {
        match self {
            Self::Fixed(percent) => percent.clamp(10, 90),
            Self::Auto => match view_cols {
                Some(cols) if cols > AUTO_WIDTH_BREAKPOINT_COLS => AUTO_WIDTH_WIDE_PERCENT,
                _ => AUTO_WIDTH_NARROW_PERCENT,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct WidthPermille(u16);

impl WidthPermille {
    const MIN: u16 = 1;
    const MAX: u16 = 1000;

    pub fn from_percent(percent: u16) -> Self {
        Self(percent.saturating_mul(10).clamp(Self::MIN, Self::MAX))
    }

    pub fn from_cols(cols: NonZeroU16, view_cols: NonZeroU16) -> Self {
        let cols = u64::from(cols.get());
        let view_cols = u64::from(view_cols.get());
        let permille = cols * 1000 / view_cols;
        Self(
            u16::try_from(permille)
                .unwrap_or(Self::MAX)
                .clamp(Self::MIN, Self::MAX),
        )
    }

    fn cols(self, view_cols: NonZeroU16) -> NonZeroU16 {
        let cols = (u64::from(self.0) * u64::from(view_cols.get()))
            .div_ceil(1000)
            .max(u64::from(MIN_ADJUSTABLE_WIDTH));
        NonZeroU16::new(u16::try_from(cols).unwrap_or(u16::MAX)).unwrap_or(NonZeroU16::MAX)
    }
}

impl TryFrom<u16> for WidthPermille {
    type Error = &'static str;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        if (Self::MIN..=Self::MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err("width permille must be between 1 and 1000")
        }
    }
}

impl<'de> Deserialize<'de> for WidthPermille {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = u16::deserialize(deserializer)?;
        Self::try_from(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidebarTarget {
    pub share: WidthPermille,
    pub max_cols: NonZeroU16,
    pub pinned: bool,
}

impl SidebarTarget {
    pub fn cols(self, view_cols: Option<u16>) -> NonZeroU16 {
        let Some(view_cols) = view_cols.and_then(NonZeroU16::new) else {
            return self.max_cols;
        };
        let cols = self.share.cols(view_cols);
        if self.pinned {
            cols
        } else {
            // `MIN_ADJUSTABLE_WIDTH` is a nonzero pane-width constant.
            let floor =
                NonZeroU16::new(MIN_ADJUSTABLE_WIDTH).expect("minimum pane width is nonzero");
            cols.min(self.max_cols).max(floor)
        }
    }

    pub fn zellij_step(self, view_cols: Option<u16>, max_percent: u16) -> (u16, NonZeroU16) {
        let max_percent = max_percent.clamp(10, 90) / 5 * 5;
        let Some(view_cols) = view_cols.and_then(NonZeroU16::new) else {
            let percent = (5..=max_percent)
                .step_by(5)
                .min_by_key(|percent| (self.share.0.abs_diff(percent * 10), *percent))
                .unwrap_or(5);
            return (percent, self.max_cols);
        };
        let estimate =
            |percent: u16| (u32::from(percent) * u32::from(view_cols.get())).div_ceil(100) as u16;
        let target = self.cols(Some(view_cols.get())).get();
        let percent = (5..=max_percent)
            .step_by(5)
            .filter(|percent| estimate(*percent) >= MIN_ADJUSTABLE_WIDTH)
            .min_by_key(|percent| (estimate(*percent).abs_diff(target), *percent))
            .or_else(|| {
                (5..=100)
                    .step_by(5)
                    .find(|percent| estimate(*percent) >= MIN_ADJUSTABLE_WIDTH)
            })
            .unwrap_or(100);
        // Positive view and percentage make the ceiling estimate nonzero.
        let cols = NonZeroU16::new(estimate(percent)).expect("positive Zellij step estimate");
        (percent, cols)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidebarWidth {
    pub percent: WidthPercent,
    pub max_cols: NonZeroU16,
    pub max_percent: u16,
}

impl SidebarWidth {
    pub fn from_config(theme: &crate::config::ThemeConfig) -> Self {
        let display = &theme.display;
        let percent = match display.width_percent {
            Some(percent) => WidthPercent::Fixed(percent),
            None if theme.pets.enabled => WidthPercent::Fixed(AUTO_WIDTH_WIDE_PERCENT),
            None => WidthPercent::Auto,
        };
        Self {
            percent,
            max_cols: display.max_cols,
            max_percent: display.max_percent,
        }
    }

    pub fn target_cols(self, total_cols: u64) -> u64 {
        let percent = self
            .percent
            .resolve(Some(total_cols))
            .min(self.max_percent.clamp(10, 90));
        let cols = (total_cols * u64::from(percent)).div_ceil(100).max(1);
        cols.min(self.cap_cols())
    }

    fn cap_cols(self) -> u64 {
        u64::from(self.max_cols.get())
    }
}

impl Default for SidebarWidth {
    fn default() -> Self {
        Self::from_config(&crate::config::ThemeConfig::default())
    }
}

pub const CLIENT_SIZE_ENV: &str = "RIMZ_CLIENT_SIZE";

fn parse_client_size(value: &str) -> Option<(u16, u16)> {
    let (cols, rows) = value.split_once('x')?;
    let cols = cols.parse::<u16>().ok().filter(|cols| *cols > 0)?;
    let rows = rows.parse::<u16>().ok().filter(|rows| *rows > 0)?;
    Some((cols, rows))
}

pub fn client_size_from_env() -> Option<(u16, u16)> {
    crate::utils::env::var(CLIENT_SIZE_ENV)
        .ok()
        .as_deref()
        .and_then(parse_client_size)
}

pub(crate) fn sidebar_width_off_spec(cols: u64, canonical_cols: u64, step_cols: u64) -> bool {
    cols.abs_diff(canonical_cols) > step_cols.max(1) / 2
}

pub(crate) fn width_step_regressed(before: u64, after: u64, target: u64) -> bool {
    after.abs_diff(target) > before.abs_diff(target)
}

pub(super) fn zellij_resize_step_cols(view_cols: u64) -> u64 {
    (view_cols / 20).max(1)
}

pub(super) fn zellij_resize_stop_step_cols(view_cols: u64) -> u64 {
    view_cols.div_ceil(20).max(1)
}

pub fn detect_terminal_size() -> Option<(u16, u16)> {
    terminal_size::terminal_size().map(|(width, height)| (width.0, height.0))
}

pub fn split_along_longer_edge(cols: u16, rows: u16) -> SplitDirection {
    const CELL_ASPECT: u32 = 2;
    if u32::from(cols) > u32::from(rows) * CELL_ASPECT {
        SplitDirection::Right
    } else {
        SplitDirection::Down
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_adjustment_uses_directional_inexact_magnitudes() {
        let inexact = WidthStep {
            cols: 10,
            stop_step_cols: 11,
            exact: false,
            view_cols: 200,
            fullscreen_active: None,
        };
        let exact = WidthStep {
            cols: 2,
            stop_step_cols: 1,
            exact: true,
            view_cols: 200,
            fullscreen_active: None,
        };

        assert_eq!(
            adjust_target_cols(30, WidthAdjust::Wider, inexact, 24, 100),
            NonZeroU16::new(40)
        );
        assert_eq!(
            adjust_target_cols(75, WidthAdjust::Wider, inexact, 24, 100),
            NonZeroU16::new(85),
            "a floor-sized Zellij keypress targets the next measured lattice width",
        );
        assert_eq!(
            adjust_target_cols(40, WidthAdjust::Narrower, inexact, 24, 100),
            NonZeroU16::new(29)
        );
        assert_eq!(
            adjust_target_cols(75, WidthAdjust::Narrower, inexact, 24, 100),
            NonZeroU16::new(64),
            "a Zellij shrink uses the ceiling-sized native step",
        );
        assert_eq!(
            adjust_target_cols(30, WidthAdjust::Narrower, inexact, 24, 100),
            NonZeroU16::new(24)
        );
        assert_eq!(
            adjust_target_cols(25, WidthAdjust::Narrower, exact, 24, 100),
            NonZeroU16::new(24)
        );
        assert_eq!(
            adjust_target_cols(24, WidthAdjust::Narrower, exact, 24, 100),
            None
        );
        assert_eq!(
            adjust_target_cols(100, WidthAdjust::Wider, exact, 24, 100),
            None
        );
        assert_eq!(
            adjust_target_cols(95, WidthAdjust::Wider, inexact, 24, 100),
            NonZeroU16::new(100)
        );
    }

    #[test]
    fn sidebar_width_uses_configured_percent_and_cap() {
        let mut theme = crate::config::ThemeConfig::default();
        let width = SidebarWidth::from_config(&theme);
        assert_eq!(width.percent, WidthPercent::Auto);
        assert_eq!(width.cap_cols(), 72);
        assert_eq!(width.target_cols(120), 30);
        assert_eq!(width.target_cols(300), 72);

        theme.display.width_percent = Some(25);
        let max = NonZeroU16::new(100).expect("nonzero");
        theme.display.max_cols = max;
        let width = SidebarWidth::from_config(&theme);
        assert_eq!(width.percent, WidthPercent::Fixed(25));
        assert_eq!(width.max_cols, max);
        assert_eq!(width.target_cols(120), 30);

        theme.display.width_percent = Some(5);
        let width = SidebarWidth::from_config(&theme);
        assert_eq!(
            width.percent,
            WidthPercent::Fixed(5),
            "config stays raw until use",
        );
        assert_eq!(width.target_cols(120), 12);
        assert_eq!(width.percent.resolve(None), 10);

        theme.display.width_percent = Some(95);
        let width = SidebarWidth::from_config(&theme);
        assert_eq!(width.target_cols(60), 30);
        assert_eq!(width.percent.resolve(None), 90);
    }

    #[test]
    fn pets_enabled_widens_the_automatic_default() {
        let mut theme = crate::config::ThemeConfig::default();
        theme.pets.enabled = true;

        let width = SidebarWidth::from_config(&theme);
        assert_eq!(width.percent, WidthPercent::Fixed(30));
        assert_eq!(width.target_cols(120), 36);
        assert_eq!(width.target_cols(300), 72);
        assert_eq!(width.percent.resolve(None), 30);

        theme.display.width_percent = Some(20);
        let width = SidebarWidth::from_config(&theme);
        assert_eq!(width.percent, WidthPercent::Fixed(20));
    }

    #[test]
    fn automatic_width_switches_at_240_view_columns() {
        let width = SidebarWidth::default();

        assert_eq!(width.target_cols(200), 50);
        assert_eq!(width.target_cols(240), 60);
        assert_eq!(width.target_cols(241), 72);
    }

    #[test]
    fn width_permille_round_trips_columns_and_holds_the_floor() {
        let cols = |cols| NonZeroU16::new(cols).expect("nonzero");

        for (view, target) in [
            (120, 30),
            (127, 31),
            (213, 72),
            (400, 82),
            (213, 63),
            (213, 64),
        ] {
            let view = cols(view);
            let target = cols(target);
            assert_eq!(WidthPermille::from_cols(target, view).cols(view), target);
        }
        assert_eq!(
            WidthPermille::from_percent(1).cols(cols(120)),
            cols(MIN_ADJUSTABLE_WIDTH),
        );
    }

    #[test]
    fn capped_sidebar_target_allows_pins_to_exceed_only_max_cols() {
        let target = SidebarTarget {
            share: WidthPermille::from_percent(25),
            max_cols: NonZeroU16::new(72).expect("nonzero"),
            pinned: false,
        };
        assert_eq!(target.cols(Some(120)), NonZeroU16::new(30).unwrap());
        assert_eq!(target.cols(Some(400)), NonZeroU16::new(72).unwrap());
        assert_eq!(target.cols(None), NonZeroU16::new(72).unwrap());

        let pinned = SidebarTarget {
            pinned: true,
            ..target
        };
        assert_eq!(pinned.cols(Some(400)), NonZeroU16::new(100).unwrap());

        let below_floor = SidebarTarget {
            max_cols: NonZeroU16::new(3).unwrap(),
            ..target
        };
        assert_eq!(
            below_floor.cols(Some(120)),
            NonZeroU16::new(MIN_ADJUSTABLE_WIDTH).unwrap(),
        );
    }

    #[test]
    fn zellij_step_chooses_the_closest_bounded_grid_width() {
        let target = SidebarTarget {
            share: WidthPermille::from_percent(25),
            max_cols: NonZeroU16::new(64).unwrap(),
            pinned: false,
        };
        for (view, percent, cols) in [(300, 20, 60), (270, 25, 68), (290, 20, 58)] {
            assert_eq!(
                target.zellij_step(Some(view), 50),
                (percent, NonZeroU16::new(cols).unwrap())
            );
        }
        assert_eq!(
            SidebarTarget {
                share: WidthPermille::from_percent(30),
                ..target
            }
            .zellij_step(Some(340), 50),
            (20, NonZeroU16::new(68).unwrap())
        );
        for (permille, percent) in [(213, 20), (244, 25), (225, 20), (400, 40)] {
            assert_eq!(
                SidebarTarget {
                    share: WidthPermille::try_from(permille).unwrap(),
                    ..target
                }
                .zellij_step(None, 50)
                .0,
                percent
            );
        }
        let pinned = SidebarTarget {
            pinned: true,
            share: WidthPermille::try_from(225).unwrap(),
            ..target
        };
        assert_eq!(
            pinned.zellij_step(Some(280), 50),
            (20, NonZeroU16::new(56).unwrap())
        );
        assert_eq!(
            SidebarTarget {
                share: WidthPermille::from_percent(50),
                ..pinned
            }
            .zellij_step(Some(300), 44),
            (40, NonZeroU16::new(120).unwrap())
        );
        assert_eq!(
            target.zellij_step(Some(80), 10),
            (30, NonZeroU16::new(24).unwrap())
        );
        assert_eq!(
            SidebarTarget {
                share: WidthPermille::from_percent(12),
                ..target
            }
            .zellij_step(Some(400), 50),
            (10, NonZeroU16::new(40).unwrap())
        );
    }

    #[test]
    fn zellij_step_stays_within_grid_and_view_for_narrow_viewports() {
        let target = SidebarTarget {
            share: WidthPermille::from_percent(25),
            max_cols: NonZeroU16::new(64).unwrap(),
            pinned: false,
        };
        let mut violations = Vec::new();
        for view_cols in 1..=26 {
            for max_percent in [10, 50, 90] {
                let (percent, cols) = target.zellij_step(Some(view_cols), max_percent);
                if percent == 0 || percent > 100 || percent % 5 != 0 || cols.get() > view_cols {
                    violations.push((view_cols, max_percent, percent, cols.get()));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "narrow viewports produced out-of-range Zellij steps: {violations:?}"
        );
        let boundaries: Vec<_> = [1, 20, 23, 24, 25, 26]
            .into_iter()
            .map(|view_cols| {
                let (percent, cols) = target.zellij_step(Some(view_cols), 50);
                (view_cols, percent, cols.get())
            })
            .collect();
        assert_eq!(
            boundaries,
            vec![
                (1, 100, 1),
                (20, 100, 20),
                (23, 100, 23),
                (24, 100, 24),
                (25, 95, 24),
                (26, 90, 24),
            ]
        );
    }

    #[test]
    fn zellij_target_band_admits_exactly_one_grid_step() {
        for view in 80..=600 {
            for percent in (5..=90).step_by(5) {
                let target = SidebarTarget {
                    share: WidthPermille::from_percent(percent),
                    max_cols: NonZeroU16::new(64).unwrap(),
                    pinned: false,
                };
                let (percent, cols) = target.zellij_step(Some(view), 90);
                assert_eq!(percent % 5, 0, "view {view}");
                let admitted = (5_u64..=100)
                    .step_by(5)
                    .filter(|step| {
                        let estimate = (step * u64::from(view)).div_ceil(100);
                        !sidebar_width_off_spec(
                            estimate,
                            u64::from(cols.get()),
                            zellij_resize_stop_step_cols(u64::from(view)),
                        )
                    })
                    .count();
                assert_eq!(admitted, 1, "view {view}, target {cols}");
            }
        }
    }

    #[test]
    fn zellij_pinned_grid_target_keeps_drags_in_band_unless_the_floor_excludes_the_step() {
        for view in 80..=600 {
            for max_percent in (10..=90).step_by(5) {
                for measured in MIN_ADJUSTABLE_WIDTH..=view * max_percent / 100 {
                    let target = SidebarTarget {
                        share: WidthPermille::from_cols(
                            NonZeroU16::new(measured).unwrap(),
                            NonZeroU16::new(view).unwrap(),
                        ),
                        max_cols: NonZeroU16::new(64).unwrap(),
                        pinned: true,
                    };
                    let estimate = |percent: u16| (percent * view).div_ceil(100);
                    let nearest = (5..=100)
                        .step_by(5)
                        .min_by_key(|percent| (estimate(*percent).abs_diff(measured), *percent))
                        .unwrap();
                    let (percent, cols) = target.zellij_step(Some(view), max_percent);
                    if estimate(nearest) >= MIN_ADJUSTABLE_WIDTH {
                        assert!(
                            !sidebar_width_off_spec(
                                u64::from(measured),
                                u64::from(cols.get()),
                                zellij_resize_stop_step_cols(u64::from(view))
                            ),
                            "view {view}, max {max_percent}, drag {measured}, target {cols}"
                        );
                    } else {
                        let floor_step = (5..=100)
                            .step_by(5)
                            .find(|percent| estimate(*percent) >= MIN_ADJUSTABLE_WIDTH)
                            .unwrap();
                        assert_eq!(
                            (percent, cols.get()),
                            (floor_step, estimate(floor_step)),
                            "view {view}, max {max_percent}, drag {measured}"
                        );
                    }
                    assert_eq!(percent % 5, 0, "view {view}, drag {measured}");
                }
            }
        }
    }

    #[test]
    fn sidebar_width_repair_uses_the_nearest_reachable_band() {
        assert!(!sidebar_width_off_spec(72, 72, 1));
        assert!(sidebar_width_off_spec(71, 72, 1));
        assert!(sidebar_width_off_spec(73, 72, 1));

        let step = zellij_resize_stop_step_cols(213);
        assert_eq!(step, 11);
        assert!(!sidebar_width_off_spec(52, 54, step));
        assert!(!sidebar_width_off_spec(49, 54, step));
        assert!(sidebar_width_off_spec(48, 54, step));
        assert!(sidebar_width_off_spec(63, 54, step));
        assert!(!sidebar_width_off_spec(59, 54, step));
        assert!(sidebar_width_off_spec(60, 54, step));

        assert!(!sidebar_width_off_spec(53, 54, step));

        assert!(sidebar_width_off_spec(
            53,
            64,
            zellij_resize_stop_step_cols(213)
        ));
        assert!(sidebar_width_off_spec(63, 64, 1));

        assert_eq!(zellij_resize_step_cols(213), 10);
        assert_eq!(zellij_resize_stop_step_cols(213), 11);
        assert_eq!(zellij_resize_step_cols(0), 1);
        assert_eq!(zellij_resize_step_cols(19), 1);
        assert_eq!(zellij_resize_stop_step_cols(0), 1);
        assert_eq!(zellij_resize_stop_step_cols(19), 1);
    }

    #[test]
    fn width_step_regression_compares_target_distance() {
        assert!(width_step_regressed(76, 50, 64));
        assert!(width_step_regressed(53, 76, 64));
        assert!(!width_step_regressed(76, 53, 64));
        assert!(!width_step_regressed(76, 71, 64));
        assert!(!width_step_regressed(48, 55, 64));
        assert!(!width_step_regressed(53, 75, 64));
    }

    #[test]
    fn resolved_targets_can_differ_when_view_geometry_changes() {
        let width = SidebarWidth::default();
        let wide = width.target_cols(300);
        let narrow = width.target_cols(190);
        assert_eq!(wide, 72);
        assert_eq!(narrow, 48);
        assert_ne!(wide, narrow);
    }

    #[test]
    fn split_along_longer_edge_uses_cell_aspect_boundary() {
        assert_eq!(split_along_longer_edge(121, 60), SplitDirection::Right);
        assert_eq!(split_along_longer_edge(80, 60), SplitDirection::Down);
        assert_eq!(split_along_longer_edge(120, 60), SplitDirection::Down);
    }

    #[test]
    fn client_size_parser_accepts_only_nonzero_u16_pairs() {
        assert_eq!(parse_client_size("120x40"), Some((120, 40)));
        for invalid in [
            "junk",
            "120",
            "120x",
            "x40",
            "0x40",
            "120x0",
            "65536x40",
            "120x65536",
            "120x40x20",
        ] {
            assert_eq!(parse_client_size(invalid), None, "{invalid}");
        }
    }
}
