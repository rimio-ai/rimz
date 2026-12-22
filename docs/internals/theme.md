# The theme core

The theme core turns the machine's `[theme]` config into the vocabulary every human surface paints with: color tones, glyphs, provider identity, and value formats. Five renderers paint with it: the CLI's `anstyle` output, the sidebar's ratatui frames, the ratatui picker of `rimz sessions`, the `rimz palette` view, and tmux pane-border labels. All five read the same resolved vocabulary.

The core lives in [`crates/rimz/src/theme/`](../../crates/rimz/src/theme/) and is renderer-neutral. It names every color as a `Tone`, and each renderer converts that `Tone` to its own terminal color type at the last moment, so the core depends on neither ratatui nor `anstyle`. Its output is display preference only: a theme changes what a frame looks like, never what an agent can do.

The [theming guide](../guide/theme.md) says what each knob does on screen, and [interface/sidebar.md](../interface/sidebar.md) says what each tone and glyph means. This page covers how resolution works and where to change it.

## The four layers

Color flows one way through four layers, and each layer holds one decision.

```text
Layer 1  Raw          theme/raw.rs              the scheme's terminal colors, verbatim
   │                                            background, foreground, six ANSI hues,
   │                                            bright blue, selection background
   ▼
Layer 2  Semantic     theme/palette.rs          thirteen named slots, two ramps, the derived tones
   │                                            good warn caution alarm accent cool meta
   │                                            body muted faint rule selection selection_bg
   ▼
Layer 3  Component    sidebar_pane/render/      one variant per fixed sidebar UI role
   │                  theme/component.rs        Sessions, TokenTotal, WorktreePrOpen, ...
   ▼
Layer 4  Carrier      cli/render/palette.rs     Tone → anstyle::Color
                      sidebar_pane/render/      Tone → ratatui::Color
                      theme.rs
                      cli/render/mod.rs         Tone → ratatui::Color (sessions and palette)
                      mux/tmux/options.rs       Tone → tmux #[fg=…]
```

Layers 1 and 2 are the shared core and never name a terminal color type. Layer 3 exists only in the sidebar, which has enough distinct fixed roles to need names for them, and `Component::resolve` returns a ratatui `Color` through the Layer 4 conversion. The CLI's `anstyle` output has no Layer 3: it reads Layer 2 through the accessors in `cli/render/palette.rs` and a typed state mapping. The `rimz sessions` picker and `rimz palette` each resolve their own `Palette` and share the carrier conversion in `crates/rimz/src/cli/render/mod.rs::tui_color`. Outside the Layer 3 and Layer 4 modules, sidebar and palette render code pass resolved colors around and write no color literal except `Color::Reset` (see [Boundaries](#boundaries)).

The tmux border carrier, `crates/rimz/src/mux/tmux/options.rs::pane_border_format`, resolves the machine theme at apply time. Provider kinds come from the agent registry and valid `[theme.providers]` keys. Agent titles use their provider brand, titles without a matching kind use `body`, and the current-command fallback uses `muted`. Origin leads (`PaneTitleOrigin`) use `meta` for teams and `accent` for loops and workflows, and the rest of the title keeps the provider brand. The sidebar border has no label. `Tone::Indexed` becomes `colour<n>` and `Tone::Rgb` becomes `#rrggbb` inside `#[fg=…]`. Borders use truecolor under `auto` (tmux downgrades for each client's capabilities) and indexed tones under `mode = "256"`. Existing windows take a changed theme at the next room open or reattach (`ensure_session`) or `rimz reload` (`reload::upgrade_live`). New windows take it from the `after-new-window` hook, which captures the theme when it is set, at sidebar open or reconcile.

Each kind of change lands in one layer. A scheme switch replaces Layer 1, and a slot override replaces one Layer 2 slot, so every call site follows without edits. A new sidebar element names a Layer 3 component instead of picking a color. Two fixed sidebar tones sit outside the layers and ignore the scheme: `CHIP_INK`, the near-black ink on colored chips, and `VALUE_FLASH_INK`, the money settle flash, both constants in `sidebar_pane/render/theme.rs`.

## Module map

| module | job |
| --- | --- |
| [`mod.rs`](../../crates/rimz/src/theme/mod.rs) | The public surface the CLI and sidebar import. |
| [`raw.rs`](../../crates/rimz/src/theme/raw.rs) | `RawPalette`, the imported scheme colors, and `derive_tones`, the one place raw hues gain semantic meaning. `RawPalette::DEFAULT` holds the default scheme's colors. |
| [`palette.rs`](../../crates/rimz/src/theme/palette.rs) | `Palette::resolve`: raw palette selection, slot overrides, depth quantization, the heat and calm ramps (`heat_tone`, `warm_heat_tone`, `calm_tone`, `budget_tone`, `pace_tone`), derived tones, `model_tones`, and `forecast_tone`. |
| [`tone.rs`](../../crates/rimz/src/theme/tone.rs) | `Tone`, a resolved `Rgb` or `Indexed` color awaiting a renderer. |
| [`oklab.rs`](../../crates/rimz/src/theme/oklab.rs) | Perceptual color math: `blend`, `lift_lightness`, `warm_toward`, `chromatic_distance`, and the gamut fit, plus WCAG contrast from linearized sRGB. |
| [`glyphs.rs`](../../crates/rimz/src/theme/glyphs.rs) | The glyph catalog (one row per `GlyphRole`), `GlyphSet::resolve`, and the first-run Nerd Font probes. |
| [`provider.rs`](../../crates/rimz/src/theme/provider.rs) | Provider display identity: name, emblem, emblem tints, brand color, and the pixel logo sources in tier order. |
| [`identity.rs`](../../crates/rimz/src/theme/identity.rs) | `Identity`, the two scheme-independent tones: Claude clay (`Identity::Claude`) and dollar green (`Identity::Money`). |
| [`fmt.rs`](../../crates/rimz/src/theme/fmt.rs) | Renderer-independent value formats (see [Shared value formats](#shared-value-formats)). |

The serialized config shape lives in [`config/`](../../crates/rimz/src/config/), so the theme core resolves types it does not define:

- `config/theme.rs` holds `ThemeConfig`, the style folds `effective_theme_mode` and `glyph_set_source`, and `crates/rimz/src/config/theme.rs::ThemeConfig::load_lenient`, which reads `$RIMZ_HOME/theme.toml` alone without reading `config.toml`, `loop.toml`, or Markdown definitions and without populating the machine-config memo (falling back to built-in defaults when missing, unreadable, or malformed).
- `config/color.rs` holds `ColorDepth`, `ThemeMode`, `ThemeColor`, `PaletteRole`, `Semantic`, and the xterm quantizer.
- `config/scheme.rs` holds the bundled scheme catalog, the Alacritty parser that `RawPalette` converts from, and `scheme_swatches`.
- `config/glyphs.rs` holds `GlyphRole` and its config names.

## Perceptual color math

Every derived tone goes through [`oklab.rs`](../../crates/rimz/src/theme/oklab.rs) (using Björn Ottosson's OKLab coefficients) instead of sRGB arithmetic, because an sRGB midpoint does not look like a midpoint. The three color transforms take and return 8-bit sRGB tuples with OKLab forms kept internal and plain round-trips clamping channels into sRGB, while the perceptual and contrast measures (`chromatic_distance`, `lightness`, and `contrast_ratio`) take 8-bit sRGB tuples and return `f32`. Four operations carry non-obvious design rules:

- `blend(left, right, amount)` interpolates in OKLab, so the visual midpoint lands where `amount` says.
- `lift_lightness(rgb, delta)` shifts lightness and holds hue. A brightening lift can overshoot the sRGB ceiling, where a per-channel clamp would skew hue (red toward pink, blue toward cyan), so chroma eases toward neutral just enough to fit. A dimming lift is a plain lightness drop.
- `warm_toward(base, target, rotate, chroma_scale)` rotates `base` a fraction of the way toward `target`'s hue, scales chroma, and holds `base`'s lightness. It keeps a derived hue vivid where `blend` would desaturate through the midpoint.
- `chromatic_distance(left, right)` measures Euclidean distance in the OKLab a-b plane; unlike hue angle, it stays defined for achromatic colors.

## Resolving a palette

`Palette::resolve(&ThemeConfig, ColorDepth)` is the single path from scheme to semantic slots. Every renderer calls it, and no other code derives the slots. Renderer effects such as the lifts in [Subtle steps and color depth](#subtle-steps-and-color-depth) start from its output. It runs four steps.

### 1. Pick the raw palette

`raw_palette_for_theme` resolves a raw palette in three steps:

1. an inline Alacritty `[colors.*]` table at the root of `theme.toml` (`config::parse_colors`)
2. `[theme] scheme`, a bundled scheme name or a file path (`config::explicit_scheme`), skipped when it names `config::DEFAULT_SCHEME`
3. `RawPalette::DEFAULT`, the compiled-in `TokyoNight Night` (`config::DEFAULT_SCHEME`) colors, used when neither step applies (pinned equal to the bundled file by `crates/rimz/src/theme/raw.rs::tests::default_raw_palette_matches_default_bundled_scheme`)

A malformed inline table or an unresolvable scheme name falls through to the next source, so resolution always returns a palette and never fails a render. The bundled catalog is the Alacritty files under [`crates/rimz/themes/alacritty/`](../../crates/rimz/themes/alacritty/). `crates/rimz/build.rs` compresses them into one embedded map that `config/scheme.rs` reads, and `cargo xtask theme-refresh` re-imports them from upstream. For single-scheme resolution, `crates/rimz/src/config/scheme.rs::lookup_bundled_scheme` streams the compressed catalog with a visitor and skips non-matching entries without populating `crates/rimz/src/config/scheme.rs::CATALOG` when it is not already loaded, so thin long-lived processes such as the unloaded hibernation hold retain no catalog heap.

The config health path reports what the fall-through hides. `broken_machine_files_in` in `config.rs` runs `config::scheme::validate_theme` over both configured sources (the inline table and `scheme`), independent of precedence, and returns one `ConfigErr::Theme` per invalid source. Each message names the palette actually in effect. Because `crates/rimz/src/theme/palette.rs::raw_palette_for_theme` is private, `crates/rimz/src/config/scheme.rs::validate_theme` repeats its precedence (`colors`, then `scheme`, then `DEFAULT_SCHEME`) to name that active palette, and `crates/rimz/src/config/scheme.rs::tests::the_named_effective_palette_is_the_one_the_renderer_resolves` pins the two together branch by branch. Room birth (`room::judgment::judge`, under `rimz start`) prints these as notices and still opens the room, and `rimz doctor` lists them in config health. `MachineConfig::load` does not run this check. A theme file that cannot be read or parsed becomes a `ConfigNotices::unreadable_files` entry in both strict and lenient machine loads. Only `ConfigEditor::get` keeps that read strict.

### 2. Derive the thirteen slots

`RawPalette::derive_tones` assigns meaning to the raw colors and returns a `config::Semantic`:

| slot | derivation |
| --- | --- |
| `good`, `warn`, `alarm`, `accent`, `cool`, `meta` | the scheme's six ANSI hues directly |
| `caution` | `warm_toward` from yellow toward red with richer chroma, giving an amber-orange on every scheme where a linear blend would wash out to coral |
| `body`, `muted`, `faint`, `rule` | four `blend` steps along the neutral ladder from background toward foreground |
| `selection` | `bright_blue` blended toward foreground and lifted in lightness, so a selected card never borrows a data hue |
| `selection_bg` | background blended gently toward the scheme's `selection_background` when supplied, else toward `blue` |

The neutral ladder steps from background toward foreground, which is why it darkens on a light scheme and brightens on a dark one. `selection_bg` stays close to the background because it fills a whole card, which wants far less contrast than a text-selection highlight. Beside sidebar card fills, `crates/rimz/src/cli/render/palette.rs::human_chip` and `crates/rimz/src/cli/render/palette.rs::system_chip` reuse `crates/rimz/src/config/color.rs::Semantic` field `selection_bg` as their contrasting foreground.

### 3. Apply slot overrides and quantize

Each slot in `ThemeConfig` is an optional `ThemeColor`: a `PaletteRole` name, an RGB hex, or a raw xterm index. A role names one of the scheme's raw Layer 1 colors (`RawPalette::role_rgb`), never another slot. An omitted slot keeps the derived tone. A role or RGB value then passes through `Tone::from_rgb`, which emits `Tone::Rgb` at truecolor depth and the nearest xterm index at indexed depth. A raw index becomes `Tone::Indexed` unchanged at both depths.

### 4. Build the ramps and derived tones

Beside the flat slots, `Palette` carries two ramps and four derived tones. None of them is a config slot.

| derived | built from | worn by |
| --- | --- | --- |
| heat ramp | stops `good → warn → caution → alarm` | the five ramp methods in the next table |
| calm ramp | stops `body → good` | the five ramp methods in the next table |
| `expense` | the heat ramp's `alarm` stop with chroma scaled (`INPUT_EXPENSE_CHROMA`) and lightness deepened (`INPUT_EXPENSE_DEEPEN`), so fresh input reads redder than a full context bar and lands on its own xterm cell at indexed depth | `Component::Input`, the `↘` fresh-input marker and the reddest tone on screen |
| `cache_expired` | the heat ramp's `alarm` stop blended toward `muted` by `CACHE_EXPIRED_GREY`, then depth-quantized | `Component::CacheExpired`: the context meter's expired-cache fill and lead glyph, its age clock, the stale line's age past the resolved or assumed ceiling when the card has a cache, and the card's expired-cache notice |
| `budget_exhausted` | the heat ramp's `alarm` stop blended toward the raw scheme background by `BUDGET_EXHAUSTED_DIM`, then depth-quantized | `Component::BudgetExhausted`: the strip of a fully spent pixel budget bar; the text bar keeps `alarm` |
| `fast_mode` | `warm_toward` from `warn` toward raw red, stepped in lightness (`FAST_MODE_LIGHTNESS_STEP`) and passed through the contrast walk below | `Component::FastMode` and the CLI's bold fast-mode badge (`crates/rimz/src/cli/render/palette.rs::fast_mode`) |

The fast-mode amber steps `FAST_MODE_LIGHTNESS_STEP` in OKLab lightness toward whichever of white or black contrasts more with the scheme background (white wins ties), then passes through `readable_rgb`, the bounded readability walk shared with `model_tones`. That walk lifts by `READABLE_CONTRAST_STEP` until the emitted color clears `MIN_READABLE_CONTRAST` (measuring the quantized cell's RGB at indexed depth), accumulating extra steps when a lift rounds back to the same 8-bit RGB so quantization plateaus do not stall it.

The ramps reach callers through five methods on `Palette`, and nothing outside `theme/` reads the stop arrays or `ramp_tone`:

| method | input | colors |
| --- | --- | --- |
| `Palette::budget_tone` | a remaining percent and the `[theme.display.budget_bar]` zones (0% always holds `alarm`) | the sidebar's provider budget bar and its window label, and the window percentages of `rimz accounts` |
| `Palette::pace_tone` | a `PaceReading` and the `[theme.display.budget_bar.burn_rate]` bands | the sidebar reset marker and the CLI pace reading: the heat ramp's warm tail for overburn, the calm ramp for underspend once elapsed share clears `COOL_PACE_MIN_ELAPSED`, and no tone at rest |
| `Palette::heat_tone` (via `Theme::heat_tone`) | an amount from 0 to 1 | the context meter, the remote link badge, and a reset-credit expiry within a week where redeeming is the user's (`▬`) |
| `Palette::warm_heat_tone` (via `Theme::warm_heat_tone`) | an amount from 0 to 1, mapped into the warm tail | the child quiet clock, and the card age clock's `warn → caution → alarm` cache warning band ([band width](./sidebar/sidebar.md#the-line-template)). An assumed clock stays muted until its ceiling (then takes `Component::CacheExpired` with no warning band), a card without a clock stays muted, and a no-cache card has no pin and keeps its stale-line digits muted. |
| `Palette::calm_tone` (via `Theme::calm_tone`) | an amount from 0 to 1 | a reset-credit expiry within a week where RimZ redeems (`⟳`), and the redeem-now glyph's breath between the body tone and `good` |

`Palette::budget_tone` and `Palette::pace_tone` serve the CLI and the sidebar directly, while `Theme::heat_tone`, `Theme::warm_heat_tone`, and `Theme::calm_tone` in `sidebar_pane/render/theme.rs` delegate to the matching `Palette` methods and convert the `Tone`. Internal `ramp_tone` (`pub(super)`) interpolates piecewise in OKLab across any number of stops, serving `Palette` and `crates/rimz/src/theme/glyphs.rs::nerd_font_probe_gradient`. `Palette::warm_heat_tone` maps `[0, 1]` into the warm tail starting at `HEAT_RAMP_WARM_START` (from `warn` onward) for readers whose low end should rest warm instead of healthy green: an idle agent is stale, not optimal.

Ramp stops resolve through `derived_rgb_slot`, which differs from a flat slot in one case. An override naming a raw xterm index 0 to 15 has a terminal-defined RGB value the core cannot know, so the ramp keeps the derived tone while the flat slot wears the override. An index of 16 or above converts through `xterm_rgb` and joins the ramp. The derived tones read their sources through the same rule: `expense` reads `alarm`, `cache_expired` reads `alarm` and `muted`, `budget_exhausted` reads `alarm`, and `fast_mode` reads `warn`. A user recolors a derived tone only through its source slot, so a new derived tone is also named in that slot's row of the [guide's slot table](../guide/theme.md#color-slots).

## Color depth and graceful degradation

Depth is decided at the renderer and passed into the core. `ThemeConfig::effective_theme_mode` folds the style preset into `[theme] mode`: an explicit `truecolor` or `256` mode wins. Under `auto`, the default, `style = "modern"` means truecolor and anything else stays auto, so writing `mode = "auto"` does not undo `modern`. `ThemeMode::depth(truecolor_advertised)` then returns `ColorDepth::Truecolor` or `ColorDepth::Indexed`. The advertisement comes from `tui::truecolor()` (`COLORTERM` or terminfo, cached once per process). The sidebar reads it in `Theme::for_sidebar`, the CLI when its `LazyLock` theme in `cli/render/palette.rs` first loads, and the picker in `PickerTheme::load`. `crates/rimz/src/tui.rs::truecolor` checks `COLORTERM` before terminfo because the terminfo probe spawns `tput` up to eight times (`Tc`, `RGB`, `setrgbf`, `setrgbb`, each with and without `-x`) on the start-up path.

### Subtle steps and color depth

Several sidebar cues are lightness shifts smaller than one step of the 256-color cube. At indexed depth the nearest cube cell is a jump that reads as a different color, so `sidebar_pane/render/theme.rs` renders each cue differently by depth:

| cue | truecolor | indexed | `NO_COLOR` |
| --- | --- | --- | --- |
| breathing pulse (`Theme::breathe`) | `lift_lightness` of the tone | base tone plus the sample's `DIM` or `BOLD` modifier | the modifier alone |
| unread blink and shimmer beam (`Theme::pulse`, `Theme::shimmer_cell`, through `Theme::lifted`) | lifted tone, held bold | base tone, bold toggled by pole or under the beam | the bold toggle alone |
| redeem-now breath (`Theme::calm_tone` at `animation::redeem_breath_amount`) | the calm ramp from `good` to the body tone, held bold | the same ramp, quantized to the nearest cube cell | held still, bold alone (`ResolvedAnimations::without_color`) |
| selected-card band and unread wash (`Theme::selection_band`, `Theme::unread_wash`) | `selection_bg` lightness stepped down by `highlight_steps.band` or up by `.wash` | the same directions, both stepped by `highlight_steps.indexed`, sized to move one cube cell | no fill |
| soft brand tone (`Theme::body_brand`): a calm card's name and lead glyph through `emphasize`, subagent type names, launched solo agent names, finished-roster names, and the off-screen focus marker's agent name | brand dimmed by `SOFT_BRAND_DIM` (0.05) | full brand | `Theme::body`, which is the `DIM` weight alone |

Cues that already span a full color step, such as the neutral ladder and the heat ramp, keep their color at every depth.

These helpers round-trip a color through RGB (`color_to_rgb`) and quantize it again, so at indexed depth "base tone" means the nearest 256-color cell to that RGB. For a slot override naming a raw xterm index 0 to 15, the helpers assume a fixed ANSI RGB for that index. The breathing, unread, and soft-brand cues then show a cube cell instead of the terminal's own color for that index. The `[theme.display.highlight_steps]` units are 0.01 OKLab lightness, and the defaults are `band = 5`, `wash = 1`, `indexed = 4`.

`NO_COLOR` (set and non-empty, read by `tui::no_color()`) drops color and keeps glyph shapes and weight modifiers, so every gauge, status, and marker still reads. The sidebar applies it in `Theme::style`, the helpers above, and the neutral chrome accessors: `Theme::body`, `muted`, and `faint` fall back to the `DIM` weight, and a chip (`Theme::chip`) drops its fill. The CLI applies it at the output stream: `render::out()` is an `anstream::AutoStream`, which strips ANSI when stdout is not a terminal, `NO_COLOR` is set, or `CLICOLOR=0`. The global `--color` flag overrides that choice: `never` always strips, and `always` keeps color even through a pipe or under `NO_COLOR` ([rust-conventions.md](../contributing/rust-conventions.md)).

## Glyphs

`GLYPH_CATALOG` in `theme/glyphs.rs` is the home of every shipped glyph. It holds one row per `GlyphRole`, in the enum's discriminant order: a Unicode glyph and an optional Nerd Font icon. The namespaces of `crates/rimz/src/config/glyphs.rs::GlyphRole` follow the sidebar's top-to-bottom reading order from `status` through `chrome` ([theme guide](../guide/theme.md#glyphs)). A `None` icon keeps the Unicode shape in both presets. The drawn gauges, box-drawing chrome, spines, spinner and clock heads, and the compacting wave all take that path, because the terminal grid draws them more precisely than an icon.

`GlyphSet::resolve(&ThemeConfig)` runs one pass:

1. `ThemeConfig::glyph_set_source` picks the preset: `[theme.glyphs] set` if present, else `nerd_font` under `style = "modern"`, else `unicode`.
2. Every role takes the preset's glyph, falling back to Unicode where the Nerd Font column is `None`.
3. Each inline override under `[theme.glyphs.<set>]` for the chosen set replaces its role.

The sidebar reads glyphs through `Theme::glyph(GlyphRole)`. CLI renderers call `theme_glyphs(&ThemeConfig)`, which resolves the set once and returns a lookup closure. `crates/rimz/src/theme/glyphs.rs` holds the shared status-head glyph and color defaults (`agent_status_head`, `agent_phase_head`, `status_head_glyph`, `status_head_color`), `crates/rimz/src/store/snapshot/row.rs::SidebarRow::status_head` maps agent and process rows onto those heads (applying compacting, delegating, thinking, and foreign-user process precedence), and `crates/rimz/src/store/snapshot/view/model.rs` holds the worktree and CI marker rules (`SidebarWorktreeGroup::pr_marker`, `SidebarWorktreeGroup::trunk_marker`, `WorktreeMarker::glyph`, `WorktreeMarker::tone`, `WorktreeCi::glyph`, `WorktreeCi::tone`).

Sidebar render code writes no shipped glyph by hand, with two exceptions. The spinner frame sequences live in `render/animation.rs`. The Nerd Font elapsed clock draws eighths from its own `NERD_AGE_SLICES` table in `sidebar_pane/render/labels/glyphs.rs` (`elapsed_glyph`), so `[theme.glyphs.nerd_font.clock]` quarter-face overrides do not reach those slices. The `over` override (`GlyphRole::ClockOver`) supplies the ring on the cache-expired line and on a child's quiet clock past the stall window. Card and wait age faces never ring: they use the hour scale (`hour_age_glyph`) and stay full past it.

Four roles carry rules of their own, in three entries:

- `meter.compaction_wall` keeps no Nerd Font icon in `GLYPH_CATALOG` so the auto-compaction end-stop (provider-native or RimZ-enforced) stays a terminal box-drawing character in both sets. Pixel meters draw the same end-stop in the `CompactionPoint` tone and include its presence and color in `MeterRaster`'s content key.
- `card.unloaded` keeps U+FE0E text presentation on its Unicode snowflake in `GLYPH_CATALOG` so terminals do not render emoji width. The card measures the resolved glyph's width, user overrides included, before admitting the badge after the handle.
- `card.message_queued` and `card.typing` carry both Unicode and Nerd Font icons in `GLYPH_CATALOG`. The card measures each resolved glyph's width, user overrides included, before it admits the message cluster.

Tab and window names are the exception to configured glyphs. `crates/rimz/src/sidebar/produce/tab_status.rs::TabStatus::glyph` appends a fixed status suffix (`!`, `?`, `⏸`, `⢿`, `✓`) to a Zellij tab or tmux window name, whatever the glyph set. `strip_status_glyph_suffix` removes a waiting, attention, paused, working, or done glyph from any built-in or configured set off the end of a name, so the mux backends can match a room tab by its base name.

`nerd_font_probe_glyphs` (eight catalog icons) and `nerd_font_probe_gradient` (a color sweep) back the color and icons questions of `rimz setup` in `cli/first_run.rs` (`Questions::ask_color`, `Questions::ask_icons`); a first plain `rimz` asks neither. Each asks whether the terminal renders its probe, and the review writes `theme.mode` or `theme.glyphs.set` only when the answer differs from the effective default, so the color and glyph halves of `modern` degrade independently. The probe checks only Nerd Font icons. The Unicode set relies on stock fallback fonts instead; because CI carries no fonts, `crates/rimz/src/theme/glyphs/tests.rs::unicode_glyphs_stay_in_fallback_covered_blocks` pins its codepoints to the Unicode blocks those fonts carry plus a short list of justified exceptions. When adding a row to `crates/rimz/src/theme/glyphs.rs::GLYPH_CATALOG`, verify a new Nerd Font codepoint against the font's cmap with fontTools and a new Unicode-set codepoint against stock fallback fonts with `fc-list ':charset=<hex>'`.

## Provider identity

`resolve_provider_identity(kind, styles)` resolves display name, ASCII emblem lines, emblem tints (`crates/rimz/src/agents/emblems.rs::EmblemTint` `start` and `len` are Unicode scalar `char` offsets into the row, not byte or display-cell offsets), and `BrandColor` from the registered agent definition (`agents::spec_by_kind`) and `crates/rimz/src/agents/emblems.rs::emblem_for`. Non-empty `[theme.providers.<kind>]` fields then win field by field:

- `product_name` replaces the name.
- `color` replaces the brand and leaves the art and its tints intact.
- `ascii_art` replaces the art and clears the tints, so the replacement paints in the single brand color.

The pixel logo is resolved beside it, by `resolve_provider_logos(kind, styles)` in [`theme/provider.rs`](../../crates/rimz/src/theme/provider.rs): the sources to try in order, a non-empty `logo` file first, then the shipped SVG (`agents::shipped_logo`) unless a non-empty `ascii_art` is set. The renderer draws the first whose image is ready and falls back to the text emblem when none is, so an `ascii_art` override keeps the text emblem on the pixel path. `currentColor` in either SVG takes the resolved brand as a truecolor value, and the file's other colors are drawn as written ([pixel logos](./sidebar/pets.md#provider-logos)).

An unregistered kind gets a title-cased name (`provider_title_case`) and a neutral grey indexed fallback. `resolve_provider_brand` returns the brand alone, without allocating the name or cloning emblem lines. Name, tab, and other color-only paths use it, and full dashboard panels use the whole identity.

`BrandColor::tone(&Palette)` converts a brand to a `Tone`. A registered definition's `BrandColor::Brand` carries both a truecolor RGB and a hand-picked xterm index. At indexed depth it emits the authored index instead of quantizing the RGB, because the nearest cube cell to a brand color is often not the one a person would pick. A configured `color` resolves like a slot override: a role through the palette, RGB quantized by depth, a raw index unchanged.

`crates/rimz/src/theme/palette.rs::Palette::model_tones` colors the models of the held `rimz stats` dashboard from one resolved brand per model (in rank order) and a co-visibility predicate. It builds a two-tier pool of readable candidates (each clearing `MIN_READABLE_CONTRAST` via `readable_rgb` and avoiding `muted`, which stays reserved for the Other row): tier one holds each distinct brand's tone (owned by that brand) plus the scheme's six normal hues (unowned), and tier two adds one distinct foreground blend per tier-one candidate under the same owner. Each model in rank order takes the nearest eligible unused candidate to its brand by `oklab::chromatic_distance` (tier one before tier two), never taking a candidate owned by another brand or matching another brand's authored color so contrast adjustment cannot steal a sibling brand's first tone. Once both tiers are exhausted, it reuses a candidate held by no co-visible model before falling back to the nearest tier-one candidate.

The held dashboard passes a ranked model union through `crates/rimz/src/cli/render/palette.rs::model_styles` and marks two models co-visible when one tab's full Models fold names both ([stats.md](./stats.md#held-dashboard-rows)). `model_styles` also pairs each model tone with `Palette::forecast_tone`, which blends a tone toward the scheme background until the emitted color differs from the original with strictly lower lightness contrast (falling back to the background when no blend separates).

Readability cannot assume scheme hues or provider brand colors clear `MIN_READABLE_CONTRAST` against a scheme's background, because many bundled schemes and brands miss that floor. Rules promising readable or distinct colors are tested over `config::scheme_swatches()` at both depths. `crates/rimz/src/theme/palette.rs::emitted_rgb` reads ANSI indices 0 to 15 as their xterm default RGB, so a terminal's custom ANSI palette can change their actual contrast or separation.

Identity depends only on the provider kind and the theme config, never on whether the dashboard shows that provider's panel. Human-facing provider names, agent handles, tabs, emblems, and the logo's brand color all resolve through it, and JSON fields keep the definition's own values. One field breaks that rule: `rimz accounts --json` serializes `product_name` from the resolved identity, so it carries a `[theme.providers.<kind>] product_name` override (`crates/rimz/src/sidebar/enrich/accounts.rs::ProviderReport`).

## Interface language

Four meanings cover every human-facing use of color, and a new surface picks from them instead of choosing hues.

| meaning | rule | home |
| --- | --- | --- |
| Identity | the resolved provider brand, for provider names, agent handles, tabs, and emblems. A provider logo image is identity that carries its own colors: `currentColor` in its SVG takes the resolved brand and every other color stays as the file draws it ([pixel logos](./sidebar/pets.md#provider-logos)). Model spend markers use readable scheme hues nearest that brand. Statuses, plans, and headings use their own roles. RimZ's own wordmarks in `rimz stats` and `rimz sessions` (which `rimz web` shows with no separate wordmark) wear the scheme `accent` slot; `scripts/install.sh` keeps literal amber (`#ffb454`) because it cannot read the theme. | `theme/provider.rs`, `theme/identity.rs`, `theme/palette.rs` |
| State | typed lifecycle values map to a state role, and a glyph or status word carries the same meaning without color | `cli/render/status.rs` (CLI), `theme/glyphs.rs`, `store/snapshot/row.rs`, `store/snapshot/view/model.rs` (shared status and worktree marks) |
| Hierarchy | `body` for primary content, `muted` for labels and metadata, `faint` for separators and placeholders, bold for emphasis. Headings are muted bold except the held stats dashboard's body-bold section titles. `accent` marks categories and RimZ wordmarks. | every renderer |
| Quantity | dollar green (`Identity::Money`) for currency, the token-category tones, and the heat ramp plus shape-readable bars for percentages and budgets | `theme/identity.rs`, `theme/palette.rs` |

In the CLI, `cli/render/status.rs` is the CLI State home, separate from the shared status-head colors in `theme/glyphs.rs`, and holds the whole CLI state mapping. `StateRole` names eight roles, and `role` maps each to a palette accessor:

| role | tone |
| --- | --- |
| `Success` | `good` |
| `Working` | `cool` |
| `Waiting`, `Paused` | `warn` |
| `Failed`, `Unavailable` | `alarm` |
| `Neutral`, `Unknown` | `muted` |

One function per typed enum matches it with no wildcard: `agent` (`AgentStatus`), `run` (`RunStatus`), `workflow` (the workflow `RunState`), `message` (`MessageStatus`), `trust_item` (`ItemState`, with `trust_items_summary` aggregating headings), `account` (`AccountStatus`), `provider` (`ProviderStatus`), `worktree` (`LandedVerdict`), `forward` (the `rimz remote ports` `ForwardState`), `lsp` (`lsp::registry::State`), and `loop_task` (`Status`). A new variant is then a compile error in this file, never a silent default that colors one state two ways in two commands. `lsp` returns the role instead of a style, because `render::verdict` and doctor's health tally consume it. `agent` also takes the `TurnPhase`: a running agent that is reasoning reads cool, and one that is acting reads good. A sleeping agent reads cool and an idle one muted. `account` reads `Ready` good and every account problem warn. `Unknown` maps no typed status: `rimz loop` passes it for a condition term whose value was not read, and `render::verdict` gives it the `?` glyph.

In the sidebar, `Component` in `render/theme/component.rs` is the equivalent for fixed roles, and `Component::resolve` is its one mapping to a palette slot. `Component::CompactionPoint` maps the context meter's wall and the identity label's point to `meta`, both at `DIM` weight, and the `/window` suffix uses `muted`. `Theme` has no `accent`, `cool`, or `meta` accessor, so sidebar render code reaches a categorical slot only by naming a component: the intent shows at the call site while the hue stays one central decision. The one other route is `render/animation.rs`, which reads the built-in status-head color defaults from `theme/glyphs.rs` (`status_head_color`, resolved through `Palette::animation_color`, with `None` for idle leaving an un-overridden idle head uncolored) and layers user `[theme.animations]` overrides over them. There the paused and sleeping heads default to `cool`, and the compacting wave to `meta`.

Two kinds of sidebar color stay off the component layer. Amount-driven tones come from `Theme::heat_tone`, `warm_heat_tone`, and `calm_tone`. Fixed positive, floor, and negative chrome (diff churn, unread banners, spent budget tracks) uses the flat `Theme::good`, `warn`, and `alarm`, where the tier name is the intent. Footer notice chips, leads, separators, overflow tags, and the active degraded alarm resolve through their own `Component` variants. Trunk and CI markers resolve through component roles (`Component::from_worktree_marker`, `Component::from_worktree_ci`), and `Component::resolve` delegates those variants to `WorktreeMarker::tone` and `WorktreeCi::tone` in `store/snapshot/view/model.rs` so a retune moves every surface together. The conflict marker and cockpit PR count share `Component::WorktreePrConflict` so a retune moves both.

Card marks have their own component tokens: `CardUnloaded` maps the unloaded-hibernation badge to `cool`, `PermissionModePlan`, `PermissionModeAsk`, `PermissionModeAcceptEdits`, `PermissionModeAuto`, and `PermissionModeYolo` map the live permission-mode marks to `cool`, `muted`, `meta`, `warn`, and `alarm`, `MessageQueued` maps the queued glyph to `cool`, and `Typing` maps the pen to `accent`. The queued count uses `body`. Adding a mark includes its component in `Component::ALL` and its slot in the [theme guide](../guide/theme.md#color-slots).

## Shared value formats

[`crates/rimz/src/theme/fmt.rs`](../../crates/rimz/src/theme/fmt.rs) and its inline unit tests own the shared renderer-independent value formats (clocks, ages, durations, counts, bytes, command previews, paths, and currency). The cross-module rules and non-obvious policies live below:

| helper | rule |
| --- | --- |
| `local_clock` | day-qualified local clock shared by workflow instants and capacity waits (paired with `age_short` in `held_start`) |
| `window_label`, `window_duration_label`, `duration_label` | `window_label` prefers a window's scope label, delegates known durations to `window_duration_label` (which collapses month-length spans to `mo` and otherwise delegates to `duration_label`), or falls back to `usage`; `duration_label` keeps exact units for non-window callers |
| `run_duration`, `active_duration`, `reset_countdown` | `run_duration` (which uses `crates/rimz/src/utils/time.rs::format_duration_coarse` below an hour) and `active_duration` share `reset_countdown`'s two-unit format (`reset_secs`) at an hour and above |
| `dollars_cap` | drops `.00` on whole amounts while `crates/rimz/src/agents/state.rs::BudgetPark::label` uses `BudgetWindow::fmt_spend` instead to keep two decimals beside spend |
| `currency2`, `currency_left`, `dollars_left` | truncate magnitudes toward zero so positive spendable credit is never overstated, except that `currency2` and `currency_left` show a nonzero negative amount under one cent as `-¥0.01` |

`crates/rimz/src/theme/fmt.rs::one_line` collapses non-empty lines with `; ` and passes control characters through unchanged, so pack- or repository-supplied text must go through `crates/rimz/src/packs/mod.rs::one_line` instead.

Fixed-width sidebar labels keep their own clipping and rounding in `sidebar_pane/render/fmt.rs`, where the column budget decides, and plan labels stay with the agent definition that owns the plan vocabulary.

## Boundaries

The theme applies to human presentation only. JSON, hook stdout, pane capture, scripting values, and streaming protocols stay canonical raw data, so neither configuration nor terminal capability can change a machine-readable contract, and ANSI emission stays inside the renderers. The one known break is the `product_name` field of `rimz accounts --json` ([Provider identity](#provider-identity)).

Four checks in [`xtask/src/invariants.rs`](../../xtask/src/invariants.rs) guard the boundaries, and `cargo xtask invariants` runs them. Test modules and test files are exempt from all four. The color check scans the `rimz palette` renderer (`cli/palette/`) beside sidebar render code. The `rimz sessions` picker is outside that scan and shares its carrier conversion with the palette.

| invariant | enforces |
| --- | --- |
| `ensure_no_hardcoded_ui_colors` | Sidebar and palette render code name a `Component` or a semantic accessor, never a ratatui `Color` variant. Only `Color::Reset` may be written by hand, and `Indexed` and `Rgb` values come from the theme pipeline. Exempt are any file named `theme.rs` (the render-side carrier) and anything under a `theme/` directory. |
| `ensure_cli_color_provenance` | CLI colors resolve through `cli/render/palette.rs` accessors, and no other CLI file constructs an `anstyle` color. |
| `ensure_no_hardcoded_glyphs` | Sidebar render code outside `render/animation.rs` writes none of the catalog's shipped glyph literals (a fixed list in the check) outside comments. It reads them through `Theme::glyph`. |
| `ensure_brand_resolution_single_home` | Only `agents/definition.rs`, `agents/adapters/plugin/mod.rs`, and `theme/provider.rs` contain the field access `.brand.color` outside tests. Everything else, including scenario presets, resolves the brand through the theme core. |

## Where to make a change

| to | change |
| --- | --- |
| retune a hue for every element that wears it | the slot's derivation in `RawPalette::derive_tones`, or, for one machine, the slot override in `theme.toml` |
| color a new sidebar element | add a `Component` variant, map it in `Component::resolve`, and add it to the test-only `Component::ALL`, which the coverage test in `render/theme/tests.rs` walks |
| color a new CLI state | the typed mapping in `cli/render/status.rs` |
| add a configurable glyph | add the role in the `glyph_roles!` table in `config/glyphs.rs`, then its row at the same position in `GLYPH_CATALOG`, then a commented row per set in `config/templates/theme.template.toml` (template tests walk `GlyphRole::ALL` and `AnimationRole::ALL`, so drift fails the build). A new literal also goes into the `ensure_no_hardcoded_glyphs` list, which nothing keeps in step with the catalog |
| retire a glyph or animation role | For a glyph, remove its row in the `glyph_roles!` table in `config/glyphs.rs` and its `GLYPH_CATALOG` row in `theme/glyphs.rs`. For an animation, remove its `AnimationRole` variant, its `ThemeAnimationsConfig` field, its `status_head_glyph` and `status_head_color` arms in `theme/glyphs.rs`, and its `builtin` arm in `sidebar_pane/render/animation.rs` (a field left behind still reads the old `[theme.animations.<role>]` table, so that table never warns). In both cases remove its template rows. An old override then loads as an unknown-key warning while other settings apply, so removal needs no compatibility code |
| change how a ramp sweeps | the stop arrays in `Palette::resolve_with_raw` (sampled by `Palette::heat_tone`, `warm_heat_tone`, and `calm_tone`) |
| brand a new provider | the agent definition's brand fields (`[theme.providers.<kind>]` stays the user's override) |
| refresh the bundled schemes | `cargo xtask theme-refresh`, which re-imports the upstream Alacritty catalog |
| add a shared human format | `theme/fmt.rs` |

Sidebar-only presentation lives with the sidebar renderer in [`sidebar_pane/render/`](../../crates/rimz/src/sidebar_pane/render/): animation roles, breath and shimmer sampling, and fixed-cell label geometry are in the [sidebar internals](./sidebar/sidebar.md), and the dashboard pet is in [pets.md](./sidebar/pets.md).
