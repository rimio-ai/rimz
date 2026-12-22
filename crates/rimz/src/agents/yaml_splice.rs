use std::ops::Range;

use serde_saphyr::granit_parser::{Event, Marker};

pub(super) fn marker_byte_offset(text: &str, marker: Marker) -> usize {
    marker.byte_offset().unwrap_or_else(|| {
        text.char_indices()
            .nth(marker.index())
            .map_or(text.len(), |(offset, _)| offset)
    })
}

pub(super) fn event_is_forbidden_yaml(event: &Event<'_>) -> bool {
    matches!(event, Event::Alias { .. })
        || match event {
            Event::Scalar { anchor_id, tag, .. }
            | Event::MappingStart { anchor_id, tag, .. }
            | Event::SequenceStart { anchor_id, tag, .. } => *anchor_id != 0 || tag.is_some(),
            _ => false,
        }
}

pub(super) fn comments_and_blank_lines_only(text: &str) -> bool {
    text.lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
}

pub(super) fn extend_span_to_line_end(text: &str, start: usize, mut end: usize) -> Range<usize> {
    if end > start && text.as_bytes().get(end.wrapping_sub(1)) != Some(&b'\n') {
        end = text[end..]
            .find('\n')
            .map_or(text.len(), |index| end + index + 1);
    }
    start..end
}
