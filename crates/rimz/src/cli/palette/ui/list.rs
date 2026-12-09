//! List region rendering across every palette mode and launch step.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

use super::{
    PaletteTheme, StyledSeg, fill_row, put_char, put_highlighted, put_str, put_styled_segments,
    put_truncated, wrap_lines,
};
use crate::cli::palette::Mode;
use crate::cli::palette::launch::{Profile, Step};
use crate::cli::palette::model::{
    Candidate, CommandGroup, Entry, ListMessageTone, MatchField, MatchHighlight, PaletteState,
};
use crate::cli::palette::score::{
    CardField, ProfileField, WhereField, WorktreeField, description_excerpt,
};

enum ListRow<'a> {
    Header {
        label: String,
        count: Option<usize>,
    },
    Blank,
    Text {
        text: String,
        muted: bool,
    },
    Agent {
        entry_idx: usize,
        card: &'a Candidate,
        highlight: Option<&'a MatchHighlight>,
    },
    Worktree {
        entry_idx: usize,
        entry: &'a Entry,
        card_count: usize,
        branch: &'a str,
    },
    Command {
        entry_idx: usize,
        entry: &'a Entry,
    },
    Profile {
        entry_idx: usize,
        profile: &'a Profile,
        highlight: Option<&'a MatchHighlight>,
    },
    Where {
        entry_idx: usize,
        entry: &'a Entry,
    },
    NewWorktree {
        label: String,
        valid: bool,
    },
}

impl ListRow<'_> {
    fn is_selected(&self, selected: usize) -> bool {
        match self {
            Self::Agent { entry_idx, .. }
            | Self::Worktree { entry_idx, .. }
            | Self::Command { entry_idx, .. }
            | Self::Profile { entry_idx, .. }
            | Self::Where { entry_idx, .. } => *entry_idx == selected,
            Self::NewWorktree { valid, .. } => *valid,
            Self::Header { .. } | Self::Blank | Self::Text { .. } => false,
        }
    }
}

pub(super) fn render_list(
    buf: &mut Buffer,
    area: Rect,
    state: &mut PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let viewport_h = usize::from(area.height);
    if viewport_h == 0 || area.width < 4 {
        return;
    }

    if let Some(message) = state.list_message() {
        let style = match message.tone {
            ListMessageTone::Muted => theme.muted(),
            ListMessageTone::Warn => theme.warn(),
            ListMessageTone::Alarm => theme.alarm(),
        };
        let content_w = usize::from(area.width).saturating_sub(3);
        for (idx, line) in wrap_lines(&message.text, content_w)
            .into_iter()
            .take(viewport_h)
            .enumerate()
        {
            put_str(
                buf,
                area.x + 2,
                area.y + idx as u16,
                area.right() - 1,
                &line,
                style,
            );
        }
        return;
    }

    if state.mode() == Mode::New && state.launch_state().is_loading() {
        return;
    }

    let content_w = usize::from(area.width).saturating_sub(3);
    let (total_rows, selected_row, first_is_header) = {
        let rows = build_rows(state, entries, content_w);
        (
            rows.len(),
            rows.iter().position(|row| row.is_selected(state.selected)),
            matches!(rows.first(), Some(ListRow::Header { .. })),
        )
    };
    state.clamp_scroll(total_rows, selected_row, viewport_h);
    if state.selected == 0
        && selected_row == Some(1)
        && first_is_header
        && viewport_h > 1
        && state.scroll == 1
    {
        state.scroll = 0;
    }

    let rows = build_rows(state, entries, content_w);
    let scroll = state.scroll;
    let has_above = scroll > 0;
    let has_below = scroll + viewport_h < total_rows;
    let gutter_x = area.right() - 1;

    for (vis_idx, row) in rows.iter().skip(scroll).take(viewport_h).enumerate() {
        let y = area.y + vis_idx as u16;
        let selected = row.is_selected(state.selected);
        render_row(buf, area, y, row, selected, theme);

        let gutter_char = if vis_idx == 0 && has_above {
            Some('↑')
        } else if vis_idx + 1 == viewport_h && has_below {
            Some('↓')
        } else {
            None
        };
        if let Some(ch) = gutter_char {
            let style = if selected {
                theme.on_selection(theme.faint())
            } else {
                theme.faint()
            };
            put_char(buf, gutter_x, y, ch, style);
        }
    }
}

fn build_rows<'a>(
    state: &'a PaletteState,
    entries: &'a [Entry],
    content_w: usize,
) -> Vec<ListRow<'a>> {
    match state.mode() {
        Mode::Cards => entries
            .iter()
            .enumerate()
            .filter_map(|(entry_idx, entry)| {
                let card = state.card_by_id(&entry.id)?;
                Some(ListRow::Agent {
                    entry_idx,
                    card,
                    highlight: entry.highlight.as_ref(),
                })
            })
            .collect(),
        Mode::Worktrees => {
            let mut rows = Vec::with_capacity(entries.len() + 1);
            rows.push(ListRow::Header {
                label: "WORKTREES".to_owned(),
                count: None,
            });
            for (entry_idx, entry) in entries.iter().enumerate() {
                let key = entry.id.strip_prefix("group:").unwrap_or(&entry.id);
                let group_cards = state.worktree_cards(key);
                let branch = group_cards
                    .first()
                    .map(|card| card.branch.as_str())
                    .unwrap_or_default();
                rows.push(ListRow::Worktree {
                    entry_idx,
                    entry,
                    card_count: group_cards.len(),
                    branch,
                });
            }
            rows
        }
        Mode::Commands => {
            let mut rows = Vec::new();
            let mut current_group: Option<CommandGroup> = None;
            for (entry_idx, entry) in entries.iter().enumerate() {
                if entry.group != current_group {
                    current_group = entry.group;
                    if let Some(group) = current_group {
                        rows.push(ListRow::Header {
                            label: command_group_header(group, state.target()),
                            count: None,
                        });
                    }
                }
                rows.push(ListRow::Command { entry_idx, entry });
            }
            rows
        }
        Mode::New => build_new_rows(state, entries, content_w),
    }
}

fn build_new_rows<'a>(
    state: &'a PaletteState,
    entries: &'a [Entry],
    content_w: usize,
) -> Vec<ListRow<'a>> {
    let Some(setup) = state.launch_setup() else {
        return Vec::new();
    };
    let Some(flow) = state.flow() else {
        let mut rows = Vec::with_capacity(entries.len() + 1);
        rows.push(ListRow::Header {
            label: "PROFILES".to_owned(),
            count: Some(entries.len()),
        });
        for (entry_idx, entry) in entries.iter().enumerate() {
            let Some(name) = entry.id.strip_prefix("profile:") else {
                continue;
            };
            let Some(profile) = setup.profiles.iter().find(|p| p.name == name) else {
                continue;
            };
            rows.push(ListRow::Profile {
                entry_idx,
                profile,
                highlight: entry.highlight.as_ref(),
            });
        }
        return rows;
    };
    match flow.step {
        Step::Where => {
            let mut rows = Vec::with_capacity(entries.len() + 1);
            rows.push(ListRow::Header {
                label: "WHERE".to_owned(),
                count: Some(entries.len()),
            });
            for (entry_idx, entry) in entries.iter().enumerate() {
                rows.push(ListRow::Where { entry_idx, entry });
            }
            rows
        }
        Step::Name => {
            let name = flow.name.trim();
            let valid = setup.name_refusal(name).is_none();
            let label = if name.is_empty() {
                "generated name from trunk".to_owned()
            } else {
                format!("{name} from trunk")
            };
            let mut rows = vec![
                ListRow::Header {
                    label: "NEW WORKTREE".to_owned(),
                    count: None,
                },
                ListRow::NewWorktree { label, valid },
            ];
            let taken = setup.taken_names(name);
            if !taken.is_empty() {
                rows.push(ListRow::Blank);
                rows.push(ListRow::Header {
                    label: "TAKEN".to_owned(),
                    count: Some(taken.len()),
                });
                for existing in taken {
                    rows.push(ListRow::Text {
                        text: existing,
                        muted: true,
                    });
                }
            }
            rows
        }
        Step::Prompt => {
            let mut rows = vec![ListRow::Header {
                label: "PROMPT".to_owned(),
                count: None,
            }];
            if !flow.prompt.trim().is_empty() {
                for line in wrap_lines(&flow.prompt, content_w) {
                    rows.push(ListRow::Text {
                        text: line,
                        muted: false,
                    });
                }
            }
            rows
        }
    }
}

fn command_group_header(group: CommandGroup, target: Option<&Candidate>) -> String {
    match group {
        CommandGroup::Target => match target {
            Some(card) if !card.kind.is_empty() => format!("FOR {} · {}", card.label, card.kind),
            Some(card) => format!("FOR {}", card.label),
            None => "FOR TARGET".to_owned(),
        },
        CommandGroup::Room => "ROOM".to_owned(),
        CommandGroup::Sidebar => "SIDEBAR".to_owned(),
        CommandGroup::EveryLiveRoom => "EVERY LIVE ROOM".to_owned(),
    }
}

fn render_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    row: &ListRow<'_>,
    selected: bool,
    theme: &PaletteTheme,
) {
    if selected {
        fill_row(buf, area.x, y, area.width, theme.selection_bg());
        put_char(buf, area.x, y, '▶', theme.selection_primary());
    }
    let content_x = area.x + 2;
    let content_w = usize::from(area.width).saturating_sub(3);
    let primary_style = if selected {
        theme.selection_primary()
    } else {
        theme.body()
    };
    let muted_style = if selected {
        theme.on_selection(theme.muted())
    } else {
        theme.muted()
    };
    let match_style = theme.match_style(selected);

    match row {
        ListRow::Blank => {}
        ListRow::Header { label, count } => {
            let count_text = count.map(|n| n.to_string());
            let right_w = count_text
                .as_deref()
                .map(|text| UnicodeWidthStr::width(text) + 1)
                .unwrap_or(0);
            let label_max = usize::from(area.width).saturating_sub(2 + right_w);
            put_truncated(buf, area.x + 1, y, label_max, label, theme.header());
            if let Some(count_text) = count_text {
                let cw = UnicodeWidthStr::width(count_text.as_str()) as u16;
                let cx = area.right().saturating_sub(2 + cw);
                put_str(buf, cx, y, area.right() - 1, &count_text, theme.faint());
            }
        }
        ListRow::Text { text, muted } => {
            let style = if *muted { theme.muted() } else { theme.body() };
            put_truncated(buf, content_x, y, content_w, text, style);
        }
        ListRow::NewWorktree { label, .. } => {
            put_truncated(buf, content_x, y, content_w, label, primary_style);
        }
        ListRow::Command { entry, .. } => {
            let indices = match entry.highlight.as_ref() {
                Some(hl) if hl.field == MatchField::Command => hl.indices.as_slice(),
                _ => &[],
            };
            put_highlighted(
                buf,
                content_x,
                y,
                content_w,
                &entry.label,
                primary_style,
                match_style,
                indices,
            );
        }
        ListRow::Agent {
            card, highlight, ..
        } => {
            render_agent_row(
                buf,
                content_x,
                area.right() - 1,
                y,
                content_w,
                card,
                *highlight,
                selected,
                primary_style,
                muted_style,
                match_style,
                theme,
            );
        }
        ListRow::Worktree {
            entry,
            card_count,
            branch,
            ..
        } => {
            render_worktree_row(
                buf,
                content_x,
                area.right() - 1,
                y,
                content_w,
                entry,
                *card_count,
                branch,
                primary_style,
                muted_style,
                match_style,
            );
        }
        ListRow::Profile {
            profile, highlight, ..
        } => {
            render_profile_row(
                buf,
                content_x,
                y,
                content_w,
                profile,
                *highlight,
                selected,
                primary_style,
                muted_style,
                match_style,
                theme,
            );
        }
        ListRow::Where { entry, .. } => {
            render_where_row(
                buf,
                content_x,
                y,
                content_w,
                entry,
                primary_style,
                muted_style,
                match_style,
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one row with pre-resolved styles"
)]
fn render_agent_row(
    buf: &mut Buffer,
    content_x: u16,
    gutter_x: u16,
    y: u16,
    content_w: usize,
    card: &Candidate,
    highlight: Option<&MatchHighlight>,
    selected: bool,
    primary_style: ratatui::style::Style,
    muted_style: ratatui::style::Style,
    match_style: ratatui::style::Style,
    theme: &PaletteTheme,
) {
    let status_w = 7.min(content_w);
    let rem = content_w.saturating_sub(status_w + 1);
    let (handle_w, kind_w, desc_w) = if rem >= 28 {
        (15, 7, rem - 24)
    } else if rem >= 23 {
        (15, 7, 0)
    } else {
        (rem, 0, 0)
    };

    let (primary_text, label_shift) = if card.pane.is_none() {
        (format!("↳ {}", card.label), 2usize)
    } else {
        (card.label.clone(), 0usize)
    };
    let label_indices: Vec<usize> = match highlight {
        Some(hl) if hl.field == MatchField::Card(CardField::Label) => {
            hl.indices.iter().map(|&idx| idx + label_shift).collect()
        }
        _ => Vec::new(),
    };
    put_highlighted(
        buf,
        content_x,
        y,
        handle_w,
        &primary_text,
        primary_style,
        match_style,
        &label_indices,
    );

    if kind_w > 0 && !card.kind.is_empty() {
        let kind_x = content_x + handle_w as u16 + 1;
        let kind_style = theme.brand(&card.kind, selected);
        let kind_indices = match highlight {
            Some(hl) if hl.field == MatchField::Card(CardField::Kind) => hl.indices.as_slice(),
            _ => &[],
        };
        put_highlighted(
            buf,
            kind_x,
            y,
            kind_w,
            &card.kind,
            kind_style,
            match_style,
            kind_indices,
        );
    }

    if desc_w > 0 {
        let desc_x = content_x + (handle_w + 1 + kind_w + 1) as u16;
        let (desc_text, desc_indices): (String, Vec<usize>) = match highlight {
            Some(hl) if hl.field == MatchField::Card(CardField::Worktree) => (
                format!("#{}", card.worktree),
                hl.indices.iter().map(|&idx| idx + 1).collect(),
            ),
            Some(hl) if hl.field == MatchField::Card(CardField::Branch) => (
                format!("branch {}", card.branch),
                hl.indices.iter().map(|&idx| idx + 7).collect(),
            ),
            Some(hl) if hl.field == MatchField::Card(CardField::Pr) => (
                card.pr.map(|n| format!("#{n}")).unwrap_or_default(),
                hl.indices.clone(),
            ),
            Some(hl) if hl.field == MatchField::Card(CardField::Name) => {
                (card.name.clone(), hl.indices.clone())
            }
            Some(hl) if hl.field == MatchField::Card(CardField::Description) => {
                (card.description.clone(), hl.indices.clone())
            }
            _ => (card.description.clone(), Vec::new()),
        };
        if !desc_text.is_empty() {
            put_highlighted(
                buf,
                desc_x,
                y,
                desc_w,
                &desc_text,
                muted_style,
                match_style,
                &desc_indices,
            );
        }
    }

    if status_w > 0 {
        let sw = UnicodeWidthStr::width(card.status.as_str()).min(status_w);
        let sx = gutter_x.saturating_sub(sw as u16);
        put_truncated(buf, sx, y, status_w, &card.status, muted_style);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one row with pre-resolved styles"
)]
fn render_worktree_row(
    buf: &mut Buffer,
    content_x: u16,
    gutter_x: u16,
    y: u16,
    content_w: usize,
    entry: &Entry,
    card_count: usize,
    branch: &str,
    primary_style: ratatui::style::Style,
    muted_style: ratatui::style::Style,
    match_style: ratatui::style::Style,
) {
    let count_text = if card_count == 1 {
        "1 card".to_owned()
    } else {
        format!("{card_count} cards")
    };
    let count_w = UnicodeWidthStr::width(count_text.as_str()).min(content_w);
    let rem = content_w.saturating_sub(count_w + 1);
    let (name_w, meta_w) = if rem >= 25 { (20, rem - 21) } else { (rem, 0) };

    let name_indices = match entry.highlight.as_ref() {
        Some(hl) if hl.field == MatchField::Worktree(WorktreeField::Label) => hl.indices.as_slice(),
        _ => &[],
    };
    put_highlighted(
        buf,
        content_x,
        y,
        name_w,
        &entry.label,
        primary_style,
        match_style,
        name_indices,
    );

    if meta_w > 0 {
        let meta_x = content_x + name_w as u16 + 1;
        let (meta_text, meta_indices): (String, Vec<usize>) = match entry.highlight.as_ref() {
            Some(hl) if hl.field == MatchField::Worktree(WorktreeField::Branch) => (
                format!("branch {branch}"),
                hl.indices.iter().map(|&idx| idx + 7).collect(),
            ),
            Some(hl) if hl.field == MatchField::Worktree(WorktreeField::Meta) => {
                (entry.meta.clone(), hl.indices.clone())
            }
            _ => (entry.meta.clone(), Vec::new()),
        };
        if !meta_text.is_empty() {
            put_highlighted(
                buf,
                meta_x,
                y,
                meta_w,
                &meta_text,
                muted_style,
                match_style,
                &meta_indices,
            );
        }
    }

    if count_w > 0 {
        let cx = gutter_x.saturating_sub(count_w as u16);
        put_truncated(buf, cx, y, count_w, &count_text, muted_style);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one row with pre-resolved styles"
)]
fn render_profile_row(
    buf: &mut Buffer,
    content_x: u16,
    y: u16,
    content_w: usize,
    profile: &Profile,
    highlight: Option<&MatchHighlight>,
    selected: bool,
    primary_style: ratatui::style::Style,
    muted_style: ratatui::style::Style,
    match_style: ratatui::style::Style,
    theme: &PaletteTheme,
) {
    let (name_w, sec_w) = if content_w >= 20 {
        (15, content_w - 16)
    } else {
        (content_w, 0)
    };
    let name_indices = match highlight {
        Some(hl) if hl.field == MatchField::Profile(ProfileField::Name) => hl.indices.as_slice(),
        _ => &[],
    };
    put_highlighted(
        buf,
        content_x,
        y,
        name_w,
        &profile.name,
        primary_style,
        match_style,
        name_indices,
    );

    if sec_w == 0 {
        return;
    }
    let sec_x = content_x + name_w as u16 + 1;
    if let Some(hl) = highlight
        && hl.field == MatchField::Profile(ProfileField::Description)
    {
        let (excerpt, adjusted) = description_excerpt(&profile.description, &hl.indices, sec_w);
        put_highlighted(
            buf,
            sec_x,
            y,
            sec_w,
            &excerpt,
            muted_style,
            match_style,
            &adjusted,
        );
        return;
    }

    let model_indices = match highlight {
        Some(hl) if hl.field == MatchField::Profile(ProfileField::Model) => hl.indices.as_slice(),
        _ => &[],
    };
    let kind_style = profile
        .brand_key()
        .map_or(muted_style, |key| theme.brand(key, selected));
    let mut segments: Vec<StyledSeg<'_>> = Vec::with_capacity(5);
    let push_sep = |segments: &mut Vec<StyledSeg<'_>>| {
        if !segments.is_empty() {
            segments.push(StyledSeg {
                text: " · ",
                style: muted_style,
                match_style: None,
                indices: &[],
            });
        }
    };
    if !profile.kind.is_empty() {
        segments.push(StyledSeg {
            text: &profile.kind,
            style: kind_style,
            match_style: None,
            indices: &[],
        });
    }
    if !profile.model.is_empty() {
        push_sep(&mut segments);
        segments.push(StyledSeg {
            text: &profile.model,
            style: muted_style,
            match_style: Some(match_style),
            indices: model_indices,
        });
    }
    if !profile.effort.is_empty() {
        push_sep(&mut segments);
        segments.push(StyledSeg {
            text: &profile.effort,
            style: muted_style,
            match_style: None,
            indices: &[],
        });
    }
    put_styled_segments(buf, sec_x, y, sec_w, &segments, muted_style);
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one row with pre-resolved styles"
)]
fn render_where_row(
    buf: &mut Buffer,
    content_x: u16,
    y: u16,
    content_w: usize,
    entry: &Entry,
    primary_style: ratatui::style::Style,
    muted_style: ratatui::style::Style,
    match_style: ratatui::style::Style,
) {
    let (place_w, detail_w) = if content_w >= 23 {
        (18, content_w - 19)
    } else {
        (content_w, 0)
    };
    let label_indices = match entry.highlight.as_ref() {
        Some(hl) if hl.field == MatchField::Where(WhereField::Label) => hl.indices.as_slice(),
        _ => &[],
    };
    put_highlighted(
        buf,
        content_x,
        y,
        place_w,
        &entry.label,
        primary_style,
        match_style,
        label_indices,
    );
    if detail_w > 0 {
        let detail_x = content_x + place_w as u16 + 1;
        let (detail_text, detail_indices): (String, Vec<usize>) = match entry.highlight.as_ref() {
            Some(hl) if hl.field == MatchField::Where(WhereField::Branch) => (
                format!("branch {}", entry.detail),
                hl.indices.iter().map(|&idx| idx + 7).collect(),
            ),
            Some(hl) if hl.field == MatchField::Where(WhereField::Detail) => {
                (entry.meta.clone(), hl.indices.clone())
            }
            _ => (entry.meta.clone(), Vec::new()),
        };
        if !detail_text.is_empty() {
            put_highlighted(
                buf,
                detail_x,
                y,
                detail_w,
                &detail_text,
                muted_style,
                match_style,
                &detail_indices,
            );
        }
    }
}
