use serde::de::DeserializeOwned;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommentRefusal {
    Comments,
    CommentsAndTrailingCommas,
}

impl CommentRefusal {
    pub(super) const fn reason(self) -> &'static str {
        match self {
            Self::Comments => "contains JSON comments; remove the comments before RimZ rewrites it",
            Self::CommentsAndTrailingCommas => {
                "contains JSON comments and trailing commas; remove them before RimZ rewrites it"
            }
        }
    }
}

pub(super) fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    let bytes = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    serde_json::from_slice(&normalize(bytes).bytes)
}

pub(super) fn comment_refusal<T: DeserializeOwned>(bytes: &[u8]) -> Option<CommentRefusal> {
    let bytes = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let normalized = normalize(bytes);
    if !normalized.saw_comment {
        return None;
    }
    let valid_or_blank = normalized.bytes.iter().all(u8::is_ascii_whitespace)
        || serde_json::from_slice::<T>(&normalized.bytes).is_ok();
    if !valid_or_blank {
        return None;
    }
    Some(if normalized.saw_trailing_comma {
        CommentRefusal::CommentsAndTrailingCommas
    } else {
        CommentRefusal::Comments
    })
}

#[derive(Debug, Eq, PartialEq)]
struct Normalized {
    bytes: Vec<u8>,
    saw_comment: bool,
    saw_trailing_comma: bool,
}

fn normalize(bytes: &[u8]) -> Normalized {
    #[derive(Clone, Copy)]
    enum State {
        Normal,
        String { escaped: bool },
        LineComment,
        BlockComment { start: usize },
    }

    let mut normalized = bytes.to_vec();
    let mut saw_comment = false;
    let mut saw_trailing_comma = false;
    let mut state = State::Normal;
    let mut last_significant = None;
    let mut trailing_comma = None;
    let mut index = 0;

    while index < bytes.len() {
        match state {
            State::Normal => match bytes[index] {
                b'"' => {
                    last_significant = Some(b'"');
                    trailing_comma = None;
                    state = State::String { escaped: false };
                    index += 1;
                }
                b'/' if bytes.get(index + 1) == Some(&b'/') => {
                    normalized[index] = b' ';
                    normalized[index + 1] = b' ';
                    saw_comment = true;
                    state = State::LineComment;
                    index += 2;
                }
                b'/' if bytes.get(index + 1) == Some(&b'*') => {
                    normalized[index] = b' ';
                    normalized[index + 1] = b' ';
                    saw_comment = true;
                    state = State::BlockComment { start: index };
                    index += 2;
                }
                b'}' | b']' => {
                    if let Some(comma) = trailing_comma.take() {
                        normalized[comma] = b' ';
                        saw_trailing_comma = true;
                    }
                    last_significant = Some(bytes[index]);
                    index += 1;
                }
                byte if byte.is_ascii_whitespace() => index += 1,
                byte => {
                    let ends_a_value = !matches!(last_significant, None | Some(b'{' | b'[' | b','));
                    trailing_comma = (byte == b',' && ends_a_value).then_some(index);
                    last_significant = Some(byte);
                    index += 1;
                }
            },
            State::String { escaped } => {
                if escaped {
                    state = State::String { escaped: false };
                } else if bytes[index] == b'\\' {
                    state = State::String { escaped: true };
                } else if bytes[index] == b'"' {
                    state = State::Normal;
                }
                index += 1;
            }
            State::LineComment => {
                if matches!(bytes[index], b'\n' | b'\r') {
                    state = State::Normal;
                } else {
                    normalized[index] = b' ';
                }
                index += 1;
            }
            State::BlockComment { .. } => {
                if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                    normalized[index] = b' ';
                    normalized[index + 1] = b' ';
                    state = State::Normal;
                    index += 2;
                } else {
                    if !matches!(bytes[index], b'\n' | b'\r') {
                        normalized[index] = b' ';
                    }
                    index += 1;
                }
            }
        }
    }

    if let State::BlockComment { start } = state {
        normalized[start] = b'/';
        normalized[start + 1] = b'*';
    }

    Normalized {
        bytes: normalized,
        saw_comment,
        saw_trailing_comma,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_comments_and_trailing_commas_without_touching_strings() {
        let input = br#"// leading
        {
          "url": "https://example.com/a/*literal*/", /* between fields */
          "quote": "escaped: \" // literal",
          "items": [1, 2, // final item
          ],
        } // trailing"#;

        let value: serde_json::Value = from_slice(input).unwrap();

        assert_eq!(
            value,
            json!({
                "url": "https://example.com/a/*literal*/",
                "quote": "escaped: \" // literal",
                "items": [1, 2],
            })
        );
        assert_eq!(normalize(input).bytes.len(), input.len());
    }

    #[test]
    fn strict_json_passes_through_byte_identical() {
        let input = br#"{"nested":[true,false],"text":"comma, slash // star /*"}"#;

        assert_eq!(
            normalize(input),
            Normalized {
                bytes: input.to_vec(),
                saw_comment: false,
                saw_trailing_comma: false,
            }
        );
        assert!(from_slice::<serde_json::Value>(input).is_ok());
    }

    #[test]
    fn scans_non_utf8_comment_bytes_without_lossy_conversion() {
        let input = [b'{', b'/', b'/', 0xff, b'\n', b'}'];

        assert_eq!(from_slice::<serde_json::Value>(&input).unwrap(), json!({}));
    }

    #[test]
    fn one_leading_bom_is_skipped_and_malformed_json_behind_it_still_errors() {
        let value: serde_json::Value = from_slice("\u{feff}{\"a\": 1, // c\n}".as_bytes()).unwrap();
        assert_eq!(value, json!({"a": 1}));
        assert!(from_slice::<serde_json::Value>("\u{feff}{\"a\": [1,,]}".as_bytes()).is_err());
        assert!(from_slice::<serde_json::Value>("\u{feff}\u{feff}{}".as_bytes()).is_err());
    }

    #[test]
    fn malformed_json_and_unterminated_comments_still_error() {
        for input in ["[1,,]", "{,}", "[,]", "[ /* none */ , ]", r#"{"a": [,]}"#] {
            assert!(
                from_slice::<serde_json::Value>(input.as_bytes()).is_err(),
                "{input}"
            );
        }
        assert!(from_slice::<serde_json::Value>(br#"{"value": 1} /* open"#).is_err());
        assert!(from_slice::<serde_json::Value>(br#"{"value": 1} /*"#).is_err());
    }

    #[test]
    fn comment_refusal_distinguishes_comments_trailing_commas_and_malformed_json() {
        assert_eq!(
            comment_refusal::<serde_json::Value>(b"// note\n"),
            Some(CommentRefusal::Comments)
        );
        assert_eq!(
            comment_refusal::<serde_json::Value>(b"/* note */"),
            Some(CommentRefusal::Comments)
        );
        assert_eq!(
            comment_refusal::<serde_json::Value>(br#"{"a": 1} // note"#),
            Some(CommentRefusal::Comments)
        );
        assert_eq!(
            comment_refusal::<serde_json::Value>(b"{\"a\": 1, // note\n}"),
            Some(CommentRefusal::CommentsAndTrailingCommas)
        );
        assert_eq!(comment_refusal::<serde_json::Value>(br#"{"a": 1,}"#), None);
        assert_eq!(
            comment_refusal::<serde_json::Value>(b"// note\n{\"a\": [1,,]}"),
            None
        );
    }
}
