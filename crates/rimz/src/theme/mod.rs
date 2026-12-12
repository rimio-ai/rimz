//! Renderer-neutral interface theme resolution.
//!
//! Schemes become raw palettes, semantic slots resolve at the requested color
//! depth, glyph sets resolve from one built-in catalog plus configured
//! overrides, and renderer edges convert [`Tone`] into their terminal carrier.
//! Provider identity, setup probes, and shared value formats live here so human
//! surfaces use one vocabulary without coupling the core to ratatui or anstyle.

mod glyphs;
mod identity;
pub(crate) mod oklab;
mod palette;
mod provider;
mod raw;
mod tone;

pub mod fmt;

pub(crate) use glyphs::agent_status_glyph_role;
#[cfg(test)]
pub(crate) use glyphs::unicode_glyph;
pub(crate) use glyphs::{GlyphSet, GlyphSetKind, agent_phase_head, status_head_color};
pub use glyphs::{
    agent_status_head, nerd_font_probe_glyphs, nerd_font_probe_gradient, status_head_glyph,
    status_head_tone, strip_status_glyph_suffix, theme_glyphs,
};
pub use identity::Identity;
pub(crate) use palette::HEAT_RAMP_WARM_START;
pub use palette::Palette;
pub(crate) use palette::{interpolate_heat, ramp_tone};
pub use provider::{
    BrandColor, ResolvedProviderIdentity, resolve_provider_brand, resolve_provider_identity,
};
pub(crate) use provider::{ProviderLogo, provider_title_case, resolve_provider_logos};
pub use tone::Tone;
