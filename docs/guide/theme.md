# Theming

Your terminal already runs a color scheme you picked. RimZ reads the same Alacritty scheme files, so the sidebar and every `rimz` command can wear the palette you already stare at all day:

```sh
rimz config set theme "Catppuccin Mocha"   # the palette; rimz list-themes prints every bundled name
rimz config set theme.style modern         # truecolor plus Nerd Font icons
rimz config set theme.pets.enabled true    # an animated companion on the provider dashboard
```

Those three cover what most people change. The rest of this page goes a level down: individual color roles, glyph shapes, status-head animations, the sidebar's sizing, and each provider's branding.

All of it lives in one per-machine file, `~/.rimz/theme.toml`. `rimz config set` writes that file in place and keeps your comments; `rimz config init --print` prints the commented template, which carries every key on this page with its shipped default ([configuration](./configuration.md#the-files-in-your-home-directory)). A running sidebar picks up an edit on its next refresh, a second or two later, with no restart and no reload; the sidebar's own width is the one exception, under [Display](#display). A file that will not parse falls back to built-in defaults: `rimz start` prints one line naming the file and the line that broke it, but a sidebar that is already running just snaps to the defaults without a word. When the column changes in a way you did not ask for, `rimz doctor` names the file and the line.

If the file parses but a palette source is invalid, start and doctor report that source separately; other settings still apply. A running sidebar still falls back without a notice.

A theme changes what RimZ paints, never what an agent can do. Every element carries its state by shape first, so color reinforces the meaning rather than carrying it, and any palette stays readable, including no color at all. This page is the settings; [interface/sidebar.md](../interface/sidebar.md) is what each tone and glyph means on screen, and [the glyph legend](../interface/sidebar.md#reading-the-glyphs) is the meaning table.

## Color scheme

`theme.scheme` picks the palette. Unset, RimZ uses the bundled `TokyoNight Night`. The value is a bundled theme name or a path to an Alacritty TOML file, where `~` expands.

```toml
[theme]
scheme = "Catppuccin Mocha"
# scheme = "~/themes/rimz.toml"
```

The bundled catalog is the Alacritty export of [iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes/tree/master/alacritty), so a name resolves to the same palette in every terminal and every multiplexer. `rimz list-themes` prints all of them with color chips ([reference](../reference/cli/config.md#list-themes)); a name with spaces needs TOML quotes.

Set it through the command rather than by hand when you can. `rimz config set theme "Catppuccin Mocha"` is shorthand for `theme.scheme`, and it refuses a name or path it cannot resolve. If a hand edit names a scheme that does not exist, `rimz start` reports it without refusing the room, and `rimz doctor` lists the error. The start notice names the palette the sidebar keeps: valid inline colors if present, otherwise the default. Other theme settings still apply.

Every human `rimz` command resolves the same scheme, slot overrides, provider overrides, and color depth as the sidebar. Machine-readable output stays plain: JSON, hook decisions, pane captures, scripting values, and streams carry no theme styling. Browser rooms use the active scheme while `[web] style_client` is true, which is the default ([configuration](./configuration.md#web-access)).

### Paste a palette inline

To use a palette RimZ does not bundle without saving it as a file, drop an Alacritty `[colors.*]` block at the root of `theme.toml`. A valid inline palette wins over `scheme`, but start and doctor still report an invalid configured scheme.

```toml
[colors.primary]
background = "#1a1b26"
foreground = "#c0caf5"

[colors.normal]
red = "#f7768e"
green = "#9ece6a"
yellow = "#e0af68"
blue = "#7aa2f7"
magenta = "#bb9af7"
cyan = "#7dcfff"
```

Those are the required keys: `colors.primary.background` and `foreground`, plus the six `colors.normal` hues. Two more are optional. `colors.bright.blue` is the selection accent, falling back to `normal.blue`; `colors.selection.background` is the selected-card band. A block with a required key missing or a color RimZ cannot parse is reported by `rimz start` and `rimz doctor`. The sidebar uses the configured scheme if it resolves, otherwise the default; the start notice names which. If both sources are invalid, both are reported. Fix the named key in `theme.toml`; other theme settings still apply.

## Style preset

`theme.style` sets a color depth and a glyph set with one key. `modern` means truecolor plus the [Nerd Font glyphs](#glyphs); `default` means [automatic color depth](#color-depth) plus the shipped Unicode glyphs.

```toml
[theme]
style = "modern"   # or "default"
```

Either half can be set on its own instead. `theme.mode = "truecolor"` or `"256"` decides the depth whatever the preset says, and `theme.glyphs.set` decides the glyph set the same way, so you can take the Nerd Font icons at 256-color depth or pin truecolor and keep the Unicode glyphs. The one value that does not override is `mode = "auto"`, which means "let something else decide" and so leaves `modern` on truecolor.

`modern` expects a terminal that renders both halves, 24-bit color and a Nerd Font face. `rimz setup` probes the two separately and, at its review, writes an explicit `theme.mode` or `theme.glyphs.set` only where the answer changes what you would otherwise get, so either half can degrade on its own. [Installation](./installation.md#truecolor-terminal-and-a-nerd-font-optional) lists the terminals and fonts that qualify.

## Color depth

`theme.mode` sets the palette depth.

| value | depth |
| --- | --- |
| `auto` (default) | truecolor when the terminal advertises direct color, otherwise the same tones quantized to xterm 256 indexes |
| `truecolor` | always RGB |
| `256` | always indexed |

RimZ reads the advertisement from `COLORTERM` (`truecolor` or `24bit`) or from the `$TERM` terminfo entry; Ghostty, kitty, WezTerm, iTerm2, and Alacritty all set one. Inside a RimZ tmux room, RimZ stamps `COLORTERM=truecolor` when the room starts if the launching terminal advertised it, so `auto` resolves to truecolor despite tmux's `tmux-256color` default.

`NO_COLOR`, set to any non-empty value, strips color while keeping glyph shapes and the bold and dim weights, so every gauge, status, and marker still reads.

### What a 256-color terminal loses

Four sidebar cues are lightness shifts finer than one step of the 256-color cube. At indexed depth each falls back to something the cube carries cleanly; every other cue keeps its color at any depth.

| cue | at 256 colors | under `NO_COLOR` |
| --- | --- | --- |
| a breathing pulse | the base tone with a `DIM` or `BOLD` weight | the weight alone |
| the unread shimmer or blink | the base tone, bold toggled | the bold toggle alone |
| the selected band and the unread wash | one cube cell either side of `selection_bg` | no fill |
| the softened brand colors: a calm card's name and lead glyph, subagent type names, launched solo agent names, inactive-roster names, and the off-screen focus marker's agent name | the full brand color | the `body` tone |

The step sizes are [`[theme.display.highlight_steps]`](#highlight-steps).

## Color slots

A scheme gives RimZ a raw terminal palette: background, foreground, six hues, and a selection accent. From it RimZ derives thirteen slots, the roles everything on screen paints with. The slots are the layer to tune, because an override reaches every element that uses the slot and survives a scheme switch.

Each slot sits under `[theme]` and takes a palette role name (`background`, `foreground`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `bright_blue`), a `#rrggbb` hex, or a raw 0-255 xterm index. An omitted slot keeps the scheme's tone. A role name resolves through the active palette, so `good = "green"` tracks a pasted `[colors.normal] green` the same way it tracks a bundled scheme.

```toml
[theme]
good = "#a0d0a0"   # a hex retunes the slot
warn = 173         # a raw xterm index stays exact at every depth
caution = "yellow" # a palette role tracks the active [colors] table
```

| slot | what it paints |
| --- | --- |
| `good` | calm and positive: running tallies, low gauges, `+` additions, the `◌` cache-read marker, the compacted-context meter's glyph while it has no size estimate, and a closed reopenable launched solo's `✓` mark |
| `warn` | the caution floor: resting `?` waits, a waiting permission card's tool name, a waiting plan-approval card's `plan` label, a booked launch's `⚠` needs-a-fix segment and entry lead, the state word of a workflow run whose step waits, the card's live `auto` permission-mode mark, the low-mid gauge rung; turned toward amber and kept readable against the background for the fast-mode `ϟ` bolt |
| `caution` | the warm "hot, costly, or blocked until you act" amber: the gauge mid-band, the age-heat midpoint, the active stall lead and figures, the footer's warning and failure chips and their bold `⚠` lead, the conflicted pull request marker and cockpit PR count, and the `PREFIX`, `PANE`, `TAB`, `RESIZE`, `SCROLL` and `MOVE` room-mode marks on the key row above the footer |
| `alarm` | danger: failed `!`, a closed reopenable launched solo's `!` mark, the card's live `yolo` permission-mode mark, the active `sidebar degraded` footer alarm, the full-gauge crest, `-` removals (the fresh-input `↘` marker is a deeper red one step past it), greyed toward `muted` for an expired context meter and its age clock, and dimmed a little past halfway toward the background for a fully spent pixel budget bar |
| `accent` | data and branding: the `◎` sessions glyph, the `↗` output marker, the card's `✎` typing pen, a paste upload's `↑` and the received share of its bar, the pending and continuation keys of the which-key hint on the key row above the footer, and RimZ's wordmarks in `rimz stats` and `rimz sessions` (`rimz web` displays the sessions picker and has no separate wordmark) |
| `cool` | cool informational: large window tags, the `◇` token total, the paused `⏸` glyph, the card's `❄︎` unloaded-hibernation badge, the card's live `plan` permission-mode mark, and the card's `↧` queued-message glyph |
| `meta` | delegation and compaction: the `⧉` subagents, `⧖` waits, `▶` launched and `▷` booked headers on an agent card, the `◍` cache-write marker, the workflow badge, the team name on a waits, launched or booked entry, the card's live `edits` permission-mode mark, and the context meter's `┤` compaction wall and matching point label |
| `body` | body text: stat figures, subagent lines, the profile an awaited agent or booked launch entry names (and a launched solo entry with no recorded provider kind), worktree headers, workflow state words, active stall resource words, not-tracked fix text, and the card's due-message count |
| `muted` | chrome: labels, ages, subordinate values, the card's live `ask` permission-mode mark, the successor card's italic predecessor end reason (`after clear`), the running card's italic request retry text (`retrying ...`), a running card's current tool, a group header's `· branch` beside a lane label it differs from (and on the project checkout's header, the `root ·` label and seam when a branch is shown beside it), a workflow run's count of other open steps, the needs-you filter header, the fading stall lead and items, stall overflow tags, the footer's key-refusal and skipped-settings chips, their quiet `⚠` lead, and the `+N` notice overflow tag, the not-tracked suffix and `tip:` label, the compacted-context meter's empty track while it has no size estimate, a finished provider-native cancelled subagent's `⊘` lead, an unfired booked launch's `▷` lead, a fired one's or a closed reopenable launched solo's `–` lead, a launched entry's `▶` lead while it is `starting`, on a subagent, waits, launched or booked entry the `#` channel suffix, on a team entry the `team` tag and the stage's mark (`◉`, or the done mark once its board is `Done`), the subagents and waits section's paging line (`▸ +N done` / `▸ +M more`) and the `✓ done (N)` count on the subagents and waits line, a closed reopenable subagent or launched solo entry while its reopen is in flight, and every line of a card whose close has begun |
| `faint` | faintest chrome: measured bar tracks, unsupported card context meters and token marks (`value.unsupported`), the spent part of budget bars and the unknown budget track, the part of a paste upload's bar still to arrive, `·` separators (including between stall items and footer notice chips), dotted dividers, workflow detour connectors, nested subagent background-work markers, and dimmed inert entries (provider-native children, paneless children whose recorded session cannot resume, closed non-reopenable launched solos, and closed launched teams) |
| `rule` | the darkest chrome, one step below `faint`: the scrollbar track |
| `selection` | the selected card's bright `▌` spine, the light `▏` mark beside its cursor entry, and the dim `▎` lane bracket |
| `selection_bg` | the selected card's recessed background band |

Two rules keep the palette honest: `alarm` red marks danger, and one warm `caution` amber means "hot, costly, or blocked until you act" everywhere. The [expired context meter](./sidebar.md) and its age clock wear a fixed greyed red, `alarm` blended halfway to `muted`, not another tunable slot.

The four health slots also form a ramp, `good → warn → caution → alarm`, green through gold and orange to red, and the live meters slide along it. The context meter, the remote link badge, and the draining provider budget bar ride the whole ramp. The card age clock stays neutral until its [cache warning band](../interface/sidebar.md#the-card), then warms from yellow through orange to red using the agent's resolved lifetime, fallback included. A card with tokens whose lifetime resolves to `off` or `infinite` keeps a muted pin for an hour after its last request, then takes the expired greyed red. A [no-cache card](../interface/sidebar.md#the-card) has no pin, even during a hold, and its stale-line age stays muted. Its face never rings. The reset-countdown pace uses the warm tail, with a cool green tail of its own once spending runs well under pace.

An override joins the ramp when it is a hex color or an xterm index of 16 or above. A flat ANSI index of 0 to 15 is terminal-defined, so RimZ cannot know its RGB value: that slot wears your override while the ramp keeps the scheme's derived tone. Money figures sit outside the slots altogether, on a fixed dollar green (`#85bb65`), as does each provider's [brand color](#provider-styling). RimZ's wordmarks in `rimz stats` and `rimz sessions` (which `rimz web` displays with no separate wordmark) wear the `accent` slot, so switching schemes or overriding `accent` recolors them; the standalone installer keeps fixed amber (`#ffb454`) because it cannot read the theme.

## Glyphs

`[theme.glyphs]` shapes the sidebar's glyph vocabulary. `set` chooses the preset, `unicode` (the default) or `nerd_font`, and a `[theme.glyphs.<set>.<group>]` table overrides single glyphs on top of it. `rimz config set theme.glyphs nerd_font` is shorthand for `theme.glyphs.set`.

```toml
[theme.glyphs]
set = "nerd_font"

[theme.glyphs.unicode.tokens]
total = "◇"
```

Glyphs are grouped by where they appear as you read the sidebar down the column. The commented template shows every glyph of both shipped sets, group by group, so overriding one is uncomment-and-edit; a test walks the role catalog against the template, so a glyph RimZ can draw is a glyph you can restyle.

| group | what it covers |
| --- | --- |
| `status` | the leading status heads, one per state an agent can be in, plus the `⟲` repeated-tool marker |
| `cockpit` | the workspace, sessions, agents, and open-PR counters at the top |
| `tokens` | the token-accounting markers |
| `meter` | the drawn gauges, bars, and scrollbar; `compaction_wall` is the `┤` end-stop in both sets (override it with `"\|"` for a straight wall); `context_compacted` marks a compacted context until the first real reading (`↻` in Unicode, `` in Nerd Font), independently of `tokens.compaction`; it takes the fill's tone when an estimate fills the track, otherwise the healthy green start of the heat ramp, leaving the empty track `muted` |
| `clock` | age faces: cards and waits fill over an hour and stay full; `over` (`◉`) marks the cache-expired line or child quiet past its stall window, never a card age face or long wait |
| `value` | compact value qualifiers, such as the active-time `approx` marker, the `seam` separator between values (`·`), and the `unsupported` mark (`–` in both sets) drawn where an adapter does not report a card context reading |
| `worktree` | the group header's git story: branch and merge, ahead and behind, trunk state, PR and CI state; a collapsed inactive group's `expand`; the `dotted` rule that seals the selected header, draws the `external` divider, and flanks the inactive chip; and the inactive chip's `inactive_closed` / `inactive_open` |
| `pipeline` | a team's stage dots and workflow rails; `check_passed` (`◆`) and `check_future` (`◇`) distinguish reached and unreached checks |
| `workflow` | the run-level `held` mark (`⊘` in both sets) for capacity holds needing a fix; an agent's blocking ask keeps `status.waiting` (`?` in Unicode) |
| `card` | the agent card body: subagents (including `subagent_cancelled`, `⊘` in both sets), waits, launched agents and teams (`launched` is `▶` in both sets), booked launches (`booked` is `▷` / `󰃰`, and `booking_ended` is `–` in both sets), parked background, `unloaded` (`❄︎` / ``), `message_queued` (`↧` / `󱃚`) and `typing` (`✎` / `󰏫`) |
| `process` | the CPU, memory, and IO row |
| `keys` | the help overlay's action leads |
| `chrome` | framing, spines, tabs, badges, the search lead, the help-box frame, and the paste upload row; `stall` is `⧗` (Nerd Font `󰾆`), `stall_fading` is `↓` in both sets, `upload` is `↑` (Nerd Font ``), and `control_key`, the `⌃` of the upload row's cancel hint, is `⌃` in both sets |

Each glyph must occupy one or two terminal cells; RimZ refuses anything empty or wider. Use the second cell for a trailing space when a Nerd Font icon draws double-width.

Some shapes are identical in both presets, because the terminal grid draws them more precisely than any icon: the drawn gauges, the box-drawing chrome, the `worktree.dotted` seal, the spinner frames, and the `compacting` wave. Zellij and tmux tab names sit outside the vocabulary entirely. The status suffix RimZ appends to a tab name is always the built-in Unicode `?`, `!`, `⏸`, `⢿`, or `✓`, whatever the glyph set and your overrides say.

Nerd Font mode assumes a Nerd Font v3 or later face is active. Install one from [Nerd Fonts](https://www.nerdfonts.com/font-downloads) or a Homebrew cask ([installation](./installation.md#truecolor-terminal-and-a-nerd-font-optional)) and select it as your terminal font. A non-`Mono` build draws its icons double-width; that is when a glyph needs the trailing space.

The `status` group sets head shapes only. Their color, effect, and speed live in [`[theme.animations]`](#animations), where two of the names differ: the glyph `status.attention` is the animation role `failed`, and `status.done` is `success`.

## Animations

`[theme.animations]` themes the status heads the sidebar paints; [the glyph legend](../interface/sidebar.md#reading-the-glyphs) says what each head means. There are ten roles: `thinking`, `working`, `compacting`, `delegating`, `idle`, `success`, `paused`, `sleeping`, `waiting`, and `failed`, and the template carries a commented block for each.

Each role takes four optional fields, and an omitted field keeps the built-in, so a one-line override leaves the rest alone.

```toml
[theme.animations.thinking]
color = "clay"
speed = "fast"

[theme.animations.idle]
effect = "breathe"
```

- `frames` is a string, split into one frame per Unicode codepoint (`"⠁⠂⠄⡀"`), or an array, which keeps a multi-codepoint single-cell glyph intact (`["⏸︎"]`). Every frame must occupy exactly one cell.
- `color` takes a semantic slot (`good`, `warn`, `caution`, `alarm`, `accent`, `cool`, `meta`, `body`, `muted`, `faint`), a palette role name, the fixed brand tone `clay`, a `#rrggbb` hex, or a raw index.
- `effect` is `static` or `breathe`. `breathe` shows in three places: a subagent entry's lead glyph (`thinking`, `working`, and the six resting heads), the current stage of a team's pipeline line (its owner's `working` or resting head), and a busy process row (`working`). An agent card's lead glyph takes [the card's emphasis](#unread-attention) instead, so `breathe` on `compacting` or `delegating` shows nowhere. An explicit `static` also stills the pet motion that role drives, unless you supply multi-frame `frames`.
- `speed` is `slow`, `normal`, or `fast`, and paces both the frame advance and the effect.

The six resting heads (`idle`, `success`, `paused`, `sleeping`, `waiting`, `failed`) take their shape from [`[theme.glyphs] set`](#glyphs); the four spinners keep their Unicode frames in every preset. The cockpit's `? ! ⏸ ✓` counters show each head's still glyph. A literal blink is just a frame sequence, `frames = [" ", "!"]`.

### Unread attention

`theme.animations.unread` picks the signal an unread attention row carries. The lead glyph, the card name, the description, and the cockpit `?`, `!`, and `✓` buckets all take the same choice, so a row that needs you reads with one voice.

```toml
[theme.animations]
unread = "shimmer"   # or "bright", "blink"
```

| value | the lead row reads as |
| --- | --- |
| `shimmer` (default) | a light beam flowing across the glyph, name, and description, quickening with age |
| `bright` | a constant bright, bold crest, no motion |
| `blink` | a hard two-pole brightness toggle, quickening with age |

The moving signal is reserved for the one row that most needs you, the oldest unanswered `waiting` or `failed`. Every other unread row, an unread `✓` included, settles to the steady `bright` crest, so a single pane is the only thing moving. The one exception outside the cards is a provider block's reset-credit marker, which breathes while an agent on that account is stopped on a limit and redeeming a credit is worth it ([the sidebar reference](../interface/sidebar.md#the-provider-dashboard)).

An unread card also rests on a soft wash, the selection blue lifted a step, the way a mail inbox shades an unread line. The wash never moves and it survives every color depth, dropping only under `NO_COLOR`. Setting `effect = "static"` on `waiting`, `failed`, or `success` overrides the `unread` choice for that role and holds the row at a constant bold tone.

### Reset-credit breath

`theme.animations.redeem_breath` switches the reset-credit marker's breath. It is on by default; `false` holds the redeem-now marker still, green and bold, so bold alone carries the state, as it does on a terminal without colour.

```toml
[theme.animations]
redeem_breath = false
```

## Display

`[theme.display]` tunes the sidebar's sizing, render cadence, dashboard layout, and card detail, and its `popup` table sizes the palette popup.

| key | default | what it does |
| --- | --- | --- |
| `refresh_ms` | `100` | the animation and paint grid in milliseconds, clamped to 16 through 1000. Heads play frames in order, at most one per tick (slower with `speed`); late paints slow playback instead of skipping frames. Data polling keeps its own cadence |
| `pixel` | `auto` | `auto` lets kitty-graphics pets, context meters, provider budget bars, and provider logos paint where the terminal and multiplexer support them; `off` keeps all four drawn out of text cells |
| `width_percent` | unset | a fixed sidebar share of each view, clamped to 10 through `max_percent`. Unset means 30% on views wider than 240 columns or whenever pets are on, and 25% otherwise, also bounded by `max_percent`. Zellij uses the closest allowed 5% step |
| `max_cols` | `72` | column cap on the unpinned sidebar default |
| `max_percent` | `50` | maximum sidebar share, including widths you set with keys or dragging; clamped to 10 through 90. Zellij uses the nearest 5% step inside this bound (`44` permits at most 40%). The 24-column minimum wins on narrow views |
| `scrollbar` | `auto` | `auto` shows the overflow indicator only while the view moves; `always` and `never` pin it |
| `card_density` | `auto` | `auto` keeps the standard card; `expanded` keeps the stats line on every engaged card and opens every card's subagents and waits; `compact` trims resting cards |
| `stale_after_secs` | `86400` | Read idle and done cards quiet past this many seconds shrink to one line; `0` disables it, and `expanded` density never shrinks cards |
| `provider_tabs` | `auto` | how the dashboard picks between stacked provider blocks and a tab rail: `auto` tabs at three providers or more, `always` at more than one, `never` not at all |
| `provider_list` | unset | which providers appear and in what order. Unset ranks them by usage: running first, then recently used, then recently logged in. A list is a strict allowlist unless it contains `"all"`, which expands the rest in usage order at that position. [`rimz accounts`](../reference/cli/accounts.md#list) also lists the named providers first, but shows every provider and ignores `"all"` |
| `max_provider_blocks` | `3` | how many blocks a stacked dashboard shows before eliding the rest. A tab rail and an explicit `provider_list` both ignore it |

```toml
[theme.display]
width_percent = 30        # a fixed share; omit for the width-keyed default
card_density = "compact"
provider_list = ["claude", "codex", "all"]
```

Sidebar width is the one setting here a running sidebar does not pick up. `width_percent`, `max_cols`, and `max_percent` are read when a sidebar starts, so a live room keeps its current width until the sidebar restarts. Inside the room, `<` and `>` resize it immediately and outrank the default percentage and column cap, but never `max_percent` ([sidebar](./sidebar.md#setting-the-width)).

The context meter paints a pixel-precise stripe when `pixel = "auto"`, truecolor is active, and kitty graphics is available: directly in kitty or Ghostty, through tmux 3.6 or later with `allow-passthrough` on, or in a Zellij 0.45 or later room whose pane graphics query succeeds (an attached kitty-capable client, with `support_kitty_graphics_protocol` enabled). Its compaction end-stop shares the text wall's tone and position. Every other path draws the half-cell bar instead, as does `NO_COLOR`. The provider dashboard's budget bars follow the same rule: on that path each bar is one continuous slanted pixel bar in the cells of its `▰▱` text bar, and anywhere else, or when your theme overrides a mana glyph, it stays the text bar. Each dashboard block's emblem follows it too: on that path the provider's logo replaces the text emblem, and anywhere else the text emblem stays ([provider logos](#provider-logos)). Pets stay on cell art under Zellij ([pets](./pets.md#crisp-pixels-and-cell-art)). Setting `pixel = "off"` opts out of the pixel meter, the pixel budget bars, the provider logos, and pixel pets.

### Meter color stops

Three nested tables move the stops the sidebar's meters slide through. Every key is optional; the values below are the shipped ones.

`[theme.display.context_meter]` warms a card's context read out of green. By default, `scale = "compaction"` measures progress toward the effective auto-compaction point, including Codex's own setting when RimZ sets none, OpenCode's predicted default point, and a RimZ-enforced ceiling such as Antigravity's when below the model window and any provider point. A `┤` wall ends that track, and the identity line pairs the point with the model capacity (`372k/1M` for Claude or Antigravity, `372k/872k` for Codex, `835k/1M` for OpenCode). Without a known point, the meter stays window-scaled with no wall. `scale = "window"` restores the session's usable-window meter with no wall. Its single-number label still shows the published capacity, falling back to the usable window when unpublished.

Each of `green`, `yellow`, `amber`, and `red` names a percentage on the selected scale *and* an absolute token count, and the meter takes the worse of the two, so a large-window model that is calm by percentage still warms on sheer volume. Token stops stay absolute. Separately, the drawn fill is log-warped so the working range keeps its visual space instead of bunching at the left edge. Its strength follows the selected denominator: up to 256k the fill stays linear, and the curve reaches full strength at 1M. `log_scale = false` turns the warp off. The percentage and color stops never take that geometric warp; the fill and displayed percentage stop at 100% even if usage passes the compaction point.

```toml
[theme.display.context_meter]
scale = "compaction"
log_scale = true
green = { percent = 50, tokens = 128000 }
yellow = { percent = 70, tokens = 192000 }
amber = { percent = 80, tokens = 256000 }
red = { percent = 90, tokens = 384000 }
```

`[theme.display.budget_bar]` names the *remaining* budget percent at which the draining provider bar reaches each warm stop. Its nested `[theme.display.budget_bar.burn_rate]` colors the sidebar reset marker and the CLI pace reading instead, by how fast you are spending against how much of the window has passed. The values are percentages of even pace: `100` is on-pace, `200` is twice as fast as the window can sustain. Below `green` the pace tone starts cooling, and it saturates at `deep_green` once enough of the window has elapsed.

```toml
[theme.display.budget_bar]
yellow = 50
amber = 25
red = 10

[theme.display.budget_bar.burn_rate]
green = 67
deep_green = 33
yellow = 100
amber = 150
red = 200
```

### Highlight steps

`[theme.display.highlight_steps]` sets how far the selected band and the unread wash sit from `selection_bg`, in units of 0.01 perceptual lightness. `band` recesses the selected card and `wash` lifts the unread row, both at truecolor depth; `indexed` is the single 256-color cube step taken darker for the band and lighter for the wash.

```toml
[theme.display.highlight_steps]
band = 5
wash = 1
indexed = 4
```

### Popup size

`[theme.display.popup]` sizes the window `rimz palette --popup` opens. Each axis takes its percentage of the room's pane area, raised to a floor of 100 by 24 cells and capped at the ceiling and at the area itself, so a small terminal gets the whole area and a large one stops at the ceiling. A ceiling below the floor wins over it. Sizes count the popup's border. Values outside a key's range are kept in the file and clamped when the popup opens, and every open reads the file again, so an edit applies at the next open with no reload.

| key | default | what it does |
| --- | --- | --- |
| `width_percent` | `60` | target width as a share of the pane area, clamped to 10 through 100 |
| `height_percent` | `50` | target height as a share of the pane area, clamped to 10 through 100 |
| `max_cols` | `160` | width ceiling in cells, at least 34 |
| `max_rows` | `40` | height ceiling in cells, at least 10 |

```toml
[theme.display.popup]
width_percent = 70
max_cols = 140
```

## Provider styling

`[theme.providers.<kind>]` restyles one provider's dashboard block over the built-in defaults: its display name, ASCII emblem, pixel logo, and brand color (Claude clay `#d97757`, Codex blue `#2fb1d1`, Pi green `#27a077`, Open Code grey `#a0a0a0`). The brand color also styles agent titles in RimZ-owned tmux pane borders. Border colors update on the next room open, reattach, or `rimz reload`; newly opened windows take a changed theme after open, reattach, or sidebar reconcile refreshes their defaults. Set `[tmux] pane_border_status = "inherit"` to keep your tmux theme's labels instead.

```toml
[theme.providers.claude]
product_name = "Claude"
color = "#d97757"
ascii_art = """
 ▐▛███▜▌
▝▜█████▛▘
  ▘▘ ▝▝
"""
```

`color` takes a palette role, a `#rrggbb` hex, or a raw index. Every field is optional, so a color override leaves the shipped art and its built-in tints intact; an `ascii_art` override paints your replacement in the single brand color. A provider RimZ ships art for uses its own emblem, and every other kind gets the shared fallback.

### Provider logos

Where the dashboard draws pixel budget bars (`pixel = "auto"`, truecolor, a kitty or Ghostty client, and a pane wide enough for the emblem column), each block draws its provider's logo in the emblem's place: a mark three rows tall, centred on the block's detail lines. RimZ measures the part of the SVG that paints, so a transparent margin around your mark changes neither its size nor its centring; a mark wider than the emblem column at three rows is drawn as wide as the column and shorter, and an SVG that paints nothing visible draws as if `logo` were unset. RimZ ships a logo for every built-in provider. Point `logo` at your own SVG to replace it:

```toml
[theme.providers.claude]
logo = "~/.config/rimz/claude.svg"
```

The path is read as `theme.scheme`'s is, with `~` expanded; give it as an absolute or `~` path. The block picks the first of these that applies: your `logo`, then your `ascii_art` (a text emblem you set keeps the text emblem on the pixel path too), then the shipped logo, then the text emblem. A kind with no shipped logo, such as a plugin, keeps its emblem.

`currentColor` in the SVG takes the provider's brand color as your theme resolves it, a `color` override included, and every other color in the file is drawn as written. The file is treated as untrusted: RimZ reads at most 256 KiB, loads no image, file, or URL the SVG names, and rasterizes it off the paint path. Until the image is ready the block shows the next choice in the list. A `logo` RimZ cannot read, that is over the cap, or that is not valid SVG warns at `rimz start` with the file and the cause, shows in `rimz doctor`, and the block draws as if `logo` were unset until you fix the file or remove the key.

The sidebar reads the file when it first draws the logo, and again whenever a setting under `[theme]` changes or the sidebar restarts. An SVG rewritten in place at the same path keeps its old image until one of those happens; pointing `logo` at a new path picks up the new file at once.

Which blocks appear and in what order is a [Display](#display) setting; how RimZ finds the providers to show is in [configuration → Provider dashboard](./configuration.md#provider-dashboard).

## Pets

Pets put a small animated companion on the provider dashboard.

```toml
[theme.pets]
enabled = true
pet = "rocky"
```

The [pets guide](./pets.md) covers them: what the pet acts out, the built-in and [petdex.dev](https://petdex.dev/) catalogs, bringing your own sprite sheet, the pixel and cell-art render tiers, the widened sidebar that comes with them, and the offline and privacy story.

## See also

- [The sidebar on screen](../interface/sidebar.md): what every tone, glyph, bar, and animation on this page means when you see it.
- [Pets](./pets.md): the dashboard companion, its catalogs, and its render tiers.
- [Configuration](./configuration.md): the rest of `~/.rimz/`, and the sidebar settings that change what it does rather than how it looks.
- [Installation](./installation.md#truecolor-terminal-and-a-nerd-font-optional): terminals that carry truecolor and fonts that carry the Nerd Font icons.
