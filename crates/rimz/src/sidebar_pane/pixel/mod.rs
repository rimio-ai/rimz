//! Shared kitty graphics transport for pane-resident pixel surfaces.

#[cfg(feature = "testkit")]
pub(in crate::sidebar_pane) mod capture;
pub(super) mod logo;
pub(super) mod meter;
mod pacing;
mod permit;
pub(super) mod probe;
mod tty;

pub use pacing::LiveGraphicsPacer;
pub(super) use permit::ImagePermit;
pub use probe::{PixelRenderCaps, detect_env as detect_pixel_render_env};

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::sync::Arc;

use ratatui::style::Color;

use crate::MuxName;
use crate::pixel_wire::{PLACEHOLDER, ROW_COLUMN_DIACRITICS};

/// How pane-local meters and logos are placed in the terminal.
///
/// Tmux and standalone kitty/Ghostty use kitty unicode placeholders (`U=1` +
/// U+10EEEE cells); Zellij does not support `U=1`, so it places images at cell
/// coordinates with `C=1` and renders the underlying cells blank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) enum PlacementMode {
    Placeholders { wrap: bool },
    CursorAddressed,
}

impl PlacementMode {
    pub(in crate::sidebar_pane) fn for_mux(mux: MuxName) -> Self {
        match mux {
            MuxName::Tmux => Self::Placeholders { wrap: true },
            MuxName::Zellij => Self::CursorAddressed,
        }
    }

    pub(in crate::sidebar_pane) fn wrap(self) -> bool {
        matches!(self, Self::Placeholders { wrap: true })
    }

    pub(in crate::sidebar_pane) fn is_cursor_addressed(self) -> bool {
        matches!(self, Self::CursorAddressed)
    }
}

/// Source-pixel sub-rectangle passed as kitty `x`/`y`/`w`/`h` keys when a
/// cursor-addressed placement is clipped at a viewport or overlay edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SourceCrop {
    pub(super) x: u32,
    pub(super) y: u32,
    pub(super) w: u32,
    pub(super) h: u32,
}

/// One cursor-addressed placement rectangle on screen (0-based cell origin).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PlacementTarget {
    pub(super) col: u16,
    pub(super) row: u16,
    pub(super) cols: u16,
    pub(super) rows: u16,
    pub(super) crop: Option<SourceCrop>,
}

/// One contiguous horizontal run of placeholder cells on a screen row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RowSlice {
    pub(super) image_id: u32,
    pub(super) row: u16,
    pub(super) col: u16,
    pub(super) cols: u16,
    pub(super) first_img_col: u16,
    pub(super) img_row: u16,
}

/// Scan composed lines for placeholder cells whose image id `owns` accepts.
/// Returns the visible image ids and, when `blank_cells` is set, blanks every
/// owned placeholder span and merges contiguous horizontal runs per row.
pub(super) fn observe_placeholder_spans(
    lines: &mut [ratatui::text::Line<'static>],
    width: u16,
    height: u16,
    blank_cells: bool,
    owns: impl Fn(u32) -> bool,
) -> (BTreeSet<u32>, Vec<RowSlice>) {
    let mut visible = BTreeSet::new();
    let mut slices = Vec::new();
    for (row_idx, line) in lines.iter_mut().enumerate() {
        let on_screen_row = row_idx < usize::from(height);
        let row = row_idx as u16;
        let mut col = 0usize;
        let mut current: Option<RowSlice> = None;

        for span in &mut line.spans {
            let span_w = span.width();
            if let Some(image_id) = placeholder_image_id(span.style.fg).filter(|id| owns(*id))
                && let Some((img_row, img_col)) = parse_placeholder_cluster(span.content.as_ref())
            {
                if blank_cells {
                    span.content = std::borrow::Cow::Borrowed(" ");
                    span.style.fg = None;
                }
                if on_screen_row && col < usize::from(width) {
                    visible.insert(image_id);
                    if blank_cells {
                        if let Some(slice) = current.as_mut().filter(|slice| {
                            slice.image_id == image_id
                                && slice.img_row == img_row
                                && usize::from(slice.col) + usize::from(slice.cols) == col
                                && slice.first_img_col + slice.cols == img_col
                        }) {
                            slice.cols += 1;
                        } else {
                            slices.extend(current.replace(RowSlice {
                                image_id,
                                row,
                                col: col as u16,
                                cols: 1,
                                first_img_col: img_col,
                                img_row,
                            }));
                        }
                    }
                } else {
                    slices.extend(current.take());
                }
            } else {
                slices.extend(current.take());
            }
            col += span_w;
        }
        slices.extend(current);
    }
    (visible, slices)
}

/// Trim or drop every placement rectangle overlapping `occluder`.
pub(super) fn occlude_placements(
    placements: &mut BTreeMap<u32, Vec<PlacementTarget>>,
    occluder: ratatui::layout::Rect,
    cell_size: impl Fn(u32) -> Option<(u32, u32)>,
) {
    let previous = std::mem::take(placements);
    for (image_id, targets) in previous {
        let Some((cell_w, cell_h)) = cell_size(image_id) else {
            continue;
        };
        let trimmed: Vec<PlacementTarget> = targets
            .into_iter()
            .flat_map(|target| subtract_rect(target, occluder, cell_w, cell_h))
            .collect();
        if !trimmed.is_empty() {
            placements.insert(image_id, trimmed);
        }
    }
}

/// Trim or split `target` so no placed cell overlaps `occluder`.
fn subtract_rect(
    target: PlacementTarget,
    occluder: ratatui::layout::Rect,
    cell_w: u32,
    cell_h: u32,
) -> Vec<PlacementTarget> {
    let t_left = target.col;
    let t_right = target.col.saturating_add(target.cols);
    let t_top = target.row;
    let t_bottom = target.row.saturating_add(target.rows);
    let o_left = occluder.x;
    let o_right = occluder.right();
    let o_top = occluder.y;
    let o_bottom = occluder.bottom();
    if occluder.width == 0
        || occluder.height == 0
        || t_right <= o_left
        || o_right <= t_left
        || t_bottom <= o_top
        || o_bottom <= t_top
    {
        return vec![target];
    }

    let base_x = target.crop.map_or(0, |crop| crop.x);
    let base_y = target.crop.map_or(0, |crop| crop.y);
    let slice = |col: u16, row: u16, cols: u16, rows: u16| PlacementTarget {
        col,
        row,
        cols,
        rows,
        crop: Some(SourceCrop {
            x: base_x + u32::from(col - target.col) * cell_w,
            y: base_y + u32::from(row - target.row) * cell_h,
            w: u32::from(cols) * cell_w,
            h: u32::from(rows) * cell_h,
        }),
    };

    let mut out = Vec::new();
    if t_top < o_top {
        out.push(slice(t_left, t_top, target.cols, o_top - t_top));
    }
    let mid_top = t_top.max(o_top);
    let mid_bottom = t_bottom.min(o_bottom);
    let mid_rows = mid_bottom.saturating_sub(mid_top);
    if mid_rows > 0 {
        if t_left < o_left {
            out.push(slice(t_left, mid_top, o_left - t_left, mid_rows));
        }
        if t_right > o_right {
            out.push(slice(o_right, mid_top, t_right - o_right, mid_rows));
        }
    }
    if t_bottom > o_bottom {
        out.push(slice(t_left, o_bottom, target.cols, t_bottom - o_bottom));
    }
    out
}

/// Pane-local cursor-addressed image residency for Zellij.
///
/// Tracks transmitted image content separately from active on-screen
/// placements so unchanged placements emit zero bytes, moved placements are
/// deleted before re-placing, retransmitting an image id re-places every
/// visible instance, absent images are freed with `d=I` so Zellij's
/// session-wide store cannot silently evict a refcount-0 image out from under
/// `resident`, and every pixel-to-cell transition deletes this pane's ids.
#[derive(Debug)]
pub(super) struct CursorResidency<C> {
    resident: BTreeMap<u32, C>,
    active: BTreeMap<u32, Vec<(u32, PlacementTarget)>>,
}

impl<C: Clone + Eq> CursorResidency<C> {
    pub(super) fn new() -> Self {
        Self {
            resident: BTreeMap::new(),
            active: BTreeMap::new(),
        }
    }

    pub(super) fn sync<W: Write>(
        &mut self,
        writer: &mut W,
        desired: &BTreeMap<u32, (&C, &[PlacementTarget])>,
        mut png_for: impl FnMut(u32, &C) -> Arc<[u8]>,
        screen_cleared: bool,
        force_replace: bool,
        _permit: &ImagePermit,
    ) -> io::Result<()> {
        if screen_cleared {
            // Zellij's `CSI 2 J` / `CSI 3 J` frees image data when a clear
            // removes an image's last placement, so forget both residency and
            // active placements and retransmit every visible image.
            self.resident.clear();
            self.active.clear();
        }
        let wanted: BTreeSet<u32> = desired
            .iter()
            .filter(|(_, (_, targets))| !targets.is_empty())
            .map(|(&image_id, _)| image_id)
            .collect();

        let absent: Vec<u32> = self
            .resident
            .keys()
            .chain(self.active.keys())
            .copied()
            .filter(|id| !wanted.contains(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        for image_id in absent {
            self.resident.remove(&image_id);
            self.active.remove(&image_id);
            write_graphics(writer, &delete(image_id))?;
        }

        for (&image_id, &(content, targets)) in desired {
            if targets.is_empty() {
                continue;
            }
            if self.resident.get(&image_id) != Some(content) {
                let png = png_for(image_id, content);
                write_graphics(writer, &transmit_png(image_id, &png))?;
                self.resident.insert(image_id, content.clone());
                // Zellij drops all prior placements of an id when that id is retransmitted.
                self.active.remove(&image_id);
            }

            let mut current = self.active.remove(&image_id).unwrap_or_default();
            if force_replace {
                for (old_p, _) in current.drain(..) {
                    write_graphics(writer, &delete_placement(image_id, old_p))?;
                }
            }

            let mut kept = Vec::new();
            let mut to_place = Vec::new();
            for &target in targets {
                if let Some(pos) = current.iter().position(|(_, existing)| *existing == target) {
                    kept.push(current.remove(pos));
                } else {
                    to_place.push(target);
                }
            }
            // Delete vanished or moved placements before placing replacements.
            for (old_p, _) in current {
                write_graphics(writer, &delete_placement(image_id, old_p))?;
            }
            let mut used: BTreeSet<u32> = kept.iter().map(|(p, _)| *p).collect();
            let mut next_p = 1u32;
            for target in to_place {
                while used.contains(&next_p) {
                    next_p += 1;
                }
                let placement_id = next_p;
                next_p += 1;
                used.insert(placement_id);
                write_graphics(writer, &cursor_place(image_id, placement_id, target))?;
                kept.push((placement_id, target));
            }
            self.active.insert(image_id, kept);
        }
        Ok(())
    }

    /// Delete every image and placement tracked for this pane without requiring
    /// a fresh host permit. Zellij image ids are strictly pane-local, so no
    /// other pane's sweep can clean up placements left by a lost permit, mirror
    /// frame, slot release, or unpermitted teardown.
    pub(super) fn clear_pane_local<W: Write>(&mut self, writer: &mut W) -> io::Result<()> {
        let mut ids: BTreeSet<u32> = std::mem::take(&mut self.resident).into_keys().collect();
        ids.extend(std::mem::take(&mut self.active).into_keys());
        for image_id in ids {
            write_graphics(writer, &delete(image_id))?;
        }
        Ok(())
    }

    pub(super) fn clear<W: Write>(
        &mut self,
        writer: &mut W,
        _permit: &ImagePermit,
    ) -> io::Result<()> {
        self.clear_pane_local(writer)
    }
}

const ESC: u8 = 0x1b;
pub(super) const BEGIN_SYNC: &[u8] = b"\x1b[?2026h";
pub(super) const END_SYNC: &[u8] = b"\x1b[?2026l";
const CHUNK_SIZE: usize = 4096;
const MAX_PIXEL_SLOTS: usize = 256;
const SLOT_ORIGIN: u32 = 0x520000;
const SLOT_STRIDE: u32 = 0x200;
pub(super) const LOGO_ID_OFFSET: u32 = 0x80;
pub(super) const LOGO_ID_CAPACITY: u32 = 64;
pub(super) const METER_ID_OFFSET: u32 = 0x100;
pub(super) const METER_ID_CAPACITY: u32 = 256;
pub(super) const IMAGE_ID_COLOR_MASK: u32 = 0x00ff_ffff;

/// Cross-version image-id layout. Moving it orphans images from older renderers.
/// A pane holds one only while it holds an [`ImagePermit`]: a permitted routed frame
/// takes it, and the first frame written without a permit returns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelSlot(u8);

impl PixelSlot {
    pub(super) fn new(index: u8) -> Self {
        Self(index)
    }

    pub(super) fn base(self) -> u32 {
        SLOT_ORIGIN + u32::from(self.0) * SLOT_STRIDE
    }

    /// Unbracketed: the caller's frame carries the synchronized-output bracket.
    pub(super) fn sweep<W: Write>(
        self,
        writer: &mut W,
        wrap: bool,
        _permit: &ImagePermit,
    ) -> io::Result<()> {
        for image_id in self.base()..self.base() + SLOT_STRIDE {
            write_graphics(writer, &wrap_pixel_payload(&delete(image_id), wrap))?;
        }
        Ok(())
    }
}

pub(super) struct PixelLease {
    pub(super) slot: PixelSlot,
    _guard: crate::disk::lock::WorkspaceLock,
}

impl PixelLease {
    pub(super) fn acquire(
        runtime: &crate::disk::paths::RuntimePaths,
        _permit: &ImagePermit,
    ) -> crate::disk::lock::Result<Option<Self>> {
        for index in 0..MAX_PIXEL_SLOTS {
            let slot = PixelSlot::new(index as u8);
            if let Some(guard) = crate::disk::lock::WorkspaceLock::try_acquire(
                &runtime.shared_pixel_slot_lock(slot.0),
            )? {
                #[cfg(any(test, feature = "testkit"))]
                crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::PixelSlotTake);
                return Ok(Some(Self {
                    slot,
                    _guard: guard,
                }));
            }
        }
        Ok(None)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RgbaImage {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) data: Vec<u8>,
}

impl RgbaImage {
    pub(super) fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * self.width + x) * 4) as usize;
        self.data[offset..offset + 4].try_into().unwrap_or_default()
    }
}

pub fn encode_png(width: u32, height: u32, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fastest);
        let mut writer = encoder
            .write_header()
            .expect("encoding in-memory PNG header cannot fail");
        writer
            .write_image_data(data)
            .expect("encoding valid RGBA frame data cannot fail");
    }
    bytes
}

#[derive(Debug)]
struct Resident<C> {
    image_id: u32,
    content: C,
}

/// Generic terminal image residency. Content bytes stay caller-owned and are
/// produced only when a key is first shown or its image id or content changes:
/// an unchanged image on screen is never sent again.
#[derive(Debug)]
pub(super) struct ImageResidency<K, C> {
    wrap: bool,
    images: BTreeMap<K, Resident<C>>,
    resident_ids: BTreeSet<u32>,
}

impl<K: Ord, C: Eq> ImageResidency<K, C> {
    pub(super) fn new(wrap: bool) -> Self {
        Self {
            wrap,
            images: BTreeMap::new(),
            resident_ids: BTreeSet::new(),
        }
    }

    pub(super) fn ensure<W: Write>(
        &mut self,
        writer: &mut W,
        request: ImageRequest<K, C>,
        png: impl FnOnce() -> Arc<[u8]>,
        _permit: &ImagePermit,
    ) -> io::Result<bool> {
        let ImageRequest {
            key,
            image_id,
            content,
            cols,
            rows,
        } = request;
        let changed = self
            .images
            .get(&key)
            .is_none_or(|resident| resident.image_id != image_id || resident.content != content);
        if !changed {
            return Ok(false);
        }

        let png = png();
        let payload = placeholder_image_block(image_id, cols, rows, &png);
        write_graphics(writer, &wrap_pixel_payload(&payload, self.wrap))?;
        self.images.insert(key, Resident { image_id, content });
        self.resident_ids.insert(image_id);
        Ok(true)
    }

    /// Delete every resident image whose key `keep` refuses.
    pub(super) fn delete_absent<W: Write>(
        &mut self,
        writer: &mut W,
        keep: impl Fn(&K) -> bool,
        _permit: &ImagePermit,
    ) -> io::Result<()> {
        let mut gone = Vec::new();
        self.images.retain(|key, resident| {
            let kept = keep(key);
            if !kept {
                gone.push(resident.image_id);
            }
            kept
        });
        for image_id in gone {
            self.resident_ids.remove(&image_id);
            write_graphics(writer, &wrap_pixel_payload(&delete(image_id), self.wrap))?;
        }
        Ok(())
    }

    /// Forget content without deleting terminal IDs, allowing in-place image
    /// replacement for a new pet and payload release while disabled.
    pub(super) fn invalidate(&mut self) {
        self.images.clear();
    }

    /// Unbracketed: the caller's frame or teardown carries the
    /// synchronized-output bracket, since mode 2026 does not nest.
    pub(super) fn clear<W: Write>(
        &mut self,
        writer: &mut W,
        _permit: &ImagePermit,
    ) -> io::Result<()> {
        for image_id in std::mem::take(&mut self.resident_ids) {
            write_graphics(writer, &wrap_pixel_payload(&delete(image_id), self.wrap))?;
        }
        self.invalidate();
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.images.contains_key(key)
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    #[cfg(test)]
    pub(super) fn mark_resident(&mut self, key: K, image_id: u32, content: C) {
        self.images.insert(key, Resident { image_id, content });
        self.resident_ids.insert(image_id);
    }

    #[cfg(test)]
    pub(super) fn resident_contains(&self, image_id: u32) -> bool {
        self.resident_ids.contains(&image_id)
    }

    #[cfg(test)]
    pub(super) fn resident_is_empty(&self) -> bool {
        self.resident_ids.is_empty()
    }
}

pub(super) struct ImageRequest<K, C> {
    pub(super) key: K,
    pub(super) image_id: u32,
    pub(super) content: C,
    pub(super) cols: u16,
    pub(super) rows: u16,
}

/// The one write behind every permitted graphics exit.
fn write_graphics<W: Write>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
    #[cfg(any(test, feature = "testkit"))]
    crate::testkit::host_pass::add(
        crate::testkit::host_pass::Counter::GraphicsBytes,
        bytes.len() as u64,
    );
    writer.write_all(bytes)
}

pub fn write_synchronized_pixel_output<W: Write>(
    writer: &mut W,
    body: impl FnOnce(&mut W) -> io::Result<()>,
) -> io::Result<()> {
    writer.write_all(BEGIN_SYNC)?;
    let body_result = body(writer);
    let end_result = writer.write_all(END_SYNC);
    body_result.and(end_result)
}

pub(super) fn meter_image_id(id_base: u32, index: u32) -> u32 {
    id_base + METER_ID_OFFSET + index
}

pub(super) fn logo_image_id(id_base: u32, index: u32) -> u32 {
    id_base + LOGO_ID_OFFSET + index
}

pub(super) fn sprite_image_id(id_base: u32, sprite_index: usize) -> u32 {
    let id = id_base.wrapping_add(sprite_index as u32) & IMAGE_ID_COLOR_MASK;
    id.max(1)
}

pub fn transmit_png(image_id: u32, png: &[u8]) -> Vec<u8> {
    let payload = base64(png);
    if payload.len() <= CHUNK_SIZE {
        return kitty_escape(&format!("a=t,f=100,i={image_id},q=2"), payload.as_bytes());
    }

    let mut out = Vec::new();
    let chunk_count = payload.len().div_ceil(CHUNK_SIZE);
    for (index, chunk) in payload.as_bytes().chunks(CHUNK_SIZE).enumerate() {
        let more = usize::from(index + 1 < chunk_count);
        let control = if index == 0 {
            format!("a=t,f=100,i={image_id},q=2,m={more}")
        } else {
            format!("m={more}")
        };
        out.extend_from_slice(&kitty_escape(&control, chunk));
    }
    out
}

pub fn virtual_place(image_id: u32, cols: u16, rows: u16, quiet: u8) -> Vec<u8> {
    kitty_escape(
        &format!("a=p,U=1,i={image_id},c={cols},r={rows},q={quiet}"),
        &[],
    )
}

pub(super) fn placeholder_image_block(image_id: u32, cols: u16, rows: u16, png: &[u8]) -> Vec<u8> {
    let mut payload = transmit_png(image_id, png);
    payload.extend_from_slice(&resident_place(image_id, cols, rows));
    payload
}

fn resident_place(image_id: u32, cols: u16, rows: u16) -> Vec<u8> {
    kitty_escape(
        &format!("a=p,U=1,i={image_id},p=1,c={cols},r={rows},q=2"),
        &[],
    )
}

fn delete(image_id: u32) -> Vec<u8> {
    kitty_escape(&format!("a=d,d=I,i={image_id},q=2"), &[])
}

pub(super) fn delete_placement(image_id: u32, placement_id: u32) -> Vec<u8> {
    kitty_escape(&format!("a=d,d=i,i={image_id},p={placement_id},q=2"), &[])
}

pub(super) fn cursor_place(image_id: u32, placement_id: u32, target: PlacementTarget) -> Vec<u8> {
    debug_assert!(placement_id >= 1);
    let row = u32::from(target.row) + 1;
    let col = u32::from(target.col) + 1;
    let mut out = format!("\x1b[{row};{col}H").into_bytes();
    let control = match target.crop {
        Some(SourceCrop { x, y, w, h }) => format!(
            "a=p,i={image_id},p={placement_id},c={},r={},x={x},y={y},w={w},h={h},C=1,q=2",
            target.cols, target.rows
        ),
        None => format!(
            "a=p,i={image_id},p={placement_id},c={},r={},C=1,q=2",
            target.cols, target.rows
        ),
    };
    out.extend_from_slice(&kitty_escape(&control, &[]));
    out
}

fn parse_placeholder_cluster(text: &str) -> Option<(u16, u16)> {
    let mut chars = text.chars();
    if chars.next()? != PLACEHOLDER {
        return None;
    }
    let row = ROW_COLUMN_DIACRITICS.binary_search(&chars.next()?).ok()? as u16;
    let col = ROW_COLUMN_DIACRITICS.binary_search(&chars.next()?).ok()? as u16;
    chars.next().is_none().then_some((row, col))
}

fn placeholder_image_id(color: Option<Color>) -> Option<u32> {
    match color {
        Some(Color::Rgb(red, green, blue)) => {
            Some(u32::from(red) << 16 | u32::from(green) << 8 | u32::from(blue))
        }
        _ => None,
    }
}

fn kitty_escape(control: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = b"\x1b_G".to_vec();
    out.extend_from_slice(control.as_bytes());
    out.push(b';');
    out.extend_from_slice(payload);
    out.extend_from_slice(b"\x1b\\");
    out
}

fn tmux_passthrough(payload: &[u8]) -> Vec<u8> {
    let mut out = b"\x1bPtmux;".to_vec();
    for byte in payload {
        if *byte == ESC {
            out.push(ESC);
        }
        out.push(*byte);
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

pub fn wrap_pixel_payload(payload: &[u8], wrap: bool) -> Vec<u8> {
    if wrap {
        tmux_passthrough(payload)
    } else {
        payload.to_vec()
    }
}

pub fn inline_placeholder_row(image_id: u32, row: u16, cols: u16) -> Vec<u8> {
    let mut out = Vec::new();
    push_image_id_color(&mut out, image_id);
    for col in 0..cols {
        out.extend_from_slice(placeholder_cluster(row, col).as_bytes());
    }
    out.extend_from_slice(b"\x1b[0m");
    out
}

pub(super) fn placeholder_cluster(row: u16, col: u16) -> String {
    let mut out = String::with_capacity(10);
    out.push(PLACEHOLDER);
    out.push(diacritic(row));
    out.push(diacritic(col));
    out
}

fn image_id_rgb(image_id: u32) -> (u8, u8, u8) {
    (
        ((image_id >> 16) & 0xff) as u8,
        ((image_id >> 8) & 0xff) as u8,
        (image_id & 0xff) as u8,
    )
}

pub(super) fn image_id_color(image_id: u32) -> Color {
    let (red, green, blue) = image_id_rgb(image_id);
    Color::Rgb(red, green, blue)
}

fn push_image_id_color(out: &mut Vec<u8>, image_id: u32) {
    let (red, green, blue) = image_id_rgb(image_id);
    push_fmt(out, format_args!("\x1b[38;2;{red};{green};{blue}m"));
}

fn diacritic(value: u16) -> char {
    ROW_COLUMN_DIACRITICS[usize::from(value).min(ROW_COLUMN_DIACRITICS.len() - 1)]
}

pub(super) fn placeholder_columns_supported(width: usize) -> bool {
    width <= ROW_COLUMN_DIACRITICS.len() && u16::try_from(width).is_ok()
}

fn push_fmt(out: &mut Vec<u8>, args: std::fmt::Arguments<'_>) {
    out.write_fmt(args)
        .expect("writing formatted bytes to Vec cannot fail");
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0b0000_0011) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0b0000_1111) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0b0011_1111) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transmit_encodes_png_image() {
        let bytes = transmit_png(42, &encode_png(1, 1, &[0, 1, 2, 3]));
        let text = String::from_utf8(bytes).expect("ascii kitty escapes");

        assert!(text.contains("a=t,f=100,i=42,q=2;iVBORw0KGgo"));
    }

    #[test]
    fn transmit_chunks_large_payload() {
        let png = vec![1_u8; 8192];
        let text = String::from_utf8(transmit_png(7, &png)).expect("ascii kitty escapes");
        let chunks: Vec<_> = text.split_terminator("\x1b\\").collect();
        assert_eq!(chunks.len(), 3);
        let mut payload = String::new();
        for (chunk, control) in
            chunks
                .iter()
                .zip(["\x1b_Ga=t,f=100,i=7,q=2,m=1", "\x1b_Gm=1", "\x1b_Gm=0"])
        {
            let (actual_control, data) = chunk.split_once(';').expect("kitty APC");
            assert_eq!(actual_control, control);
            assert!(data.len() <= 4096);
            payload.push_str(data);
        }
        assert_eq!(payload, base64(&png));
    }

    #[test]
    fn residency_wraps_whole_image_for_tmux() {
        let png: Arc<[u8]> = vec![1_u8; 6144].into();
        let expected = format!(
            "\x1b_Ga=t,f=100,i=7,q=2,m=1;{}\x1b\\\x1b_Gm=0;{}\x1b\\\x1b_Ga=p,U=1,i=7,p=1,c=12,r=6,q=2;\x1b\\",
            "AQEB".repeat(1024),
            "AQEB".repeat(1024),
        );
        for wrap in [false, true] {
            let mut residency = ImageResidency::new(wrap);
            let mut bytes = Vec::new();
            residency
                .ensure(
                    &mut bytes,
                    ImageRequest {
                        key: 7,
                        image_id: 7,
                        content: (),
                        cols: 12,
                        rows: 6,
                    },
                    || png.clone(),
                    &ImagePermit::for_test(),
                )
                .expect("transmit");
            let text = String::from_utf8(bytes).expect("ascii kitty escapes");
            assert_eq!(text.matches("\x1bPtmux;").count(), usize::from(wrap));
            let unwrapped = if wrap {
                text.strip_prefix("\x1bPtmux;")
                    .expect("envelope")
                    .strip_suffix("\x1b\\")
                    .expect("envelope end")
                    .replace("\x1b\x1b", "\x1b")
            } else {
                text
            };
            assert_eq!(unwrapped, expected);
        }
    }

    #[test]
    fn place_delete_and_passthrough_encode_protocol_bytes() {
        assert_eq!(
            resident_place(42, 12, 6),
            b"\x1b_Ga=p,U=1,i=42,p=1,c=12,r=6,q=2;\x1b\\".to_vec()
        );
        assert_eq!(delete(42), b"\x1b_Ga=d,d=I,i=42,q=2;\x1b\\".to_vec());
        assert_eq!(
            tmux_passthrough(b"\x1b_Ga=p;\x1b\\"),
            b"\x1bPtmux;\x1b\x1b_Ga=p;\x1b\x1b\\\x1b\\".to_vec()
        );
        assert_eq!(
            wrap_pixel_payload(b"\x1b_Ga=p;\x1b\\", false),
            b"\x1b_Ga=p;\x1b\\".to_vec()
        );
    }

    #[test]
    fn placeholder_cluster_uses_row_col_diacritics() {
        assert_eq!(placeholder_cluster(0, 1), "\u{10eeee}\u{0305}\u{030d}");
        assert_eq!(placeholder_cluster(1, 0), "\u{10eeee}\u{030d}\u{0305}");
        assert!(placeholder_columns_supported(ROW_COLUMN_DIACRITICS.len()));
        assert!(!placeholder_columns_supported(
            ROW_COLUMN_DIACRITICS.len() + 1
        ));
        assert_eq!(image_id_rgb(0x123456), (18, 52, 86));
        assert_eq!(sprite_image_id(0x00ff_ffff, 1), 1);
    }

    #[test]
    fn inline_placeholder_row_uses_image_color_without_cursor_moves() {
        let bytes = inline_placeholder_row(0x123456, 1, 2);
        let text = String::from_utf8(bytes).expect("utf8 placeholders");

        assert!(text.starts_with("\x1b[38;2;18;52;86m"));
        assert!(!text.contains('H'));
        assert!(text.contains("\u{10eeee}\u{030d}\u{0305}"));
        assert!(text.contains("\u{10eeee}\u{030d}\u{030d}"));
        assert!(text.ends_with("\x1b[0m"));
    }

    #[test]
    fn cursor_place_and_delete_placement_encode_exact_zellij_bytes() {
        let target = PlacementTarget {
            col: 3,
            row: 7,
            cols: 12,
            rows: 1,
            crop: None,
        };
        assert_eq!(
            cursor_place(42, 1, target),
            b"\x1b[8;4H\x1b_Ga=p,i=42,p=1,c=12,r=1,C=1,q=2;\x1b\\".to_vec()
        );
        let cropped = PlacementTarget {
            col: 1,
            row: 0,
            cols: 9,
            rows: 2,
            crop: Some(SourceCrop {
                x: 0,
                y: 64,
                w: 288,
                h: 128,
            }),
        };
        assert_eq!(
            cursor_place(99, 2, cropped),
            b"\x1b[1;2H\x1b_Ga=p,i=99,p=2,c=9,r=2,x=0,y=64,w=288,h=128,C=1,q=2;\x1b\\".to_vec()
        );
        assert_eq!(
            delete_placement(42, 2),
            b"\x1b_Ga=d,d=i,i=42,p=2,q=2;\x1b\\".to_vec()
        );
    }

    #[test]
    fn placeholder_cluster_round_trips_row_and_col_and_rejects_garbage() {
        assert!(ROW_COLUMN_DIACRITICS.windows(2).all(|w| w[0] < w[1]));
        for (row, col) in [(0, 0), (0, 1), (1, 0), (3, 8), (296, 296)] {
            assert_eq!(
                parse_placeholder_cluster(&placeholder_cluster(row, col)),
                Some((row, col))
            );
        }
        assert_eq!(parse_placeholder_cluster(" "), None);
        assert_eq!(parse_placeholder_cluster("\u{10eeee}"), None);
        assert_eq!(parse_placeholder_cluster("\u{10eeee}\u{0305}"), None);
        assert_eq!(
            parse_placeholder_cluster("\u{10eeee}\u{0305}\u{0305}x"),
            None
        );
        assert_eq!(
            placeholder_image_id(Some(image_id_color(0x52_0100))),
            Some(0x52_0100)
        );
        assert_eq!(placeholder_image_id(None), None);
        assert_eq!(placeholder_image_id(Some(Color::Red)), None);
    }

    #[test]
    fn cursor_residency_handles_steady_move_duplicate_retransmit_clear_and_resize() {
        let permit = ImagePermit::for_test();
        let png: Arc<[u8]> = Arc::from(encode_png(1, 1, &[1, 2, 3, 255]));
        let mut residency = CursorResidency::<u8>::new();
        let t1 = PlacementTarget {
            col: 2,
            row: 4,
            cols: 8,
            rows: 1,
            crop: None,
        };
        let t2 = PlacementTarget {
            col: 2,
            row: 10,
            cols: 8,
            rows: 1,
            crop: None,
        };
        let t2_moved = PlacementTarget { row: 11, ..t2 };

        // 1. First frame: duplicate id gets one transmit and two distinct placement ids.
        let targets = [t1, t2];
        let mut desired = BTreeMap::new();
        desired.insert(10, (&1u8, targets.as_slice()));
        let mut out = Vec::new();
        let mut renders = 0;
        residency
            .sync(
                &mut out,
                &desired,
                |_, _| {
                    renders += 1;
                    Arc::clone(&png)
                },
                false,
                false,
                &permit,
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(renders, 1);
        assert_eq!(text.matches("a=t,").count(), 1, "{text}");
        assert!(text.contains("\x1b[5;3H\x1b_Ga=p,i=10,p=1,c=8,r=1,C=1,q=2;\x1b\\"));
        assert!(text.contains("\x1b[11;3H\x1b_Ga=p,i=10,p=2,c=8,r=1,C=1,q=2;\x1b\\"));
        assert!(!text.contains("U=1"));

        // 2. Unchanged frame emits zero bytes.
        let mut out = Vec::new();
        residency
            .sync(
                &mut out,
                &desired,
                |_, _| panic!("cached"),
                false,
                false,
                &permit,
            )
            .unwrap();
        assert!(out.is_empty());

        // 3. Moving one instance deletes its old placement first, leaves untouched instance alone.
        let moved_targets = [t1, t2_moved];
        let mut desired_moved = BTreeMap::new();
        desired_moved.insert(10, (&1u8, moved_targets.as_slice()));
        let mut out = Vec::new();
        residency
            .sync(
                &mut out,
                &desired_moved,
                |_, _| panic!("no retransmit"),
                false,
                false,
                &permit,
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("a=t,"), "{text}");
        let del_pos = text.find("a=d,d=i,i=10,p=2,q=2;").expect("delete old p=2");
        let place_pos = text
            .find("\x1b[12;3H\x1b_Ga=p,i=10,p=2,c=8,r=1,C=1,q=2;\x1b\\")
            .expect("place moved");
        assert!(del_pos < place_pos, "delete precedes re-place: {text}");
        assert!(!text.contains("p=1"), "unchanged p=1 untouched: {text}");

        // 4. Content change retransmits and re-places EVERY visible instance (Zellij drops on
        //    retransmit).
        let mut desired_new = BTreeMap::new();
        desired_new.insert(10, (&2u8, moved_targets.as_slice()));
        let mut out = Vec::new();
        residency
            .sync(
                &mut out,
                &desired_new,
                |_, _| Arc::clone(&png),
                false,
                false,
                &permit,
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches("a=t,").count(), 1, "{text}");
        assert!(text.contains("\x1b[5;3H\x1b_Ga=p,i=10,p=1,c=8,r=1,C=1,q=2;\x1b\\"));
        assert!(text.contains("\x1b[12;3H\x1b_Ga=p,i=10,p=2,c=8,r=1,C=1,q=2;\x1b\\"));

        // 5. Whole-pane clear frees Zellij's image store, so sync retransmits and re-places.
        let mut out = Vec::new();
        let mut clear_renders = 0;
        residency
            .sync(
                &mut out,
                &desired_new,
                |_, _| {
                    clear_renders += 1;
                    Arc::clone(&png)
                },
                true,
                false,
                &permit,
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(clear_renders, 1, "clear retransmits image data");
        assert_eq!(text.matches("a=t,").count(), 1, "{text}");
        assert!(!text.contains("a=d,"), "{text}");
        assert_eq!(text.matches("a=p,").count(), 2, "{text}");
        assert!(
            text.find("a=t,").unwrap() < text.find("a=p,").unwrap(),
            "transmit precedes place after clear: {text}"
        );

        // 6. Force re-place (pixel-only winsize) deletes then re-places without retransmit.
        let mut out = Vec::new();
        residency
            .sync(
                &mut out,
                &desired_new,
                |_, _| panic!("no retransmit on resize"),
                false,
                true,
                &permit,
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("a=t,"), "{text}");
        assert_eq!(text.matches("a=d,d=i,").count(), 2, "{text}");
        assert_eq!(text.matches("a=p,").count(), 2, "{text}");

        // 7. Disappearing image frees its image data with d=I so Zellij cannot
        // silently evict a refcount-0 entry; returning with the same content
        // retransmits before placing.
        let empty = BTreeMap::new();
        let mut out = Vec::new();
        residency
            .sync(
                &mut out,
                &empty,
                |_, _| panic!("none"),
                false,
                false,
                &permit,
            )
            .unwrap();
        assert_eq!(out, b"\x1b_Ga=d,d=I,i=10,q=2;\x1b\\".to_vec());

        let mut return_out = Vec::new();
        residency
            .sync(
                &mut return_out,
                &desired_new,
                |_, _| Arc::clone(&png),
                false,
                false,
                &permit,
            )
            .unwrap();
        let return_text = String::from_utf8(return_out).unwrap();
        assert_eq!(return_text.matches("a=t,").count(), 1, "{return_text}");
        assert_eq!(return_text.matches("a=p,").count(), 2, "{return_text}");
        assert!(
            return_text.find("a=t,").unwrap() < return_text.find("a=p,").unwrap(),
            "retransmit precedes place on return: {return_text}"
        );

        // 8. clear_pane_local frees resident image data (d=I), then emits 0 bytes when empty.
        let mut out = Vec::new();
        residency.clear_pane_local(&mut out).unwrap();
        assert_eq!(out, b"\x1b_Ga=d,d=I,i=10,q=2;\x1b\\".to_vec());
        let mut again = Vec::new();
        residency.clear_pane_local(&mut again).unwrap();
        assert!(again.is_empty());
    }
}
