# Configuration

> How RimZ splits per-machine and repository configuration, which loader each caller uses, how unknown and removed keys behave, how lenient loads are memoized, which fields defer validation to use, and how profile tables record failures and built-in bases. The root lives in `crates/rimz/src/config.rs` and its submodules under `crates/rimz/src/config/`. For users, [configuration.md](../guide/configuration.md) owns file locations, layer precedence, and recovery; [trust.md](./harness/trust.md) owns per-item project trust.

## Tiers

Machine configuration comes from `$RIMZ_HOME` and `<agents_home>` (`crates/rimz/src/config.rs::MachineConfigFiles::machine`) and repository configuration from `<project_root>/.rimz/` ([configuration.md § Where your configuration lives](../guide/configuration.md#where-your-configuration-lives)); [trust.md](./harness/trust.md) owns which repository items stay held until granted and why machine policy stays outside project trust.

Effective launch configuration in `crates/rimz/src/config/effective.rs::load_with_roots` overlays granted repository definitions onto machine definitions without mutating the machine tier.

## Loaders and health checks

Runtime entry points call `crates/rimz/src/config.rs::MachineConfig::load_lenient`, which degrades unreadable or malformed `config.toml`, `theme.toml`, and `loop.toml` to built-in defaults with `crates/rimz/src/config.rs::ConfigNotices` while keeping valid Markdown definitions alongside definition failures ([configuration.md § When a file is broken](../guide/configuration.md#when-a-file-is-broken)); paths that act on machine policy (such as launch, worktree creation, browser daemon starts and restarts, room account resolution other than a default pin, delayed auto-approve presses, and automatic GC) call `crates/rimz/src/config.rs::MachineConfig::require_readable_core` or `crates/rimz/src/config.rs::MachineConfig::require_readable_core_for_launch` so an unreadable core file refuses them. A lenient reader is for display and enrichment.

Callers that must refuse a broken core or loop file use strict `crates/rimz/src/config.rs::MachineConfig::load` or `crates/rimz/src/config.rs::MachineConfig::load_with_agent_spec_sources`, which still recover `theme.toml` leniently ([theme.md § 1. Pick the raw palette](./theme.md#1-pick-the-raw-palette)).

Narrow readers skip Markdown definitions, packs, and workflows when a caller needs one slice: core-only readers (`crates/rimz/src/config/attention.rs::AttentionConfig::load_lenient`, `crates/rimz/src/config/accounts.rs::AccountsConfig::with_lenient`, `crates/rimz/src/config/harness.rs::HarnessConfig::load_smart_compact_lenient`, `crates/rimz/src/config.rs::MachineConfig::load_time_zone_lenient`, `crates/rimz/src/config.rs::MachineConfig::load_palette_from`, and the `sentry` feature reader on `crates/rimz/src/config/sentry.rs::SentryConfig`), loop-only readers (`crates/rimz/src/config/loop_.rs::LoopConfig::load_lenient` and strict `crates/rimz/src/config.rs::MachineConfig::load_loop`), the theme-only reader (`crates/rimz/src/config/theme.rs::ThemeConfig::load_lenient`), and the core-plus-theme readers (`crates/rimz/src/config.rs::MachineConfig::load_settings_lenient` and `crates/rimz/src/config.rs::MachineConfig::reload_settings_lenient`).

`crates/rimz/src/config.rs::broken_machine_files` collects parse, I/O, removed-key, account, account-budget, switched-on notifications, worktree-hook, theme, loop, and definition errors for `rimz doctor` (`crates/rimz/src/cli/doctor.rs::collect_machine_config`) and room judgment (`crates/rimz/src/room/judgment.rs::judge`) without changing runtime lenient loading.

`crates/rimz/src/config.rs::ConfigErr::Theme` formats without its file path so `crates/rimz/src/cli/doctor/render.rs::render_machine_config` does not duplicate `crates/rimz/src/config.rs::ConfigErr::path` (which `crates/rimz/src/cli/doctor.rs::collect_machine_config` stores separately, while `crates/rimz/src/room/judgment.rs::broken_config_notice` destructures `message` directly).

Off Linux, `crates/rimz/src/config.rs::MachineConfig::fall_back_to_host_isolation` runs before `crates/rimz/src/config/definitions/mod.rs::load` for machine isolation policy and again after it for loaded profiles so scoped isolation degrades to host idempotently while recording labels for doctor.

Loaders omit definitions that failed to load from the loaded profile and team maps, so callers reporting a missing team or profile ask `crates/rimz/src/config.rs::MachineConfig::definition_failure_for` (or `crates/rimz/src/config/effective.rs::LaunchAgents::definition_failure_for`) first and treat the name as undefined only on `None`.

## Unknown keys

Machine TOML parsing warns on unknown keys (`crates/rimz/src/config.rs::ConfigNotices`) rather than refusing the file so an older binary tolerates settings added for a newer one.

Some TOML boundaries refuse unknown keys instead of warning, either failing the parse (such as `crates/rimz/src/config/accounts.rs::NamedAccount`, [logins.md § Terms](./agents/logins.md#terms), and `crates/rimz/src/config/middleware.rs::MiddlewareConfig`) or refusing one row (`crates/rimz/src/config/loop_.rs::TaskEntry`, `crates/rimz/src/config/palette.rs::decode_pin_value`). `crates/rimz/src/config.rs::check_removed_core_keys` fails fast on renamed or removed tables and keys because silently dropping a renamed table would launch a surface the user never declared.

A hand-written `Deserialize` under `crates/rimz/src/config.rs::parse_toml_collecting` that should warn on unknown keys consumes them as `serde::de::IgnoredAny` so `serde_ignored` records them; returning an error instead fails the file on a strict load and drops it to defaults on a lenient load.

`rimz config get` and `set` decide whether a dotted path exists through `crates/rimz/src/config.rs::MachineConfig::is_known_document_key`, which walks the typed serde schema with `crates/rimz/src/config.rs::probe_known_key`. A field that eagerly deserializes into `toml::Value` or `serde_json::Value` accepts any nested path during that probe, so prefer typed serde fields or visitors; any remaining `Value`-buffering field needs a matching shape guard in `crates/rimz/src/config/edit.rs::is_unknown_buffered_path` (or a dedicated helper alongside `crates/rimz/src/config/edit.rs::is_unknown_remote_control_path`).

## Memo

`crates/rimz/src/config.rs::LOAD_MEMO` (full lenient machine load), `crates/rimz/src/config.rs::CORE_MEMO` (core-only lenient readers via `crates/rimz/src/config.rs::read_core_lenient`), and `crates/rimz/src/config.rs::LOOP_MEMO` (loop-only lenient reader via `crates/rimz/src/config/loop_.rs::LoopConfig::load_lenient`) share `crates/rimz/src/config.rs::read_memoized`; `crates/rimz/src/config.rs::MachineConfig::load_settings_lenient` reads core through `CORE_MEMO` and reads `theme.toml` unmemoized, while `crates/rimz/src/config/theme.rs::ThemeConfig::load_lenient`, `crates/rimz/src/config.rs::MachineConfig::load_palette_from`, `crates/rimz/src/config.rs::MachineConfig::reload_settings_lenient`, and `crates/rimz/src/config/sentry.rs::SentryConfig` read without populating a memo.

Each memo reuses its cached `Arc` within `crates/rimz/src/config.rs::CONFIG_STAMP_TTL` without re-checking the filesystem, and after that TTL re-checks the input stamp (`crates/rimz/src/config.rs::ConfigStamp` for `LOAD_MEMO`, `crates/rimz/src/disk/parse_cache.rs::StampedPath` for file memos) before re-reading; `crates/rimz/src/config.rs::LoadMemoKey` isolates entries across mount-view states and thread-local environment frames (used by `crates/rimz/src/hook_drain.rs::with_frame_env` and tests).

In-process writes to `config.toml`, `loop.toml`, and `theme.toml` call `crates/rimz/src/config.rs::forget_core_memos`, `crates/rimz/src/config.rs::forget_loop_memos`, or `crates/rimz/src/config.rs::forget_theme_memos` so subsequent reads in the same process observe the write within the TTL. `crates/rimz/src/cli/palette/model.rs::PaletteState::finish_act` calls `crates/rimz/src/config.rs::MachineConfig::reload_settings_lenient` after a quick-setting write because a child `rimz config` process wrote `config.toml`; it calls `crates/rimz/src/config.rs::forget_core_memos` and parses `config.toml` directly without the `crates/rimz/src/config.rs::read_stable` wait.

On a stamp miss, `crates/rimz/src/config.rs::read_memoized` caches only a read that `crates/rimz/src/config.rs::read_stable` saw settle, and otherwise returns the last cached value (or an uncached read on a cold memo), so a read that overlaps a write landing within the quiet window is not cached; [performance.md](./performance.md) gives the quiet window and attempt count.

Accepted gap: `crates/rimz/src/config.rs::STABLE_READ_QUIET` relies on mtime quiescence to detect concurrent edits; any future RimZ writer for a machine config file must publish atomically rather than rewriting in place.

## At-use validation

Fields whose typo should fail only the feature that reads them are stored raw and validated at use, such as `crates/rimz/src/config/agents.rs::AgentsConfig::startup_relaunch_wait`, `crates/rimz/src/config/agents.rs::AgentsConfig::auto_approve_delay`, `crates/rimz/src/config/agents.rs::HibernateConfig::after`, `crates/rimz/src/config/agents.rs::SubagentsConfig::linger`, `agents.shell` (validated by `crates/rimz/src/harness/launch.rs::resolve_agent_shell`), and the subagent deadline strings parsed in `crates/rimz/src/launcher/supervised.rs::resolve_deadline_ladder`.

Rejecting any of these during TOML deserialization would fail the whole `config.toml` parse under `crates/rimz/src/config.rs::MachineConfig::load_lenient`, resetting every `config.toml` setting to built-in defaults and recording an unreadable-file notice that blocks `crates/rimz/src/config.rs::MachineConfig::require_readable_core` callers.

## Profiles

Callers looking up a launch name in `crates/rimz/src/config/agents.rs::ProfilesConfig` check `crates/rimz/src/config/agents.rs::ProfilesConfig::failed` first (or resolve through `crates/rimz/src/harness/spec.rs`) so a failed row never falls back to a harness base, runtime variant, or another table; a configured `[agents.commands]` entry of the same name still wins.

A machine harness base that fails to load is omitted from the loaded rows and reported through `crates/rimz/src/config/agents.rs::ProfilesConfig::failed_base` so a launch moved onto its kind names the failure; a kind with no home or pack harness base adds no loaded row, and `crates/rimz/src/harness/spec.rs` falls back to `crates/rimz/src/config/agents.rs::ProfilesConfig::built_in_base` when a loaded harness base moves onto another kind (ordinary profiles use their own `crates/rimz/src/config/definitions/agent.rs::DefinitionSource::built_in_base`).
