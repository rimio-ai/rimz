//! Standalone kitty-graphics serialization for headless scenario capture.
//!
//! Live panes track incremental image residency across frames; headless capture
//! emits each ANSI frame standalone, carrying one unwrapped `transmit_png` plus
//! `U=1` virtual placement per image id referenced by the frame's written rows.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::sync::Arc;

use ratatui::buffer::Cell;

use super::logo::LogoImage;
use super::meter::{MeterImage, MeterPixels};
use super::{RgbaImage, parse_placeholder_cluster, placeholder_image_block, placeholder_image_id};

/// One placeholder cell found in a painted ratatui buffer row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) struct PlaceholderCell {
    pub(in crate::sidebar_pane) col: usize,
    pub(in crate::sidebar_pane) image_id: u32,
    pub(in crate::sidebar_pane) img_row: u16,
    pub(in crate::sidebar_pane) img_col: u16,
}

/// The active pixel pet image drawn on the current frame, if any.
pub(in crate::sidebar_pane) struct CapturedPetImage {
    pub(in crate::sidebar_pane) image_id: u32,
    pub(in crate::sidebar_pane) cols: u16,
    pub(in crate::sidebar_pane) rows: u16,
    pub(in crate::sidebar_pane) png: Arc<[u8]>,
}

/// One captured image's placement grid and raster input; PNG encoding is
/// deferred until the frame's ANSI is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) enum CapturedImage {
    Meter(MeterImage),
    Logo {
        image: LogoImage,
        mark: Arc<RgbaImage>,
    },
    Png {
        cols: u16,
        rows: u16,
        png: Arc<[u8]>,
    },
}

impl CapturedImage {
    fn kitty_block(&self, image_id: u32) -> Vec<u8> {
        match self {
            Self::Meter(meter) => {
                let png = meter.encode_png();
                placeholder_image_block(image_id, meter.width_cells(), 1, &png)
            }
            Self::Logo { image, mark } => {
                let png = image.encode_png(mark);
                placeholder_image_block(image_id, image.cols(), image.rows(), &png)
            }
            Self::Png { cols, rows, png } => placeholder_image_block(image_id, *cols, *rows, png),
        }
    }
}

/// Cache of serialized standalone kitty blocks across frames of one filmstrip.
///
/// Keyed by image id alongside the [`CapturedImage`] it was encoded from so an
/// LRU-reused id re-encodes when its raster input changes.
#[derive(Default)]
pub(in crate::sidebar_pane) struct KittyBlockCache {
    by_id: BTreeMap<u32, (CapturedImage, Vec<u8>)>,
}

impl KittyBlockCache {
    fn block_for(&mut self, image_id: u32, image: &CapturedImage) -> &[u8] {
        match self.by_id.entry(image_id) {
            Entry::Occupied(mut occupied) => {
                if &occupied.get().0 != image {
                    occupied.insert((image.clone(), image.kitty_block(image_id)));
                }
                &occupied.into_mut().1
            }
            Entry::Vacant(vacant) => {
                &vacant
                    .insert((image.clone(), image.kitty_block(image_id)))
                    .1
            }
        }
    }
}

/// Images captured for one painted frame, keyed by terminal image id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::sidebar_pane) struct CapturedImages {
    by_id: BTreeMap<u32, CapturedImage>,
}

/// Placeholder cells on one buffer row, matching the cells `write_row_ansi` emits.
pub(in crate::sidebar_pane) fn row_placeholders(cells: &[Cell]) -> Vec<PlaceholderCell> {
    let mut out = Vec::new();
    for (col, cell) in crate::tui::display_cells(cells).enumerate() {
        if let Some((img_row, img_col)) = parse_placeholder_cluster(cell.symbol())
            && let Some(image_id) = placeholder_image_id(Some(cell.fg))
        {
            out.push(PlaceholderCell {
                col,
                image_id,
                img_row,
                img_col,
            });
        }
    }
    out
}

impl CapturedImages {
    /// Collect the raster inputs for every image id in `referenced` from the
    /// current frame's visible meters, logos, and pixel pet without encoding PNGs.
    pub(in crate::sidebar_pane) fn from_frame(
        referenced: &BTreeSet<u32>,
        pixels: Option<&MeterPixels>,
        pet: Option<CapturedPetImage>,
    ) -> Self {
        if referenced.is_empty() {
            return Self::default();
        }
        let mut by_id = BTreeMap::new();
        if let Some(pet) = pet
            && referenced.contains(&pet.image_id)
        {
            by_id.insert(
                pet.image_id,
                CapturedImage::Png {
                    cols: pet.cols,
                    rows: pet.rows,
                    png: pet.png,
                },
            );
        }
        if let Some(pixels) = pixels {
            for (image_id, meter) in pixels.visible_images() {
                if referenced.contains(&image_id) {
                    by_id.insert(image_id, CapturedImage::Meter(meter.clone()));
                }
            }
            for (image_id, logo, mark) in pixels.logos.visible_images() {
                if referenced.contains(&image_id) {
                    by_id.insert(
                        image_id,
                        CapturedImage::Logo {
                            image: logo.clone(),
                            mark: Arc::clone(mark),
                        },
                    );
                }
            }
        }
        Self { by_id }
    }

    pub(in crate::sidebar_pane) fn get(&self, image_id: u32) -> Option<&CapturedImage> {
        self.by_id.get(&image_id)
    }

    /// Emit one unwrapped `transmit_png` plus `U=1` virtual placement per id in
    /// `ids` (ascending id order, no deletes, no sync brackets, no newlines),
    /// encoding PNGs lazily when written.
    pub(in crate::sidebar_pane) fn write_kitty_blocks<W: Write>(
        &self,
        writer: &mut W,
        ids: &BTreeSet<u32>,
        cache: &mut KittyBlockCache,
    ) -> io::Result<()> {
        for &image_id in ids {
            let Some(image) = self.by_id.get(&image_id) else {
                continue;
            };
            writer.write_all(cache.block_for(image_id, image))?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::sidebar_pane) fn from_test_png(
        image_id: u32,
        cols: u16,
        rows: u16,
        png: &[u8],
    ) -> Self {
        let mut by_id = BTreeMap::new();
        by_id.insert(
            image_id,
            CapturedImage::Png {
                cols,
                rows,
                png: Arc::from(png),
            },
        );
        Self { by_id }
    }
}
