# Configuration

> How RimZ splits per-machine and repository configuration, which loader each caller uses, how unknown and removed keys behave, how lenient loads are memoized, which fields defer validation to use, and how profile tables record failures and built-in bases. The root lives in `crates/rimz/src/config.rs` and its submodules under `crates/rimz/src/config/`. For users, [configuration.md](../guide/configuration.md) owns file locations, layer precedence, and recovery; [trust.md](./harness/trust.md) owns the project trust hash.

## Tiers

Per-machine configuration lives under `$RIMZ_HOME` (`config.toml`, `theme.toml`, `loop.toml`) and `<agents_home>` (Markdown definitions and packs) outside any repository, so machine policy never enters the project trust hash (`crates/rimz/src/config.rs::MachineConfigFiles::machine`, `crates/rimz/src/config.rs::MachineConfig`).

Repository configuration lives under `<project_root>/.rimz/config.toml`, `<project_root>/.rimz/{agents,subagents,teams,traits}/*.md`, and `<project_root>/.rimz/workflows/<name>/`, stays inert until trusted, and enters the executable-surface hash in `crates/rimz/src/trust.rs::ExecutableSurface` ([trust.md](./harness/trust.md), [configuration.md § Where your configuration lives](../guide/configuration.md#where-your-configuration-lives)).

Effective launch configuration in `crates/rimz/src/config/effective.rs::load_with_roots` overlays trusted repository definitions onto machine definitions without mutating the machine tier.

## Loaders and health checks

Runtime entry points call `crates/rimz/src/config.rs::MachineConfig::load_lenient`, which degrades unreadable or malformed `config.toml`, `theme.toml`, and `loop.toml` to built-in defaults with `crates/rimz/src/config.rs::ConfigNotices` while keeping valid Markdown definitions alongside definition failures ([configuration.md § When a file is broken](../guide/configuration.md#when-a-file-is-broken)); launch and worktree paths call `crates/rimz/src/config.rs::MachineConfig::require_readable_core` (or `crates/rimz/src/config.rs::MachineConfig::require_readable_core_for_launch`) so an unreadable core file refuses actions that depend on machine policy.

Inspection callers use strict `crates/rimz/src/config.rs::MachineConfig::load` or `crates/rimz/src/config.rs::MachineConfig::load_with_agent_spec_sources`, which fail on core or loop errors and still recover an unreadable or malformed `theme.toml` leniently into notices; among full-config readers, `crates/rimz/src/config/edit.rs::ConfigEditor::get` checks `theme.toml` strictly before delegating to `crates/rimz/src/config.rs::MachineConfig::load_from` so a broken theme refuses cleanly rather than falling back with a warning.

Narrow readers skip Markdown definitions, packs, and workflows when a caller needs one slice: core-only readers (`crates/rimz/src/config/attention.rs::AttentionConfig::load_lenient`, `crates/rimz/src/config/accounts.rs::AccountsConfig::with_lenient`, `crates/rimz/src/config/harness.rs::HarnessConfig::load_smart_compact_lenient`, `crates/rimz/src/config.rs::MachineConfig::load_time_zone_lenient`, `crates/rimz/src/config.rs::MachineConfig::load_palette_from`, and the `sentry` feature reader on `crates/rimz/src/config/sentry.rs::SentryConfig`), loop-only readers (`crates/rimz/src/config/loop_.rs::LoopConfig::load_lenient` and strict `crates/rimz/src/config.rs::MachineConfig::load_loop`), the theme-only reader (`crates/rimz/src/config/theme.rs::ThemeConfig::load_lenient`), and the core-plus-theme reader (`crates/rimz/src/config.rs::MachineConfig::load_settings_lenient`).

`crates/rimz/src/config.rs::broken_machine_files` collects parse, I/O, removed-key, account, account-budget, switched-on notifications, theme, loop, and definition errors for `rimz doctor` (`crates/rimz/src/cli/doctor.rs::collect_machine_config`) and room judgment (`crates/rimz/src/room/judgment.rs::judge`) without changing runtime lenient loading.

`crates/rimz/src/config.rs::ConfigErr::Theme` formats without its file path because both `crates/rimz/src/cli/doctor.rs::collect_machine_config` and `crates/rimz/src/room/judgment.rs::broken_config_notice` prefix `crates/rimz/src/config.rs::ConfigErr::path` themselves, pinned by `crates/rimz/src/config/tests.rs::broken_machine_files_reports_theme_without_failing_strict_load`.

Off Linux, `crates/rimz/src/config.rs::MachineConfig::fall_back_to_host_isolation` runs before `crates/rimz/src/config/definitions/mod.rs::load` for machine isolation policy and again after it for loaded profiles so scoped isolation degrades to host idempotently while recording labels for doctor.

Loaders omit definitions that failed to load from the loaded profile and team maps, so callers reporting a missing team or profile ask `crates/rimz/src/config.rs::MachineConfig::definition_failure_for` (or `crates/rimz/src/config/effective.rs::LaunchAgents::definition_failure_for`) first and treat the name as undefined only on `None`.

## Unknown keys

Machine TOML parsing warns on unknown keys (`crates/rimz/src/config.rs::ConfigNotices`) rather than refusing the file so an older binary tolerates settings added for a newer one.

Strict refusal replaces unknown-key warnings at targeted TOML boundaries: `crates/rimz/src/config/accounts.rs::NamedAccount` uses `deny_unknown_fields` because a mistyped `home` must not launch an account into a different provider home; `crates/rimz/src/config/middleware.rs::MiddlewareConfig` refuses any key other than `launch`; `crates/rimz/src/config/loop_.rs::TaskEntry` refuses unknown keys per row (recording the row in `refused` rather than emitting unknown-key notices); `crates/rimz/src/config/harness.rs::KeepWarmFields` and `crates/rimz/src/config/palette.rs::CombinationKey` reject unknown keys inside their blocks; and `crates/rimz/src/config.rs::check_removed_core_keys` fails fast on renamed or removed tables and keys because silently dropping a renamed table would launch a surface the user never declared, leaving genuine TOML syntax errors to the typed parse.

Any hand-written `Deserialize` parsed through `crates/rimz/src/config.rs::parse_toml_collecting` must consume unknown keys as `serde::de::IgnoredAny` so `serde_ignored` records them in `unknown_keys`; returning a deserialization error instead fails the whole file on a strict load and drops the whole file to defaults on a lenient load.

## Memo

`crates/rimz/src/config.rs::LOAD_MEMO` (full lenient machine load), `crates/rimz/src/config.rs::CORE_MEMO` (core-only lenient readers via `crates/rimz/src/config.rs::read_core_lenient`), and `crates/rimz/src/config.rs::LOOP_MEMO` (loop-only lenient reader via `crates/rimz/src/config/loop_.rs::LoopConfig::load_lenient`) share `crates/rimz/src/config.rs::read_memoized`; `crates/rimz/src/config.rs::MachineConfig::load_settings_lenient` reads core through `CORE_MEMO` and reads `theme.toml` unmemoized, while `crates/rimz/src/config/theme.rs::ThemeConfig::load_lenient`, `crates/rimz/src/config.rs::MachineConfig::load_palette_from`, and `crates/rimz/src/config/sentry.rs::SentryConfig` read without populating a memo.

Each memo reuses its cached `Arc` within `crates/rimz/src/config.rs::CONFIG_STAMP_TTL` without re-checking the filesystem, and after that TTL re-checks the input stamp (`crates/rimz/src/config.rs::ConfigStamp` for `LOAD_MEMO`, `crates/rimz/src/disk/parse_cache.rs::StampedPath` for file memos) before re-reading; `crates/rimz/src/config.rs::LoadMemoKey` scopes `LOAD_MEMO` entries by mount-view state and either the current working directory (frameless) or the active test environment frame (`crates/rimz/src/config.rs::LoadMemoScope`).

In-process config writes call `crates/rimz/src/config.rs::forget_core_memos` or `crates/rimz/src/config.rs::forget_loop_memos` so subsequent reads in the same process observe the write without waiting for the TTL to expire.

On a stamp miss, `crates/rimz/src/config.rs::read_stable` refuses to cache a read whose input stamp changed across the read or whose mtime falls within `crates/rimz/src/config.rs::STABLE_READ_QUIET`, keeping the last quiet cached value instead so a torn in-place edit cannot poison the memo with built-in defaults.

Accepted gap: `crates/rimz/src/config.rs::STABLE_READ_QUIET` relies on mtime quiescence to detect concurrent edits; any future RimZ writer for a machine config file must publish atomically rather than rewriting in place.

## At-use validation

Fields that a lenient load must not reset to defaults on a typo are stored raw and validated at use: `crates/rimz/src/config/agents.rs::AgentsConfig::startup_relaunch_wait`, `crates/rimz/src/config/agents.rs::AgentsConfig` field `shell` (validated by `crates/rimz/src/harness/launch.rs::resolve_agent_shell`), `crates/rimz/src/config/agents.rs::HibernateConfig::swap_schedule`, `crates/rimz/src/config/agents.rs::HibernateConfig::unload_after`, and `crates/rimz/src/config/agents.rs::SubagentsConfig::linger`.

Rejecting any of these during TOML deserialization would fail the whole `config.toml` parse, turning a single mistyped field into a silent fallback to built-in defaults for every setting under `crates/rimz/src/config.rs::MachineConfig::load_lenient`.

## Profiles

`crates/rimz/src/config/agents.rs::ProfilesConfig` holds loaded rows in `.0`, per-table failed rows in `.1` (queried via `crates/rimz/src/config/agents.rs::ProfilesConfig::failed` and populated during project, team, and embedded-workflow resolution in `crates/rimz/src/config/effective.rs::load_with_roots`, `crates/rimz/src/config/definitions/project.rs::resolve_repo_definitions`, `crates/rimz/src/config/definitions/team.rs::load`, and `crates/rimz/src/config/definitions/team.rs::load_repo`), failed machine harness bases in `.2` (queried via `crates/rimz/src/config/agents.rs::ProfilesConfig::failed_base` and populated only at machine load in `crates/rimz/src/config/definitions/mod.rs::load`), and built-in harness bases in `.3` (queried via `crates/rimz/src/config/agents.rs::ProfilesConfig::built_in_base` and populated in `crates/rimz/src/config/definitions/mod.rs::load` when `.0` is non-empty).

Callers looking up a launch name check `crates/rimz/src/config/agents.rs::ProfilesConfig::failed` first (or resolve through `crates/rimz/src/harness/spec.rs`) so a failed row never falls back to a harness base, runtime variant, command, or another table.

A machine harness base that fails to load is omitted from `.0` and recorded in `crates/rimz/src/config/agents.rs::ProfilesConfig::failed_base` so a launch moved onto its kind names the failure; a kind with no home or pack harness base adds no row to `.0` and runs on `crates/rimz/src/config/agents.rs::ProfilesConfig::built_in_base` when a launch moves onto that kind.
