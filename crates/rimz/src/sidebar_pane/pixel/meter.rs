//! Pixel-precise meter rasterization and pane-local image residency, shared by
//! the card's context meter and the dashboard's budget bars.

mod budget;
#[cfg(test)]
mod cursor_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

use ratatui::layout::Rect;
use ratatui::text::Line;

use super::{
    CursorResidency, ImagePermit, ImageRequest, ImageResidency, METER_ID_CAPACITY, PlacementMode,
    PlacementTarget, RgbaImage, SourceCrop, encode_png, meter_image_id, observe_placeholder_spans,
    occlude_placements,
};

pub(in crate::sidebar_pane) use budget::{BudgetRaster, BudgetTick};

const CELL_W: u32 = 8;
const CELL_H: u32 = 16;

/// One meter image of either shape. Both share the slot's meter ids, so a
/// budget bar is interned, protected and transmitted as a context meter is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::sidebar_pane) enum MeterImage {
    Context(MeterRaster),
    Budget(BudgetRaster),
}

impl MeterImage {
    fn width_cells(&self) -> u16 {
        match self {
            Self::Context(raster) => raster.width_cells,
            Self::Budget(raster) => raster.width_cells,
        }
    }

    fn rasterize(&self) -> RgbaImage {
        match self {
            Self::Context(raster) => rasterize(raster),
            Self::Budget(raster) => budget::rasterize(raster),
        }
    }

    fn cell_pixel_size(&self) -> (u32, u32) {
        match self {
            Self::Context(_) => (CELL_W, CELL_H),
            Self::Budget(_) => (budget::CELL_W, budget::CELL_H),
        }
    }
}

impl From<MeterRaster> for MeterImage {
    fn from(raster: MeterRaster) -> Self {
        Self::Context(raster)
    }
}

impl From<BudgetRaster> for MeterImage {
    fn from(raster: BudgetRaster) -> Self {
        Self::Budget(raster)
    }
}

/// The exact pixel shape of one context meter. Quantizing before interning keeps
/// visually identical sub-pixel updates on the same terminal image id.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::sidebar_pane) struct MeterRaster {
    pub(in crate::sidebar_pane) width_cells: u16,
    fill_px: u32,
    pub(in crate::sidebar_pane) health: [u8; 3],
    runs: Vec<(u32, [u8; 3])>,
    pub(in crate::sidebar_pane) track: [u8; 3],
    wall: Option<[u8; 3]>,
}

impl MeterRaster {
    pub(in crate::sidebar_pane) fn new(
        width_cells: u16,
        fill: f64,
        mut health: [u8; 3],
        segments: Vec<(u64, [u8; 3])>,
        mut track: [u8; 3],
        wall: Option<[u8; 3]>,
    ) -> Self {
        let width = if wall.is_some() {
            u32::from(width_cells.saturating_sub(1)).saturating_mul(CELL_W)
        } else {
            u32::from(width_cells).saturating_mul(CELL_W).max(1)
        };
        let fill = fill.clamp(0.0, 1.0);
        let fill_px = (fill * f64::from(width)).round() as u32;
        let fill_px = if fill > 0.0 && width > 0 {
            fill_px.max(1)
        } else {
            0
        };
        let active = segments
            .into_iter()
            .filter(|(weight, _)| *weight > 0)
            .collect::<Vec<_>>();
        let mut runs = active
            .iter()
            .zip(apportion_pixels(&active, fill_px))
            .filter_map(|((_, color), width)| (width > 0).then_some((width, *color)))
            .collect::<Vec<_>>();
        // Health is only painted by an unsegmented fill; omit unused key data.
        if fill_px == 0 || !runs.is_empty() {
            health = [0; 3];
        }
        for (width, color) in runs.iter_mut().skip(1) {
            if *width <= 2 {
                *color = [0; 3];
            }
        }
        if fill_px == width {
            track = [0; 3];
        }
        Self {
            width_cells,
            fill_px,
            health,
            runs,
            track,
            wall,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    index: u32,
    touched: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) struct MeterPixels {
    pub(in crate::sidebar_pane) id_base: u32,
    cursor_addressed: bool,
    table: BTreeMap<MeterImage, Entry>,
    clock: u64,
    /// Image ids referenced by the terminal's previous frame. They stay
    /// protected until composition identifies the next visible set.
    visible: BTreeSet<u32>,
    /// Active cursor-addressed placements observed on the current frame.
    placements: BTreeMap<u32, Vec<PlacementTarget>>,
    next_index: u32,
    /// The dashboard's provider logos, on their own ids in the same slot.
    pub(in crate::sidebar_pane) logos: super::logo::LogoPixels,
}

impl MeterPixels {
    #[cfg(test)]
    pub(in crate::sidebar_pane) fn new(id_base: u32) -> Self {
        Self::with_mode(id_base, PlacementMode::Placeholders { wrap: false })
    }

    pub(in crate::sidebar_pane) fn with_mode(id_base: u32, mode: PlacementMode) -> Self {
        Self {
            id_base,
            cursor_addressed: mode.is_cursor_addressed(),
            table: BTreeMap::new(),
            clock: 0,
            visible: BTreeSet::new(),
            placements: BTreeMap::new(),
            next_index: 0,
            logos: super::logo::LogoPixels::new(id_base),
        }
    }

    pub(in crate::sidebar_pane) fn begin_frame(&mut self) {
        self.clock = self.clock.wrapping_add(1);
    }

    /// Return the content-stable image id, or fall back to the cell bar when the
    /// fixed id window is entirely protected by either terminal-visible images
    /// or placeholders already composed in this frame.
    pub(in crate::sidebar_pane) fn intern(&mut self, raster: impl Into<MeterImage>) -> Option<u32> {
        let raster = raster.into();
        if let Some(entry) = self.table.get_mut(&raster) {
            entry.touched = self.clock;
            return Some(meter_image_id(self.id_base, entry.index));
        }

        let index = if self.next_index < METER_ID_CAPACITY {
            let index = self.next_index;
            self.next_index += 1;
            index
        } else {
            let evicted = self
                .table
                .iter()
                .filter(|(_, entry)| {
                    entry.touched != self.clock
                        && !self
                            .visible
                            .contains(&meter_image_id(self.id_base, entry.index))
                })
                .min_by_key(|(_, entry)| (entry.touched, entry.index))
                .map(|(raster, entry)| (raster.clone(), entry.index));
            let (evicted, index) = evicted?;
            self.table.remove(&evicted);
            index
        };
        self.table.insert(
            raster,
            Entry {
                index,
                touched: self.clock,
            },
        );
        Some(meter_image_id(self.id_base, index))
    }

    /// Observe placeholders on the composed viewport. Under cursor-addressed
    /// placement (Zellij), records cell-coordinate placement targets and blanks
    /// the placeholder spans so no U+10EEEE reaches the terminal.
    pub(in crate::sidebar_pane) fn observe_frame(
        &mut self,
        lines: &mut [Line<'static>],
        width: u16,
        height: u16,
    ) {
        self.logos
            .observe_frame(lines, width, height, self.cursor_addressed);
        let interned: BTreeMap<u32, (u16, u32, u32)> = self
            .table
            .iter()
            .map(|(image, entry)| {
                let (cell_w, cell_h) = image.cell_pixel_size();
                (
                    meter_image_id(self.id_base, entry.index),
                    (image.width_cells(), cell_w, cell_h),
                )
            })
            .collect();
        let (visible, slices) =
            observe_placeholder_spans(lines, width, height, self.cursor_addressed, |id| {
                interned.contains_key(&id)
            });
        self.placements.clear();
        for slice in slices {
            if slice.img_row != 0 {
                continue;
            }
            let Some(&(full_cols, cell_w, cell_h)) = interned.get(&slice.image_id) else {
                continue;
            };
            let crop = (slice.first_img_col > 0 || slice.cols < full_cols).then(|| {
                let full_w = u32::from(full_cols.max(1)) * cell_w;
                let x = u32::from(slice.first_img_col) * cell_w;
                let w = (u32::from(slice.cols) * cell_w).min(full_w.saturating_sub(x));
                SourceCrop {
                    x,
                    y: 0,
                    w,
                    h: cell_h,
                }
            });
            if crop.is_some_and(|c| c.w == 0) {
                continue;
            }
            self.placements
                .entry(slice.image_id)
                .or_default()
                .push(PlacementTarget {
                    col: slice.col,
                    row: slice.row,
                    cols: slice.cols,
                    rows: 1,
                    crop,
                });
        }
        for entry in self.table.values_mut() {
            if visible.contains(&meter_image_id(self.id_base, entry.index)) {
                entry.touched = self.clock;
            }
        }
        self.visible = visible;
    }

    /// Drop or trim cursor-addressed meter and logo placements covered by a
    /// floating overlay such as the help box.
    pub(in crate::sidebar_pane) fn occlude_rect(&mut self, rect: Rect, area: Rect) {
        if !self.cursor_addressed || rect.width == 0 || rect.height == 0 {
            return;
        }
        let rel = Rect {
            x: rect.x.saturating_sub(area.x),
            y: rect.y.saturating_sub(area.y),
            width: rect.width,
            height: rect.height,
        };
        self.logos.occlude_rect(rel);
        let id_base = self.id_base;
        let table = &self.table;
        occlude_placements(&mut self.placements, rel, |image_id| {
            table.iter().find_map(|(image, entry)| {
                (meter_image_id(id_base, entry.index) == image_id).then(|| image.cell_pixel_size())
            })
        });
    }

    pub(super) fn visible_placements(
        &self,
    ) -> impl Iterator<Item = (u32, &MeterImage, &[PlacementTarget])> {
        self.table.iter().filter_map(|(image, entry)| {
            let image_id = meter_image_id(self.id_base, entry.index);
            let targets = self.placements.get(&image_id)?;
            (!targets.is_empty()).then_some((image_id, image, targets.as_slice()))
        })
    }

    pub(in crate::sidebar_pane) fn visible_images(
        &self,
    ) -> impl Iterator<Item = (u32, &MeterImage)> {
        self.table.iter().filter_map(|(image, entry)| {
            let image_id = meter_image_id(self.id_base, entry.index);
            self.visible
                .contains(&image_id)
                .then_some((image_id, image))
        })
    }

    /// The visible context meters alone.
    #[cfg(test)]
    pub(in crate::sidebar_pane) fn visible_rasters(
        &self,
    ) -> impl Iterator<Item = (u32, &MeterRaster)> {
        self.visible_images()
            .filter_map(|(image_id, image)| match image {
                MeterImage::Context(raster) => Some((image_id, raster)),
                MeterImage::Budget(_) => None,
            })
    }
}

fn rasterize(raster: &MeterRaster) -> RgbaImage {
    let width = u32::from(raster.width_cells).saturating_mul(CELL_W).max(1);
    let mut image = RgbaImage {
        width,
        height: CELL_H,
        data: vec![0; width as usize * CELL_H as usize * 4],
    };
    let track_width = if let Some(wall) = raster.wall {
        let start = width.saturating_sub(CELL_W);
        let stop = start + CELL_W / 2;
        paint_rect(&mut image, start, 7, CELL_W / 2 + 1, 1, wall);
        paint_rect(&mut image, stop, 3, 1, 9, wall);
        start
    } else {
        width
    };
    paint_rect(&mut image, 0, 7, track_width, 1, raster.track);
    if raster.fill_px == 0 {
        return image;
    }

    if raster.runs.is_empty() {
        paint_rect(&mut image, 0, 6, raster.fill_px, 3, raster.health);
        return image;
    }

    let mut x = 0;
    for (index, (run_width, color)) in raster.runs.iter().copied().enumerate() {
        paint_rect(&mut image, x, 6, run_width, 3, color);
        if index > 0 {
            clear_rect(&mut image, x, 6, run_width.min(2), 3);
        }
        x += run_width;
    }
    image
}

fn apportion_pixels(segments: &[(u64, [u8; 3])], total: u32) -> Vec<u32> {
    let weight: u128 = segments.iter().map(|(value, _)| u128::from(*value)).sum();
    if weight == 0 {
        return vec![0; segments.len()];
    }
    let mut shares: Vec<(usize, u32, u128)> = segments
        .iter()
        .enumerate()
        .map(|(index, (value, _))| {
            let scaled = u128::from(*value) * u128::from(total);
            (index, (scaled / weight) as u32, scaled % weight)
        })
        .collect();
    let assigned: u32 = shares.iter().map(|(_, share, _)| *share).sum();
    shares.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.0.cmp(&right.0)));
    for (_, share, _) in shares.iter_mut().take((total - assigned) as usize) {
        *share += 1;
    }
    shares.sort_by_key(|(index, _, _)| *index);
    shares.into_iter().map(|(_, share, _)| share).collect()
}

fn paint_rect(image: &mut RgbaImage, x: u32, y: u32, width: u32, height: u32, color: [u8; 3]) {
    for row in y..(y + height).min(image.height) {
        for col in x..(x + width).min(image.width) {
            let offset = ((row * image.width + col) * 4) as usize;
            image.data[offset..offset + 4].copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
}

fn clear_rect(image: &mut RgbaImage, x: u32, y: u32, width: u32, height: u32) {
    for row in y..(y + height).min(image.height) {
        for col in x..(x + width).min(image.width) {
            let offset = ((row * image.width + col) * 4) as usize;
            image.data[offset..offset + 4].fill(0);
        }
    }
}

#[derive(Debug)]
enum MeterResidency {
    Placeholders(ImageResidency<u32, MeterImage>),
    Cursor(CursorResidency<MeterImage>),
}

#[derive(Debug)]
pub(in crate::sidebar_pane) struct MeterPainter {
    residency: MeterResidency,
}

impl MeterPainter {
    #[cfg(test)]
    pub(in crate::sidebar_pane) fn new(wrap: bool) -> Self {
        Self::with_mode(PlacementMode::Placeholders { wrap })
    }

    pub(in crate::sidebar_pane) fn with_mode(mode: PlacementMode) -> Self {
        let residency = match mode {
            PlacementMode::Placeholders { wrap } => {
                MeterResidency::Placeholders(ImageResidency::new(wrap))
            }
            PlacementMode::CursorAddressed => MeterResidency::Cursor(CursorResidency::new()),
        };
        Self { residency }
    }

    pub(in crate::sidebar_pane) fn ensure_transmitted<W: Write>(
        &mut self,
        writer: &mut W,
        image_id: u32,
        raster: &(impl Clone + Into<MeterImage>),
        permit: &ImagePermit,
    ) -> io::Result<()> {
        let MeterResidency::Placeholders(residency) = &mut self.residency else {
            return Ok(());
        };
        let content: MeterImage = raster.clone().into();
        let cols = content.width_cells();
        residency.ensure(
            writer,
            ImageRequest {
                key: image_id,
                image_id,
                content,
                cols,
                rows: 1,
            },
            || {
                let image = Into::<MeterImage>::into(raster.clone()).rasterize();
                std::sync::Arc::from(encode_png(image.width, image.height, &image.data))
            },
            permit,
        )?;
        Ok(())
    }

    pub(in crate::sidebar_pane) fn sync_cursor<W: Write>(
        &mut self,
        writer: &mut W,
        pixels: &MeterPixels,
        screen_cleared: bool,
        force_replace: bool,
        permit: &ImagePermit,
    ) -> io::Result<()> {
        let MeterResidency::Cursor(residency) = &mut self.residency else {
            return Ok(());
        };
        let desired: BTreeMap<u32, (&MeterImage, &[PlacementTarget])> = pixels
            .visible_placements()
            .map(|(id, image, targets)| (id, (image, targets)))
            .collect();
        residency.sync(
            writer,
            &desired,
            |_, image| {
                let rgba = image.rasterize();
                std::sync::Arc::from(encode_png(rgba.width, rgba.height, &rgba.data))
            },
            screen_cleared,
            force_replace,
            permit,
        )
    }

    /// Send each meter image again under its id at its next show.
    pub(in crate::sidebar_pane) fn resend_in_place(&mut self) {
        if let MeterResidency::Placeholders(residency) = &mut self.residency {
            residency.invalidate();
        }
    }

    pub(in crate::sidebar_pane) fn clear<W: Write>(
        &mut self,
        writer: &mut W,
        permit: &ImagePermit,
    ) -> io::Result<()> {
        match &mut self.residency {
            MeterResidency::Placeholders(residency) => residency.clear(writer, permit),
            MeterResidency::Cursor(residency) => residency.clear(writer, permit),
        }
    }

    pub(in crate::sidebar_pane) fn clear_pane_local<W: Write>(
        &mut self,
        writer: &mut W,
    ) -> io::Result<()> {
        match &mut self.residency {
            MeterResidency::Placeholders(_) => Ok(()),
            MeterResidency::Cursor(residency) => residency.clear_pane_local(writer),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;
    use ratatui::text::Span;

    fn raster(fill: f64) -> MeterRaster {
        MeterRaster::new(2, fill, [1, 2, 3], Vec::new(), [4, 5, 6], None)
    }

    fn distinct_raster(index: u32) -> MeterRaster {
        MeterRaster::new(
            2,
            0.5,
            [
                ((index >> 16) & 0xff) as u8,
                ((index >> 8) & 0xff) as u8,
                (index & 0xff) as u8,
            ],
            Vec::new(),
            [4, 5, 6],
            None,
        )
    }

    fn placeholder(image_id: u32) -> Span<'static> {
        Span::styled(
            super::super::placeholder_cluster(0, 0),
            Style::default().fg(super::super::image_id_color(image_id)),
        )
    }

    fn pixel(image: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
        image.pixel(x, y)
    }

    #[test]
    fn rasterize_rounds_fill_to_exact_pixel_columns() {
        for (fill, columns) in [(0.0, 0), (f64::EPSILON, 1), (0.25, 4), (0.51, 8), (1.0, 16)] {
            let image = rasterize(&raster(fill));
            let painted = (0..image.width)
                .filter(|x| pixel(&image, *x, 6)[3] == 255)
                .count();
            assert_eq!(painted, columns, "fill={fill}");
        }
    }

    #[test]
    fn compaction_wall_reserves_the_last_cell_and_keys_the_raster() {
        for segments in [Vec::new(), vec![(1, [1, 2, 3]), (1, [7, 8, 9])]] {
            for fill in [0.0, 0.5, 1.0] {
                let open = MeterRaster::new(3, fill, [1, 2, 3], segments.clone(), [4, 5, 6], None);
                let walled = MeterRaster::new(
                    3,
                    fill,
                    [1, 2, 3],
                    segments.clone(),
                    [4, 5, 6],
                    Some([9, 8, 7]),
                );
                assert_ne!(
                    open, walled,
                    "a walled and an open image cannot share a key"
                );
                let image = rasterize(&walled);
                assert_eq!(image.width, 24);
                assert_eq!(walled.fill_px, (fill * 16.0).round() as u32);
                for y in 3..12 {
                    assert_eq!(pixel(&image, 20, y), [9, 8, 7, 255], "fill={fill}, y={y}");
                }
                assert_eq!(pixel(&image, 19, 6), [0, 0, 0, 0]);
                assert_eq!(pixel(&image, 23, 7), [0, 0, 0, 0]);
                if fill == 1.0 {
                    assert_eq!(
                        pixel(&image, 15, 7)[3],
                        255,
                        "100% fills up to the wall cell"
                    );
                }
                let mut pixels = MeterPixels::new(0x120000);
                assert_ne!(pixels.intern(open), pixels.intern(walled));
            }
        }
    }

    #[test]
    fn rasterize_uses_each_segment_color_and_carves_notch() {
        let image = rasterize(&MeterRaster::new(
            2,
            1.0,
            [1, 2, 3],
            vec![(1, [9, 9, 9]), (1, [7, 8, 9])],
            [4, 5, 6],
            None,
        ));
        assert_eq!(
            pixel(&image, 0, 6),
            [9, 9, 9, 255],
            "the first run keeps its supplied composition color"
        );
        assert_eq!(pixel(&image, 8, 6), [0, 0, 0, 0]);
        assert_eq!(pixel(&image, 9, 8), [0, 0, 0, 0]);
        assert_eq!(pixel(&image, 10, 6), [7, 8, 9, 255]);
        assert_eq!(pixel(&image, 15, 7), [7, 8, 9, 255]);

        let seeded = rasterize(&MeterRaster::new(
            2,
            0.5,
            [9, 9, 9],
            vec![(1, [1, 2, 3])],
            [4, 5, 6],
            None,
        ));
        assert_eq!(
            pixel(&seeded, 0, 6),
            [1, 2, 3, 255],
            "a caller-seeded health color passes through unchanged"
        );
    }

    #[test]
    fn raster_key_ignores_colors_hidden_by_quantized_pixels() {
        assert_eq!(
            MeterRaster::new(2, 0.0, [1, 2, 3], Vec::new(), [4, 5, 6], None),
            MeterRaster::new(2, 0.0, [9, 8, 7], Vec::new(), [4, 5, 6], None),
            "an empty fill does not paint the health color"
        );
        assert_eq!(
            MeterRaster::new(2, 1.0, [1, 2, 3], Vec::new(), [4, 5, 6], None),
            MeterRaster::new(2, 1.0, [1, 2, 3], Vec::new(), [9, 8, 7], None),
            "a full fill covers the track color"
        );
        assert_ne!(
            MeterRaster::new(
                2,
                0.125,
                [1, 2, 3],
                vec![(1, [9, 9, 9]), (1, [4, 5, 6])],
                [7, 8, 9],
                None,
            ),
            MeterRaster::new(
                2,
                0.125,
                [1, 2, 3],
                vec![(1, [5, 5, 5]), (1, [8, 8, 8])],
                [7, 8, 9],
                None,
            ),
            "the visible first run keeps its supplied segment color"
        );
        assert_eq!(
            MeterRaster::new(
                2,
                0.125,
                [1, 2, 3],
                vec![(1, [9, 9, 9]), (1, [4, 5, 6])],
                [7, 8, 9],
                None,
            ),
            MeterRaster::new(
                2,
                0.125,
                [9, 8, 7],
                vec![(1, [9, 9, 9]), (1, [4, 5, 6])],
                [7, 8, 9],
                None,
            ),
            "the fallback health color is absent from a composed raster"
        );
    }

    #[test]
    fn interning_and_painting_deduplicate_visual_content() {
        let mut pixels = MeterPixels::new(0x120000);
        pixels.begin_frame();
        let first = raster(0.5);
        let same_id = pixels.intern(first.clone()).expect("first id");
        assert_eq!(pixels.intern(first.clone()), Some(same_id));

        let subpixel = raster(0.5001);
        assert_eq!(subpixel, first);
        assert_eq!(pixels.intern(subpixel.clone()), Some(same_id));

        let distinct = raster(0.75);
        let distinct_id = pixels.intern(distinct.clone()).expect("distinct id");
        assert_ne!(distinct_id, same_id);

        let mut painter = MeterPainter::new(false);
        let mut first_bytes = Vec::new();
        painter
            .ensure_transmitted(&mut first_bytes, same_id, &first, &ImagePermit::for_test())
            .expect("first");
        let text = String::from_utf8_lossy(&first_bytes);
        assert!(text.contains("a=t"));
        assert!(text.contains("a=p"));
        assert!(text.contains(&format!("i={same_id}")));
        assert!(first_bytes.starts_with(b"\x1b_G"));
        assert!(!text.contains("\x1b[?2026"));

        let mut repeat = Vec::new();
        painter
            .ensure_transmitted(&mut repeat, same_id, &subpixel, &ImagePermit::for_test())
            .expect("same");
        assert!(repeat.is_empty());

        let mut distinct_bytes = Vec::new();
        painter
            .ensure_transmitted(
                &mut distinct_bytes,
                distinct_id,
                &distinct,
                &ImagePermit::for_test(),
            )
            .expect("distinct");
        assert!(!distinct_bytes.is_empty());

        let mut clear = Vec::new();
        painter
            .clear(&mut clear, &ImagePermit::for_test())
            .expect("clear");
        assert!(String::from_utf8_lossy(&clear).contains("a=d"));
    }

    #[test]
    fn painter_wraps_each_image_in_one_tmux_envelope() {
        let mut painter = MeterPainter::new(true);
        let mut bytes = Vec::new();
        painter
            .ensure_transmitted(
                &mut bytes,
                meter_image_id(0x120000, 0),
                &raster(0.5),
                &ImagePermit::for_test(),
            )
            .expect("paint");
        assert_eq!(
            bytes
                .windows(b"\x1bPtmux;".len())
                .filter(|window| *window == b"\x1bPtmux;")
                .count(),
            1
        );
        assert!(!bytes.starts_with(super::super::BEGIN_SYNC));
        assert!(bytes.starts_with(b"\x1bPtmux;\x1b\x1b_G"));
        assert!(!String::from_utf8_lossy(&bytes).contains("[?2026"));

        let mut no_op = Vec::new();
        painter
            .ensure_transmitted(
                &mut no_op,
                meter_image_id(0x120000, 0),
                &raster(0.5),
                &ImagePermit::for_test(),
            )
            .expect("unchanged");
        assert!(no_op.is_empty(), "a no-op frame writes no sync bytes");
    }

    #[test]
    fn capacity_reuses_lru_without_touching_visible_or_current_ids() {
        let mut pixels = MeterPixels::new(0x120000);
        pixels.begin_frame();
        let ids = (0..METER_ID_CAPACITY)
            .map(|index| pixels.intern(distinct_raster(index)).expect("free id"))
            .collect::<Vec<_>>();
        pixels.observe_frame(&mut [Line::from(placeholder(ids[0]))], u16::MAX, u16::MAX);

        pixels.begin_frame();
        assert_eq!(pixels.intern(distinct_raster(1)), Some(ids[1]));
        let replacement = distinct_raster(METER_ID_CAPACITY);
        let reused = pixels.intern(replacement.clone()).expect("reused id");
        assert_eq!(reused, ids[2], "the oldest unprotected id is reused");
        assert_ne!(reused, ids[0], "the previous visible id stays immutable");
        assert_ne!(reused, ids[1], "this frame's placeholder stays immutable");

        let mut painter = MeterPainter::new(false);
        painter
            .ensure_transmitted(
                &mut Vec::new(),
                reused,
                &distinct_raster(2),
                &ImagePermit::for_test(),
            )
            .expect("old raster");
        let mut changed = Vec::new();
        painter
            .ensure_transmitted(&mut changed, reused, &replacement, &ImagePermit::for_test())
            .expect("replacement raster");
        assert!(!changed.is_empty(), "id reuse transmits the new raster");
    }

    #[test]
    fn capacity_falls_back_when_every_id_is_current() {
        let mut pixels = MeterPixels::new(0x120000);
        pixels.begin_frame();
        for index in 0..METER_ID_CAPACITY {
            assert!(pixels.intern(distinct_raster(index)).is_some());
        }
        assert_eq!(pixels.intern(distinct_raster(METER_ID_CAPACITY)), None);
    }

    #[test]
    fn observe_frame_collects_only_allocated_meter_placeholders() {
        let mut pixels = MeterPixels::new(0x120000);
        pixels.begin_frame();
        let visible_id = pixels.intern(raster(0.5)).expect("visible id");
        let hidden_id = pixels.intern(raster(0.75)).expect("hidden id");
        let unallocated_meter_id = meter_image_id(0x120000, 10);
        let pet_id = 0x120000;
        let mut lines = vec![
            Line::from(placeholder(visible_id)),
            Line::from(Span::styled(
                "ordinary",
                Style::default().fg(super::super::image_id_color(hidden_id)),
            )),
            Line::from(placeholder(unallocated_meter_id)),
            Line::from(placeholder(pet_id)),
        ];

        pixels.observe_frame(&mut lines, u16::MAX, u16::MAX);

        assert_eq!(
            pixels
                .visible_rasters()
                .map(|(image_id, _)| image_id)
                .collect::<Vec<_>>(),
            vec![visible_id]
        );
    }
}
