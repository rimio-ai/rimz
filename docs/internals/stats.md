# The stats panel

`rimz stats` renders account-global token and dollar history as a spend-first report or a held dashboard: a model spend chart, a token heatmap, totals for four windows, spend by model, provider, and profile, a compact activity summary, and the assists RimZ performed for the user. It runs in or out of a room and in or out of a project, and it touches no agent and no session. Stats itself writes only the shared state directories (`RuntimePaths::ensure_shared_dirs`) and, for an unattended rebuild, one assist record. It never opens a workspace tree. A walk that stats triggers writes what any spending walk writes: the spending publication, the shared price table (`pricing.v1.sqlite`) on a first build or successful refresh and its separate refresh state (`pricing-refresh.v1.json`), and the [shared history store](./agents/spending.md#shared-history-store) migration, closed-day recording, and maintenance.

The command has four surfaces, and most rules on this page differ between them:

| Surface | Command | Renderer |
| --- | --- | --- |
| One-shot report | `rimz stats`, or one of `--agents`, `--teams`, `--subagents` for an explicit view | `panel::render_spend`, printed once as a scrollable report |
| Held dashboard | `rimz stats --refresh` | `dashboard::Dashboard`, repainted on the alternate screen, and the managed pane of the [`dashboard` view](./rimzd.md#what-the-views-contain) |
| JSON | `--json`, alone or with an explicit view, and `--assists --json` | `json.rs`, and `assists.rs` for the assist timeline |
| Saved-day rebuild | `rimz stats --rebuild` | `rebuild.rs`, reporting rebuilt UTC days and before/after dollars, unchanged account-days, and kept-day and deferred-day warnings |

The code is [`crates/rimz/src/cli/stats/`](../../crates/rimz/src/cli/stats/mod.rs). What every figure means for someone using RimZ is the [Token Insight guide](../guide/insight.md). Every flag and JSON field is in the [stats CLI reference](../reference/cli/stats.md).

The requested rebuild (`crates/rimz/src/cli/stats/rebuild.rs::run`) calls `agents::spending::rebuild_spending_history` with the current headline spec, `RebuildScope::All`, and a delayed stderr spinner that also prints the first and last progress lines when stderr is not a terminal. The library waits up to 5 seconds for the producer lock (`RebuildErr::ProducerBusy` after that), refuses an incomplete transcript discovery, and then runs a fresh publishing walk without the ordinary cache shortcuts. The library owns transcript selection, cold parsing, comparison, durable appends and publication. The handler owns the summary line (`Nothing to rebuild.`, `No saved day changed; ...`, or `Rebuilt N UTC days: $before → $after; ...`) and the per-account stderr warnings, which collapse consecutive days into ranges. A kept day had no transcripts, so its saved figure stays. A deferred day had transcripts that could not be read, so it stays pending, and the command exits nonzero without a further message. Requested rebuilds write no assist.

Hidden `--unattended` requires `--rebuild` and is what a publishing walk spawns as a detached child after it persists saved days pending a rebuild (`WalkStats::rebuild_requested`, read by `crates/rimz/src/agents/spending/engine.rs::spawn_rebuild_if_requested`). It selects `RebuildScope::Pending` and prints nothing, including on failure, and it exits nonzero on an error or when days remain deferred. It appends one `spend_rebuild` assist when the report contains replacements, including the partial report of a failed history append, and none for empty or unchanged work. The [closed-day history rules](./agents/spending.md#closed-day-spend-lines) define targets, prices, partial days, concurrency and retention.

## Where the figures come from

Stats owns no pricing and no session placement. It reads `provider-spending.json` under the shared state root (`RuntimePaths::shared_provider_spending_path`), the aggregate the spending walk publishes ([spending.md](./agents/spending.md#what-reads-the-totals)). `crates/rimz/src/cli/stats/mod.rs::Stats::from_provider` is the whole translation: the cache's `days` and `spending.by_provider` become `by_day` and `by_provider`, while `models` and `chart` fold entries that render to the same kind-free displayed name (`model_display::display_model`, so `grok-4` and `grok-4-fast` share one row) into one row and one chart series keyed by the highest-spend member's raw id (leaving raw ids intact in the cache and closed-day rollups). `chart` keeps model dollars per hour for today and the seven local days before it, per day for 30 local days, and per block for 52 seven-day blocks, and the solo, team, and subagent `RoleTally` maps keep their published spend and effort together. The two first-retained times (`recorded_since_secs` for roles, `effort_since_secs` for effort), the timezone, and the publication time travel with them. Team totals are computed on read: `RoleView::rows` merges each team's role windows, and no second team total is stored.

Three load paths answer a run:

| Path | Runs when | What happens |
| --- | --- | --- |
| Published cache | a one-shot or JSON run finds a current-version cache aggregated today | read and render, with no walk |
| Cold walk | a one-shot or JSON run finds the cache missing, on another schema version, or aggregated on another history day | `refresh_global_spending_direct` walks with a fresh `SpendingWalker`, coalescing on `shared_spending_lock` |
| Elected service | every refresh cycle of the held dashboard | `spending::service::request` with `SpendingServiceStartup::HostEligible`, so the dashboard process can host the warm walker ([spending.md](./agents/spending.md#one-walk-per-namespace)) |

"Aggregated today" compares `chart.today` with today's local epoch day in the cache's published timezone. `crates/rimz/src/agents/spending/publish.rs::ProviderSpendingCache::is_from_today` owns this rule for one-shot loaders and the producer's TTL and timeout grace. The history day comes from the walk's aggregation time, never `refreshed_at_ms`, which can land after midnight when a walk straddles it. The account-day `day_cutoff_secs` belongs to the configured/system zone and is not read through the history zone. After a cold walk, `load_or_refresh_stats` checks the version and history day again and fails with `Spending refresh unavailable: ...` when the result still does not cover today: a non-authoritative empty discovery can preserve an old nonzero publication, and the one-shot report refuses to print it as today's. Within one history day, the one-shot figures are as fresh as the last walk that a sidebar producer, a held dashboard, or a cold run published.

The cold walk's single flight is short. `crates/rimz/src/agents/spending/engine.rs::compute_fleet_spending` first serves a publication fresh enough to skip the walk. A process that then finds the lock held polls up to 15 steps of 20 ms (`SPENDING_WAIT_STEPS` and `SPENDING_WAIT_STEP` in `crates/rimz/src/agents/spending/engine.rs`) and serves a fresh publication that lands meanwhile. When none lands, it walks locally without publishing. Only the lock holder writes the cache, so concurrent cold runs that outwait the poll each pay a full walk.

A cold walk shows the progress line `Reading session files [bar] n/total` through a delayed spinner only when the run is human-facing (no `--json`) and both stdout and stderr are terminals (`hold::should_animate_cold_stats`). Pipes and JSON get no progress output.

When the service call fails, the held dashboard falls back to any current-version publication, whatever its day, and reports the error only when none exists (`load_or_refresh_stats_via_service`).

## Windows

`Window` has four variants, in tab order: `Today`, `Week`, `Month`, and `Year`, displayed as Today, 7 days, 30 days, and 52 weeks. They cover the local calendar day in the publication's timezone and the last 7, 30, and 364 local calendar days, including today. The serialized keys remain `today`, `week`, `month`, and `year`. `--window` selects every breakdown, sessions and assists, and the held dashboard's first tab, defaulting to Today. Today selects `SpendTally.day`, independently of the sidebar's configured headline window. The heatmap, its activity summary, and the four-window totals ignore the selection.

Two token measures appear on the panel, and the difference is a trap:

| Measure | Definition | Used for |
| --- | --- | --- |
| Display tokens | `SpendWindow::display_tokens`: input (cache writes included) plus output plus cache reads | every token total printed, and the heatmap (`DaySpend.tokens` holds the same sum) |
| Work tokens | `SpendWindow::tokens`: input (cache writes included) plus output, without cache reads | row admission and ranking (held folding thresholds use dollars) |

A day is active when its `DaySpend.tokens` is above zero, priced or not.

## The heatmap

Each cell is one local calendar day in the published timezone, columns are weeks opening on Monday, and the rightmost column is the current week, with future days left blank. The week count comes from the terminal width (`fmt::weeks_for_terminal`: columns minus the 6-column gutter, halved, clamped to 4 through 52), so a narrow terminal shows as few as four weeks of history. `--dollars` shades by `DaySpend::usd` instead of tokens and retitles the block from `Token activity` to `Spend activity`.

Shading is relative to the visible grid (`Grid::build`, `shade`, and `level` in `panel.rs`):

1. The ceiling is the 90th-percentile value among active days in the grid (`HEAT_CEILING_PERCENTILE`), so one outlier day does not flatten the rest.
2. A day's value over the ceiling is clamped to 1, raised to the power 0.5 (`HEAT_GAMMA`), and floored at 0.15 (`HEAT_TRACE_FLOOR`).
3. `level` maps the result onto the ramp `· ░ ▒ ▓ █`. A day whose value is zero reads `·`, and any other day reads at least `░`.

Under `--dollars` the value is dollars, so a token-active day with no priced usage reads `·` although it counts as active everywhere else.

The month row groups the columns by the month of each column's Monday and labels a group only when it spans at least two columns. A month that begins midweek is therefore labelled one column late, and a one-column fragment at either edge goes unlabelled. The `Less · ░ ▒ ▓ █ More` key closes the grid ([activity summary](#insights)). The one-shot heatmap keeps a blank line under its title and another before the key. The held heatmap (`crates/rimz/src/cli/stats/dashboard.rs::Dashboard::heatmap`) drops the blank before the key, keeps the blank under its title until fit step 2, drops the title's indent, and shifts the month and weekday rows one column right.

## The breakdowns

Five sections break the selected window down: Models, Providers, Agents (solo profiles), Teams, and Subagents (delegated profiles). Providers carries all provider spend. Agents and Teams include owned subagents' spend, tokens, and active time, but only their seats' own sessions and messages. Agents + Teams + No owner recorded partitions fleet dollars, and Subagents is an already-counted cross-cut. Role semantics and native-child attribution belong to [spending.md](./agents/spending.md#session-role-provenance). One-shot and JSON shares divide by the selected window's fleet dollars. Held model shares do too, while the separate held profile and team sections divide by their own section's dollars. Held Providers prints no share column and scales its row bars to the largest drawn provider's dollars. A share against a zero total is zero.

### Which rows enter

| Surface | A model or provider row enters with | A profile or team row enters with |
| --- | --- | --- |
| One-shot report | dollars | dollars or recorded effort |
| Held dashboard and JSON | dollars or work tokens | dollars, work tokens, or recorded effort |

Effort is any active-time or message counter, sender-only credit included. A section with no admitted rows is omitted (except held Agents, which still draws its header when an ownerless remainder reaches one cent), and unpriced tokens still count toward the window totals and the heatmap. The held dashboard also hides Teams without team spend.

Role sections use their surface's row admission without filtering provider-named profiles. One-shot Agents, Teams, and Subagents hide only when empty.

### The one-shot report

The one-shot report opens with a Spend row of dollars, display tokens, and spend per active day for all four windows. Its Today column reads the `by_day` bucket for today, while Week, Month, and Year read the `SpendTally` windows. The breakdowns follow, with the [coverage text](#recorded-since-notes) above the first role section. Between Teams and Subagents, `No owner recorded` is `max(0, fleet - Agents - Teams)` and hides below one cent. A second one-cent floor controls its ownerless-subagent dollar note. A sum line explains the Models, Providers, and owner partitions. Subagents keeps its already-counted note even in an explicit view. The heatmap and `as of HH:MM` follow (with the date when the publication is from another day). An explicit view prints only its own section with coverage, omitting the remainder, Spend row, and heatmap. With no daily history and no selected-window role usage, the full report prints the fresh-machine copy and publication time instead.

Each section ranks by dollars, then name, keeps three rows, and merges the rest into a counted tail named for the section (`2 other models`). Explicit views are unfolded. Column choice follows the typed `SpendSection`, never its display label:

| Section | Columns after SPEND and SHARE |
| --- | --- |
| Models | INPUT, OUTPUT, CACHED, HIT |
| Providers | SESSIONS, TOKENS, HIT, TOK/S |
| Agents, Teams, Subagents (compact) | SESSIONS, AGENT-TIME, MSGS (YOU) for Teams, TOKENS, HIT, TOK/S |
| Explicit view | INPUT, OUTPUT, CACHED, HIT, SESSIONS, AGENT-TIME, MSGS (YOU) for Teams |

AGENT-TIME formats seconds with `theme::fmt::active_duration`, the formatter attribution uses. MSGS (YOU) is incoming human prompts plus received agent messages, with the human count in parentheses when nonzero (`12 (3)`). Outgoing messages stay in role-level JSON and do not inflate it. A zero effort cell reads `-`. No surface unfolds a team into its roles except JSON. Session counts use grouped thousands.

The remainder and already-counted notes come from `panel::render_spend`. Section headings use the lowercase `Window::label`: `(today)`, `(7 days)`, `(30 days)`, or `(52 weeks)`. Empty-view lines keep `Window::scope`: `today`, `last 7 days`, `last 30 days`, or `last 52 weeks`. The footer takes sessions from the selected fleet window, labels them `today`, `in the last 7 days`, `in the last 30 days`, or `in the last 52 weeks`, and divides window dollars by sessions through `fmt::fmt_usd`. Zero sessions omit that clause. Explicit views omit both the remainder and the footer's session clause.

### Held dashboard rows

The held dashboard has no Spend row. Below the wordmark (the six-row block wordmark and centred tagline, or the single centred `RimZ · The control room for your coding agents` line from fit step 10, painted in `palette::logo`) it draws the heatmap, dollar tab rail, spend chart, breakdowns, Assists, and key hint (`crates/rimz/src/cli/stats/dashboard.rs::Dashboard`). Models spans the frame, followed by Teams beside Providers and Agents beside Subagents. Models has HIT, optional TOK/S, and TOKENS. Teams carries inline `Teams $X` in its title, row dollars, a row bar, the section share, and `AGENT-TIME` (`crates/rimz/src/cli/stats/dashboard.rs::Dashboard::team_lines`), omitting messages and tokens. A Providers row carries the provider marker, full display name (up to 14 columns), dollars, a per-row dollar bar in the provider's identity tone, a `HIT` column gated at 1% of fleet dollars (else `–`), and grouped `SESSIONS` (`crates/rimz/src/cli/stats/dashboard.rs::Dashboard::provider_lines`). Agents carries `Agents $X` plus muted ` · no owner $Y` (`Stats::visible_no_owner`) when the ownerless remainder reaches one cent, drawing `Agents $0 · no owner $Y` alone when Agents has no rows. Agents and Subagents rows carry dollars, a row bar, and the section share. Provider names come from provider descriptors and model names from `model_display::display_model_for_kind` under the folded row's top-spend kind (`ModelTally.kind`), so a Claude row reads `Opus 4.8`, with `Unknown model` for an empty id. Model markers, names and chart segments use `crates/rimz/src/cli/render/palette.rs::model_styles`. Each frame assigns readable scheme hues to the union of models named by all four tabs at the full seven-row limit, ranked by 30-day dollars, then 52-week dollars, then id. A model keeps its colour across tabs and fit steps, and a later refresh can reassign colours when that ranking changes. Agents, Subagents and Teams paint markers and filled bars in meta, cool and accent respectively, with body names. Section titles are body bold, and Other rows are muted throughout.

Folding is measured against each section's own admitted dollars, not fleet totals. `dashboard::fold` ranks rows by dollars, then work tokens, then key. Models, role sections and providers keep named rows at 1% of their own section's dollars. Starting limits are seven named Models, four Teams, three Providers, and four Agents and Subagents, each plus Other. Tighter fit steps trim those caps progressively down to four Models and two Teams, Providers, Agents, and Subagents. A single-entry tail keeps its name in every section, even below the threshold or beyond the named-row limit. `RoleWindow::merge` preserves spend, agent-time, and messages through folding. Subagents remains an already-counted cross-cut, and the held dashboard omits its already-counted note at every width.

The chart stacks the active tab's named Models rows in the table's order, largest at the bottom, plus Other (`crates/rimz/src/cli/stats/dashboard.rs::Dashboard::chart_lines`). The table's swatches replace a separate legend. Today draws 24 wall-clock hours from `chart.hours`. The 7-day and 30-day views draw seven and thirty days from `chart.days`. The 52-week view draws the newest weekly blocks that fit (frame width minus the 8-column gutter, up to 52) from `chart.weeks`, as one-column bars. All are anchored to the publication's `chart.today`, preserving their keys over a midnight repaint. The plot starts at seven rows. Bars round to eighth cells, with at least `▁` for positive spend. The 7-day, 30-day and 52-week views' dashed average line is the mean of the drawn bars, including today's partial bar (the newest week in the 52-week view) and zero bars, but excluding the forecast extension. The y ceiling is the smallest of `{1, 1.2, 1.5, 2, 2.5, 3, 4, 5, 6, 8} × 10^k` covering the drawn bars, forecast and yesterday's ghost. The top tick is the largest whole-dollar member of `{1, 1.5, 2, 3, 4, 5, 6, 8, 10} × 10^k` not above that ceiling, and its half is the second tick when whole. Ticks and the average use the nearest row, `round(value / ceiling × height)` clamped to `1..=height`, counted from the bottom. The average wins collisions, taking a faint label and `┼` on the axis. Labels use stats-local `fmt::fmt_usd_compact`, at most five characters through $999M (`$876`, `$1.9k`, `$15k`, `$1.5M`), with boundary promotion after rounding. The fixed eight-column gutter includes the five-column label field, and `$0` stays on the axis row. No caption space is reserved and no average appears in the 52-week title. Chart titles have one empty line beneath them at steps 0 and 1, and sit directly above the plot from step 2. Zero spend omits the line and label. The axis labels every 6th hour on Today, every day on the 7-day view, every 7th day on the 30-day view, and every 13th week on the 52-week view. Today's final axis label (`23`) is muted, and `today` (7 and 30 days) and `now` (52 weeks) are accented. The final label starts under the newest bar when that bar is wide enough to hold it, otherwise ending at the plot edge. A label that would touch or overlap the previous label or the final label is skipped.

The held-only forecast is today's dollars plus the previous seven local days' mean dollars in hours after the walk's local wall-clock hour, missing days as zero and clamped to at least spend so far (`crates/rimz/src/cli/stats/dashboard.rs::Dashboard::forecast`). The hour comes from `ChartSpend.hour`, taken at the same instant as `chart.today` and the day tally, not the later `refreshed_at_ms` or repaint time. At full width, Today prints `today $X so far · ~$Y by midnight · █ yesterday $Z`. When the title line overflows, it first drops `today $X so far · ` because the active rail tab carries that figure. On every tab, the left chart title then shortens before any comparison figures that fit alone. With colour on, yesterday's same-hour total draws solid `█` cells above the cell containing today's bar top, up to yesterday's height rounded to whole cells, including future hours. The comparison and header swatch reuse Other's `forecast` style from `crates/rimz/src/cli/render/palette.rs::model_styles`: muted gray faded toward the background, not Other's plain muted spend tone. When the rounded ghost height exceeds the cells occupied by today's bar, the comparison tone also backs the top spend cell, preserving its glyph and model-tone foreground and closing the gap. This fill can make the comparison appear up to one cell taller. The bar holding today in the 7-day, 30-day and 52-week views extends by `F − X`. Its top segment's emitted model tone starts halfway toward the scheme background through `crates/rimz/src/theme/palette.rs::Palette::forecast_tone` and `crates/rimz/src/cli/render/palette.rs::model_styles`, advancing when depth quantization would preserve the model tone or increase its contrast. The extension uses neither dim effects nor shade glyphs. No extension draws when `F = X`, and an increase that rounds to no additional eighth leaves the spend tone unchanged. Today has no average line or forecast extension.

In a cell shared with an extension, the spent eighths keep their model-tone glyph over a forecast-tone background. Spend is measured at the cell's spent midpoint against actual dollars, never the projected bar. The background carries the forecast to the cell top, overstating it by less than one cell while keeping spent eighths exact. `HeldStats::repaint` passes the stream's colour choice to the dashboard. With colour off (`NO_COLOR`, `CLICOLOR=0`, or `--color never`), the forecast extension is omitted from both plot and ceiling. Yesterday's shape-readable ghost still draws and contributes to Today's ceiling, using whole `░` cells and no background fill. The Today header keeps both figures and its `░ yesterday` swatch.

The HIT column is `SpendWindow::cache_hit_percent`: `cache_read / (cache_read + input)`, where `input` already includes cache writes, rounded half up, and absent for a zero denominator. `CacheHealth::classify` colours it green at 90% and above, yellow from 70% to 89%, and red below.

The rate column is `SpendWindow::tokens_per_sec`: `timed_output * 1000 / timed_ms` for the selected window, rounded half up. One-shot Providers and compact profile rows print it, with `-` for an untimed row. `SpendWindow::merge` sums both counters, so one-shot tails carry the ratio of sums. Held Models hides TOK/S when every named row is untimed. When the column shows, an untimed named row and `Other` print a U+2013 placeholder, and `Other` does not count toward that decision. Held Providers and role rows omit the rate. Timing boundaries and filters belong to [spending.md](./agents/spending.md#response-timing).

Held row bars use `panel::resolve_panel_glyphs` to resolve only the filled meter role through the machine theme, while colours stay on the CLI palette ([theme.md](./theme.md#glyphs)). Filled glyph repeats are `round(usd / largest drawn row × (bar width / glyph cell width))`, including Other in the maximum, sized by `ratatui::text::Span::raw` so two-cell glyphs keep column alignment, and blank padding preserves the trailing columns without a track. Chart stacks use solid cells with eighth-block tops, yesterday's ghost uses solid `█` cells with colour or whole `░` cells without it, and the heatmap keeps its density glyphs. Dollar totals and cost per session use stats-local `fmt::fmt_usd`: `$0` at zero, `<$1` for positive amounts below a dollar, otherwise rounded whole dollars with grouped thousands. The rebuild receipt and assist timeline keep cents, JSON keeps raw numbers, and the shared theme formatters do not round this way. Token units are uppercase. Held token and agent-time cells and dashboard-mode Assists byte sizes and parked durations mute only unit letters, not digits or count nouns. Other rows skip inner unit styling to preserve their outer muted run. One-shot output and the assist timeline do not mute units.

### Recorded-since notes

A profile section can cover a window that starts before RimZ recorded roles or effort, and muted coverage text says so. Each clause shows independently when the selected window starts before its first-retained time: `roles recorded since DATE, earlier spend counts as No owner recorded` for `recorded_since_secs`, and `agent-time and messages recorded since DATE` for `effort_since_secs`. After a roles clause and a middle dot, the effort clause shortens to `agent-time and messages since DATE`. The text wraps at the Spend table's width. The window start is `Window::assist_since` at publication time: local midnight for Today, and the start of local day today minus 6, 29, or 363 for the others.

The one-shot coverage line prints above the first visible profile section, and a report without a visible profile section omits it. An explicit view keeps the window rule even with no rows and prints a `No <noun> spend recorded (<window>).` line. The held dashboard appends muted ` · roles since DATE` to the title of the first visible role section (Teams, else Agents including a header-only no-owner row, else Subagents) whenever it fits that section's column width, omitting it when no role section is drawn, and emits no effort-recording note. Effort-only history still renders profile sections when there are no spend-day buckets.

## Insights

Both heatmap summaries use `crates/rimz/src/cli/stats/panel.rs::grid_activity_summary`: active days and the busiest date come from the drawn span, beginning at `Grid::col_monday(0)` and ending today, independently of the selected window. The busiest date is the day with the most display tokens, even under `--dollars`. The legend is `N active days since Mon D · streak N days · busiest Mon D`. The streak reads `1 day` for one, the active-day count always says `days`, and the busiest date reads `–` when no day is active. Both dates print `Mon D YYYY` in earlier calendar years, keeping the day unpadded. The one-shot summary sits below the ramp key and wraps to 86 columns. The held summary sits beside the key whenever it fits with at least a two-column gap, preferring column 40 and sliding left to the frame's right edge when narrower. Otherwise it moves below and wraps to the frame width.

The current streak counts back from today, or from yesterday when today has no activity yet, so a quiet morning does not break a streak.

The streak and the JSON activity fields come from `panel::Activity::of` called with `Window::Year`, its only production argument: `active_days_28` counts the recent 28 days (`RECENT_ACTIVITY_DAYS`), while the busiest date and both streaks read the whole cached history. Its scoped branch for the 7-day and 30-day windows has no production caller.

The one-shot panel uses `panel::per_active_day`: dollars and days with tokens cover the same 1, 7, 30, or 364 local calendar days, today included. The one-shot row labels are `dollars (vs prior)`, `tokens + cache reads`, and `per active day`, and Today has a computed average. Held 7-day and 30-day chart titles instead print only the trend against the preceding equal span when it has spend, and the 52-week title has no comparison or average caption. One-shot Spend figures right-align to fixed column edges (columns 35, 52, 69, and 86, `COLUMN_EDGES` in `panel.rs`), so 7-day and 30-day trends run into the next column's padding without moving any figure. `panel::trend_label` prints `±0%` when the change rounds to zero and caps changes above 999% as `↑999%+`. The 7-day and 30-day trends compare the preceding equal span when it had dollars. Today and 52 weeks have no spend trend.

## Fitting the terminal

The dashboard is a pure frame renderer over published stats, per-tab assists, the active tab, and supplied terminal dimensions (`dashboard::Dashboard::frame`). It returns text and tab spans in screen coordinates. crossterm appears only at the held loop's terminal edge (`tui::TerminalModeGuard`, `tui::replace_frame`, and key and mouse events), and the sidebar pane's ratatui widget stack is not on this path, so tests assert on rendered text and paint-derived spans.

Width is `min(cols, 113)`, centred independently of the heatmap week count. From 100 columns (`PAIR_MIN_WIDTH`), Teams pairs beside Providers and Agents beside Subagents across two halves separated by a 3-column gap (`PAIR_GAP`); below 100 columns pairs stack and keep the same row shapes, and a band side whose partner draws nothing takes the full frame width. When the full tab rail exceeds the frame width, inactive tabs omit their totals and the active tab keeps its bracketed label and total. Every line is clipped by display width while preserving ANSI styles. On a tty, top padding is `(rows − tallest_tab_height) / 2` at the chosen fit step, shared across tabs. Tab spans cover only the painted label, total and active brackets, after horizontal clipping, margin and top padding. Removing the rail during height truncation removes its spans too. The final frame joins lines without a trailing newline, so replacing a frame of exactly the terminal height cannot scroll its first row offscreen.

The fitter measures tabs at each cumulative step in `LADDER` (`crates/rimz/src/cli/stats/dashboard.rs::LADDER`) until one overflows the row budget, and picks the first step where all four fit. All tabs share that step:

1. Full layout: big wordmark, heatmap, title blanks, full Assists, 7-row plot, 7 Models, 4 Teams, 3 Providers, 4 Agents and Subagents (step 0).
2. Collapse Assists to `Assists  N kinds · rimz stats --assists`, sharing the key-hint row when both fit with a two-column gap (step 1).
3. Drop the blank lines beneath the heatmap and chart titles (step 2).
4. Reduce named Agents and Subagents to three (step 3).
5. Reduce named Teams to three (step 4).
6. Reduce named Agents and Subagents to two (step 5).
7. Reduce named Teams and Providers to two (step 6).
8. Reduce named Models to four (step 7).
9. Reduce the plot from seven to four rows (step 8).
10. Reduce the plot to two rows (step 9).
11. Collapse the big wordmark and tagline to one centred `RimZ · The control room for your coding agents` line (step 10).
12. Drop the heatmap (step 11).
13. Drop Agents and Subagents (step 12).
14. Drop Teams and Providers (step 13).

The wordmark line (big or single-line), tab rail, chart, Models, and key hint stay through every ladder step. Beyond step 13, the body is clipped to terminal height while the final hint stays. An unknown row count uses step 0 without vertical padding. Empty history keeps the big wordmark through step 9 and switches to the single-line wordmark from step 10, followed by the fresh-machine copy, any assists, and the hint. Sections have one blank separator and no bottom padding. Only the held dashboard fits: the one-shot report scrolls and has no row budget.

## The held dashboard

`--refresh` runs `hold::run_refresh`. `TerminalModeGuard` puts the terminal in raw mode on the alternate screen with stdout click-and-wheel capture, so the dashboard owns the pane without adding mux scrollback, and keypresses and mouse reports arrive as events the loop drains. The guard disables capture on exit. `HeldStats` retains at most four spans from the last successfully painted frame. A left press inside one selects its window through the same outcome path as a jump key. Separators, other positions, wheel, releases and drags are ignored. Terminal text selection with a drag needs Shift.

One reusable worker thread (`hold::RefreshWorker`) loads through the elected service each cycle and sends back one `Result<Stats>`, with a panic caught and turned into an error. The foreground polls for events every 100 ms (`REFRESH_POLL_TICK`) and starts the next cycle once the refresh has landed and the 60-second deadline (`REFRESH_INTERVAL`) has passed. Until the first successful frame, a landed result moves the deadline to 5 seconds out (`EMPTY_REFRESH_RETRY`).

A failed refresh never exits. The first failure in a streak logs a warning and later ones log at debug until a refresh succeeds. `crates/rimz/src/main.rs::log_filter_for` turns stderr logging off for `stats --refresh` so a warning cannot smear the raw-mode frame, while the Sentry layer, when reporting is on, still captures it. A `RUST_LOG` in the environment overrides that default.

Each repaint picks one of three frames:

| State | Frame |
| --- | --- |
| a stats frame exists | the panel, even while later refreshes fail, with no staleness marker |
| no frame yet, a refresh failed | the wordmark and a centred `Spending refresh unavailable - retrying. <cause>`, ellipsized to the heatmap width for the terminal (`panel::render_unavailable`) |
| no outcome yet | nothing is written |

A history with no usage and no profile activity paints the wordmark (collapsing to the single-line wordmark only on very short panes), `No agent sessions recorded on this machine yet.`, the explanation that spend appears after the first session and comes from each agent's session files, any assist categories, and the hint. A resize repaints the current frame, and the first successful refresh replaces the unavailable frame in place. Each refresh result, successful or failed, pulls new assist records through `assist_log::HeldAssistLog`. A repaint reads no log: it reuses the `dashboard::TabAssists` rollups until a refresh changes the record set or the window starts move (local midnight, a timezone change). The earliest retained record dates the Assists header only when later than the selected window's start. A tab switch does not reread spending. Under `--hold` only quit handling and the hint differ.

| Key | Outcome |
| --- | --- |
| `←` / `→`, `h` / `l` | move one range without wrapping and repaint from the stats in hand |
| `t` / `w` / `m` / `y` (either case) | jump to Today / 7 days / 30 days / 52 weeks |
| `Tab` / `Shift-Tab` | cycle the window with wrap and repaint from the stats in hand |
| Left press on a tab | select its range through `KeyOutcome::SelectWindow` |
| `r` / `R` | reload the binary in place |
| `q`, `Ctrl-C` | quit, unless `--hold` is set |

Reload re-execs `reload::current_reexec_target()` with the original arguments through `reload::exec_current_args`. A failed exec ends the dashboard with `failed to reload stats: re-exec <path> failed: <error>`. The `r` key returns the reload outcome directly. A terminal event read or poll error also ends the loop, as a reload when a `SIGUSR1` is pending and as a quit otherwise. `SIGUSR1` sets a flag that the cycle reads and clears, and registering that handler replaces `SIGUSR1`'s default terminate disposition. `rimz reload` signals standalone dashboards and stats children whose parent is not a following supervisor. A following stats supervisor instead stops its stats child, execs the room's recorded build, and starts stats fresh from that image ([rimzd.md](./rimzd.md#following-the-room-build)). When no re-exec target resolves, the dashboard keeps running.

The final hint is `←/→ range · t/w/m/y jump · r reload · q quit`. `--hold` is a hidden flag that requires `--refresh` and exists for the `dashboard` view: the hint omits `q quit`, `q` and `Ctrl-C` become no-ops, and closing the pane still ends the process. `daemon_content::stats_argv` is exactly the resolved `rimz` binary followed by `stats --refresh --hold` ([rimzd.md](./rimzd.md#the-stats-supervisor)).

## Machine-readable surfaces

`--json` emits one document for the selected window (`crates/rimz/src/cli/stats/json.rs::stats_json`):

| Field | Holds |
| --- | --- |
| `as_of`, `timezone` | publication time (RFC 3339 with offset) and its timezone |
| `window`, `unit` | the selected window, and `usd` or `tokens` from `--dollars` |
| `roles_since`, `effort_since` | the first-retained local dates, each omitted when unknown |
| `sessions` | selected-window sessions |
| `active_days_28`, `longest_streak`, `current_streak`, `most_active_day` | always the Year computation over the whole history, whatever the window, so `active_days_28` keeps its meaning |
| `windows.today/week/month/year` | display tokens and dollars per window, with tool counts when nonzero |
| `models`, `providers` | every row with dollars or work tokens, unfolded, where the empty model id is a row named `Other`, and each row has optional `cache_hit_pct` and `tokens_per_sec` |
| `agents`, `subagents` | every admitted profile, unfolded: `profile`, `sessions`, `active_secs`, and the spend fields (`input`, `output`, `cached`, `cache_hit_pct`, `tokens`, `usd`, `share`, where `cache_hit_pct` is `null` for a zero denominator), with no model or rate |
| `teams` | every admitted team with `sessions`, `active_secs`, incoming `messages: {total, from_user}`, the spend fields, and `roles[]` rows of `role`, `sessions`, `active_secs`, `from_user`, `from_teammates`, `to_teammates`, and the spend fields |
| `days` | every local-date bucket with tokens and dollars |
| `no_owner` | selected-window `usd` outside Agents and Teams, fleet-dollar `share`, and `subagent_usd` with no recorded owner, omitted from explicit role views |
| `assists` | the selected-window [assist rollup](#the-assist-rollup), without events |

Every array is present even when empty, and every `share` is a fleet-dollar share. With an explicit view, `--json` emits `{as_of, window, agents|teams|subagents, roles_since?, effort_since?}` with only the selected array and the same admission (`json::roles_value`).

`--assists` prints the timeline instead (`assists::render_full`), and `--window` conflicts with it, while `-n` and `--all` require it. With no records it prints `no assists recorded`. Otherwise it reads both retained log generations with no date cutoff, keeps the effects classified by `AssistEvent::outcome`, and folds repeated outcomes within each subject's history of an assist kind before limiting the newest-first list to 50 lines (`-n 0` shows all retained, `--all` adds held attempts and steps that changed nothing). Each repeated line carries `×N over span` (`over span` omitted under one second). The closing `… N older assists; rimz stats --assists -n 0 for all` line counts the records outside the shown lines. `--assists --json` keeps one event per record with the same outcome filter and applies its limit to records, emitting `{as_of, rollup, events, older}`, where `as_of` is the read time in `MachineConfig::time_zone`, the zone spend history uses, and the rollup covers every retained record, not just the page.

### The assist rollup

The rollup counts only assists that took effect. In the held dashboard and in `--json`, the records start where the selected window starts (`Window::assist_since` at paint or read time), with Today at local midnight in the publication's timezone. One retained record set supplies all four dashboard suffixes. The rollup, default timeline, and repeat key share `AssistEvent::outcome`, which decides whether each record took effect, was held (including failed), or changed nothing:

| Assist | Takes effect when |
| --- | --- |
| stall notice | it has no error once queued for the parent, including a notice later withdrawn because its child run ended before delivery |
| stall nudge | it has no error once queued for the teammate, and counts under `stall_nudges` even when the immediate boundary attempt misses |
| stall interrupt | the note was typed (`stop_confirmed` or `stop_not_confirmed`) or the interrupt key was pressed (`stopped_not_typed`) with no error, counting under `stall_interrupts` |
| auto-approve | once-allow was pressed (`confirmed` or `unconfirmed`), counting under `auto_approvals` |
| auto-continue, cache keepalive, smart-compaction reminder, ceiling compaction, idle compaction, flip compaction | it was delivered |
| idle stop | the agent's pane closed, even with a cleanup error |
| hibernation | it hibernated (`hibernated = true`; older records use `unloaded = true`) |
| launch retry | the relaunch spawned |
| wake recovery | always: the wrapper writes a record only after the provider proved it started |
| auto-redeem | a window reset, since a stamp write that fails afterwards does not undo it |
| GC and temp eviction | it has no top-level error, so a partial sweep counts |
| port forward | it has no error: the local supervisor opened the forward |
| link open | it has no error: the laptop's platform opener started on the relayed URL |
| empty-dir grant | always: the provider-file write succeeded, independently of later launch preflights |
| untrusted cwd fallback | the child launched in its private directory (preparation and refused launches do not count) |
| spend rebuild | always: the helper writes a record only after at least one replacement append |
| molt, idle-stop withdrawal, judge decline, workflow transitions, resident launch, model alias, tier fallback, compact command, room resume | always: each counts as recorded |

`crates/rimz/src/cli/stats/assists.rs::category_entries` takes a `CategoryMode`: Dashboard omits held-attempt detail, counts Auto-compact requests as `compacts + held["compacts"]`, and hides zero-count categories. Timeline keeps effective counts and held detail. Both modes group counts by thousands and describe Auto-continue's duration as `(after 5.1h parked)`, not time saved. These are text projections, not changes to the rollup or timeline predicate.

`port_forward` events count under `port_forwards`, with failed opens under `held.port_forwards`. They are written on the laptop, so only that RimZ home's stats include them. A listener returning after a close counts as a new forward. Reopening an existing forward after a master replacement does not ([forward lifecycle](./remote.md#port-auto-forwarding)).

`link_open` events count under `link_opens` and `Laptop links:`, with failed opens under `held.link_opens`. Like port forwards they are written on the laptop, and repeats group by remote host. The record names the host and the URL's scheme and host, never its path or query ([the browser relay](./remote.md#the-browser-relay)).

`empty_dir_grant` events count under `empty_dir_grants` and the `Empty-dir trust:` category. The benefit names the provider, account, trusted folder, and profile when present, and the forensic line adds the provider file. Failed writes and a concurrent writer's completed grant produce no assist.

`untrusted_cwd_fallback` events count under `untrusted_cwd_fallbacks` and `Untrusted cwd:`. They carry `kind`, account `login`, `target`, private `cwd`, and optional `profile`. The benefit names the provider, account, target, and profile, and forensics add cwd. Repeated target/profile starts group by account as empty-root grants do, without merging the two categories. An explicit empty start has no fallback assist.

`soft_compact` counts the smart-compaction reminder under `soft_compacts` (`Compact reminder:`), only when delivered. A miss remains in `held.soft_compacts` and the forensic timeline. The `rimz agents compact` the agent then runs, and the continue queued behind it, add no assist: they are the caller's own command, recorded as message records.

A held or failed attempt increments `held` under the count it would have joined (`AssistEvent::count_key`), and the timeline header prints it beside that count: `Auto-compact: N (M held)`. Records of the freeze stage that older releases had are neither counted nor held. Four projections are easy to get wrong:

- A temp eviction increments `tmp_evictions`, never `sweeps`, and the timeline header's `Temp evictions:` row is separate from `Auto-gc:` and carries its held attempts. Its bytes join `reclaimed_bytes`, so the `Auto-gc:` byte detail is the combined GC and temp-eviction total, and it prints only when the `Auto-gc:` row does. The timeline keeps the handle, workspace, allocated reclaimed bytes, optional latest owner end, measured free bytes, and floor. Temp-unit bytes count hardlinks once per tree, measured free space can lag removal, and snapshots can retain the blocks. Ordinary GC bytes are apparent sizes.
- Automatic hibernations increment `hibernations`, even when `reclaimed_bytes` is 0 (such as off Linux), and `hibernate_reclaimed_bytes` sums their reclaimed bytes, kept apart from GC bytes. A record an older release wrote with `unloaded: true` counts the same way. Its freeze records (`frozen: true`, or `reclaimed_bytes` with neither flag) still parse and appear only under `--all`, without incrementing `hibernations`, `hibernate_reclaimed_bytes`, or `held`. Hibernate hold reasons enter `hibernate_holds`, the newest per `kind/agent_id`, whatever the record's outcome.
- `redeems` includes manual redemptions, which also count in `manual_redeems`. The `Auto-redeem:` row subtracts them, and no row prints manual redemptions, so their held attempts (`held.manual_redeems`) reach JSON only.
- The three workflow counts print as one `Workflow:` row, and the molts print as `Molts:`.

`crates/rimz/src/harness/assist_log.rs::Assist` owns the durable records and their fields, and `crates/rimz/src/harness/assist_log.rs::append` their rotation.

## Where the code lives

| File | Owns |
| --- | --- |
| `mod.rs` | `StatsArgs`, `Window`, `RoleView`, `Stats`, the three load paths, the shared constants, and the wordmark |
| `panel.rs` | one-shot breakdowns, shared heatmap and formatting helpers, the unavailable frame, and `emit` |
| `dashboard.rs` | the pure held frame, chart, folding, geometry and measured fit ladder, and per-tab assist projection |
| `hold.rs` | the `--refresh` loop, key and click handling, the reload signal and re-exec, the cold-walk spinner, and the progress line the rebuild reuses |
| `rebuild.rs` | the `--rebuild` handler: scope choice, summary, kept and deferred warnings, and the unattended assist |
| `assists.rs` | the assist fold, `Window::assist_since`, its panel rows, and the `--assists` timeline |
| `json.rs` | the `--json` documents and the `--assists --json` envelope |
| `fmt.rs` | token, dollar, and day formatting, unit muting, display names, and `weeks_for_terminal` |
| `tests.rs`, `tests/held.rs`, `tests/held/charts.rs`, `tests/held/columns.rs`, `assists/tests.rs` | the unit suites and held-frame snapshots |

## Tests

`tests.rs` and its `tests/held.rs` child cover rendered strings. Held snapshots cover all four tabs at 119×76 and 119×40, four colour-off stacked frames at 96×76, four caps-full daemon-held frames at 103×56, and empty history. A geometry matrix covers ten widths from 60 to 160 and every height from 10 to 90, checking line count, display width, a common fit step, and no final newline. `tests/held/charts.rs` covers the chart: tick rows and average collisions, bar counts and eighth-block tops, the ceiling ladder, the forecast hour and extension, and the yesterday ghost with and without colour. Click tests paint full, short, padded, clipped and truncated rails before driving `HeldStats` with mouse events. The PTY journey `stats_refresh_clicks_tabs_and_restores_mouse_capture_on_exit` checks capture enable/disable and an SGR click repaint. It does not prove real multiplexer forwarding. `tests/held/columns.rs` pins whole 119-column rows (spend, provider, role, heatmap, and average-line columns) to the reference mock. One-shot assertions cover active-day averages, trend alignment, independent coverage dates and placement, agent-time columns, clamped unassigned spend, grouped sessions, footer scope, activity, and fresh-machine copy. `assists/tests.rs` covers the fold and timeline lines, with one inline snapshot. The load paths run against temporary `RuntimePaths`: a published cache served without a walk, a publication served on its history day whatever its account day (`one_shot_serves_the_published_history_day_across_zones`), and a cold refresh publishing the rollups the sidebar reads. The held loop is driven through `key_outcome` and `HeldStats` without a terminal. Counted-open tests (`rimz::testkit::rotating_log_opens`) pin that a repaint opens no assist log and that a refresh reads only the appended bytes.

```sh
cargo xtask test 'cli::stats'
```

## See also

- [spending.md](./agents/spending.md): the walk, the incremental cache, the spending service, and the pricing behind every figure.
- [loops.md](./harness/loops.md#the-assist-log): the assist log.
- [rimzd.md](./rimzd.md): the `dashboard` and `rimzd` background views, including the stats supervisor.
- [theme.md](./theme.md): the palette and glyph resolution the panel uses.
- [Token Insight guide](../guide/insight.md): what the figures mean, for someone using RimZ.
