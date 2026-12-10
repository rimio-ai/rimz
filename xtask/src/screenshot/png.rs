//! Minimal PNG chunk framing for tagging full-size screenshots with 144 DPI `pHYs`.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

/// 144 DPI (`144 / 0.0254 = 5669.29`, rounded): matches macOS 2x Retina PNG captures.
pub(super) const RETINA_2X_PIXELS_PER_METER: u32 = 5_669;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const PHYS_UNIT_METER: u8 = 1;
const CHUNK_OVERHEAD: usize = 12;

/// Rewrite `path` in place with a 144 DPI `pHYs` chunk directly after `IHDR`.
/// Callers pass a private staged path so readers never observe an untagged or partial file.
pub(super) fn write_retina_phys(path: &Path) -> Result<()> {
    let raw = fs::read(path).with_context(|| format!("reading staged PNG {}", path.display()))?;
    let tagged =
        with_retina_phys(&raw).with_context(|| format!("tagging staged PNG {}", path.display()))?;
    fs::write(path, tagged).with_context(|| format!("writing staged PNG {}", path.display()))
}

/// Read `(width, height)` from the `IHDR` header of a base64-encoded PNG by decoding
/// only its first 32 base64 characters (24 bytes), without decoding image data.
pub(super) fn png_dimensions_from_base64(base64: &str) -> Option<(u32, u32)> {
    let bytes = base64.as_bytes();
    if bytes.len() < 32 {
        return None;
    }
    let mut header = [0u8; 24];
    for (block_idx, chunk) in bytes[..32].chunks_exact(4).enumerate() {
        let v0 = decode_base64_sextet(chunk[0])?;
        let v1 = decode_base64_sextet(chunk[1])?;
        let v2 = decode_base64_sextet(chunk[2])?;
        let v3 = decode_base64_sextet(chunk[3])?;
        let out = block_idx * 3;
        header[out] = (v0 << 2) | (v1 >> 4);
        header[out + 1] = (v1 << 4) | (v2 >> 2);
        header[out + 2] = (v2 << 6) | v3;
    }
    if &header[0..8] != PNG_SIGNATURE {
        return None;
    }
    let ihdr_len = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    if ihdr_len != 13 || &header[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let height = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    (width > 0 && height > 0).then_some((width, height))
}

fn decode_base64_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Insert (or replace) a 144 DPI `pHYs` chunk directly after `IHDR` in a PNG byte stream.
pub(super) fn with_retina_phys(png: &[u8]) -> Result<Vec<u8>> {
    if !png.starts_with(PNG_SIGNATURE) {
        bail!("input does not start with a PNG signature");
    }
    let (first_type, ihdr_end) = next_chunk_bounds(png, PNG_SIGNATURE.len())?;
    if first_type != b"IHDR" {
        bail!("first PNG chunk is not IHDR");
    }

    let phys = build_phys_chunk(RETINA_2X_PIXELS_PER_METER, RETINA_2X_PIXELS_PER_METER);
    let mut out = Vec::with_capacity(png.len() + phys.len());
    out.extend_from_slice(&png[..ihdr_end]);
    out.extend_from_slice(&phys);

    let mut pos = ihdr_end;
    while pos < png.len() {
        let (chunk_type, end) = next_chunk_bounds(png, pos)?;
        if chunk_type != b"pHYs" {
            out.extend_from_slice(&png[pos..end]);
        }
        pos = end;
    }
    Ok(out)
}

fn next_chunk_bounds(png: &[u8], pos: usize) -> Result<(&[u8], usize)> {
    let header_end = pos
        .checked_add(8)
        .filter(|&end| end <= png.len())
        .context("truncated PNG chunk header")?;
    let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
    let end = pos
        .checked_add(CHUNK_OVERHEAD)
        .and_then(|n| n.checked_add(len))
        .filter(|&end| end <= png.len())
        .context("truncated PNG chunk body")?;
    Ok((&png[pos + 4..header_end], end))
}

fn build_phys_chunk(ppu_x: u32, ppu_y: u32) -> [u8; 21] {
    let mut type_and_data = [0u8; 13];
    type_and_data[0..4].copy_from_slice(b"pHYs");
    type_and_data[4..8].copy_from_slice(&ppu_x.to_be_bytes());
    type_and_data[8..12].copy_from_slice(&ppu_y.to_be_bytes());
    type_and_data[12] = PHYS_UNIT_METER;
    let crc = png_crc32(&type_and_data);

    let mut chunk = [0u8; 21];
    chunk[0..4].copy_from_slice(&9u32.to_be_bytes());
    chunk[4..17].copy_from_slice(&type_and_data);
    chunk[17..21].copy_from_slice(&crc.to_be_bytes());
    chunk
}

/// IEEE 802.3 CRC-32 used by PNG chunks (polynomial `0xEDB88320`).
fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
pub(super) mod test_helpers {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

    pub(in crate::screenshot) fn build_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut crc_input = Vec::with_capacity(4 + data.len());
        crc_input.extend_from_slice(chunk_type);
        crc_input.extend_from_slice(data);
        let crc = super::png_crc32(&crc_input);

        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    pub(in crate::screenshot) fn minimal_untagged_png() -> Vec<u8> {
        minimal_png_with_size(1, 1)
    }

    pub(in crate::screenshot) fn minimal_png_with_size(width: u32, height: u32) -> Vec<u8> {
        let mut out = PNG_SIG.to_vec();
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&height.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 2;
        out.extend_from_slice(&build_chunk(b"IHDR", &ihdr));
        out.extend_from_slice(&build_chunk(b"IDAT", &[0x78, 0x01, 0x63, 0x60, 0x00, 0x00]));
        out.extend_from_slice(&build_chunk(b"IEND", &[]));
        out
    }

    pub(in crate::screenshot) fn base64_encode(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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

    #[derive(Debug, PartialEq, Eq)]
    pub(in crate::screenshot) struct ParsedChunk {
        pub(in crate::screenshot) chunk_type: [u8; 4],
        pub(in crate::screenshot) data: Vec<u8>,
        pub(in crate::screenshot) crc: u32,
        pub(in crate::screenshot) crc_valid: bool,
    }

    pub(in crate::screenshot) fn parse_chunks(png: &[u8]) -> Vec<ParsedChunk> {
        assert!(
            png.starts_with(PNG_SIG),
            "not a PNG signature: {:?}",
            &png[..png.len().min(8)]
        );
        let mut chunks = Vec::new();
        let mut pos = 8;
        while pos < png.len() {
            assert!(pos + 12 <= png.len(), "truncated chunk header at {pos}");
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let chunk_type: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
            let data_end = pos + 8 + len;
            assert!(data_end + 4 <= png.len(), "truncated chunk body at {pos}");
            let data = png[pos + 8..data_end].to_vec();
            let crc = u32::from_be_bytes(png[data_end..data_end + 4].try_into().unwrap());
            let expected = super::png_crc32(&png[pos + 4..data_end]);
            chunks.push(ParsedChunk {
                chunk_type,
                data,
                crc,
                crc_valid: crc == expected,
            });
            pos = data_end + 4;
        }
        chunks
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::{
        base64_encode, build_chunk, minimal_png_with_size, minimal_untagged_png, parse_chunks,
    };
    use super::*;

    #[test]
    fn png_crc32_matches_known_png_chunk_vectors() {
        let mut phys_payload = Vec::with_capacity(13);
        phys_payload.extend_from_slice(b"pHYs");
        phys_payload.extend_from_slice(&5_669u32.to_be_bytes());
        phys_payload.extend_from_slice(&5_669u32.to_be_bytes());
        phys_payload.push(1);

        assert_eq!(
            (png_crc32(b"IEND"), png_crc32(&phys_payload)),
            (0xAE42_6082, 0x4952_24F0),
            "CRC-32 must match IEEE 802.3 PNG vectors for IEND and 144 DPI pHYs"
        );
    }

    #[test]
    fn with_retina_phys_places_valid_chunk_directly_after_ihdr_and_replaces_existing() {
        let untagged = minimal_untagged_png();
        let tagged = with_retina_phys(&untagged).expect("tag untagged PNG");
        let chunks = parse_chunks(&tagged);
        let types: Vec<[u8; 4]> = chunks.iter().map(|c| c.chunk_type).collect();
        assert_eq!(
            types,
            vec![*b"IHDR", *b"pHYs", *b"IDAT", *b"IEND"],
            "pHYs must sit directly after IHDR"
        );
        assert!(
            chunks.iter().all(|c| c.crc_valid),
            "every chunk CRC must be valid: {chunks:?}"
        );
        let phys = &chunks[1];
        assert_eq!(
            phys.data.len(),
            9,
            "pHYs payload must be 9 bytes: {:?}",
            phys.data
        );
        assert_eq!(
            (
                u32::from_be_bytes(phys.data[0..4].try_into().unwrap()),
                u32::from_be_bytes(phys.data[4..8].try_into().unwrap()),
                phys.data[8],
                phys.crc,
            ),
            (5_669, 5_669, 1, 0x4952_24F0),
            "pHYs must encode 5669x5669 px/m unit 1 with valid CRC"
        );

        // A PNG with an existing pHYs later in the stream gets it replaced, not duplicated.
        let mut with_old_phys = b"\x89PNG\r\n\x1a\n".to_vec();
        with_old_phys.extend_from_slice(&build_chunk(
            b"IHDR",
            &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0],
        ));
        with_old_phys.extend_from_slice(&build_chunk(b"sRGB", &[0]));
        let mut old_phys_data = Vec::with_capacity(9);
        old_phys_data.extend_from_slice(&2_835u32.to_be_bytes());
        old_phys_data.extend_from_slice(&2_835u32.to_be_bytes());
        old_phys_data.push(1);
        with_old_phys.extend_from_slice(&build_chunk(b"pHYs", &old_phys_data));
        with_old_phys.extend_from_slice(&build_chunk(b"IDAT", &[1, 2, 3]));
        with_old_phys.extend_from_slice(&build_chunk(b"IEND", &[]));

        let replaced = with_retina_phys(&with_old_phys).expect("replace existing pHYs");
        let replaced_chunks = parse_chunks(&replaced);
        let replaced_types: Vec<[u8; 4]> = replaced_chunks.iter().map(|c| c.chunk_type).collect();
        assert_eq!(
            replaced_types,
            vec![*b"IHDR", *b"pHYs", *b"sRGB", *b"IDAT", *b"IEND"],
            "existing pHYs must be replaced directly after IHDR with no duplicate"
        );
        assert_eq!(replaced_chunks[1].crc, 0x4952_24F0);
        assert!(replaced_chunks.iter().all(|c| c.crc_valid));
    }

    #[test]
    fn with_retina_phys_rejects_malformed_png_inputs() {
        let mut non_ihdr_first = b"\x89PNG\r\n\x1a\n".to_vec();
        non_ihdr_first.extend_from_slice(&build_chunk(b"IDAT", &[0]));

        let mut truncated_chunk = b"\x89PNG\r\n\x1a\n".to_vec();
        truncated_chunk.extend_from_slice(&build_chunk(
            b"IHDR",
            &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0],
        ));
        truncated_chunk.extend_from_slice(&100u32.to_be_bytes());
        truncated_chunk.extend_from_slice(b"IDAT");

        let results: Vec<(&str, bool)> = [
            ("empty", &[][..]),
            ("wrong signature", b"not a png file"),
            ("truncated after signature", b"\x89PNG\r\n\x1a\n\x00\x00"),
            ("first chunk not IHDR", non_ihdr_first.as_slice()),
            ("truncated trailing chunk", truncated_chunk.as_slice()),
        ]
        .into_iter()
        .map(|(label, bytes)| (label, with_retina_phys(bytes).is_err()))
        .collect();

        assert_eq!(
            results,
            vec![
                ("empty", true),
                ("wrong signature", true),
                ("truncated after signature", true),
                ("first chunk not IHDR", true),
                ("truncated trailing chunk", true),
            ],
            "every malformed PNG input must be refused"
        );
    }

    #[test]
    fn png_dimensions_from_base64_reads_ihdr_and_rejects_malformed_inputs() {
        let valid_cases = [(1, 1), (336, 16), (840, 48), (288, 272)];
        let actual_valid: Vec<_> = valid_cases
            .iter()
            .map(|&(w, h)| {
                let encoded = base64_encode(&minimal_png_with_size(w, h));
                ((w, h), png_dimensions_from_base64(&encoded))
            })
            .collect();
        let expected_valid: Vec<_> = valid_cases
            .iter()
            .map(|&(w, h)| ((w, h), Some((w, h))))
            .collect();
        assert_eq!(
            actual_valid, expected_valid,
            "valid base64 PNGs must decode exact IHDR dimensions"
        );

        let mut non_ihdr = b"\x89PNG\r\n\x1a\n".to_vec();
        non_ihdr.extend_from_slice(&build_chunk(b"IDAT", &[0, 0, 0, 1, 0, 0, 0, 1]));
        let bad_ihdr_len = {
            let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
            bytes.extend_from_slice(&12u32.to_be_bytes());
            bytes.extend_from_slice(b"IHDR");
            bytes.extend_from_slice(&10u32.to_be_bytes());
            bytes.extend_from_slice(&20u32.to_be_bytes());
            bytes
        };
        let invalid_cases = [
            ("empty", String::new()),
            ("short", "iVBORw0KGgo=".to_owned()),
            (
                "bad-base64-char",
                format!("!{}", &base64_encode(&minimal_png_with_size(8, 16))[1..]),
            ),
            ("not-png", base64_encode(&[0u8; 32])),
            ("non-ihdr", base64_encode(&non_ihdr)),
            ("bad-ihdr-len", base64_encode(&bad_ihdr_len)),
            ("zero-width", base64_encode(&minimal_png_with_size(0, 16))),
            ("zero-height", base64_encode(&minimal_png_with_size(16, 0))),
        ];
        let actual_invalid: Vec<_> = invalid_cases
            .iter()
            .map(|(label, encoded)| (*label, png_dimensions_from_base64(encoded)))
            .collect();
        let expected_invalid: Vec<_> = invalid_cases
            .iter()
            .map(|(label, _)| (*label, None))
            .collect();
        assert_eq!(
            actual_invalid, expected_invalid,
            "malformed base64 PNG headers must return None"
        );
    }
}
