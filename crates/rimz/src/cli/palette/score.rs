//! Fuzzy subsequence scoring, winning-field selection, and excerpt slicing.

#[cfg(test)]
use unicode_width::UnicodeWidthChar;

use super::launch::Profile;
use super::model::Candidate;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FuzzyMatch {
    pub(super) score: i64,
    pub(super) indices: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardField {
    Label,
    Name,
    Kind,
    Worktree,
    Branch,
    Pr,
    Description,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardMatch {
    pub(super) field: CardField,
    pub(super) priority: usize,
    pub(super) matched: FuzzyMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileField {
    Name,
    Model,
    Description,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProfileMatch {
    pub(super) field: ProfileField,
    pub(super) priority: usize,
    pub(super) matched: FuzzyMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorktreeField {
    Label,
    Meta,
    Branch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorktreeMatch {
    pub(super) field: WorktreeField,
    pub(super) priority: usize,
    pub(super) matched: FuzzyMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WhereField {
    Label,
    Detail,
    Branch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WhereMatch {
    pub(super) field: WhereField,
    pub(super) priority: usize,
    pub(super) matched: FuzzyMatch,
}

/// Finds the highest-scoring case-insensitive subsequence of `query` in `text`, breaking score
/// ties in favour of more contiguous matches and then earlier positions. Returned indices are
/// char offsets into `text`.
pub(super) fn fuzzy_match(query: &str, text: &str) -> Option<FuzzyMatch> {
    let q_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if q_chars.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            indices: Vec::new(),
        });
    }
    let t_chars: Vec<(usize, char)> = text
        .chars()
        .enumerate()
        .flat_map(|(orig, ch)| ch.to_lowercase().map(move |lower| (orig, lower)))
        .collect();
    if t_chars.len() < q_chars.len() {
        return None;
    }
    // Fast subsequence pre-check so non-matches return without DP allocation.
    {
        let mut cursor = t_chars.iter().map(|&(_, ch)| ch);
        for &qc in &q_chars {
            cursor.find(|&tc| tc == qc)?;
        }
    }

    let q_len = q_chars.len();
    let t_len = t_chars.len();
    // Each cell holds (score, contiguous_pairs, prev_t_index) for matching q_chars[i] at
    // t_chars[j].
    let mut prev_row: Vec<Option<(i64, usize)>> = vec![None; t_len];
    let mut parents: Vec<Vec<usize>> = vec![vec![0; t_len]; q_len];

    for (j, &(_, tc)) in t_chars.iter().enumerate() {
        if tc == q_chars[0] {
            prev_row[j] = Some((-(j as i64), 0));
        }
    }

    for (i, &qc) in q_chars.iter().enumerate().skip(1) {
        let mut cur_row: Vec<Option<(i64, usize)>> = vec![None; t_len];
        // Best (score, contiguous_pairs) and its index among prev_row[0..j-1] (non-adjacent).
        let mut best_non_adj: Option<((i64, usize), usize)> = None;
        for (j, &(_, tc)) in t_chars.iter().enumerate() {
            if j >= 2
                && let Some(val) = prev_row[j - 2]
                && best_non_adj.is_none_or(|(best, _)| val > best)
            {
                best_non_adj = Some((val, j - 2));
            }
            if tc != qc || j == 0 {
                continue;
            }
            let adj =
                prev_row[j - 1].map(|(score, contig)| ((score - j as i64 + 10, contig + 1), j - 1));
            let non_adj =
                best_non_adj.map(|((score, contig), idx)| ((score - j as i64, contig), idx));
            let chosen = match (adj, non_adj) {
                (Some(a), Some(b)) => {
                    if a.0 >= b.0 {
                        Some(a)
                    } else {
                        Some(b)
                    }
                }
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            if let Some((val, parent)) = chosen {
                cur_row[j] = Some(val);
                parents[i][j] = parent;
            }
        }
        prev_row = cur_row;
    }

    let (best_end, (score, _)) = prev_row
        .into_iter()
        .enumerate()
        .filter_map(|(j, val)| val.map(|val| (j, val)))
        .fold(None, |acc: Option<(usize, (i64, usize))>, item| match acc {
            Some(best) if best.1 >= item.1 => Some(best),
            _ => Some(item),
        })?;

    let mut positions = vec![0usize; q_len];
    let mut cursor = best_end;
    for i in (0..q_len).rev() {
        positions[i] = t_chars[cursor].0;
        if i > 0 {
            cursor = parents[i][cursor];
        }
    }
    positions.dedup();
    Some(FuzzyMatch {
        score,
        indices: positions,
    })
}

#[cfg(test)]
pub(super) fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    fuzzy_match(query, text).map(|matched| matched.score)
}

pub(super) fn score_card(query: &str, card: &Candidate) -> Option<CardMatch> {
    if query.is_empty() {
        return Some(CardMatch {
            field: CardField::Label,
            priority: 7,
            matched: FuzzyMatch {
                score: 0,
                indices: Vec::new(),
            },
        });
    }
    let pr = card
        .pr
        .map(|number| format!("#{number}"))
        .unwrap_or_default();
    let fields = [
        (CardField::Label, card.label.as_str()),
        (CardField::Name, card.name.as_str()),
        (CardField::Kind, card.kind.as_str()),
        (CardField::Worktree, card.worktree.as_str()),
        (CardField::Branch, card.branch.as_str()),
        (CardField::Pr, pr.as_str()),
        (CardField::Description, card.description.as_str()),
    ];
    fields
        .into_iter()
        .enumerate()
        .find_map(|(index, (field, text))| {
            (!text.is_empty())
                .then(|| fuzzy_match(query, text))
                .flatten()
                .map(|matched| CardMatch {
                    field,
                    priority: 7 - index,
                    matched,
                })
        })
}

pub(super) fn score_profile(query: &str, profile: &Profile) -> Option<ProfileMatch> {
    if query.is_empty() {
        return Some(ProfileMatch {
            field: ProfileField::Name,
            priority: 3,
            matched: FuzzyMatch {
                score: 0,
                indices: Vec::new(),
            },
        });
    }
    let fields = [
        (ProfileField::Name, profile.name.as_str()),
        (ProfileField::Model, profile.model.as_str()),
        (ProfileField::Description, profile.description.as_str()),
    ];
    fields
        .into_iter()
        .enumerate()
        .find_map(|(index, (field, text))| {
            (!text.is_empty())
                .then(|| fuzzy_match(query, text))
                .flatten()
                .map(|matched| ProfileMatch {
                    field,
                    priority: 3 - index,
                    matched,
                })
        })
}

pub(super) fn score_worktree(
    query: &str,
    label: &str,
    meta: &str,
    branch: &str,
) -> Option<WorktreeMatch> {
    if query.is_empty() {
        return Some(WorktreeMatch {
            field: WorktreeField::Label,
            priority: 3,
            matched: FuzzyMatch {
                score: 0,
                indices: Vec::new(),
            },
        });
    }
    let fields = [
        (WorktreeField::Label, label),
        (WorktreeField::Meta, meta),
        (WorktreeField::Branch, branch),
    ];
    fields
        .into_iter()
        .enumerate()
        .find_map(|(index, (field, text))| {
            (!text.is_empty())
                .then(|| fuzzy_match(query, text))
                .flatten()
                .map(|matched| WorktreeMatch {
                    field,
                    priority: 3 - index,
                    matched,
                })
        })
}

pub(super) fn score_where(
    query: &str,
    label: &str,
    detail: &str,
    branch: &str,
) -> Option<WhereMatch> {
    if query.is_empty() {
        return Some(WhereMatch {
            field: WhereField::Label,
            priority: 3,
            matched: FuzzyMatch {
                score: 0,
                indices: Vec::new(),
            },
        });
    }
    let fields = [
        (WhereField::Label, label),
        (WhereField::Detail, detail),
        (WhereField::Branch, branch),
    ];
    fields
        .into_iter()
        .enumerate()
        .find_map(|(index, (field, text))| {
            (!text.is_empty())
                .then(|| fuzzy_match(query, text))
                .flatten()
                .map(|matched| WhereMatch {
                    field,
                    priority: 3 - index,
                    matched,
                })
        })
}

/// Slice a description excerpt starting a few words before the first matched character so the
/// winning match is visible inside `max_width`, returning the excerpt and its adjusted char
/// indices.
#[cfg(test)]
pub(super) fn description_excerpt(
    text: &str,
    indices: &[usize],
    max_width: usize,
) -> (String, Vec<usize>) {
    let chars: Vec<char> = text.chars().collect();
    if max_width == 0 || chars.is_empty() {
        return (String::new(), Vec::new());
    }
    let start_char = if let Some(&first) = indices.first() {
        let first = first.min(chars.len() - 1);
        let candidate = walk_back_words(&chars, first, 2);
        let prefix_cols = usize::from(candidate > 0)
            + chars[candidate..first]
                .iter()
                .map(|ch| ch.width().unwrap_or(0))
                .sum::<usize>();
        if prefix_cols <= max_width.saturating_sub(4) {
            candidate
        } else {
            walk_back_cols(&chars, first, max_width / 3)
        }
    } else {
        0
    };
    let has_prefix = start_char > 0;
    let total_tail_width: usize = chars[start_char..]
        .iter()
        .map(|ch| ch.width().unwrap_or(0))
        .sum();
    let fits_whole = usize::from(has_prefix) + total_tail_width <= max_width;

    let mut out = String::new();
    let mut used = 0usize;
    let mut offset = 0usize;
    if has_prefix {
        out.push('…');
        used += 1;
        offset = 1;
    }
    let limit = if fits_whole {
        max_width
    } else {
        max_width.saturating_sub(1)
    };
    let mut kept_end = start_char;
    for (idx, &ch) in chars.iter().enumerate().skip(start_char) {
        let ch_width = ch.width().unwrap_or(0);
        if used + ch_width > limit {
            break;
        }
        out.push(ch);
        used += ch_width;
        kept_end = idx + 1;
    }
    if !fits_whole && max_width > usize::from(has_prefix) {
        out.push('…');
    }
    let adjusted = indices
        .iter()
        .copied()
        .filter(|&idx| idx >= start_char && idx < kept_end)
        .map(|idx| offset + (idx - start_char))
        .collect();
    (out, adjusted)
}

#[cfg(test)]
fn walk_back_words(chars: &[char], from: usize, words: usize) -> usize {
    let mut pos = from;
    while pos > 0 && !chars[pos - 1].is_whitespace() {
        pos -= 1;
    }
    for _ in 0..words {
        let mut cursor = pos;
        while cursor > 0 && chars[cursor - 1].is_whitespace() {
            cursor -= 1;
        }
        if cursor == 0 {
            return 0;
        }
        while cursor > 0 && !chars[cursor - 1].is_whitespace() {
            cursor -= 1;
        }
        pos = cursor;
    }
    pos
}

#[cfg(test)]
fn walk_back_cols(chars: &[char], from: usize, max_cols: usize) -> usize {
    let mut pos = from;
    let mut cols = 0usize;
    while pos > 0 {
        let ch_width = chars[pos - 1].width().unwrap_or(0);
        if cols + ch_width > max_cols {
            break;
        }
        cols += ch_width;
        pos -= 1;
    }
    pos
}
