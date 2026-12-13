//! Renderer-neutral glyph catalog, configured-set resolution, and setup probes.

use std::borrow::Cow;

use crate::agents::{AgentStatus, TurnPhase};
use crate::config::{AnimationColor, AnimationRole, GlyphRole, ThemeConfig};

use super::palette::ramp_tone;
use super::{Palette, Tone};

#[derive(Clone, Copy, Debug)]
struct GlyphCatalogRow {
    role: GlyphRole,
    unicode: &'static str,
    nerd_font: Option<&'static str>,
}

macro_rules! glyph {
    ($role:ident, $unicode:literal, $nerd_font:expr) => {
        GlyphCatalogRow {
            role: GlyphRole::$role,
            unicode: $unicode,
            nerd_font: $nerd_font,
        }
    };
}

/// One row per [`GlyphRole`], in exact discriminant order. `None` keeps the
/// Unicode glyph in the Nerd Font set: drawn gauges, spines, caps, hairlines,
/// spinner/clock heads, and the compacting wave stay on the terminal grid.
/// Verify new Nerd Font codepoints against the font's cmap with fontTools before adding them.
/// Unicode-set glyphs must render through stock fallback fonts, not only the
/// terminal's primary face: `unicode_glyphs_stay_in_fallback_covered_blocks`
/// holds the allowed blocks and the justified exceptions. Check a new codepoint
/// with `fc-list ':charset=<hex>'` or fontTools before adding it.
const GLYPH_CATALOG: &[GlyphCatalogRow] = &[
    glyph!(StatusWaiting, "?", Some("\u{f128}")),
    glyph!(StatusAttention, "!", Some("\u{f12a}")),
    glyph!(StatusPaused, "⏸\u{FE0E}", Some("\u{f04c}")),
    glyph!(StatusSleeping, "☾", Some("\u{f0904}")),
    glyph!(StatusDone, "✓", Some("\u{f00c}")),
    glyph!(StatusIdle, "○", Some("\u{f2dd}")),
    glyph!(StatusWorking, "⢿", None),
    glyph!(StatusThinking, "⠁", None),
    glyph!(StatusDelegating, "⢄", None),
    glyph!(StatusCompacting, "▇", None),
    glyph!(ToolRepeat, "⟲", Some("\u{f0453}")),
    glyph!(CockpitWorkspace, "⌘", Some("\u{eda7}")),
    glyph!(CockpitSessions, "◎", Some("\u{ee83}")),
    glyph!(CockpitAgents, "¤", Some("\u{ee9c}")),
    glyph!(CockpitPrOpen, "⑃", Some("\u{efa0}")),
    glyph!(TokensTotal, "◇", Some("\u{ed58}")),
    glyph!(TokensInput, "↘", Some("\u{f103}")),
    glyph!(TokensOutput, "↗", Some("\u{f102}")),
    glyph!(TokensCacheRead, "◌", Some("\u{f1978}")),
    glyph!(TokensCacheWrite, "◍", Some("\u{f1c0}")),
    glyph!(TokensFilled, "▤", Some("\u{f0fe6}")),
    glyph!(TokensCompaction, "↻", Some("\u{f0e2}")),
    glyph!(MeterContextFull, "▣", Some("\u{f0570}")),
    glyph!(MeterContextEmpty, "▢", Some("\u{f11d9}")),
    glyph!(MeterCompacted, "↻", Some("\u{f0e2}")),
    glyph!(MeterBarFilled, "━", None),
    glyph!(MeterBarTrack, "─", None),
    glyph!(MeterCompactionWall, "┤", None),
    glyph!(MeterBarCap, "╺", None),
    glyph!(MeterBarHalf, "╸", None),
    glyph!(MeterManaFilled, "▰", None),
    glyph!(MeterManaTrack, "▱", None),
    glyph!(MeterManaTick, "╱", None),
    glyph!(MeterManaCeiling, "╎", None),
    glyph!(MeterReset, "↻", Some("\u{f0450}")),
    glyph!(MeterRedeemArmed, "⟳", Some("\u{f006a}")),
    glyph!(MeterRedeemManual, "▬", Some("\u{f145}")),
    glyph!(MeterUnlimited, "∞", None),
    glyph!(MeterScrollThumb, "▐", None),
    glyph!(MeterScrollTrack, "▕", None),
    glyph!(ClockQ1, "◔", None),
    glyph!(ClockQ2, "◑", None),
    glyph!(ClockQ3, "◕", None),
    glyph!(ClockQ4, "●", None),
    // An expired cache or child quiet past its stall window, never a long wait.
    glyph!(ClockOver, "◉", None),
    glyph!(ValueApprox, "≈", None),
    glyph!(Seam, "·", None),
    glyph!(WorktreeBranch, "⑂", Some("\u{e0a0}")),
    glyph!(WorktreeMerge, "↩", Some("\u{f17f}")),
    glyph!(WorktreeAhead, "⇡", None),
    glyph!(WorktreeBehind, "⇣", None),
    glyph!(WorktreeTrunkEqual, "≡", None),
    glyph!(WorktreeTrunkBranch, "⑂", Some("\u{f418}")),
    glyph!(WorktreeTrunkMerge, "✓", Some("\u{f419}")),
    glyph!(WorktreePrOpen, "⑃", Some("\u{f407}")),
    glyph!(WorktreePrClosed, "✕", Some("\u{f4dc}")),
    glyph!(WorktreePrQueue, "⇉", Some("\u{f4db}")),
    glyph!(WorktreePrConflict, "↯", Some("\u{ec6e}")),
    glyph!(WorktreePrStack, "→", Some("\u{f061}")),
    glyph!(WorktreeCiPassing, "✓", Some("\u{f058}")),
    glyph!(WorktreeCiFailing, "✕", Some("\u{f057}")),
    glyph!(WorktreeCiPending, "◌", Some("\u{f192}")),
    glyph!(WorktreeReconciling, "⟳", Some("\u{f46a}")),
    glyph!(WorktreeExpand, "▸", None),
    glyph!(WorktreeDotted, "┄", None),
    glyph!(WorktreeInactiveClosed, "▸", None),
    glyph!(WorktreeInactiveOpen, "▾", None),
    glyph!(ChannelHash, "#", Some("\u{f292}")),
    glyph!(PipelinePassed, "●", None),
    glyph!(PipelineCurrent, "◉", None),
    glyph!(PipelineFuture, "○", None),
    glyph!(PipelineDone, "●", Some("\u{f05e0}")),
    glyph!(PipelineCheckPassed, "◆", None),
    glyph!(PipelineCheckFuture, "◇", None),
    glyph!(WorkflowHeld, "⊘", None),
    glyph!(CardSubagents, "⧉", Some("\u{ed50}")),
    glyph!(CardWaits, "⧖", Some("\u{f00a0}")),
    glyph!(CardWaitTimer, "◷", Some("\u{f051f}")),
    glyph!(CardWaitSignal, "⌁", Some("\u{f1720}")),
    glyph!(CardBooked, "▷", Some("\u{f00f0}")),
    glyph!(CardBookingEnded, "–", None),
    glyph!(CardLaunched, "▶", None),
    glyph!(CardParkedBg, "⋯", None),
    glyph!(CardTierMove, "↪", None),
    glyph!(CardFast, "ϟ", Some("\u{f0e7}")),
    glyph!(CardMessageQueued, "↧", Some("\u{f10da}")),
    glyph!(CardTyping, "✎", Some("\u{f03eb}")),
    glyph!(CardUnloaded, "❄\u{FE0E}", Some("\u{f2dc}")),
    glyph!(ProcessCpu, "C", Some("\u{ef8f}")),
    glyph!(ProcessMem, "M", Some("\u{efc5}")),
    glyph!(ProcessIo, "⇅", Some("\u{f09f}")),
    glyph!(KeysMove, "↕", Some("\u{f07d}")),
    glyph!(KeysFocus, "⏎", Some("\u{f05b}")),
    glyph!(KeysInbox, "␣", Some("\u{f01c}")),
    glyph!(KeysRead, "✉", Some("\u{f0e0}")),
    glyph!(KeysUnread, "●", Some("\u{f111}")),
    glyph!(KeysAll, "≡", Some("\u{f03a}")),
    glyph!(KeysAccounts, "↔", Some("\u{f07e}")),
    glyph!(KeysReload, "⟳", Some("\u{f021}")),
    glyph!(KeysDismiss, "✕", Some("\u{f00d}")),
    glyph!(KeysSidebar, "▐", Some("\u{f0db}")),
    glyph!(ChromeAlert, "⚠", None),
    glyph!(ChromePresenceAway, "zᶻ", Some("\u{f186}")),
    glyph!(ChromeRemoteLink, "⇄", Some("\u{ede3}")),
    glyph!(ChromeUpload, "↑", Some("\u{f093}")),
    glyph!(ChromeControlKey, "⌃", None),
    glyph!(ChromeStall, "⧗", Some("\u{f0f86}")),
    glyph!(ChromeStallFading, "↓", None),
    glyph!(ChromeRemoteControl, "⇅", None),
    glyph!(ChromeHairline, "─", None),
    glyph!(ChromeBoxTopLeft, "╭", None),
    glyph!(ChromeBoxTopRight, "╮", None),
    glyph!(ChromeBoxBottomLeft, "╰", None),
    glyph!(ChromeBoxBottomRight, "╯", None),
    glyph!(ChromeBoxVertical, "│", None),
    glyph!(ChromeTabCapLeft, "┤", None),
    glyph!(ChromeTabCapRight, "├", None),
    glyph!(ChromeSpineCardLeft, "▌", None),
    glyph!(ChromeSpineCardRight, "▐", None),
    glyph!(ChromeSpineLaneLeft, "▎", None),
    glyph!(ChromeSpineLaneRight, "🮇", None),
    glyph!(ChromeSpineEntry, "▏", None),
    glyph!(ChromeInfinity, "∞", Some("\u{edfe}")),
    glyph!(ChromeSearch, "/", Some("\u{f002}")),
    glyph!(ChromeFocusAbove, "↑", None),
    glyph!(ChromeFocusBelow, "↓", None),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlyphSetKind {
    Unicode,
    NerdFont,
}

impl GlyphSetKind {
    fn from_source(source: Option<&str>) -> Self {
        match source {
            Some("nerd_font") => Self::NerdFont,
            _ => Self::Unicode,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Unicode => "unicode",
            Self::NerdFont => "nerd_font",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GlyphSet {
    kind: GlyphSetKind,
    glyphs: Vec<Cow<'static, str>>,
}

impl Default for GlyphSet {
    fn default() -> Self {
        Self::resolve(&ThemeConfig::default())
    }
}

impl GlyphSet {
    /// Resolve style-derived set selection, explicit `glyphs.set` precedence,
    /// preset fallback, and matching inline overrides in one pass.
    pub(crate) fn resolve(theme: &ThemeConfig) -> Self {
        let kind = GlyphSetKind::from_source(theme.glyph_set_source());
        let mut glyphs = GlyphRole::ALL
            .iter()
            .copied()
            .map(|role| match kind {
                GlyphSetKind::Unicode => Cow::Borrowed(unicode_glyph(role)),
                GlyphSetKind::NerdFont => {
                    Cow::Borrowed(nerd_font_glyph(role).unwrap_or_else(|| unicode_glyph(role)))
                }
            })
            .collect::<Vec<_>>();

        for &role in GlyphRole::ALL {
            if let Some(glyph) = theme.glyphs.glyph(kind.name(), role) {
                glyphs[role as usize] = Cow::Owned(glyph.to_owned());
            }
        }

        Self { kind, glyphs }
    }

    pub(crate) fn glyph(&self, role: GlyphRole) -> &str {
        &self.glyphs[role as usize]
    }

    pub(crate) fn kind(&self) -> GlyphSetKind {
        self.kind
    }
}

fn catalog_row(role: GlyphRole) -> &'static GlyphCatalogRow {
    let row = &GLYPH_CATALOG[role as usize];
    debug_assert_eq!(row.role, role);
    row
}

pub(crate) fn unicode_glyph(role: GlyphRole) -> &'static str {
    catalog_row(role).unicode
}

/// The Nerd Font glyph for a role, or `None` when the preset keeps the role's
/// Unicode default. The Nerd Font set is the Unicode base with this curated icon
/// selection layered over it (see `docs/guide/theme.md#glyphs`): the drawn
/// gauges, spines, caps, hairline, the dotted seal, the compacting wave, and the
/// status spinner/clock heads (which animate through frame sequences in
/// `animation.rs`) and the mana bar's `▰▱╱╎` all return `None` and keep their
/// box-drawing or Unicode shape.
pub(crate) fn nerd_font_glyph(role: GlyphRole) -> Option<&'static str> {
    catalog_row(role).nerd_font
}

/// Resolve the glyph set under `theme`, so every human surface honors the same
/// `[theme] style` / `[theme.glyphs]` configuration.
pub fn theme_glyphs(theme: &ThemeConfig) -> impl Fn(GlyphRole) -> String {
    let glyphs = GlyphSet::resolve(theme);
    move |role| glyphs.glyph(role).to_owned()
}

pub fn agent_status_head(status: AgentStatus) -> AnimationRole {
    match status {
        AgentStatus::Waiting => AnimationRole::Waiting,
        AgentStatus::Failed => AnimationRole::Failed,
        AgentStatus::Running => AnimationRole::Working,
        AgentStatus::Idle => AnimationRole::Idle,
        AgentStatus::Success => AnimationRole::Success,
        AgentStatus::Paused => AnimationRole::Paused,
        AgentStatus::Sleeping => AnimationRole::Sleeping,
    }
}

pub(crate) fn agent_phase_head(status: AgentStatus, phase: TurnPhase) -> AnimationRole {
    if status == AgentStatus::Running && phase == TurnPhase::Reasoning {
        AnimationRole::Thinking
    } else {
        agent_status_head(status)
    }
}

pub fn status_head_glyph(head: AnimationRole) -> GlyphRole {
    match head {
        AnimationRole::Thinking | AnimationRole::Working | AnimationRole::Delegating => {
            GlyphRole::StatusWorking
        }
        AnimationRole::Compacting => GlyphRole::StatusCompacting,
        AnimationRole::Idle => GlyphRole::StatusIdle,
        AnimationRole::Success => GlyphRole::StatusDone,
        AnimationRole::Paused => GlyphRole::StatusPaused,
        AnimationRole::Sleeping => GlyphRole::StatusSleeping,
        AnimationRole::Waiting => GlyphRole::StatusWaiting,
        AnimationRole::Failed => GlyphRole::StatusAttention,
    }
}

pub(crate) fn status_head_color(head: AnimationRole) -> Option<AnimationColor> {
    match head {
        AnimationRole::Thinking | AnimationRole::Working | AnimationRole::Delegating => {
            Some(AnimationColor::Clay)
        }
        AnimationRole::Compacting => Some(AnimationColor::Meta),
        AnimationRole::Idle => None,
        AnimationRole::Success => Some(AnimationColor::Good),
        AnimationRole::Paused | AnimationRole::Sleeping => Some(AnimationColor::Cool),
        AnimationRole::Waiting => Some(AnimationColor::Warn),
        AnimationRole::Failed => Some(AnimationColor::Alarm),
    }
}

pub fn status_head_tone(head: AnimationRole, palette: &Palette) -> Option<Tone> {
    status_head_color(head).map(|color| palette.animation_color(color))
}

/// The still glyph role carrying an agent lifecycle state across every
/// human-facing surface.
pub(crate) fn agent_status_glyph_role(status: AgentStatus) -> GlyphRole {
    status_head_glyph(agent_status_head(status))
}

/// Strip one status glyph suffix emitted by any built-in or configured glyph
/// set. The returned base always borrows the observed name, preserving manual
/// renames byte-for-byte.
pub fn strip_status_glyph_suffix<'a>(name: &'a str, theme: &ThemeConfig) -> &'a str {
    let mut glyphs = STATUS_SUFFIX_ROLES
        .iter()
        .flat_map(|&role| {
            [
                Some(unicode_glyph(role)),
                nerd_font_glyph(role),
                theme.glyphs.glyph("unicode", role),
                theme.glyphs.glyph("nerd_font", role),
            ]
        })
        .flatten()
        .collect::<Vec<_>>();
    glyphs.sort_unstable_by_key(|glyph| std::cmp::Reverse(glyph.len()));
    glyphs
        .into_iter()
        .find_map(|glyph| name.strip_suffix(glyph)?.strip_suffix(' '))
        .unwrap_or(name)
}

const STATUS_SUFFIX_ROLES: [GlyphRole; 5] = [
    GlyphRole::StatusWaiting,
    GlyphRole::StatusAttention,
    GlyphRole::StatusPaused,
    GlyphRole::StatusWorking,
    GlyphRole::StatusDone,
];

pub fn nerd_font_probe_glyphs() -> [&'static str; 8] {
    [
        nerd_font_glyph(GlyphRole::CockpitWorkspace).expect("workspace icon"),
        nerd_font_glyph(GlyphRole::CockpitAgents).expect("agents icon"),
        nerd_font_glyph(GlyphRole::TokensTotal).expect("tokens icon"),
        nerd_font_glyph(GlyphRole::WorktreeBranch).expect("branch icon"),
        nerd_font_glyph(GlyphRole::ChannelHash).expect("channel icon"),
        nerd_font_glyph(GlyphRole::KeysFocus).expect("focus icon"),
        nerd_font_glyph(GlyphRole::KeysUnread).expect("unread icon"),
        nerd_font_glyph(GlyphRole::ChromeInfinity).expect("infinity icon"),
    ]
}

/// The setup probe's color sweep: the sidebar's identity hues resampled to
/// `width` cells with perceptually even OKLab steps between anchors.
pub fn nerd_font_probe_gradient(width: usize) -> Vec<(u8, u8, u8)> {
    const ANCHORS: &[(u8, u8, u8)] = &[
        (125, 207, 255),
        (105, 192, 255),
        (122, 162, 247),
        (146, 138, 255),
        (187, 154, 247),
        (247, 118, 142),
        (255, 158, 100),
        (224, 175, 104),
        (158, 206, 106),
        (115, 218, 202),
        (42, 195, 222),
        (125, 207, 255),
    ];
    (0..width)
        .map(|cell| {
            let amount = if width <= 1 {
                0.0
            } else {
                cell as f32 / (width - 1) as f32
            };
            ramp_tone(ANCHORS, amount)
        })
        .collect()
}

#[cfg(test)]
mod tests;
