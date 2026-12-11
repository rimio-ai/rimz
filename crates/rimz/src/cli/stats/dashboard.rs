use super::fmt::*;
use super::panel::PanelGlyphs;
use super::panel::{display_width, ellipsize, header_lines, pad_left, pad_to};
use super::*;
use rimz::harness::assist_log::AssistRecord;
use rimz::theme::fmt::{active_duration, group_thousands};
use std::collections::BTreeSet;

const CHART_GUTTER: usize = 8;
const PAIR_MIN_WIDTH: usize = 100;
const PAIR_GAP: usize = 3;

#[derive(Clone, Copy)]
enum Wordmark {
    Big,
    Line,
}

#[derive(Clone, Copy)]
struct Fit {
    wordmark: Wordmark,
    heatmap: bool,
    title_blank: bool,
    compact_assists: bool,
    plot_height: usize,
    models_limit: usize,
    teams_limit: usize,
    providers_limit: usize,
    profiles_limit: usize,
    show_profiles: bool,
    show_teams_providers: bool,
}

const fn ladder() -> [Fit; 14] {
    let s0 = Fit {
        wordmark: Wordmark::Big,
        heatmap: true,
        title_blank: true,
        compact_assists: false,
        plot_height: 7,
        models_limit: 7,
        teams_limit: 4,
        providers_limit: 3,
        profiles_limit: 4,
        show_profiles: true,
        show_teams_providers: true,
    };
    let s1 = Fit {
        compact_assists: true,
        ..s0
    };
    let s2 = Fit {
        title_blank: false,
        ..s1
    };
    let s3 = Fit {
        profiles_limit: 3,
        ..s2
    };
    let s4 = Fit {
        teams_limit: 3,
        ..s3
    };
    let s5 = Fit {
        profiles_limit: 2,
        ..s4
    };
    let s6 = Fit {
        teams_limit: 2,
        providers_limit: 2,
        ..s5
    };
    let s7 = Fit {
        models_limit: 4,
        ..s6
    };
    let s8 = Fit {
        plot_height: 4,
        ..s7
    };
    let s9 = Fit {
        plot_height: 2,
        ..s8
    };
    let s10 = Fit {
        wordmark: Wordmark::Line,
        ..s9
    };
    let s11 = Fit {
        heatmap: false,
        ..s10
    };
    let s12 = Fit {
        show_profiles: false,
        ..s11
    };
    let s13 = Fit {
        show_teams_providers: false,
        ..s12
    };
    [s0, s1, s2, s3, s4, s5, s6, s7, s8, s9, s10, s11, s12, s13]
}

const LADDER: [Fit; 14] = ladder();

#[derive(Default)]
pub(super) struct TabAssists {
    pub(super) tabs: [assists::AssistRollup; 4],
    pub(super) earliest: Option<Timestamp>,
    pub(super) starts: [Option<Timestamp>; 4],
}

impl TabAssists {
    pub(super) fn window_starts(now: Timestamp, timezone: &str) -> [Option<Timestamp>; 4] {
        Window::TABS.map(|window| window.assist_since(now, timezone))
    }

    pub(super) fn from_records(records: &[AssistRecord], starts: [Option<Timestamp>; 4]) -> Self {
        let offsets = starts.map(|start| {
            records.partition_point(|record| start.is_some_and(|start| record.at < start))
        });
        let base = offsets.into_iter().min().unwrap_or(records.len());
        let events = records[base..]
            .iter()
            .cloned()
            .map(assists::AssistEvent::from_record)
            .collect::<Vec<_>>();
        Self {
            earliest: records.first().map(|record| record.at),
            starts,
            tabs: offsets.map(|offset| {
                assists::AssistRollup::from_newest_first(events[offset - base..].iter().rev())
            }),
        }
    }
}

pub(super) struct Dashboard<'a> {
    pub(super) stats: &'a Stats,
    pub(super) assists: &'a TabAssists,
    pub(super) today: i64,
    pub(super) dollars: bool,
    pub(super) glyphs: &'a PanelGlyphs,
    pub(super) hold: bool,
    pub(super) color: bool,
}

pub(super) struct Frame {
    pub(super) text: String,
    pub(super) tab_hits: Vec<TabHit>,
    #[cfg(test)]
    pub(super) step: usize,
}

pub(super) struct TabHit {
    pub(super) window: Window,
    pub(super) row: usize,
    pub(super) columns: std::ops::Range<usize>,
}

struct ModelStyles<'a> {
    named: BTreeMap<&'a str, render::palette::ModelStyle>,
    other: render::palette::ModelStyle,
}

impl ModelStyles<'_> {
    fn get(&self, id: Option<&str>) -> render::palette::ModelStyle {
        id.and_then(|id| self.named.get(id))
            .copied()
            .unwrap_or(self.other)
    }
}

impl Dashboard<'_> {
    pub(super) fn frame(&self, active: Window, cols: usize, rows: Option<usize>) -> Frame {
        let width = cols.min(113);
        let models = self.model_styles();
        // The heatmap is tab-independent, so build it once per frame outside the fit search.
        let heatmap = self.heatmap(width);
        let (step, tallest) = rows.map_or((0, 0), |rows| {
            (0..LADDER.len())
                .find_map(|step| {
                    let mut tallest = 0;
                    for tab in Window::TABS {
                        let height = self
                            .lines(tab, width, LADDER[step], &models, &heatmap)
                            .0
                            .len();
                        if height > rows {
                            return None;
                        }
                        tallest = tallest.max(height);
                    }
                    Some((step, tallest))
                })
                .unwrap_or((LADDER.len() - 1, rows))
        });
        let margin = " ".repeat(cols.saturating_sub(width) / 2);
        let (mut lines, mut tab_hits) = self.lines(active, width, LADDER[step], &models, &heatmap);
        if let Some(rows) = rows {
            if lines.len() > rows {
                let hint = lines.pop();
                lines.truncate(rows.saturating_sub(1));
                while lines.last().is_some_and(String::is_empty) {
                    lines.pop();
                }
                tab_hits.retain(|hit| hit.row < lines.len());
                if rows > 0 {
                    lines.extend(hint);
                }
            }
            let padding = rows.saturating_sub(tallest) / 2;
            lines.splice(0..0, std::iter::repeat_n(String::new(), padding));
            for hit in &mut tab_hits {
                hit.row += padding;
            }
        }
        tab_hits.retain_mut(|hit| {
            hit.columns.end = hit.columns.end.min(width);
            if hit.columns.start >= hit.columns.end {
                return false;
            }
            hit.columns.start += margin.len();
            hit.columns.end += margin.len();
            true
        });
        let text = lines
            .into_iter()
            .map(|line| {
                if line.is_empty() {
                    return line;
                }
                format!("{margin}{}", clip(&line, width))
            })
            .collect::<Vec<_>>()
            .join("\n");
        Frame {
            text,
            tab_hits,
            #[cfg(test)]
            step,
        }
    }

    fn lines(
        &self,
        active: Window,
        width: usize,
        fit: Fit,
        styles: &ModelStyles<'_>,
        heatmap: &[String],
    ) -> (Vec<String>, Vec<TabHit>) {
        let mut lines = Vec::new();
        let hint = render::paint(
            render::palette::muted(),
            if self.hold {
                "←/→ range · t/w/m/y jump · r reload"
            } else {
                "←/→ range · t/w/m/y jump · r reload · q quit"
            },
        );
        match fit.wordmark {
            Wordmark::Big => lines.extend(header_lines(width).into_iter().skip(1)),
            Wordmark::Line => {
                let text = format!("RimZ · {TAGLINE}");
                lines.push(panel::center(
                    &render::paint(render::palette::logo(), &text),
                    display_width(&text),
                    width,
                ));
            }
        }
        let role_rows = [RoleView::Agents, RoleView::Subagents, RoleView::Teams]
            .map(|view| view.rows(self.stats, active));
        if self.stats.by_day.is_empty()
            && role_rows
                .iter()
                .flat_map(|rows| rows.values())
                .all(|row| !row.has_usage())
        {
            let mut copy_lines = Vec::new();
            for copy in [
                "No agent sessions recorded on this machine yet.",
                "Spend appears here after your first agent session; rimz stats reads it from each agent's own session files.",
            ] {
                copy_lines.extend(render::wrap_words(copy, width));
            }
            section(&mut lines, copy_lines);
            self.push_footer(&mut lines, active, width, fit.compact_assists, hint);
            return (lines, Vec::new());
        }
        if fit.heatmap {
            let mut block = heatmap.to_vec();
            if fit.title_blank && !block.is_empty() {
                block.insert(1, String::new());
            }
            section(&mut lines, block);
        }
        let tab_labels = Window::TABS.map(|tab| {
            format!(
                "{} {}",
                tab.label(),
                fmt_usd(tab.select(&self.stats.total).usd)
            )
        });
        let full_rail_width = tab_labels
            .iter()
            .map(|label| display_width(label))
            .sum::<usize>()
            + 3 * display_width("  ·  ")
            + 4;
        let mut rail = String::new();
        let mut tab_hits = Vec::with_capacity(Window::TABS.len());
        for (tab, label) in Window::TABS.into_iter().zip(tab_labels) {
            if !rail.is_empty() {
                rail.push_str(&render::paint(render::palette::muted(), "  ·  "));
            }
            let start = display_width(&rail);
            let label = if tab == active {
                render::paint(render::palette::accent().bold(), &format!("[ {label} ]"))
            } else if full_rail_width > width {
                render::paint(render::palette::body(), tab.label())
            } else {
                render::paint(render::palette::body(), &label)
            };
            rail.push_str(&label);
            tab_hits.push(TabHit {
                window: tab,
                row: 0,
                columns: start..display_width(&rail),
            });
        }
        section(&mut lines, vec![rail]);
        for hit in &mut tab_hits {
            hit.row = lines.len() - 1;
        }
        let models = self.model_rows(active, fit.models_limit);
        section(
            &mut lines,
            self.chart_lines(
                active,
                width,
                fit.plot_height,
                fit.title_blank,
                &models,
                styles,
            ),
        );
        section(&mut lines, self.model_lines(&models, active, width, styles));
        let split = pair_widths(width);
        let [agents_rows, subagents_rows, teams_rows] = role_rows;
        let roles_since = self.roles_since(active);
        let teams_shown =
            fit.show_teams_providers && teams_rows.values().any(|row| row.spend.usd > 0.0);
        if fit.show_teams_providers {
            let team_rows = if teams_shown {
                fold(teams_rows.into_iter().collect(), fit.teams_limit, true)
            } else {
                Vec::new()
            };
            let provider_rows = fold(
                self.stats
                    .by_provider
                    .iter()
                    .map(|(kind, tally)| {
                        (
                            kind.clone(),
                            RoleWindow {
                                spend: active.select(tally),
                                ..Default::default()
                            },
                        )
                    })
                    .collect(),
                fit.providers_limit,
                true,
            );
            let (teams_width, providers_width) = band_widths(
                width,
                split,
                !team_rows.is_empty(),
                !provider_rows.is_empty(),
            );
            section(
                &mut lines,
                pair(
                    self.team_lines(&team_rows, teams_width, roles_since.as_deref()),
                    self.provider_lines(&provider_rows, active, providers_width),
                    split,
                ),
            );
        }
        if fit.show_profiles {
            let agents = fold(agents_rows.into_iter().collect(), fit.profiles_limit, true);
            let subagents = fold(
                subagents_rows.into_iter().collect(),
                fit.profiles_limit,
                true,
            );
            let no_owner = self.stats.visible_no_owner(active);
            let agents_drawn = !agents.is_empty() || no_owner.is_some();
            let (agents_width, subagents_width) =
                band_widths(width, split, agents_drawn, !subagents.is_empty());
            let agents_since = if teams_shown {
                None
            } else {
                roles_since.as_deref()
            };
            let subagents_since = if teams_shown || agents_drawn {
                None
            } else {
                roles_since.as_deref()
            };
            section(
                &mut lines,
                pair(
                    self.profile_lines(
                        RoleView::Agents,
                        &agents,
                        no_owner,
                        agents_width,
                        render::palette::meta(),
                        agents_since,
                    ),
                    self.profile_lines(
                        RoleView::Subagents,
                        &subagents,
                        None,
                        subagents_width,
                        render::palette::cool(),
                        subagents_since,
                    ),
                    split,
                ),
            );
        }
        self.push_footer(&mut lines, active, width, fit.compact_assists, hint);
        (lines, tab_hits)
    }

    fn roles_since(&self, active: Window) -> Option<String> {
        let since = self.stats.recorded_since()?;
        let start = active.assist_since(self.stats.as_of().timestamp(), &self.stats.timezone)?;
        (start < since.timestamp()).then(|| format!(" · roles since {}", since.strftime("%b %d")))
    }

    fn push_footer(
        &self,
        lines: &mut Vec<String>,
        active: Window,
        width: usize,
        compact: bool,
        hint: String,
    ) {
        let assists = self.assist_lines(active, width, compact);
        if compact
            && let [one_line] = assists.as_slice()
            && display_width(one_line) + 2 + display_width(&hint) <= width
        {
            let combined = format!(
                "{}{hint}",
                pad_to(one_line, width.saturating_sub(display_width(&hint)))
            );
            section(lines, vec![combined]);
            return;
        }
        section(lines, assists);
        section(lines, vec![hint]);
    }

    fn model_styles(&self) -> ModelStyles<'_> {
        let named = Window::TABS.map(|tab| {
            self.model_rows(tab, 7)
                .into_iter()
                .filter_map(|row| row.key)
                .collect::<BTreeSet<_>>()
        });
        let mut models = self
            .stats
            .by_model
            .iter()
            .filter(|(id, _)| named.iter().any(|group| group.contains(*id)))
            .collect::<Vec<_>>();
        models.sort_by(|(a_id, a), (b_id, b)| {
            b.tally
                .month
                .usd
                .total_cmp(&a.tally.month.usd)
                .then_with(|| b.tally.year.usd.total_cmp(&a.tally.year.usd))
                .then_with(|| a_id.cmp(b_id))
        });
        let kinds = models
            .iter()
            .map(|(_, model)| model.kind.as_str())
            .collect::<Vec<_>>();
        let (styles, other) = render::palette::model_styles(&kinds, |left, right| {
            named
                .iter()
                .any(|group| group.contains(models[left].0) && group.contains(models[right].0))
        });
        ModelStyles {
            named: models
                .into_iter()
                .map(|(id, _)| id.as_str())
                .zip(styles)
                .collect(),
            other,
        }
    }

    fn model_rows(&self, active: Window, limit: usize) -> Vec<Row> {
        fold(
            self.stats
                .by_model
                .iter()
                .map(|(id, model)| {
                    (
                        id.clone(),
                        RoleWindow {
                            spend: active.select(&model.tally),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            limit,
            true,
        )
    }

    fn model_lines(
        &self,
        rows: &[Row],
        active: Window,
        width: usize,
        styles: &ModelStyles<'_>,
    ) -> Vec<String> {
        if rows.is_empty() {
            return Vec::new();
        }
        let show_rate = rows
            .iter()
            .any(|row| row.key.is_some() && row.value.spend.tokens_per_sec().is_some());
        let columns = SpendColumns::fixed(
            rows,
            width
                .saturating_sub(if show_rate { 63 } else { 51 })
                .min(48),
        );
        let mut lines = vec![format!(
            "{}{}{}{}",
            pad_to(
                &render::paint(title_style(), "Models"),
                columns.prefix_width() + 5
            ),
            pad_left("HIT", 13),
            if show_rate {
                pad_left("TOK/S", 12)
            } else {
                String::new()
            },
            pad_left("TOKENS", 8),
        )];
        let total = active.select(&self.stats.total).usd;
        for row in rows {
            let style = styles.get(row.key.as_deref()).mark;
            let name = row.key.as_deref().map_or_else(
                || "Other".into(),
                |id| {
                    model_name(
                        id,
                        self.stats.by_model.get(id).map(|model| model.kind.as_str()),
                    )
                },
            );
            let rate = if row.key.is_none() {
                "–".into()
            } else {
                row.value
                    .spend
                    .tokens_per_sec()
                    .map_or_else(|| "–".into(), |rate| rate.to_string())
            };
            let cache_hit = hit(&row.value.spend, row.key.is_some());
            let metrics = format!(
                "{}{}{}",
                pad_left(&cache_hit, 13),
                if show_rate {
                    pad_left(&rate, 12)
                } else {
                    String::new()
                },
                pad_left(
                    &row_units(row, &fmt_tokens(row.value.spend.display_tokens())),
                    8
                )
            );
            lines.push(self.spend_row(
                &name,
                row,
                columns,
                BarMark::Block(style),
                Some(total),
                &metrics,
            ));
        }
        lines
    }

    fn profile_lines(
        &self,
        role: RoleView,
        rows: &[Row],
        no_owner: Option<f64>,
        width: usize,
        style: anstyle::Style,
        roles_since: Option<&str>,
    ) -> Vec<String> {
        if rows.is_empty() && no_owner.is_none() {
            return Vec::new();
        }
        let total = rows.iter().map(|row| row.value.spend.usd).sum();
        let mut header = format!(
            "{} {}",
            render::paint(title_style(), role.label()),
            fmt_usd(total)
        );
        if let Some(no_owner) = no_owner {
            header.push_str(&render::paint(
                render::palette::muted(),
                &format!(" · no owner {}", fmt_usd(no_owner)),
            ));
        }
        if let Some(clause) = roles_since
            && display_width(&header) + display_width(clause) <= width
        {
            header.push_str(&render::paint(render::palette::muted(), clause));
        }
        let mut lines = vec![header];
        if !rows.is_empty() {
            let columns = SpendColumns::fixed(rows, width.saturating_sub(30).min(24));
            lines.extend(rows.iter().map(|row| {
                self.spend_row(
                    row.name(),
                    row,
                    columns,
                    BarMark::Dot(style),
                    Some(total),
                    "",
                )
            }));
        }
        lines
    }

    fn team_lines(&self, rows: &[Row], width: usize, roles_since: Option<&str>) -> Vec<String> {
        if rows.is_empty() {
            return Vec::new();
        }
        let total = rows.iter().map(|row| row.value.spend.usd).sum();
        let name_width = rows
            .iter()
            .map(|row| display_width(row.name()))
            .max()
            .unwrap_or(0)
            .clamp(8, 12);
        let time_col = rows
            .iter()
            .map(|row| display_width(&active_duration(row.value.effort.active_ms / 1_000)))
            .max()
            .unwrap_or(0)
            .max(7)
            + 2;
        let columns = SpendColumns::sized(rows, name_width, width, 10 + time_col, 48);
        let row_width = columns.prefix_width() + 5 + time_col;
        let mut left = format!(
            "{} {}",
            render::paint(title_style(), "Teams"),
            fmt_usd(total)
        );
        if let Some(clause) = roles_since
            && display_width(&left) + display_width(clause) + 2 + "AGENT-TIME".len() <= row_width
        {
            left.push_str(&render::paint(render::palette::muted(), clause));
        }
        let mut lines = vec![format!(
            "{}AGENT-TIME",
            pad_to(
                &left,
                row_width
                    .saturating_sub("AGENT-TIME".len())
                    .max(display_width(&left) + 2)
            )
        )];
        let mark = BarMark::Dot(render::palette::accent());
        for row in rows {
            let time = pad_left(
                &row_units(row, &active_duration(row.value.effort.active_ms / 1_000)),
                time_col,
            );
            lines.push(self.spend_row(row.name(), row, columns, mark, Some(total), &time));
        }
        lines
    }

    fn spend_row(
        &self,
        name: &str,
        row: &Row,
        columns: SpendColumns,
        mark: BarMark,
        total: Option<f64>,
        tail: &str,
    ) -> String {
        let usd = row.value.spend.usd;
        let cell_width = ratatui::text::Span::raw(self.glyphs.bar_filled.as_str())
            .width()
            .max(1);
        let filled = columns.filled(usd, cell_width);
        let (marker, style, name_style) = match mark {
            BarMark::Block(style) => ("█", style, style),
            BarMark::Dot(style) => ("●", style, render::palette::body()),
        };
        let paint = |style, text: &str| {
            if row.key.is_none() {
                text.to_owned()
            } else {
                render::paint(style, text)
            }
        };
        let share = total
            .map(|total| format!(" {}", pad_left(&percent(ratio(usd, total)), 4)))
            .unwrap_or_default();
        let line = format!(
            "{} {}{}  {}{}{share}{tail}",
            paint(style, marker),
            pad_to(
                &paint(name_style, &ellipsize(name, columns.name)),
                columns.name + columns.gap
            ),
            pad_left(
                &paint(render::palette::money(), &fmt_usd(usd)),
                columns.dollars
            ),
            paint(style, &self.glyphs.bar_filled.repeat(filled)),
            " ".repeat(columns.bar - filled * cell_width),
        );
        if row.key.is_none() {
            render::paint(render::palette::muted(), &line)
        } else {
            line
        }
    }

    fn provider_lines(&self, rows: &[Row], active: Window, width: usize) -> Vec<String> {
        if rows.is_empty() {
            return Vec::new();
        }
        let total = active.select(&self.stats.total).usd;
        let names = rows
            .iter()
            .map(|row| {
                row.key
                    .as_deref()
                    .map(agent_display_name)
                    .unwrap_or_else(|| "Other".into())
            })
            .collect::<Vec<_>>();
        let name_width = names
            .iter()
            .map(|name| display_width(name))
            .max()
            .unwrap_or(0)
            .clamp(8, 14);
        let hit_col = 6;
        let sessions_col = rows
            .iter()
            .map(|row| display_width(&group_thousands(u64::from(row.value.spend.sessions))))
            .max()
            .unwrap_or(0)
            .max("SESSIONS".len())
            + 2;
        let columns = SpendColumns::sized(rows, name_width, width, 5 + hit_col + sessions_col, 24);
        let mut lines = vec![format!(
            "{}{}{}",
            pad_to(
                &render::paint(title_style(), "Providers"),
                columns.prefix_width()
            ),
            pad_left("HIT", hit_col),
            pad_left("SESSIONS", sessions_col),
        )];
        for (row, name) in rows.iter().zip(&names) {
            let kind = row.key.as_deref();
            let style = kind.map_or_else(render::palette::muted, render::palette::identity);
            let cache_hit = if ratio(row.value.spend.usd, total) >= 0.01 {
                hit(&row.value.spend, kind.is_some())
            } else {
                "–".into()
            };
            let suffix = format!(
                "{}{}",
                pad_left(&cache_hit, hit_col),
                pad_left(
                    &group_thousands(u64::from(row.value.spend.sessions)),
                    sessions_col
                ),
            );
            lines.push(self.spend_row(name, row, columns, BarMark::Block(style), None, &suffix));
        }
        lines
    }

    fn heatmap(&self, width: usize) -> Vec<String> {
        let mut lines = Vec::new();
        let grid = panel::heatmap_lines(
            &mut lines,
            self.stats,
            self.today,
            weeks_for_terminal(width),
            self.dollars,
            title_style(),
        );
        lines.retain(|line| !line.is_empty());
        if let Some(header) = lines.first_mut() {
            *header = header.trim_start().to_owned();
        }
        if let [_, grid @ .., _] = lines.as_mut_slice() {
            for line in grid {
                line.insert(0, ' ');
            }
        }
        let summary = panel::grid_activity_summary(&self.stats.by_day, &grid);
        let summary_col = 40.min(width.saturating_sub(display_width(&summary)));
        if let Some(key) = lines.last_mut()
            && display_width(key) + 2 <= summary_col
        {
            *key = format!(
                "{}{}",
                pad_to(key, summary_col),
                render::paint(render::palette::muted(), &summary)
            );
        } else {
            lines.extend(
                render::wrap_words(&summary, width)
                    .into_iter()
                    .map(|line| render::paint(render::palette::muted(), &line)),
            );
        }
        lines
    }

    fn assist_lines(&self, active: Window, width: usize, compact: bool) -> Vec<String> {
        let index = Window::TABS
            .iter()
            .position(|tab| *tab == active)
            .unwrap_or(0);
        let entries =
            assists::category_rows(&self.assists.tabs[index], assists::CategoryMode::Dashboard);
        if entries.is_empty() {
            return Vec::new();
        }
        if compact {
            return vec![format!(
                "{}  {} kind{} · rimz stats --assists",
                render::paint(title_style(), "Assists"),
                entries.len(),
                if entries.len() == 1 { "" } else { "s" }
            )];
        }
        let mut title = "Assists".to_owned();
        if let Some(since) = self.assists.earliest
            && self.assists.starts[index].is_some_and(|start| since > start)
        {
            let zone =
                jiff::tz::TimeZone::get(&self.stats.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
            title.push_str(&format!(
                " (records since {})",
                since.to_zoned_datetime(zone).strftime("%b %d")
            ));
        }
        let mut lines = Vec::new();
        assists::panel_lines(
            &mut lines,
            &self.assists.tabs[index],
            width,
            &title,
            title_style(),
        );
        lines
    }

    fn chart_title(&self, active: Window, comparison: anstyle::Style) -> String {
        let selected = active.select(&self.stats.total).usd;
        if active == Window::Today {
            let swatch = if self.color {
                format!("{comparison}█{}", render::palette::muted())
            } else {
                "░".into()
            };
            return format!(
                "today {} so far · ~{} by midnight · {swatch} yesterday {}",
                fmt_usd(selected),
                fmt_usd(self.forecast()),
                fmt_usd(
                    self.stats
                        .by_day
                        .get(&(self.stats.chart.today - 1))
                        .map_or(0.0, |day| day.usd)
                )
            );
        }
        panel::spend_trend(&self.stats.by_day, self.today, active)
            .map(|trend| {
                format!(
                    "{} vs prior {} days",
                    panel::trend_label(trend),
                    active.span_days()
                )
            })
            .unwrap_or_default()
    }

    fn forecast(&self) -> f64 {
        let today = self.stats.chart.today;
        let hour = i64::from(self.stats.chart.hour);
        let remaining = (1..=7)
            .flat_map(|ago| {
                self.stats
                    .chart
                    .hours
                    .range(((today - ago) * 24 + hour + 1)..((today - ago + 1) * 24))
                    .map(|(_, cells)| cells.values().sum::<f64>())
            })
            .sum::<f64>()
            / 7.0;
        let so_far = self.stats.total.day.usd;
        (so_far + remaining).max(so_far)
    }

    fn chart_lines(
        &self,
        active: Window,
        width: usize,
        height: usize,
        title_blank: bool,
        models: &[Row],
        styles: &ModelStyles<'_>,
    ) -> Vec<String> {
        let weekly = active == Window::Year;
        let hourly = active == Window::Today;
        let (count, span, data) = match active {
            Window::Today => (24, 1, &self.stats.chart.hours),
            Window::Week => (7, 1, &self.stats.chart.days),
            Window::Month => (30, 1, &self.stats.chart.days),
            Window::Year => (
                width.saturating_sub(CHART_GUTTER).clamp(1, 52),
                7,
                &self.stats.chart.weeks,
            ),
        };
        let last_day = if hourly {
            self.stats.chart.today * 24 + 23
        } else {
            self.stats.chart.today
        };
        let dates = (0..count)
            .map(|index| last_day - (count - 1 - index) as i64 * span)
            .collect::<Vec<_>>();
        let top = models
            .iter()
            .filter_map(|row| row.key.as_deref())
            .collect::<Vec<_>>();
        let totals = dates
            .iter()
            .map(|day| {
                data.get(day)
                    .map_or(0.0, |cells| cells.values().sum::<f64>())
            })
            .collect::<Vec<_>>();
        let yesterday: Vec<_> = dates
            .iter()
            .map(|hour| {
                if hourly {
                    data.get(&(hour - 24))
                        .map_or(0.0, |cells| cells.values().sum::<f64>())
                } else {
                    0.0
                }
            })
            .collect();
        let extension = if hourly || !self.color {
            0.0
        } else {
            (self.forecast() - self.stats.total.day.usd).max(0.0)
        };
        let max = totals
            .iter()
            .copied()
            .chain(yesterday.iter().copied())
            .chain(std::iter::once(
                totals.last().copied().unwrap_or(0.0) + extension,
            ))
            .fold(0.0, f64::max);
        let average = if hourly {
            0.0
        } else {
            totals.iter().sum::<f64>() / count as f64
        };
        let ceiling = round_ceiling(max);
        let ghost_heights = yesterday
            .iter()
            .map(|total| (total / ceiling * height as f64).round() as usize)
            .collect::<Vec<_>>();
        let comparison_style = if self.color {
            styles.other.forecast
        } else {
            render::palette::muted()
        };
        // The y labels' convention: plot row k from the bottom (k counted from 1) stands for
        // k/height of the ceiling, so the line takes the row nearest the mean, never below row 1.
        let nearest_row =
            |value: f64| ((value / ceiling * height as f64).round() as usize).clamp(1, height) - 1;
        let average_row = (average > 0.0).then(|| nearest_row(average));
        let magnitude = 10_f64.powf(ceiling.log10().floor());
        let tick = [1.0, 1.5, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0]
            .into_iter()
            .map(|step| step * magnitude)
            .rfind(|value| *value <= ceiling && value.fract() == 0.0);
        let ticks = tick
            .into_iter()
            .flat_map(|tick| [tick, tick / 2.0])
            .filter(|value| *value >= 1.0 && value.fract() == 0.0)
            .map(|value| (nearest_row(value), fmt_usd_compact(value)))
            .collect::<BTreeMap<_, _>>();
        let stride = ((width.saturating_sub(CHART_GUTTER) + 1) / count)
            .clamp(1, if weekly { 2 } else { width.max(1) });
        let bar_width = if weekly {
            1
        } else {
            stride.saturating_sub(1).max(1)
        };
        let gap = stride - bar_width;
        let plot_width = count * stride - gap;
        let left = match active {
            Window::Today => "Spend per hour · today".into(),
            Window::Week => "Spend per day · last 7 days".into(),
            Window::Month => "Spend per day · last 30 days".into(),
            Window::Year => format!("Spend per week · last {count} weeks"),
        };
        let mut right = if weekly {
            String::new()
        } else {
            self.chart_title(active, comparison_style)
        };
        if hourly
            && display_width(&left) + 2 + display_width(&right) > width
            && let Some((_, comparison)) = right.split_once(" · ")
        {
            right = comparison.to_owned();
        }
        let left = clip(&left, width.saturating_sub(display_width(&right) + 2));
        let mut lines = vec![format!(
            "{}{}",
            pad_to(
                &render::paint(title_style(), &left),
                width.saturating_sub(display_width(&right))
            ),
            render::paint(render::palette::muted(), &right)
        )];
        if title_blank {
            lines.push(String::new());
        }
        let bars = dates
            .iter()
            .zip(&totals)
            .enumerate()
            .map(|(index, (day, total))| {
                let extra = if *day == last_day { extension } else { 0.0 };
                let projected = *total + extra;
                if projected <= 0.0 {
                    return Vec::new();
                }
                let cells = data.get(day);
                let segments = top
                    .iter()
                    .map(|id| {
                        (
                            Some(*id),
                            cells
                                .and_then(|cells| cells.get(*id))
                                .copied()
                                .unwrap_or(0.0),
                        )
                    })
                    .chain(std::iter::once((
                        None,
                        (*total
                            - top
                                .iter()
                                .map(|id| {
                                    cells
                                        .and_then(|cells| cells.get(*id))
                                        .copied()
                                        .unwrap_or(0.0)
                                })
                                .sum::<f64>())
                        .max(0.0),
                    )))
                    .collect::<Vec<_>>();
                let units = eighths(projected, ceiling, height);
                let spent_units = eighths(*total, ceiling, height);
                let top_id = if spent_units == 0 {
                    None
                } else {
                    let top_fraction = (spent_units - 1) % 8 + 1;
                    segment_at(
                        &segments,
                        (spent_units as f64 - top_fraction as f64 / 2.0) / spent_units as f64
                            * total,
                    )
                };
                let forecast_style = styles.get(top_id).forecast;
                let cell_count = units.div_ceil(8);
                (0..cell_count)
                    .map(|cell| {
                        let projected = (units - cell * 8).min(8);
                        let spent = spent_units.saturating_sub(cell * 8).min(8);
                        if spent == 0 {
                            return (BLOCKS[projected - 1], forecast_style);
                        }
                        let at =
                            (cell as f64 * 8.0 + spent as f64 / 2.0) / spent_units as f64 * total;
                        let style = styles.get(segment_at(&segments, at)).mark;
                        let background = if projected > spent {
                            forecast_style.get_fg_color()
                        } else if self.color
                            && ghost_heights[index] > cell_count
                            && cell + 1 == cell_count
                        {
                            comparison_style.get_fg_color()
                        } else {
                            None
                        };
                        (BLOCKS[spent - 1], style.bg_color(background))
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        for row in (0..height).rev() {
            let is_average = average_row == Some(row);
            let label = if is_average {
                fmt_usd_compact(average)
            } else {
                ticks.get(&row).cloned().unwrap_or_default()
            };
            let join = if is_average { '┼' } else { '┤' };
            let mut line = render::paint(
                if is_average {
                    render::palette::faint()
                } else {
                    render::palette::muted()
                },
                &format!("{label:>width$} {join} ", width = CHART_GUTTER - 3),
            );
            let baseline = if is_average { "┄" } else { " " };
            for (index, bar) in bars.iter().enumerate() {
                if let Some(&(glyph, style)) = bar.get(row) {
                    line.push_str(&render::paint(style, &glyph.to_string().repeat(bar_width)));
                } else {
                    let ghost = row < ghost_heights[index];
                    let glyph = if ghost {
                        if self.color { "█" } else { "░" }
                    } else {
                        baseline
                    };
                    line.push_str(&render::paint(
                        if ghost {
                            comparison_style
                        } else {
                            render::palette::faint()
                        },
                        &glyph.repeat(bar_width),
                    ));
                }
                if index + 1 < count {
                    line.push_str(&render::paint(
                        render::palette::faint(),
                        &baseline.repeat(gap),
                    ));
                }
            }
            lines.push(line.trim_end().to_owned());
        }
        let final_label = if hourly {
            "23"
        } else if weekly {
            "now"
        } else {
            "today"
        };
        let final_start = if bar_width >= final_label.len() {
            (count - 1) * stride
        } else {
            plot_width.saturating_sub(final_label.len())
        };
        let mut axis = String::new();
        let every = match active {
            Window::Today => 6,
            Window::Week => 1,
            Window::Month => 7,
            Window::Year => 13,
        };
        for index in (0..count - 1).step_by(every) {
            let label = if hourly {
                format!("{:02}", dates[index].rem_euclid(24))
            } else {
                fmt_day(dates[index])
            };
            let start = index * stride;
            if (!axis.is_empty() && start < display_width(&axis) + 1)
                || start + label.len() + 1 >= final_start
            {
                continue;
            }
            axis = pad_to(&axis, start);
            axis.push_str(&render::paint(render::palette::muted(), &label));
        }
        lines.push(format!(
            "{}{}{}",
            render::paint(
                render::palette::muted(),
                &format!("{:>width$} └─", "$0", width = CHART_GUTTER - 3)
            ),
            pad_to(&axis, final_start),
            render::paint(
                if hourly {
                    render::palette::muted()
                } else {
                    render::palette::accent()
                },
                final_label
            )
        ));
        lines
    }
}

struct Row {
    key: Option<String>,
    value: RoleWindow,
}

#[derive(Clone, Copy)]
enum BarMark {
    Block(anstyle::Style),
    Dot(anstyle::Style),
}

#[derive(Clone, Copy)]
struct SpendColumns {
    name: usize,
    gap: usize,
    dollars: usize,
    bar: usize,
    maximum: f64,
}

impl SpendColumns {
    fn metrics(rows: &[Row]) -> (usize, f64) {
        let dollars = rows
            .iter()
            .map(|row| display_width(&fmt_usd(row.value.spend.usd)))
            .max()
            .unwrap_or(0)
            .max(7);
        let maximum = rows
            .iter()
            .map(|row| row.value.spend.usd)
            .fold(0.0, f64::max);
        (dollars, maximum)
    }

    fn fixed(rows: &[Row], bar: usize) -> Self {
        let (dollars, maximum) = Self::metrics(rows);
        Self {
            name: 14,
            gap: 0,
            dollars,
            bar: bar.saturating_sub(dollars - 7),
            maximum,
        }
    }

    fn sized(rows: &[Row], name: usize, width: usize, fixed_rest: usize, max_bar: usize) -> Self {
        let (dollars, maximum) = Self::metrics(rows);
        Self {
            name,
            gap: 1,
            dollars,
            bar: width
                .saturating_sub(fixed_rest + name + dollars)
                .min(max_bar),
            maximum,
        }
    }

    fn prefix_width(&self) -> usize {
        4 + self.name + self.gap + self.dollars + self.bar
    }

    fn filled(&self, usd: f64, cell_width: usize) -> usize {
        let slots = self.bar / cell_width;
        (ratio(usd, self.maximum) * slots as f64)
            .round()
            .clamp(0.0, slots as f64) as usize
    }
}

impl Row {
    fn name(&self) -> &str {
        self.key.as_deref().unwrap_or("Other")
    }
}

fn fold(mut rows: Vec<(String, RoleWindow)>, limit: usize, threshold: bool) -> Vec<Row> {
    rows.retain(|(_, row)| row.has_usage());
    rows.sort_by(|a, b| {
        b.1.spend
            .usd
            .total_cmp(&a.1.spend.usd)
            .then_with(|| b.1.spend.tokens.cmp(&a.1.spend.tokens))
            .then_with(|| a.0.cmp(&b.0))
    });
    let total = rows.iter().map(|(_, row)| row.spend.usd).sum();
    let (mut named, mut tail) = (Vec::new(), Vec::new());
    for (key, value) in rows {
        let keep = named.len() < limit && (!threshold || ratio(value.spend.usd, total) >= 0.01);
        if keep {
            named.push(Row {
                key: Some(key),
                value,
            });
        } else {
            tail.push(Row {
                key: Some(key),
                value,
            });
        }
    }
    if tail.len() == 1 {
        named.extend(tail);
    } else if !tail.is_empty() {
        let mut value = RoleWindow::default();
        for row in tail {
            value.merge(&row.value);
        }
        named.push(Row { key: None, value });
    }
    named
}

fn model_name(id: &str, kind: Option<&str>) -> String {
    if id.is_empty() {
        "Unknown model".into()
    } else {
        rimz::agents::model_display::display_model_for_kind(id, kind)
            .chars()
            .filter(|ch| !ch.is_control())
            .collect()
    }
}

fn row_units(row: &Row, text: &str) -> String {
    if row.key.is_none() {
        text.to_owned()
    } else {
        muted_units(text)
    }
}

fn ratio(value: f64, total: f64) -> f64 {
    if total > 0.0 { value / total } else { 0.0 }
}

fn percent(share: f64) -> String {
    if share <= 0.0 {
        "0%".into()
    } else if share < 0.01 {
        "<1%".into()
    } else {
        format!("{:.0}%", share * 100.0)
    }
}

fn hit(spend: &SpendWindow, color: bool) -> String {
    use rimz::agents::CacheHealth;
    let Some(hit) = spend.cache_hit_percent() else {
        return "–".into();
    };
    let label = format!("{hit}%");
    if !color {
        return label;
    }
    let style = match CacheHealth::classify(hit) {
        CacheHealth::Good => render::palette::good(),
        CacheHealth::Caution => render::palette::warn(),
        CacheHealth::Alarm => render::palette::alarm(),
    };
    render::paint(style, &label)
}

/// Dashboard section titles read as content, unlike the muted headers of other commands.
fn title_style() -> anstyle::Style {
    render::palette::body().bold()
}

fn section(lines: &mut Vec<String>, section: Vec<String>) {
    if section.is_empty() {
        return;
    }
    if !lines.is_empty() && lines.last().is_some_and(|line| !line.is_empty()) {
        lines.push(String::new());
    }
    lines.extend(section);
}

fn pair_widths(width: usize) -> Option<(usize, usize)> {
    (width >= PAIR_MIN_WIDTH).then(|| {
        let left = (width - PAIR_GAP) / 2;
        (left, width - left - PAIR_GAP)
    })
}

fn band_widths(
    width: usize,
    split: Option<(usize, usize)>,
    has_left: bool,
    has_right: bool,
) -> (usize, usize) {
    match split {
        Some((left, right)) if has_left && has_right => (left, right),
        _ => (width, width),
    }
}

fn pair(left: Vec<String>, right: Vec<String>, split: Option<(usize, usize)>) -> Vec<String> {
    if left.is_empty() {
        return right;
    }
    if right.is_empty() {
        return left;
    }
    let Some((left_width, right_width)) = split else {
        let mut lines = left;
        section(&mut lines, right);
        return lines;
    };
    (0..left.len().max(right.len()))
        .map(|index| {
            let left = left.get(index).map_or("", String::as_str);
            let right = right.get(index).map_or("", String::as_str);
            let left = clip(left, left_width);
            let right = clip(right, right_width);
            format!("{}{right}", pad_to(&left, left_width + PAIR_GAP))
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn round_ceiling(max: f64) -> f64 {
    if max <= 0.0 {
        return 1.0;
    }
    let magnitude = 10_f64.powf(max.log10().floor());
    [1.0, 1.2, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0]
        .into_iter()
        .map(|step| step * magnitude)
        .find(|ceiling| *ceiling >= max)
        .unwrap_or(magnitude * 10.0)
}

const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn segment_at<'a>(segments: &[(Option<&'a str>, f64)], at: f64) -> Option<&'a str> {
    let mut sum = 0.0;
    segments
        .iter()
        .find_map(|(id, usd)| {
            sum += usd;
            (sum > at).then_some(*id)
        })
        .flatten()
}

fn eighths(usd: f64, ceiling: f64, height: usize) -> usize {
    if usd <= 0.0 {
        return 0;
    }
    (usd / ceiling * height as f64 * 8.0)
        .round()
        .clamp(1.0, (height * 8) as f64) as usize
}

fn clip(line: &str, width: usize) -> String {
    let mut output = String::new();
    let mut chars = line.chars();
    let mut used = 0;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            output.push(ch);
            for ch in chars.by_ref() {
                output.push(ch);
                if ch == 'm' {
                    break;
                }
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cells > width {
            output.push_str("\x1b[0m");
            break;
        }
        output.push(ch);
        used += cells;
    }
    output.trim_end().to_owned()
}
