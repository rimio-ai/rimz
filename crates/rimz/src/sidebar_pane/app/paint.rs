//! Paint one sidebar frame, including pixel-pet image residency.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::WindowSize;
use tracing::warn;

use crate::MuxName;
use crate::RuntimePaths;
use crate::config::{CellAspect, PixelMode};
use crate::sidebar_pane::pets::{
    PetAssets, PetBody, PetRenderTier, PetViewFrame, PixelPainter, effective_render_tier,
};
#[cfg(feature = "testkit")]
use crate::sidebar_pane::pixel::capture::CapturedPetImage;
use crate::sidebar_pane::pixel::logo::{LogoPainter, LogoReserve};
use crate::sidebar_pane::pixel::meter::{MeterPainter, MeterPixels};
use crate::sidebar_pane::pixel::probe::CAPS_REFRESH_INTERVAL;
use crate::sidebar_pane::pixel::{
    BEGIN_SYNC, END_SYNC, ImagePermit, PixelLease, PixelRenderCaps, PixelSlot, PlacementMode,
};
use crate::sidebar_pane::render::{self, UiState, ViewState};
use crate::store::snapshot::SidebarSnapshot;

use super::backend::{BufferedFrame, PaneBackend};
use super::mirror_queue::Grant;

/// Spacing between slot requests while a denied pane stays on screen.
const SLOT_RETRY: Duration = Duration::from_secs(2);

/// A held pixel slot and every value derived from its image ids. Dropping it
/// frees the slot and forgets what was transmitted, without deletes.
struct HeldSlot {
    slot: PixelSlot,
    /// `None` only for test painters that start on a fixed slot.
    _lease: Option<PixelLease>,
    pet: PixelPainter,
    meter: MeterPainter,
    logo: LogoPainter,
    swept: bool,
    retire: Retire,
    /// The host's client attach count when this slot's images were last sent.
    client_attaches: u64,
}

/// Where a held slot is in returning after routed frames lose their pixel surface.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Retire {
    Kept,
    /// A routed pass found no pixel surface; its frame's deletes are not written yet.
    Surfaceless,
    /// A routed frame carrying the deletes was written; the next routed pass
    /// without a surface returns the slot.
    DeletesWritten,
    /// A routed pass had no image permit and drew no ids; the slot returns
    /// once that frame is written.
    Unpermitted,
}

impl HeldSlot {
    fn new(
        slot: PixelSlot,
        lease: Option<PixelLease>,
        placement_mode: PlacementMode,
        client_attaches: u64,
    ) -> Self {
        Self {
            slot,
            _lease: lease,
            pet: PixelPainter::with_slot(slot, placement_mode.wrap()),
            meter: MeterPainter::with_mode(placement_mode),
            logo: LogoPainter::with_mode(placement_mode),
            swept: false,
            retire: Retire::Kept,
            client_attaches,
        }
    }

    /// Unbracketed: the caller's frame carries the synchronized-output bracket.
    fn sweep_once<W: Write>(
        &mut self,
        writer: &mut W,
        wrap: bool,
        permit: &ImagePermit,
    ) -> io::Result<()> {
        if !self.swept {
            self.slot.sweep(writer, wrap, permit)?;
            self.swept = true;
        }
        Ok(())
    }
}

enum SlotState {
    Free {
        retry_at: Option<Instant>,
        /// This denial episode has warned; it ends when a take succeeds.
        warned: bool,
    },
    Held(Box<HeldSlot>),
}

#[derive(Clone, Copy)]
pub(super) enum PaintKind<'a> {
    /// A routed frame; it draws images only under this pass's host permit.
    Routed(Option<&'a ImagePermit>),
    /// A hidden mirror, painted only under its queue grant; it draws no images.
    Mirror(#[expect(dead_code, reason = "held to prove the queue granted the paint")] &'a Grant),
}

pub(super) struct FramePainter {
    assets: PetAssets,
    caps: PixelRenderCaps,
    /// Per-attachment Zellij kitty graphics capability from in-band `a=q`
    /// replies. Kept separate from `caps` so pets stay cell art under Zellij
    /// and `RoomCaps::detect` never clobbers it.
    zellij_kitty: bool,
    last_caps_refresh: Instant,
    probed_aspect: Option<CellAspect>,
    last_window_size: Option<WindowSize>,
    /// Next cursor-addressed paint re-places visible placements without
    /// retransmitting PNG data (winsize change, capability on, client attach).
    replace_pending: bool,
    /// Cursor-addressed mode sweeps the 512-id slot once per attachment to
    /// clear any transmitted-only images left by a SIGKILL'd host; subsequent
    /// slot takes on the same attachment skip the sweep because every
    /// pixel-to-cell exit deletes its own pane-local ids.
    cursor_swept: bool,
    /// The runtime whose shared root holds the user-wide slot locks.
    slot_pool: RuntimePaths,
    slot: SlotState,
    placement_mode: PlacementMode,
    client_attaches: u64,
    #[cfg(test)]
    _slot_pool_dir: Option<tempfile::TempDir>,
}

impl FramePainter {
    #[cfg(feature = "testkit")]
    pub(super) fn prepare_play_pet(
        &mut self,
        view: &ViewState,
        ui: &mut UiState,
        snapshot: &SidebarSnapshot,
        now: Instant,
    ) -> bool {
        let permit = ImagePermit::for_test();
        let kind = PaintKind::Routed(Some(&permit));
        self.refresh_view(ui, view, snapshot, false, kind, now);
        let ready = self.assets.settle_load(std::time::Duration::from_secs(5));
        self.refresh_view(ui, view, snapshot, false, kind, now);
        ready
    }

    /// A painter already holding `slot` without its lock, over a private pool.
    #[cfg(test)]
    pub(super) fn with_slot(slot: Option<PixelSlot>, caps: PixelRenderCaps) -> Self {
        Self::test_held(PetAssets::default(), caps, false, slot)
    }

    #[cfg(test)]
    pub(super) fn with_assets(assets: PetAssets, caps: PixelRenderCaps, pixel_wrap: bool) -> Self {
        Self::test_held(assets, caps, pixel_wrap, Some(PixelSlot::new(0)))
    }

    #[cfg(test)]
    pub(super) fn test_held(
        assets: PetAssets,
        caps: PixelRenderCaps,
        pixel_wrap: bool,
        slot: Option<PixelSlot>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("slot pool dir");
        let pool = RuntimePaths::under(crate::sidebar_pane::app::fixtures::workspace(), dir.path())
            .expect("slot pool");
        let mut painter = Self::new(caps, pixel_wrap, pool);
        painter.assets = assets;
        if let Some(slot) = slot {
            painter.slot = SlotState::Held(Box::new(HeldSlot::new(
                slot,
                None,
                painter.placement_mode,
                0,
            )));
        }
        painter._slot_pool_dir = Some(dir);
        painter
    }

    #[cfg(test)]
    pub(super) fn set_assets(&mut self, assets: PetAssets) {
        self.assets = assets;
    }

    pub(super) fn with_mode(
        caps: PixelRenderCaps,
        placement_mode: PlacementMode,
        slot_pool: RuntimePaths,
    ) -> Self {
        Self {
            assets: PetAssets::default(),
            caps,
            zellij_kitty: false,
            last_caps_refresh: Instant::now(),
            probed_aspect: None,
            last_window_size: None,
            replace_pending: false,
            cursor_swept: false,
            slot_pool,
            slot: SlotState::Free {
                retry_at: None,
                warned: false,
            },
            placement_mode,
            client_attaches: 0,
            #[cfg(test)]
            _slot_pool_dir: None,
        }
    }

    #[cfg(feature = "testkit")]
    pub(super) fn set_placement_mode(&mut self, mode: PlacementMode) {
        self.placement_mode = mode;
    }

    /// Record a Zellij `a=q` capability reply. Returns `true` only when the
    /// capability changed.
    pub(super) fn set_zellij_kitty(&mut self, supported: bool) -> bool {
        if self.zellij_kitty == supported {
            return false;
        }
        self.zellij_kitty = supported;
        if supported {
            self.replace_pending = true;
        }
        true
    }

    #[cfg(test)]
    pub(super) fn zellij_kitty(&self) -> bool {
        self.zellij_kitty
    }

    pub(super) fn mark_caps_refreshed(&mut self, now: Instant) {
        self.last_caps_refresh = self.last_caps_refresh.max(now);
    }

    /// Whether Zellij's 10s capability backstop re-query is due.
    pub(super) fn take_zellij_query_due(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.last_caps_refresh) < CAPS_REFRESH_INTERVAL {
            return false;
        }
        self.last_caps_refresh = now;
        true
    }

    /// Track terminal cell and pixel geometry; any change (including pixel-only)
    /// schedules a cursor-addressed re-place without clearing or retransmitting.
    fn note_window_size(&mut self, window: WindowSize) {
        if self.last_window_size.is_some_and(|prev| prev != window) {
            self.replace_pending = true;
        }
        self.last_window_size = Some(window);
    }

    /// Seed the host's client attach count on attachment startup without
    /// treating pre-existing attaches as a new arrival.
    pub(super) fn seed_client_attaches(&mut self, attaches: u64) {
        self.client_attaches = attaches;
        if let SlotState::Held(held) = &mut self.slot {
            held.client_attaches = attaches;
        }
    }

    /// Record the host's client attach count. Returns `(grew, needs_repaint)`:
    /// `grew` is true whenever the count increased; `needs_repaint` is true
    /// when a held slot's images predate the new count.
    pub(super) fn observe_client_attaches(&mut self, attaches: u64) -> (bool, bool) {
        let previous = std::mem::replace(&mut self.client_attaches, attaches);
        let grew = attaches > previous;
        let needs_repaint = previous != attaches
            && matches!(&self.slot, SlotState::Held(held) if held.client_attaches != attaches);
        (grew, needs_repaint)
    }

    /// Release the held slot, deleting any pane-local cursor-addressed
    /// placements first because no other pane's sweep can reach a Zellij pane.
    pub(super) fn release_slot_clearing_pane_local<W: Write>(
        &mut self,
        backend: &mut W,
        ui: &mut UiState,
    ) -> io::Result<()> {
        if !self.holds_slot() {
            return Ok(());
        }
        let mut graphics = Vec::new();
        if self.placement_mode.is_cursor_addressed()
            && let SlotState::Held(held) = &mut self.slot
        {
            held.meter.clear_pane_local(&mut graphics)?;
            held.logo.clear_pane_local(&mut graphics)?;
        }
        self.release_slot(ui);
        if graphics.is_empty() {
            return Ok(());
        }
        backend.write_all(BEGIN_SYNC)?;
        let body_result = backend.write_all(&graphics);
        let end_result = backend.write_all(END_SYNC);
        let flush_result = backend.flush();
        body_result.and(end_result).and(flush_result)
    }

    #[cfg(test)]
    pub(super) fn new(caps: PixelRenderCaps, pixel_wrap: bool, slot_pool: RuntimePaths) -> Self {
        Self::with_mode(
            caps,
            PlacementMode::Placeholders { wrap: pixel_wrap },
            slot_pool,
        )
    }

    /// Record the host's client attach count. A client new to the session has
    /// received no image, so a held slot whose images went out under an older
    /// count is due one resend of each visible image in place. Returns true only
    /// on the call that first sees a new count, so a held-back paint asks once.
    #[cfg(test)]
    pub(super) fn note_client_attaches(&mut self, attaches: u64) -> bool {
        self.observe_client_attaches(attaches).1
    }

    /// Forget what the held slot sent before a client attached, so this frame
    /// sends each visible image again under its id, without a delete. Under
    /// Zellij cursor-addressed placement, re-places visible placements without
    /// retransmitting PNG data.
    fn resend_after_client_attach(&mut self) {
        let SlotState::Held(held) = &mut self.slot else {
            return;
        };
        if held.client_attaches == self.client_attaches {
            return;
        }
        held.client_attaches = self.client_attaches;
        if self.placement_mode.is_cursor_addressed() {
            self.replace_pending = true;
            return;
        }
        held.pet.resend_in_place();
        held.meter.resend_in_place();
        held.logo.resend_in_place();
    }

    pub(super) fn holds_slot(&self) -> bool {
        matches!(self.slot, SlotState::Held(_))
    }

    /// Return the slot without writing: the pane's frame already carries no ids,
    /// and the next holder's sweep retires the images left behind. A free
    /// painter keeps its denial episode.
    pub(super) fn release_slot(&mut self, ui: &mut UiState) {
        if !self.holds_slot() {
            return;
        }
        self.slot = SlotState::Free {
            retry_at: None,
            warned: false,
        };
        ui.meter_pixels = None;
    }

    /// A routed frame was written: deletes it carried now let the slot retire,
    /// and a frame drawn without a permit returns the slot its ids left.
    pub(super) fn routed_frame_written(&mut self, ui: &mut UiState) {
        let SlotState::Held(held) = &mut self.slot else {
            return;
        };
        match held.retire {
            Retire::Surfaceless => held.retire = Retire::DeletesWritten,
            Retire::Unpermitted => self.release_slot(ui),
            Retire::Kept | Retire::DeletesWritten => {}
        }
    }

    /// A hidden pass ends any on-screen retry spacing, so the next arrival
    /// tries for a slot at once.
    pub(super) fn clear_slot_retry(&mut self) {
        if let SlotState::Free { retry_at, .. } = &mut self.slot {
            *retry_at = None;
        }
    }

    fn take_slot_if_due(&mut self, ui: &mut UiState, now: Instant, permit: &ImagePermit) {
        let SlotState::Free { retry_at, warned } = &mut self.slot else {
            return;
        };
        if retry_at.is_some_and(|at| now < at) {
            return;
        }
        let denial = match PixelLease::acquire(&self.slot_pool, permit) {
            Ok(Some(lease)) => {
                self.slot = SlotState::Held(Box::new(HeldSlot::new(
                    lease.slot,
                    Some(lease),
                    self.placement_mode,
                    self.client_attaches,
                )));
                ui.meter_pixels = None;
                return;
            }
            Ok(None) => None,
            Err(err) => Some(err),
        };
        *retry_at = Some(now + SLOT_RETRY);
        if std::mem::replace(warned, true) {
            return;
        }
        match denial {
            None => warn!(
                "sidebar pixel slots are all held; this pane shows an empty pet box and cell \
                 meters, and retries"
            ),
            Some(err) => warn!(
                error = %err,
                "sidebar pixel slot lock failed; this pane shows an empty pet box and cell \
                 meters, and retries"
            ),
        }
    }

    /// The painted pane's cell aspect; `None` keeps the configured one.
    pub(super) fn set_probed_aspect(&mut self, aspect: Option<CellAspect>) {
        self.probed_aspect = aspect;
    }

    #[cfg(test)]
    pub(super) fn caps(&self) -> PixelRenderCaps {
        self.caps
    }

    #[cfg(test)]
    pub(super) fn set_caps(&mut self, caps: PixelRenderCaps) {
        self.caps = caps;
    }

    pub(super) fn refresh_caps_with(
        &mut self,
        mux: MuxName,
        session_name: &str,
        cell_aspect: Option<CellAspect>,
        detect: impl FnOnce(MuxName, &str, PixelRenderCaps) -> PixelRenderCaps,
    ) -> bool {
        let previous = (self.caps, self.probed_aspect);
        self.caps = detect(mux, session_name, self.caps);
        self.last_caps_refresh = Instant::now();
        self.probed_aspect = cell_aspect;
        (self.caps, self.probed_aspect) != previous
    }

    pub(super) fn refresh_caps_if_stale_with(
        &mut self,
        mux: MuxName,
        session_name: &str,
        now: Instant,
        detect: impl FnOnce(MuxName, &str, PixelRenderCaps) -> PixelRenderCaps,
    ) -> bool {
        if mux != MuxName::Tmux
            || now.saturating_duration_since(self.last_caps_refresh) < CAPS_REFRESH_INTERVAL
        {
            return false;
        }
        let previous = self.caps;
        self.caps = detect(mux, session_name, previous);
        self.last_caps_refresh = now;
        self.caps != previous
    }

    /// A permitted routed frame takes a slot when a pixel surface resolves. A
    /// routed frame without a permit and a mirror draw no image ids; the slot
    /// returns once that frame is written.
    pub(super) fn refresh_view(
        &mut self,
        ui: &mut UiState,
        view: &ViewState,
        snapshot: &SidebarSnapshot,
        alert_active: bool,
        kind: PaintKind<'_>,
        now: Instant,
    ) {
        let action = render::selected_pet_action(snapshot, view);
        let theme = ui.theme(&snapshot.theme);
        let pet_body_enabled = theme.pet_body_enabled();
        let tier = effective_render_tier(
            snapshot.theme.pets.glyphs,
            snapshot.theme.display.pixel,
            self.caps,
            !snapshot.providers.is_empty() && pet_body_enabled,
        );
        let meter_surface = snapshot.theme.display.pixel == PixelMode::Auto
            && match self.placement_mode {
                PlacementMode::Placeholders { .. } => {
                    self.caps.pixel_transport && self.caps.kitty_clients
                }
                PlacementMode::CursorAddressed => self.zellij_kitty,
            };
        let pixel_surface =
            meter_surface || (snapshot.theme.pets.enabled && tier == PetRenderTier::Pixel);
        let permit = match kind {
            PaintKind::Routed(permit) => permit,
            PaintKind::Mirror(_) => None,
        };
        match kind {
            PaintKind::Mirror(_) => {}
            PaintKind::Routed(None) => {
                if let SlotState::Held(held) = &mut self.slot {
                    held.retire = Retire::Unpermitted;
                }
            }
            PaintKind::Routed(Some(permit)) if pixel_surface => {
                self.take_slot_if_due(ui, now, permit);
                if let SlotState::Held(held) = &mut self.slot {
                    held.retire = Retire::Kept;
                }
            }
            PaintKind::Routed(Some(_)) => {
                if let SlotState::Held(held) = &mut self.slot {
                    if held.retire == Retire::DeletesWritten {
                        self.release_slot(ui);
                    } else {
                        held.retire = Retire::Surfaceless;
                    }
                }
            }
        }
        let id_base = match (&self.slot, permit) {
            (SlotState::Held(held), Some(_)) => Some(held.slot.base()),
            _ => None,
        };
        let body =
            (render::pets_on_dashboard(snapshot, alert_active) && pet_body_enabled).then_some(tier);
        let unread_triggered = if snapshot.theme.pets.enabled {
            self.assets
                .observe_unread_rows(render::unread_pet_row_ids(snapshot))
        } else {
            false
        };
        let cell_aspect = snapshot
            .theme
            .pets
            .cell_aspect
            .or(self.probed_aspect)
            .unwrap_or(CellAspect::NEUTRAL);
        ui.pet = self.assets.view(
            &snapshot.theme.pets,
            PetViewFrame {
                action,
                phase: view.cosmetic_phase.unwrap_or(view.animation_phase),
                frame_ms: if view.cosmetic_phase.is_some() {
                    Default::default()
                } else {
                    view.frame_ms
                },
                refresh_ms: snapshot.theme.display.resolved_refresh_ms(),
                body,
                pixel_id_base: id_base,
                cell_aspect,
                motion_enabled: render::pet_motion_enabled(&theme.animations, action),
                unread_triggered,
            },
        );
        if let SlotState::Held(held) = &mut self.slot
            && (!snapshot.theme.pets.enabled || tier != PetRenderTier::Pixel)
        {
            held.pet.release_process_payload();
        }
        match id_base.filter(|_| meter_surface) {
            Some(base) => {
                let mode = self.placement_mode;
                let pixels = ui
                    .meter_pixels
                    .get_or_insert_with(|| MeterPixels::with_mode(base, mode));
                pixels.begin_frame();
                pixels.logos.prepare(&snapshot.theme, cell_aspect.ratio());
            }
            None => ui.meter_pixels = None,
        }
        ui.logo_reserve =
            (meter_surface && permit.is_none()).then(|| LogoReserve::new(cell_aspect.ratio()));
    }

    #[cfg(test)]
    pub(super) fn draw_and_paint(
        &mut self,
        terminal: &mut Terminal<PaneBackend>,
        snapshot: &SidebarSnapshot,
        alert: Option<&render::Alert>,
        view: &mut ViewState,
        ui: &mut UiState,
    ) -> io::Result<()> {
        let permit = ImagePermit::for_test();
        let kind = PaintKind::Routed(Some(&permit));
        let (body_result, frame) = self.compose_frame(terminal, snapshot, alert, view, ui, kind);
        body_result.and(frame.write(terminal.backend_mut()))?;
        self.routed_frame_written(ui);
        Ok(())
    }

    pub(super) fn compose_frame(
        &mut self,
        terminal: &mut Terminal<PaneBackend>,
        snapshot: &SidebarSnapshot,
        alert: Option<&render::Alert>,
        view: &mut ViewState,
        ui: &mut UiState,
        kind: PaintKind<'_>,
    ) -> (io::Result<()>, BufferedFrame) {
        if self.placement_mode.is_cursor_addressed()
            && let Some(window) = terminal.backend().window_size_snapshot()
        {
            self.note_window_size(window);
        }
        terminal.backend_mut().begin_frame();
        let mut graphics = Vec::new();
        let mut bracket = false;
        let body_result = (|| {
            if std::mem::take(&mut ui.clear_pending) {
                terminal.clear()?;
            }
            let permit = match kind {
                PaintKind::Routed(permit) => permit,
                PaintKind::Mirror(_) => None,
            };
            if let Some(permit) = permit {
                self.resend_after_client_attach();
                self.ensure_pixel_transmitted(&mut graphics, ui, permit)?;
                bracket = !graphics.is_empty();
                terminal.backend_mut().write_all(&graphics)?;
                graphics.clear();
            }
            render::draw_to_terminal(terminal, snapshot, alert, view, ui)?;
            let screen_cleared = terminal.backend().frame_cleared();
            if let Some(permit) = permit {
                self.ensure_meters_transmitted_with_clear(
                    &mut graphics,
                    ui,
                    permit,
                    screen_cleared,
                )?;
            } else if self.placement_mode.is_cursor_addressed() {
                self.clear_pane_local_meters(&mut graphics)?;
            }
            bracket |= !graphics.is_empty();
            terminal.backend_mut().write_all(&graphics)
        })();
        let width = terminal.get_frame().area().width;
        (
            body_result,
            terminal
                .backend_mut()
                .take_frame(bracket, width, matches!(kind, PaintKind::Mirror(_))),
        )
    }

    #[cfg(feature = "testkit")]
    pub(super) fn visible_pet_image(&self, ui: &UiState) -> Option<CapturedPetImage> {
        let PetBody::Pixel(pixel) = ui.pet.as_ref().and_then(|view| view.body.as_ref())? else {
            return None;
        };
        let png = self.assets.pixel_frame(&pixel.pet_id, pixel.sprite_index)?;
        Some(CapturedPetImage {
            image_id: pixel.image_id,
            cols: pixel.size.cols,
            rows: pixel.size.rows,
            png,
        })
    }

    pub(super) fn ensure_pixel_transmitted<W: Write>(
        &mut self,
        writer: &mut W,
        ui: &UiState,
        permit: &ImagePermit,
    ) -> io::Result<()> {
        let SlotState::Held(held) = &mut self.slot else {
            return Ok(());
        };
        if held.pet.pet_id.is_none() {
            held.pet.clear(writer, permit)?;
        }
        let Some(PetBody::Pixel(pixel)) = ui.pet.as_ref().and_then(|view| view.body.as_ref())
        else {
            return Ok(());
        };
        held.sweep_once(writer, self.placement_mode.wrap(), permit)?;
        if let Some(png) = self.assets.pixel_frame(&pixel.pet_id, pixel.sprite_index) {
            held.pet.ensure_transmitted(writer, pixel, png, permit)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn ensure_meters_transmitted<W: Write>(
        &mut self,
        writer: &mut W,
        ui: &UiState,
        permit: &ImagePermit,
    ) -> io::Result<()> {
        self.ensure_meters_transmitted_with_clear(writer, ui, permit, false)
    }

    fn ensure_meters_transmitted_with_clear<W: Write>(
        &mut self,
        writer: &mut W,
        ui: &UiState,
        permit: &ImagePermit,
        screen_cleared: bool,
    ) -> io::Result<()> {
        let SlotState::Held(held) = &mut self.slot else {
            return Ok(());
        };
        let Some(pixels) = &ui.meter_pixels else {
            held.logo.clear(writer, permit)?;
            return held.meter.clear(writer, permit);
        };
        if self.placement_mode.is_cursor_addressed() {
            if !self.cursor_swept {
                held.sweep_once(writer, false, permit)?;
                self.cursor_swept = true;
            }
            let force_replace = std::mem::take(&mut self.replace_pending);
            held.meter
                .sync_cursor(writer, pixels, screen_cleared, force_replace, permit)?;
            return held.logo.sync_cursor(
                writer,
                &pixels.logos,
                screen_cleared,
                force_replace,
                permit,
            );
        }
        held.sweep_once(writer, self.placement_mode.wrap(), permit)?;
        for (image_id, raster) in pixels.visible_images() {
            held.meter
                .ensure_transmitted(writer, image_id, raster, permit)?;
        }
        held.logo.ensure_transmitted(writer, &pixels.logos, permit)
    }

    fn clear_pane_local_meters<W: Write>(&mut self, writer: &mut W) -> io::Result<()> {
        let SlotState::Held(held) = &mut self.slot else {
            return Ok(());
        };
        held.logo.clear_pane_local(writer)?;
        held.meter.clear_pane_local(writer)
    }

    /// Delete every resident image under a permit, then return the slot. Without
    /// a permit, return the slot and write nothing in placeholder mode (its next
    /// holder's sweep retires the images left behind), or delete this pane's
    /// tracked cursor-addressed ids in Zellij where ids are strictly pane-local.
    pub(super) fn clear<W: Write>(
        &mut self,
        backend: &mut W,
        permit: Option<&ImagePermit>,
    ) -> io::Result<()> {
        let SlotState::Held(held) = &mut self.slot else {
            return Ok(());
        };
        let mut graphics = Vec::new();
        if let Some(permit) = permit {
            held.pet.clear(&mut graphics, permit)?;
            held.meter.clear(&mut graphics, permit)?;
            held.logo.clear(&mut graphics, permit)?;
        } else if self.placement_mode.is_cursor_addressed() {
            held.meter.clear_pane_local(&mut graphics)?;
            held.logo.clear_pane_local(&mut graphics)?;
        }
        self.slot = SlotState::Free {
            retry_at: None,
            warned: false,
        };
        if graphics.is_empty() {
            return Ok(());
        }
        backend.write_all(BEGIN_SYNC)?;
        let body_result = backend.write_all(&graphics);
        let end_result = backend.write_all(END_SYNC);
        let flush_result = backend.flush();
        body_result.and(end_result).and(flush_result)
    }
}
