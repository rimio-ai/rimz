//! Perceptual color math in the OKLab space, shared by scheme derivation, CLI
//! rendering, and the sidebar renderer. Blending, lightness lifts, and the
//! chroma-preserving mutes that back derived semantic and component tones all
//! happen here, so every generated tone steps evenly to the eye instead of in
//! raw sRGB.
//!
//! Inputs and outputs are 8-bit sRGB tuples ([`Rgb`]); the OKLab/OKLCH forms
//! stay internal. Conversions use Björn Ottosson's coefficients; round-trips
//! clamp per channel back into sRGB gamut.

pub(super) type Rgb = (u8, u8, u8);

pub(super) fn lightness(rgb: Rgb) -> f32 {
    Oklab::from_rgb(rgb).l
}

/// Perceptually-even interpolation between two sRGB colors: `amount` of `0.0`
/// returns `left`, `1.0` returns `right`, blended in OKLab so the midpoint
/// reads as the visual midpoint.
pub(super) fn blend(left: Rgb, right: Rgb, amount: f32) -> Rgb {
    let left = Oklab::from_rgb(left);
    let right = Oklab::from_rgb(right);
    Oklab {
        l: lerp(left.l, right.l, amount),
        a: lerp(left.a, right.a, amount),
        b: lerp(left.b, right.b, amount),
    }
    .to_rgb()
}

/// Shift a color's OKLab lightness by `delta`, holding its hue. A brightening
/// lift can push a saturated tone past the sRGB ceiling, where a per-channel
/// clamp would skew the hue (red → pink, blue → cyan); there, chroma eases
/// toward neutral just enough to fit, so the tone keeps its color and only loses
/// saturation as it nears white. A dimming lift stays a plain lightness drop —
/// it does not overshoot the ceiling, so its hue holds without easing chroma.
pub(crate) fn lift_lightness(rgb: Rgb, delta: f32) -> Rgb {
    let mut color = Oklab::from_rgb(rgb);
    color.l = (color.l + delta).clamp(0.0, 1.0);
    if delta > 0.0 {
        color = color.fit_to_gamut();
    }
    color.to_rgb()
}

/// Warm `base` toward `target`'s hue while enriching chroma, holding `base`'s
/// lightness. Unlike [`blend`] — which desaturates through the midpoint and
/// drifts toward the target's lightness — this keeps the source vivid: a gold
/// `yellow` rotated a fraction toward a rose `red` and saturated lands on a true
/// amber-orange, not a washed-out coral. `rotate` is the fraction of the
/// shortest-path hue swing toward `target` (`0.0` holds `base`'s hue), and
/// `chroma_scale` multiplies chroma (`1.0` holds it). Chroma eases back into the
/// sRGB gamut if the enriched tone overshoots.
pub(super) fn warm_toward(base: Rgb, target: Rgb, rotate: f32, chroma_scale: f32) -> Rgb {
    use std::f32::consts::{PI, TAU};
    let base = Oklab::from_rgb(base);
    let target = Oklab::from_rgb(target);
    let chroma = base.a.hypot(base.b) * chroma_scale;
    let base_hue = base.b.atan2(base.a);
    let target_hue = target.b.atan2(target.a);
    let mut delta = target_hue - base_hue;
    while delta > PI {
        delta -= TAU;
    }
    while delta < -PI {
        delta += TAU;
    }
    let hue = base_hue + delta * rotate;
    Oklab {
        l: base.l,
        a: chroma * hue.cos(),
        b: chroma * hue.sin(),
    }
    .fit_to_gamut()
    .to_rgb()
}

/// Distance in OKLab's a-b plane, lightness ignored: how far apart two colors' hue and
/// chroma sit. Unlike a hue angle, it stays defined for achromatic colors.
pub(super) fn chromatic_distance(left: Rgb, right: Rgb) -> f32 {
    let left = Oklab::from_rgb(left);
    let right = Oklab::from_rgb(right);
    (left.a - right.a).hypot(left.b - right.b)
}

/// Test-only: the OKLab hue angle (radians) of an sRGB color, so a derived tone
/// can be asserted to land on the intended arc between two hues rather than only
/// passing per-channel inequalities a darker off-hue tone might also satisfy.
#[cfg(test)]
pub(crate) fn hue_angle(rgb: Rgb) -> f32 {
    let color = Oklab::from_rgb(rgb);
    color.b.atan2(color.a)
}

/// Test-only: perceptual chroma for assertions on derived tones.
#[cfg(test)]
pub(crate) fn chroma(rgb: Rgb) -> f32 {
    let color = Oklab::from_rgb(rgb);
    color.a.hypot(color.b)
}

/// Iterations of the chroma-fit bisection: 16 resolves the scale to 1/65536,
/// far finer than 8-bit sRGB can show.
const GAMUT_FIT_ITERS: usize = 16;
/// Linear-channel tolerance when testing sRGB-gamut membership.
const GAMUT_EPS: f32 = 1e-4;

fn lerp(left: f32, right: f32, amount: f32) -> f32 {
    left + (right - left) * amount
}

#[derive(Clone, Copy, Debug)]
struct Oklab {
    l: f32,
    a: f32,
    b: f32,
}

impl Oklab {
    fn from_rgb((red, green, blue): Rgb) -> Self {
        let r = srgb_to_linear(red);
        let g = srgb_to_linear(green);
        let b = srgb_to_linear(blue);

        let l = 0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b;
        let m = 0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b;
        let s = 0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b;

        let l_ = l.cbrt();
        let m_ = m.cbrt();
        let s_ = s.cbrt();

        Self {
            l: 0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
            a: 1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
            b: 0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
        }
    }

    /// Linear sRGB channels before the per-channel encode and clamp, so gamut
    /// tests see the true out-of-range values.
    fn to_linear(self) -> (f32, f32, f32) {
        let l_ = self.l + 0.396_337_78 * self.a + 0.215_803_76 * self.b;
        let m_ = self.l - 0.105_561_346 * self.a - 0.063_854_17 * self.b;
        let s_ = self.l - 0.089_484_18 * self.a - 1.291_485_5 * self.b;

        let l = l_ * l_ * l_;
        let m = m_ * m_ * m_;
        let s = s_ * s_ * s_;

        (
            4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
            -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
        )
    }

    fn to_rgb(self) -> Rgb {
        let (red, green, blue) = self.to_linear();
        (
            linear_to_srgb(red),
            linear_to_srgb(green),
            linear_to_srgb(blue),
        )
    }

    /// Whether the tone sits inside the sRGB gamut: every linear channel within
    /// `[0, 1]`, give or take [`GAMUT_EPS`].
    fn in_gamut(self) -> bool {
        let (red, green, blue) = self.to_linear();
        let within = |value: f32| (-GAMUT_EPS..=1.0 + GAMUT_EPS).contains(&value);
        within(red) && within(green) && within(blue)
    }

    /// Ease chroma toward the neutral axis just until the tone fits the sRGB
    /// gamut, holding lightness and hue. Scaling `a` and `b` by one factor keeps
    /// the hue angle fixed, so only saturation gives way. A no-op when already in
    /// gamut, so an in-range lift is returned unchanged.
    fn fit_to_gamut(self) -> Self {
        if self.in_gamut() {
            return self;
        }
        let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
        for _ in 0..GAMUT_FIT_ITERS {
            let mid = 0.5 * (lo + hi);
            let candidate = Self {
                l: self.l,
                a: self.a * mid,
                b: self.b * mid,
            };
            if candidate.in_gamut() {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Self {
            l: self.l,
            a: self.a * lo,
            b: self.b * lo,
        }
    }
}

fn srgb_to_linear(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG 2.x contrast between emitted sRGB colors, from their relative luminance.
pub(super) fn contrast_ratio(left: Rgb, right: Rgb) -> f32 {
    let luminance = |(red, green, blue)| {
        0.2126 * srgb_to_linear(red)
            + 0.7152 * srgb_to_linear(green)
            + 0.0722 * srgb_to_linear(blue)
    };
    let left = luminance(left);
    let right = luminance(right);
    (left.max(right) + 0.05) / (left.min(right) + 0.05)
}

fn linear_to_srgb(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let value = if value <= 0.003_130_8 {
        12.92 * value
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_ratio_matches_wcag_reference_values() {
        assert!((contrast_ratio((0, 0, 0), (255, 255, 255)) - 21.0).abs() < 0.001);
        assert!((contrast_ratio((255, 255, 255), (0, 0, 0)) - 21.0).abs() < 0.001);
        assert!((contrast_ratio((119, 119, 119), (255, 255, 255)) - 4.478).abs() < 0.001);
        assert_eq!(contrast_ratio((32, 64, 96), (32, 64, 96)), 1.0);
    }

    #[test]
    fn lift_lightness_preserves_oklab_hue_axes() {
        let base = Oklab::from_rgb((0xdf, 0xb6, 0x6d));
        let lifted = Oklab::from_rgb(lift_lightness((0xdf, 0xb6, 0x6d), 0.05));
        assert!(
            lifted.l > base.l,
            "lightness should move upward through OKLab"
        );
        assert!((lifted.a - base.a).abs() < 0.01);
        assert!((lifted.b - base.b).abs() < 0.01);
    }

    #[test]
    fn clipping_lift_holds_hue_by_easing_chroma() {
        // A saturated tone lifted hard would clip per-channel and skew its hue
        // (red → pink, blue → cyan); the chroma-fit must hold the hue angle and
        // give up only saturation instead.
        let base = Oklab::from_rgb((0xf7, 0x76, 0x8e));
        let lifted = Oklab::from_rgb(lift_lightness((0xf7, 0x76, 0x8e), 0.10));
        let hue = |c: Oklab| c.b.atan2(c.a);
        assert!(lifted.l > base.l, "lightness still rises");
        assert!(
            (hue(lifted) - hue(base)).abs() < 0.03,
            "hue angle holds despite the gamut-clipping lift"
        );
        assert!(
            lifted.a.hypot(lifted.b) < base.a.hypot(base.b),
            "chroma eases to stay in gamut"
        );
    }

    #[test]
    fn blend_endpoints_return_inputs() {
        let left = (0x10, 0x20, 0x30);
        let right = (0xc0, 0xa0, 0x40);
        assert_eq!(blend(left, right, 0.0), left);
        assert_eq!(blend(left, right, 1.0), right);
    }

    #[test]
    fn warm_toward_lands_a_vivid_orange_not_a_coral() {
        // Tokyo Night gold warmed toward its rose-red. A linear blend desaturates
        // into coral (blue rises toward the rose red); warming the hue and
        // enriching chroma instead lands a true amber-orange — its blue channel
        // falls *below* the source gold's, the signature of orange over coral.
        let yellow = (0xe0, 0xaf, 0x68);
        let red = (0xf7, 0x76, 0x8e);
        let amber = warm_toward(yellow, red, 0.22, 1.35);
        assert!(
            amber.2 < yellow.2,
            "orange pulls blue below the gold: {amber:?}"
        );
        assert!(
            blend(yellow, red, 0.5).2 > yellow.2,
            "the plain blend instead drifts blue up toward the rose red — a coral"
        );
        assert_ne!(amber, blend(yellow, red, 0.5));
    }

    #[test]
    fn warm_toward_zero_rotation_and_unit_chroma_holds_the_source() {
        let gold = (0xe0, 0xaf, 0x68);
        let held = warm_toward(gold, (0xf7, 0x76, 0x8e), 0.0, 1.0);
        // Round-trip through OKLab is lossless to within a channel step.
        assert!(held.0.abs_diff(gold.0) <= 1);
        assert!(held.1.abs_diff(gold.1) <= 1);
        assert!(held.2.abs_diff(gold.2) <= 1);
    }
}
