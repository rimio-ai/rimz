//! Class-aware fuzzy matching, winning-field selection, and excerpt slicing.

use rimz::agents::{ModelCatalog, ModelEntry};
use unicode_width::UnicodeWidthChar;

use super::launch::{Profile, RecentDisplay, RecentRow, Team, recent_model_aliases};
use super::model::{Candidate, ClosedRow};

/// Match quality tier: word-boundary contiguous hits outrank mid-word contiguous hits, which
/// outrank scattered subsequences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MatchClass {
    Scattered,
    Contiguous,
    WordHit,
}

/// Whether a searchable field accepts scattered subsequences (`Identity`) or requires a
/// contiguous run (`Prose`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldKind {
    Identity,
    Prose,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FuzzyMatch {
    pub(super) class: MatchClass,
    pub(super) score: i64,
    pub(super) indices: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FieldMatch<F> {
    pub(super) field: F,
    pub(super) priority: usize,
    pub(super) matched: FuzzyMatch,
}

impl<F> FieldMatch<F> {
    pub(super) fn rank(&self) -> (MatchClass, usize, i64) {
        (self.matched.class, self.priority, self.matched.score)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FieldHit<F> {
    pub(super) field: F,
    pub(super) indices: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum AgentRank {
    Tokens {
        worst_class: MatchClass,
        worst_priority: usize,
    },
    Whole {
        class: MatchClass,
        priority: usize,
        score: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AgentMatch<F> {
    pub(super) rank: AgentRank,
    pub(super) hits: Vec<FieldHit<F>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardField {
    Label,
    Address,
    Name,
    Kind,
    Worktree,
    Team,
    Role,
    Branch,
    Pr,
    RowDescription,
    Description,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClosedField {
    Handle,
    Address,
    Kind,
    Worktree,
    Team,
    Role,
    Branch,
    Description,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileField {
    Name,
    Model,
    ModelAlias,
    Description,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TeamField {
    Name,
    Role(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecentField {
    Profile,
    Model,
    ModelAlias,
    Extra(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorktreeScopeField {
    Label,
    Branch,
    Pr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModelField {
    Name,
    Id,
    Alias(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WhereField {
    Name,
    Branch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OptionField {
    Label,
    Detail,
}

/// Matches `query` against an identity field (word hit, then contiguous, then scattered).
pub(super) fn fuzzy_match(query: &str, text: &str) -> Option<FuzzyMatch> {
    match_field(query, text, FieldKind::Identity)
}

/// Finds the highest-class, highest-scoring case-insensitive match of `query` in `text`.
///
/// Word-boundary contiguous runs win over mid-word contiguous runs, which win over scattered
/// subsequences. Prose fields reject scattered matches. Returned indices are char offsets into
/// `text`.
pub(super) fn match_field(query: &str, text: &str, kind: FieldKind) -> Option<FuzzyMatch> {
    let q_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if q_chars.is_empty() {
        return Some(FuzzyMatch {
            class: MatchClass::WordHit,
            score: 0,
            indices: Vec::new(),
        });
    }
    let orig_chars: Vec<char> = text.chars().collect();
    let t_chars: Vec<(usize, char)> = orig_chars
        .iter()
        .enumerate()
        .flat_map(|(orig, &ch)| ch.to_lowercase().map(move |lower| (orig, lower)))
        .collect();
    if t_chars.len() < q_chars.len() {
        return None;
    }

    let q_len = q_chars.len();
    let mut first_contiguous: Option<usize> = None;
    for start in 0..=t_chars.len() - q_len {
        if t_chars[start..start + q_len]
            .iter()
            .zip(&q_chars)
            .all(|(&(_, tc), &qc)| tc == qc)
        {
            if is_word_boundary(&orig_chars, &t_chars, start) {
                return Some(contiguous_match(
                    &t_chars,
                    start,
                    q_len,
                    MatchClass::WordHit,
                ));
            }
            if first_contiguous.is_none() {
                first_contiguous = Some(start);
            }
        }
    }
    if let Some(start) = first_contiguous {
        return Some(contiguous_match(
            &t_chars,
            start,
            q_len,
            MatchClass::Contiguous,
        ));
    }

    if kind == FieldKind::Prose {
        return None;
    }
    scattered_match(&q_chars, &t_chars)
}

fn is_word_boundary(orig_chars: &[char], t_chars: &[(usize, char)], start: usize) -> bool {
    if start == 0 {
        return true;
    }
    let orig_idx = t_chars[start].0;
    if orig_idx == t_chars[start - 1].0 {
        return false;
    }
    let prev = orig_chars[orig_idx - 1];
    prev.is_whitespace() || matches!(prev, '-' | '_' | '/' | '.' | '@' | '#')
}

fn contiguous_match(
    t_chars: &[(usize, char)],
    start: usize,
    q_len: usize,
    class: MatchClass,
) -> FuzzyMatch {
    let pos_sum: i64 = (start..start + q_len).map(|j| j as i64).sum();
    let score = -pos_sum + 10 * (q_len.saturating_sub(1) as i64);
    let mut indices: Vec<usize> = t_chars[start..start + q_len]
        .iter()
        .map(|&(orig, _)| orig)
        .collect();
    indices.dedup();
    FuzzyMatch {
        class,
        score,
        indices,
    }
}

fn scattered_match(q_chars: &[char], t_chars: &[(usize, char)]) -> Option<FuzzyMatch> {
    // Fast subsequence pre-check so non-matches return without DP allocation.
    {
        let mut cursor = t_chars.iter().map(|&(_, ch)| ch);
        for &qc in q_chars {
            cursor.find(|&tc| tc == qc)?;
        }
    }

    let q_len = q_chars.len();
    let t_len = t_chars.len();
    // Each cell holds (score, contiguous_pairs) for matching q_chars[i] at t_chars[j].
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
        class: MatchClass::Scattered,
        score,
        indices: positions,
    })
}

#[cfg(test)]
pub(super) fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    fuzzy_match(query, text).map(|matched| matched.score)
}

/// Scores a row's fields in priority order (earlier entries have higher priority) and returns the
/// winning field decided by match class first, then field priority, then score.
fn score_fields<F: Copy>(query: &str, fields: &[(F, FieldKind, &str)]) -> Option<FieldMatch<F>> {
    let &(first_field, _, _) = fields.first()?;
    let count = fields.len();
    if query.is_empty() {
        return Some(FieldMatch {
            field: first_field,
            priority: count,
            matched: FuzzyMatch {
                class: MatchClass::WordHit,
                score: 0,
                indices: Vec::new(),
            },
        });
    }
    fields
        .iter()
        .enumerate()
        .filter_map(|(index, &(field, kind, text))| {
            if text.is_empty() {
                return None;
            }
            let matched = match_field(query, text, kind)?;
            Some(FieldMatch {
                field,
                priority: count - index,
                matched,
            })
        })
        .max_by_key(FieldMatch::rank)
}

fn score_agent_fields<F: Copy>(
    query: &str,
    fields: &[(F, FieldKind, &str)],
) -> Option<AgentMatch<F>> {
    if let Some(whole) = score_fields(query, fields) {
        let hits = if whole.matched.indices.is_empty() {
            Vec::new()
        } else {
            vec![FieldHit {
                field: whole.field,
                indices: whole.matched.indices,
            }]
        };
        return Some(AgentMatch {
            rank: AgentRank::Whole {
                class: whole.matched.class,
                priority: whole.priority,
                score: whole.matched.score,
            },
            hits,
        });
    }
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let count = fields.len();
    let mut worst_token: Option<(MatchClass, usize)> = None;
    let mut per_field: Vec<Vec<usize>> = vec![Vec::new(); count];
    for token in tokens {
        let (field_idx, matched) = fields
            .iter()
            .enumerate()
            .filter_map(|(index, &(_, _, text))| {
                if text.is_empty() {
                    return None;
                }
                let matched = match_field(token, text, FieldKind::Prose)?;
                Some((index, count - index, matched))
            })
            .max_by_key(|&(_, priority, ref matched)| (matched.class, priority, matched.score))
            .map(|(index, _, matched)| (index, matched))?;
        let token_rank = (matched.class, count - field_idx);
        worst_token = Some(match worst_token {
            Some(existing) => existing.min(token_rank),
            None => token_rank,
        });
        per_field[field_idx].extend(matched.indices);
    }
    let (worst_class, worst_priority) = worst_token?;
    let mut hits = Vec::new();
    for (index, mut indices) in per_field.into_iter().enumerate() {
        if indices.is_empty() {
            continue;
        }
        indices.sort_unstable();
        indices.dedup();
        hits.push(FieldHit {
            field: fields[index].0,
            indices,
        });
    }
    Some(AgentMatch {
        rank: AgentRank::Tokens {
            worst_class,
            worst_priority,
        },
        hits,
    })
}

pub(super) fn score_card(query: &str, card: &Candidate) -> Option<AgentMatch<CardField>> {
    let pr = card
        .pr
        .map(|number| format!("#{number}"))
        .unwrap_or_default();
    let team = card.team.as_deref().unwrap_or("");
    let role = card.role.as_deref().unwrap_or("");
    let row_desc = if card.row_description == card.description {
        ""
    } else {
        card.row_description.as_str()
    };
    score_agent_fields(
        query,
        &[
            (CardField::Label, FieldKind::Identity, card.label.as_str()),
            (
                CardField::Address,
                FieldKind::Identity,
                card.target.as_str(),
            ),
            (CardField::Name, FieldKind::Identity, card.name.as_str()),
            (CardField::Kind, FieldKind::Identity, card.kind.as_str()),
            (
                CardField::Worktree,
                FieldKind::Identity,
                card.worktree.as_str(),
            ),
            (CardField::Team, FieldKind::Identity, team),
            (CardField::Role, FieldKind::Identity, role),
            (CardField::Branch, FieldKind::Identity, card.branch.as_str()),
            (CardField::Pr, FieldKind::Identity, pr.as_str()),
            (CardField::RowDescription, FieldKind::Prose, row_desc),
            (
                CardField::Description,
                FieldKind::Prose,
                card.description.as_str(),
            ),
        ],
    )
}

pub(super) fn score_closed(
    query: &str,
    row: &ClosedRow,
    base_handle: &str,
    address: &str,
) -> Option<AgentMatch<ClosedField>> {
    score_agent_fields(
        query,
        &[
            (ClosedField::Handle, FieldKind::Identity, base_handle),
            (ClosedField::Address, FieldKind::Identity, address),
            (
                ClosedField::Kind,
                FieldKind::Identity,
                row.agent.kind.as_str(),
            ),
            (
                ClosedField::Worktree,
                FieldKind::Identity,
                row.agent.worktree.as_deref().unwrap_or(""),
            ),
            (
                ClosedField::Team,
                FieldKind::Identity,
                row.agent.team.as_deref().unwrap_or(""),
            ),
            (
                ClosedField::Role,
                FieldKind::Identity,
                row.agent.role.as_deref().unwrap_or(""),
            ),
            (
                ClosedField::Branch,
                FieldKind::Identity,
                row.agent.branch.as_deref().unwrap_or(""),
            ),
            (
                ClosedField::Description,
                FieldKind::Prose,
                row.agent.description.as_deref().unwrap_or(""),
            ),
        ],
    )
}

fn best_identity_match<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = (usize, &'a str)>,
) -> (usize, &'a str) {
    if query.is_empty() {
        return (0, "");
    }
    candidates
        .into_iter()
        .filter(|(_, text)| !text.is_empty())
        .filter_map(|(idx, text)| {
            let matched = match_field(query, text, FieldKind::Identity)?;
            Some(((matched.class, matched.score), (idx, text)))
        })
        .max_by_key(|(rank, _)| *rank)
        .map_or((0, ""), |(_, hit)| hit)
}

pub(super) fn score_profile(
    query: &str,
    profile: &Profile,
    catalog: &ModelCatalog,
) -> Option<FieldMatch<ProfileField>> {
    let display_model = profile.display_model(catalog);
    let aliases = profile.model_aliases(catalog);
    let (_, best_alias) = best_identity_match(query, aliases.into_iter().enumerate());
    score_fields(
        query,
        &[
            (
                ProfileField::Name,
                FieldKind::Identity,
                profile.name.as_str(),
            ),
            (
                ProfileField::Model,
                FieldKind::Identity,
                display_model.as_ref(),
            ),
            (ProfileField::ModelAlias, FieldKind::Identity, best_alias),
            (
                ProfileField::Description,
                FieldKind::Prose,
                profile.description.as_str(),
            ),
        ],
    )
}

pub(super) fn score_team(query: &str, team: &Team) -> Option<FieldMatch<TeamField>> {
    let (best_role_idx, best_role_text) = best_identity_match(
        query,
        team.seats
            .iter()
            .enumerate()
            .map(|(idx, seat)| (idx, seat.role.as_str())),
    );
    score_fields(
        query,
        &[
            (TeamField::Name, FieldKind::Identity, team.name.as_str()),
            (
                TeamField::Role(best_role_idx),
                FieldKind::Identity,
                best_role_text,
            ),
        ],
    )
}

pub(super) fn score_recent(
    query: &str,
    row: &RecentRow,
    profile: &Profile,
    display: &RecentDisplay,
    catalog: &ModelCatalog,
) -> Option<FieldMatch<RecentField>> {
    let aliases = recent_model_aliases(row, profile, &display.model, catalog);
    let (_, best_alias) = best_identity_match(query, aliases.into_iter().enumerate());
    let (best_extra_idx, best_extra_text) = best_identity_match(
        query,
        display
            .extras
            .iter()
            .enumerate()
            .map(|(idx, extra)| (idx, extra.text.as_str())),
    );
    score_fields(
        query,
        &[
            (
                RecentField::Profile,
                FieldKind::Identity,
                profile.name.as_str(),
            ),
            (
                RecentField::Model,
                FieldKind::Identity,
                display.model.as_str(),
            ),
            (RecentField::ModelAlias, FieldKind::Identity, best_alias),
            (
                RecentField::Extra(best_extra_idx),
                FieldKind::Identity,
                best_extra_text,
            ),
        ],
    )
}

pub(super) fn score_worktree_scope(
    query: &str,
    label: &str,
    branch: &str,
    pr: Option<u64>,
) -> Option<FieldMatch<WorktreeScopeField>> {
    let pr_text = pr.map(|number| format!("#{number}")).unwrap_or_default();
    score_fields(
        query,
        &[
            (WorktreeScopeField::Label, FieldKind::Identity, label),
            (WorktreeScopeField::Branch, FieldKind::Identity, branch),
            (
                WorktreeScopeField::Pr,
                FieldKind::Identity,
                pr_text.as_str(),
            ),
        ],
    )
}

pub(super) fn score_model(query: &str, entry: &ModelEntry) -> Option<FieldMatch<ModelField>> {
    let id = entry.id.as_deref().unwrap_or("");
    let (best_alias_idx, best_alias_text) = best_identity_match(
        query,
        entry
            .aliases
            .iter()
            .enumerate()
            .filter(|(_, alias)| alias.as_str() != id && alias.as_str() != entry.name)
            .map(|(idx, alias)| (idx, alias.as_str())),
    );
    score_fields(
        query,
        &[
            (ModelField::Name, FieldKind::Identity, entry.name.as_str()),
            (ModelField::Id, FieldKind::Identity, id),
            (
                ModelField::Alias(best_alias_idx),
                FieldKind::Identity,
                best_alias_text,
            ),
        ],
    )
}

pub(super) fn score_where(query: &str, name: &str, branch: &str) -> Option<FieldMatch<WhereField>> {
    score_fields(
        query,
        &[
            (WhereField::Name, FieldKind::Identity, name),
            (WhereField::Branch, FieldKind::Identity, branch),
        ],
    )
}

pub(super) fn score_option(
    query: &str,
    label: &str,
    detail: &str,
) -> Option<FieldMatch<OptionField>> {
    score_fields(
        query,
        &[
            (OptionField::Label, FieldKind::Identity, label),
            (OptionField::Detail, FieldKind::Prose, detail),
        ],
    )
}

/// Slice a description excerpt starting a few words before the first matched character so the
/// winning match is visible inside `max_width`, returning the excerpt and its adjusted char
/// indices.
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
