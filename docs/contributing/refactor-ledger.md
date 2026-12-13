# Refactor ledger

The memory between passes of the [refactor program](./refactor-program.md): where the program stands, what has been reviewed, and which upward edges are intended. A pass reads it first and edits it last. `cargo xtask atlas survey` parses the tables under `## Module verdicts` and `## Admission intents` (`xtask/src/atlas/ledger.rs`), so their column shapes are a contract; the other sections are prose. The ledger holds state, not history: each pass (or, in a [full round](./refactor-program.md#full-rounds), each batch's closing piece) rewrites Status whole, and pass figures go in their PR and record commit. Keep every note to one clause.

## Status

- **Survey:** base `c4679ab997`: 9143 scoped commits (pace window 2286), 24 admission intents, 247 holds; no parse failures, ledger problems, pending restamps or ambiguous verdict keys. Stale keys: `guard:$0Some($1)=&$2.degraded`, `shape:auto_flag+blocking_tool_kind+optional_payload_string+session_start_signal+tool_effect` and `shape:kind+path+std::fs::read_dir+to_str`. Open families: 10 shape families (7 across `agents/adapters`, plus `sidebar_pane/render` span builders, `poll` loops and `config/engine`/`mcp_tools` launch wrappers) and 20 guard families (8 suppressed by verdict).
- **Seam queue:** none queued; a seam a survey surfaces is added here as `queued` and picked before module passes; a landed seam leaves the list, its direction living in `refactor-target.toml` and the module's `AGENTS.md`.
- **Reopened:** 75 rank rows reached their reopen count, led by `agents/adapters/claude`, `store/snapshot/view`, `sidebar_pane/render/sections`, `message` and `store/writer`.
- **Never reviewed:** 269 library rank rows carry no hold, led by `hook_drain`, `sidebar_pane/app/loop_state`, `agents/adapters/codex/(root)`, `store/snapshot/project` and `harness/schedule/runner`; some ledger rows (`harness/schedule`, `lsp`, `store/snapshot`) sit above the granularity the survey ranks and so hold no rank row. Binary modules and test-only rows carry no hold.
- **Unreviewed admissions:** `crates/rimz/src/config` to `harness::auto_redeem` (2), `harness::name` (1), `harness::signal` (1) and `harness::workflow_script` (1); `crates/rimz/src/message` to `harness::hibernate` (16), `launcher::agent_pane` (2), `harness::budget` (1), `harness::deadline` (1) and `harness::scratch` (1); `crates/rimz/src/message/send.rs` to `harness::hibernate` (7) and `launcher::agent_pane` (2); `crates/rimz/src/agents` (5) and `crates/rimz/src/agents/adapters/antigravity` (3) to `worktree`; and `crates/rimz/src/tui.rs`, `crates/rimz/src/tui/editor.rs` and `crates/rimz/src/update.rs` to `child_process` (1 each); no unadmitted upward sites.
- **Cycles held by intent:** `daemon_view ↔ remote_control`, `daemon_view ↔ sidebar`, `agents ↔ proc`, `pane ↔ proc`, `config ↔ harness`, `config ↔ trust` (trust hashes the command-executing fields; effective config reads trust) and `harness ↔ message`. Also listed by the survey and backed by `keep` admissions: `agents ↔ config`, `agents ↔ theme`, `address ↔ agents`, `config ↔ store`, `harness ↔ mcp` and `room ↔ sidebar`; backed by unreviewed admissions: `launcher ↔ message` and `agents ↔ worktree`; plus the crate-root re-export cycles (`launcher`, `agents`, `store`, `workspace`, `child_process`). The survey also lists same-layer `launcher ↔ mcp_tools`, `harness ↔ worktree`, `config ↔ theme`, `harness ↔ sandbox`, `child_process ↔ proc` and `hook_drain ↔ launcher`.
- **CLI edge:** `cli` submodule surface budgets in `refactor-target.toml` cap `cli/supervised` (33), `cli/agents_cmd/mod.rs` (40), `cli/agents_cmd/exec.rs` (5), `cli/agents_cmd/session_step.rs` (2), `cli/agents_cmd/exec/duty.rs` (7), `cli/agents_cmd/exec/supervisor.rs` (17), `cli/agents_cmd/launch.rs` (2), `cli/transcript` (21), `cli/room` (15), `cli/remote.rs` (3), `cli/remote/supervisor.rs` (10) and `cli/remote/web.rs` (2); each pass that rehomes logic out of `cli` lowers the ones it closes. `cli/render` has no rule: it is the shared presentation hub, and view-model splits widen it by design.

## Module verdicts

One row per module at the granularity `survey` ranks. `holds` carries the reviewed SHA (the record commit's parent as written, or the commit that wrote the row once restamped) and the scoped-commit count that reopens it; `survey` flags the module `held` until the count is reached, then `reopen`. A landed module pass writes `holds; landed pass-N`; a bare `landed` marks a module whose edges a seam pass reviewed. A module reviewed under a parent's pass gets its own row at the parent's SHA.

| module | status | sha | reopen at | note |
| --- | --- | --- | --- | --- |
| `address` | holds; landed pass-14 | `b269429c2` | 30 | grammar, renderer, pane binding and launch lineage at L4; one channel reconciler. |
| `agents` | holds; landed pass-18a | `045e858e8` | 30 | root exports only outside-spelled names; hook representation private; install defaults stay trait defaults. |
| `agents/(root)` | holds; landed pass-31b; pass-33h | `00b2438bd` | 30 | outside-spelled facade with signature-floor exceptions; one launch-dir refusal enum whose variants carry what they print, and refreshes built from `Default`. |
| `agents/state` | holds; landed pass-31b; pass-33i | `59ec5e7ff` | 30 | one displayed-status rung order (`walk_rungs`) for the agent and the sidebar row, reached from the store only through `project_display`; one prompt rule and error-marker projection with direct current-layout decoding. |
| `agents/folder_trust` | holds; landed pass-31b | `00b2438bd` | 30 | room-login rows require the known repo root while adapter decisions remain optional-root; grant errors stay strings, since every consumer renders them. |
| `agents/account_links` | holds; landed pass-31b | `ac8b4038a` | 30 | guarded settings sharing with signature-floored error and report types. |
| `agents/provider_file` | holds; landed pass-31b | `ac8b4038a` | 30 | symlink-following writer also serves pricing snapshots under the provider-file invariant. |
| `agents/context` | holds; landed pass-18a; pass-33h | `00b2438bd` | 30 | observation, usage and record helpers visible only as far as their readers. |
| `agents/definition` | holds; landed pass-18a; pass-32a | `6ea09c504` | 30 | with `agents`; the spec declares the hook-context reply shape (`HookContextReply`) and `AgentDefinition::attach_hook_context` is its one writer. |
| `agents/adapters` | landed pass-2 | — | — | sibling families are provider policy over shared helpers; interiors are per-adapter rows. |
| `agents/adapters/(root)` | holds | `4a82d6b28` | 30 | module declarations and the registry; nothing escapes `agents`. |
| `agents/adapters/install_report` | holds | `4a82d6b28` | 30 | `report_files` is `pub(super)` for the sibling installers. |
| `agents/adapters/claude` | holds; landed pass-9; pass-27a; pass-32a; pass-33g | `5e21c0c9e` | 30 | one-of hook payload (`ClaudeHook`) parsed once per hook, one ask decision and payload parser, proc-owned ancestry, three distinct home rules, child-cost fold, remote trio, and `deny_native_tool` (multi-value `--disallowedTools`, either denial order, 696a4d504); pane discovery keyed by its account alone with window groups carrying their rank, and the pane `refresh`, spend fold, hook decoder and remote blockers recorded inherent. |
| `agents/adapters/codex` | holds; landed pass-9; pass-31c; pass-33g | `5e21c0c9e` | 30 | one-of hook payload, `config_home` as the one home rule, one spend emission tail; one framed transport and handshake; pane names indexed per workspace once, the full scan ordered by `revision_order`, and the permission, trust, discovery, spend and settle hotspots recorded inherent. |
| `agents/adapters/kimi` | holds; landed pass-19c | `d3a951a73` | 30 | registry adapter is the sole escaping item. |
| `agents/adapters/qwen` | holds; landed pass-19c | `d3a951a73` | 30 | registry adapter is the sole escaping item. |
| `agents/adapters/copilot` | holds; landed pass-20c; pass-33g | `5e21c0c9e` | 30 | registry adapter is the sole escaping item; payload types floored (caveat 13); ask signals built through one constructor, with `decode_hook` recorded inherent. |
| `agents/adapters/antigravity` | holds; landed pass-20c | `e55c49fd4` | 30 | registry adapter is the sole escaping item. |
| `agents/adapters/pi` | holds; landed pass-21c | `dde310cbf` | 30 | registry adapter is the sole escaping item. |
| `agents/adapters/opencode` | holds; landed pass-21c | `dde310cbf` | 30 | registry adapter only; tolerant payload decode (now the shared `decode_or_default`) and `sqlite_io` adapter hold. |
| `agents/adapters/plugin` | holds; landed pass-21c | `00b2438bd` | 30 | `agents::plugins` re-exports stay `pub` for the binary; `PluginAdapter` private; manifest and check errors stay strings that consumers render or persist. |
| `agents/adapters/grok` | holds; landed pass-21c | `dde310cbf` | 30 | registry adapter is the sole escaping item. |
| `agents/adapters/droid` | holds; landed pass-21c | `dde310cbf` | 30 | registry adapter is the sole escaping item. |
| `agents/adapters/kiro` | holds; landed pass-21c | `dde310cbf` | 30 | registry adapter is the sole escaping item. |
| `agents/adapters/amp` | holds; landed pass-21c | `dde310cbf` | 30 | registry adapter only; tolerant payload decode (now the shared `decode_or_default`) holds. |
| `agents/attribution` | holds | `2f84d791a` | 30 | report types stay `pub`: the binary's renderer reads their fields in production. |
| `agents/lifecycle` | holds; landed pass-22c; pass-33a | `dcf9d7e4a` | 30 | tool effect typed; turn and compaction flags hold as orthogonal facts. |
| `agents/pricing` | holds; landed pass-22c | `ca23feb3b` | 30 | rate model private; `PriceBook` and cached-book entries public for binary, bench and integration. |
| `agents/spending` | holds; landed pass-13; pass-33 | `21e72ec88` | 30 | one writer per cache, one engine election, one mode through the walk with one persisted acknowledgement, keyed fold windows; walker, ledger and migration residuals are fix-pinned state machines. |
| `agents/capabilities` | holds; landed pass-32a | `6ea09c504` | 30 | trait floor unchanged with hook-context attachment moved to the spec: trait methods have no own visibility and `AgentDefinition` hands out `dyn AgentIntegration`: all ten traits stay `pub`. |
| `agents/hook_types` | holds; landed pass-24b | `6f49ccef0` | 30 | hook representation at `pub(super)`; `HookRouting` and two binary-called `HookOutput` readers stay `pub`. |
| `agents/account` | holds; landed pass-24b; pass-33h | `00b2438bd` | 30 | cache schema and reset-credit types stay `pub` for the integration crate; the harness holds the adapter's `ResetCreditOffer` itself. |
| `agents/credits` | holds; landed pass-24b; pass-33h | `00b2438bd` | 30 | OAuth transport `pub(super)` classifies a transport failure once; probe and snapshot types floored by signature. |
| `agents/managed_json_hooks` | holds; landed pass-24b | `6f49ccef0` | 30 | JSON hook merge backend reachable only from `agents`. |
| `agents/managed_statusline` | holds; landed pass-24b | `6f49ccef0` | 30 | escapes nothing. |
| `agents/settings_json` | holds; landed pass-24b | `6f49ccef0` | 30 | strict JSON primitives `pub(super)`; install path stays strict, tolerant read is `jsonc`. |
| `agents/managed_source` | holds | `6f49ccef0` | 30 | inherent methods are the adapters' seam; forwarders pinned by `0022abeca`, `aa72ece02`. |
| `agents/question` | holds; landed pass-24b | `6f49ccef0` | 30 | `NormalizedQuestion` floored by `decode` (caveat 13). |
| `agents/transcript_fs` | holds; landed pass-25 | `4a82d6b28` | 30 | tail readers at `agents` reach; its lossy visitor propagates inner errors. |
| `agents/registry` | holds; landed pass-24b | `6f49ccef0` | 30 | catalog lookups stay `pub` for the binary. |
| `agents/runtime_control` | holds; landed pass-24b | `6f49ccef0` | 30 | forwarders are the `agents` boundary; issue and error types floored by signature. |
| `agents/login` | holds; landed pass-24b; pass-33h | `00b2438bd` | 30 | one precedence ladder yields a room account's name and source; history pools ask `ProviderLogin::pool`. |
| `agents/delegated_account` | holds; landed pass-24b | `6f49ccef0` | 30 | delegated OAuth usage is an `agents` interior. |
| `agents/identity` | holds; landed pass-24b | `6f49ccef0` | 30 | resolvers `pub(super)`. |
| `agents/locate` | holds; landed pass-24b | `6f49ccef0` | 30 | install-file discovery no longer escapes. |
| `agents/payload` | holds; landed pass-24b | `6f49ccef0` | 30 | `sanitize_user_prompt` and `non_empty_trimmed` keep crate reach for `store/message` tests. |
| `agents/tools` | holds; landed pass-24b | `6f49ccef0` | 30 | `definition_model_kind` is the one escaping name, for the integration crate. |
| `agents/session` | holds; landed pass-24b | `6f49ccef0` | 30 | `DaemonSessionEvidence` floored by `SessionCapability`. |
| `agents/observation` | holds; landed pass-24b | `6f49ccef0` | 30 | observation field and signature types stay `pub`. |
| `agents/petname` | holds; landed pass-24b | `6f49ccef0` | 30 | reserved words and `valid_agent_name` stay `pub` for the binary. |
| `agents/local_session_cache` | holds; landed pass-24b; pass-33h | `00b2438bd` | 30 | `IncrementalCatalog::refresh` answers whether it enumerated; `ValueRefresh` floored at `pub(super)` (caveat 13). |
| `agents/jsonc` | holds; landed pass-24b | `6f49ccef0` | 30 | the only JSONC entry point. |
| `agents/version` | holds; landed pass-24b | `6f49ccef0` | 30 | escapes nothing. |
| `agents/model_display` | holds; landed pass-24b | `6f49ccef0` | 30 | `ParsedModel`, `RenderedModel`, `home_series`, `home_series_owner`, and `display_model_for_kind` share one model parse and series-aware render. |
| `agents/background_shell` | holds; landed pass-24b | `6f49ccef0` | 30 | report fold at crate reach. |
| `agents/transcript` | holds | `6f49ccef0` | 30 | root-re-exported types imported by adapters; `TranscriptPosition::new` pinned by `0022abeca`. |
| `agents/turns` | holds | `6f49ccef0` | 30 | the binary's history command reads `TurnOutcome`. |
| `agents/skill_links` | holds | `6f49ccef0` | 30 | plan/apply types public; host-mode symlink ownership unchanged. |
| `agents/skills` | holds; landed pass-26c | `38b487c52` | 30 | key constructor and reader `pub(super)`; `SkillDir`, `ProviderSkillKey` and `HostSkillArgErr` floored by signature. |
| `agents/emblems` | holds | `6f49ccef0` | 30 | `EmblemTint` floored by `Emblem`. |
| `agents/open_ask` | holds | `6f49ccef0` | 30 | the record the binary and sidebar read. |
| `agents/plugins` | holds; landed pass-21c | `dde310cbf` | 30 | with `agents/adapters/plugin`. |
| `agents/conformance` | holds | `6f49ccef0` | 30 | `#[cfg(test)]`, no production surface. |
| `agents/testkit` | holds | `6f49ccef0` | 30 | `#[cfg(test)]`, no production surface. |
| `agent_activity` | holds; landed pass-r1-003 | `03a73e5a81` | 30 | keyed and direct readers only, no directory-wide reader. |
| `child_process` | holds; landed pass-24a; pass-r1-004 | `bc5f5592f` | 30 | one drop-driven wait guard; `agent_helper_argv` and `register_signal_wake` stay `pub` for integration tests and the dead non-Unix `cli` arm. |
| `config` | holds; landed pass-24a | `2a9ec66e5` | 30 | the façade alone decides reach; child declarations keep `pub` as "offered to the façade". |
| `config/(root)` | holds; landed pass-24a | `2a9ec66e5` | 30 | with `config`; owns façade, loaders, notices and file registry. |
| `config/accounts` | holds; landed pass-24a | `2a9ec66e5` | 30 | named-account and budget records. |
| `config/agents` | holds; landed pass-24a | `2a9ec66e5` | 30 | profile, team and subagent records. |
| `config/animation` | holds | `2a9ec66e5` | 30 | `MachineConfig` field type; `is_unset` is a live serde predicate. |
| `config/attention` | holds | `2a9ec66e5` | 30 | `MachineConfig` field type. |
| `config/color` | holds; landed pass-24a | `2a9ec66e5` | 30 | `Semantic::DEFAULT` test-gated; production reads the embedded catalog. |
| `config/definitions` | holds; landed pass-24a; pass-31d | `2f84d791a` | 30 | one private load scope feeds every resolver; one safe-name predicate. |
| `config/definitions/(root)` | holds; landed pass-r1-008 | `b65958fdd8` | 30 | facade, repo scanner and shared load state hold with one unknown-reference refusal behind `Namespace::lookup` and `SubagentCheck::check_lookup`, one `BaseLoad::shared` constructor, direct matching on `OwnedSkillCheck`, and private `EmbeddedScope`, `refuse_embedded_reference` and `LoadedDefinitions::pack_items`. |
| `config/definitions/agent` | holds; landed pass-r1-008 | `b65958fdd8` | 30 | chain resolution and profile lowering hold behind one scoped namespace walker, free `kind_base`, `Clone` struct updates on `DefinitionSourceInner`, and `finish_profile` as the single lowering boundary. |
| `config/definitions/builtin` | holds; landed pass-r1-008 | `b65958fdd8` | 30 | shipped harness bases stay in one table with a shared Claude fallback constant, keyed directly by `AgentDefinition`. |
| `config/definitions/catalog` | holds | `b65958fdd8` | 30 | pack and home item catalog with claim resolution and conflict tracking holds. |
| `config/definitions/contest` | holds; landed pass-r1-008 | `b65958fdd8` | 30 | list-contest settlement and warning grammar hold behind `settle` and `launch_warning` over plain nearest-first `ListWriters` layers. |
| `config/definitions/customization` | holds; landed pass-r1-008 | `b65958fdd8` | 30 | `PackOverride` holds as a transient `(home, item)` handle with stub generation once in `check`, one removal path for single and group resets, and existing-destination refusals through `disk::atomic::AtomicErr`. |
| `config/definitions/frontmatter` | holds; landed pass-r1-009 | `dc034d2b82` | 30 | strict YAML frontmatter parsing, one off-or-count scalar reader, one error formatter without the tombstone flag, and `Frontmatter::finish` raw-YAML env span validation hold. |
| `config/definitions/inventory` | holds; landed pass-r1-009 | `dc034d2b82` | 30 | `PackInventory::load` takes `&MachineConfig` whole and `PackView::match_item` returns `ItemKey` directly with no impossible arm in `PackView::item`. |
| `config/definitions/project` | holds; landed pass-r1-009 | `dc034d2b82` | 30 | `resolve_repo_definitions` overlays both repository namespaces through one private helper; the two-phase pipeline with `resolve_repo_workflows` and the namespace-pair sequence wait on cross-area deferrals. |
| `config/definitions/review` | holds | `dc034d2b82` | 30 | committed-versus-staged pack review comparison holds; cleanup only. |
| `config/definitions/team` | holds; landed pass-r1-009 | `dc034d2b82` | 30 | the roster owns role handles and seat keys, `SeatLoader::load` reuses `RoleBinding` and frontmatter's `+` helpers, and one file loader serves both tiers. |
| `config/definitions/traits` | holds; landed pass-r1-009 | `dc034d2b82` | 30 | trait rendering and team consensus assembly both read through `TextRead`. |
| `config/diagnosis` | holds; landed pass-24a | `2a9ec66e5` | 30 | two test-gated accessors pin `1862840`. |
| `config/display` | holds; landed pass-24a | `2a9ec66e5` | 30 | section record; `is_unset` is a live serde predicate. |
| `config/edit` | holds; landed pass-24a | `2a9ec66e5` | 30 | comment-preserving writer and template merge hold. |
| `config/effective` | holds; landed pass-24a | `2a9ec66e5` | 30 | project-task parse and error types floored by `load`. |
| `config/gc` | holds | `2a9ec66e5` | 30 | `MachineConfig` field type. |
| `config/glyphs` | holds; landed pass-24a; pass-31d | `2f84d791a` | 30 | `GlyphRole` names stay `pub` for `theme/glyphs.rs`. |
| `config/harness` | holds; landed pass-26c | `38b487c52` | 30 | `DayCap`/`TurnCap` verdicts hold; owns the prompt-cache margin its TTL parse validates against. |
| `config/loop_` | holds; landed pass-24a | `2a9ec66e5` | 30 | `Tasks` and `LoopConfig` stay `pub` for the integration crate. |
| `config/lsp` | holds; landed pass-26a | `1ec086301` | 30 | one root-marker predicate on the server config; façade controls reach. |
| `config/mux` | holds | `2a9ec66e5` | 30 | backend option records test-gated at the façade. |
| `config/notifications` | holds; landed pass-24a | `2a9ec66e5` | 30 | `NotificationKind` re-exported by `sidebar/notify.rs`. |
| `config/pets` | holds; landed pass-24a | `2a9ec66e5` | 30 | `is_default` is a live serde predicate. |
| `config/remote_control` | holds | `2a9ec66e5` | 30 | `MachineConfig` field type. |
| `config/resume` | holds; landed pass-25 | `4a82d6b28` | 30 | config reads its own backoff ramp; duration-parser verdict holds. |
| `config/scheme` | holds | `2a9ec66e5` | 30 | scheme lookup and validation hold. |
| `config/sentry` | holds | `2a9ec66e5` | 30 | `MachineConfig` field type. |
| `config/sidebar` | holds; landed pass-24a | `2a9ec66e5` | 30 | section record. |
| `config/skills` | holds; landed pass-24a | `2a9ec66e5` | 30 | skill-list validator at crate reach for sandbox and agents. |
| `config/theme` | holds | `2a9ec66e5` | 30 | `MachineConfig` field type; predicates are live serde predicates. |
| `config/tiers` | holds; landed pass-31d | `2f84d791a` | 30 | tier table and resolver; walking stays inside `config`. |
| `config/tool_rules` | holds | `8169df102` | 30 | one validated rule newtype; `ToolRuleErr` stays `pub` as `FromStr::Err`. |
| `config/web` | holds | `2a9ec66e5` | 30 | `WebPrefs` left the façade. |
| `config/worktree` | holds; landed pass-24a | `2a9ec66e5` | 30 | base parse errors left the façade. |
| `daemon_view` | holds; landed pass-15c | `944c8120e` | 30 | background-view specs and repair; both cycles held by intent. |
| `diag` | holds; landed pass-16 | `b90a229cb` | 30 | evidence vocabulary and append mechanics at L3 below store; one sink admission point. |
| `disk` | holds; landed pass-31e; pass-r1-002 | `67e525bf6` | 30 | the constructor family holds as ambient and explicit-root pairs with private raw runtime builder; one parse-cache key, one lock guard core, surface narrowed to its readers. |
| `fs_watch` | holds; landed pass-r1-002 | `67e525bf6` | 30 | one constructor over notify with file-open events masked off. |
| `harness` | landed pass-5; pass-7; pass-8; pass-14; pass-20a; pass-23b; pass-25; pass-32c | — | — | policy reaching down; never reaches `sidebar`: usage refresh returns, its CLI entry publishes; the supervised launch plan and verify settlement are harness calls. |
| `harness/schedule` | holds; landed pass-14; pass-23b; pass-28e | `38acd72cb` | 30 | one arming rule and one check gate with `run_command`, `team_lifecycle_signals` and `build_entry` inherent by verdict. |
| `harness/resume` | holds; landed pass-32d | `292a99451` | 30 | the resolver core is fallible with one degrade policy, and cohort restore has one arm per posture source. |
| `harness/plan` | holds; landed pass-28f | `f4084e548` | 30 | posture owns exec-request construction for every relaunch doorway. |
| `harness/launch` | holds | `f4084e548` | 30 | fresh requests and the private pane-identity key table keep the exec wire unchanged. |
| `harness/spec` | holds; landed pass-20a | `4d7889261` | 30 | layout parse family stays `pub`. |
| `harness/budget` | holds; landed pass-20a | `4d7889261` | 30 | evaluation private; ledger types are signature types. |
| `harness/run` | holds; landed pass-29b | `74fd1e168` | 30 | newly terminal non-peer spend and owed-wake assembly stay behind lifecycle settlement; spend recording is private. |
| `harness/rebirth` | holds; landed pass-23b | `25faa1bf6` | 30 | `materialize` returns the plan; types floored by `room::RoomContext::inspect_rebirth`. |
| `harness/auto_continue` | holds; landed pass-25 | `4a82d6b28` | 30 | `message` admission on `ResumeUnrecovered` held by intent. |
| `harness/auto_redeem` | holds; landed pass-25 | `4a82d6b28` | 30 | `AutoRedeemErr`/`Redeemed` are the CLI entry's error and return. |
| `harness/prompt_compose` | holds; landed pass-23b | `25faa1bf6` | 30 | prompt types stay `pub` via `LaunchPlan.prompt`. |
| `harness/scratch` | holds; landed pass-23b | `25faa1bf6` | 30 | scan types floored by the teams CLI. |
| `harness/subagent_policy` | holds; landed pass-23b | `25faa1bf6` | 30 | `catalog` is the launch-time entry. |
| `harness/team_prompt` | holds; landed pass-23b | `25faa1bf6` | 30 | consensus text and copy path stay `pub` for `config`. |
| `harness/orphan_sweep` | holds; landed pass-23b | `25faa1bf6` | 30 | types floored by `resolve`. |
| `harness/run_timeout` | holds; landed pass-23b | `25faa1bf6` | 30 | request type stays `pub` for the integration crate. |
| `harness/launch_reminders` | holds; landed pass-23b | `25faa1bf6` | 30 | `wrap` held by a `harness/launch` test. |
| `harness/launch_context` | holds; landed pass-23b | `25faa1bf6` | 30 | `TeamLaunchContext` floored by signatures. |
| `harness/assist_log` | holds; landed pass-23b | `25faa1bf6` | 30 | `log_path` read by the binary's stats test. |
| `harness/owed` | holds; landed pass-23b | `25faa1bf6` | 30 | binary test names `OwedWake` variants. |
| `harness/team_stage` | holds; landed pass-28g | `e2a97f1d6` | 30 | owns the committed lifecycle reaction and private registration re-wake. |
| `harness/ancestry` | holds; landed pass-23b | `25faa1bf6` | 30 | error floored by the resolver. |
| `harness/parent_watch` | holds; landed pass-23b | `25faa1bf6` | 30 | reached from the exec command. |
| `harness/run_wake` | holds; landed pass-23b | `25faa1bf6` | 30 | verdicted under `harness/run`. |
| `harness/auto_gc` | holds; landed pass-23b | `25faa1bf6` | 30 | reached from the binary. |
| `harness/fleet` | holds; landed pass-23b | `25faa1bf6` | 30 | reached from the binary. |
| `harness/idle_compact` | holds; landed pass-26c | `38b487c52` | 30 | reached from the binary; reads the cache margin from `config`. |
| `harness/board` | holds | `38b487c52` | 30 | `BoardErr` and `BoardSection` floored by `record`, which the teams CLI calls. |
| `harness/cache_keepalive` | holds | `38b487c52` | 30 | request type stays `pub` for the integration crate. |
| `harness/deadline` | holds; landed pass-26c | `38b487c52` | 30 | rung selection `pub(super)` for `run`; stop channel private. |
| `harness/launch_env` | holds | `38b487c52` | 30 | already `pub(super)`; `LaunchEnv` floored by the launch reminders render. |
| `harness/launch_plan` | holds; landed pass-24c; pass-32b | `19681d1bf` | 30 | error and warning types floor `compile`/`apply`; `prepare_exec` is the exec wrapper's one launch-decision entry. |
| `harness/(root)` | holds; landed pass-24c | `e083557ba` | 30 | declarations and re-exports. |
| `ids` | holds; landed pass-5; pass-16; pass-24c; pass-34a | `ccd385fc2` | 30 | one `InvalidId` parse error (`FromStr::Err`, beside `UnknownMux`, `InvalidTeamInstanceId` and `InvalidLane`), shared string-trait and label macros, and crate-only lane helpers. |
| `lsp` | holds; landed pass-26a | `1ec086301` | 30 | one sweep, memory measure, parsed target and lease list; domain presentation and broker RAII hold. |
| `mcp` | holds; landed pass-r1-005 | `c4679ab997` | 30 | catalog, wording, server, runner and launch_env stay behind one `Runner::run` seam, `Tool::call` returns `Failure`, `TOOLS` and `BUILT_IN` hold production data once, capability error names come from `Capability::ALL`, and module-internal helpers sit at `pub(super)` or private reach. |
| `message` | holds; landed pass-31a; pass-33c | `f32dffda9` | 30 | each attempt's batch fate settles in `execute_attempt`; send drops two unconstructed `SendErr` variants; approved SLOC ceiling +23 for request type and struct-literal composition at seven call sites. |
| `mux` | holds; landed pass-18c | `9ba3585b9` | 30 | planner verdicts private; `SplitPaneOptions::from_command` owns the pane-command projection. |
| `mux/(root)` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | `MuxBackend` facade, shared `sidebar_serve_argv` builder and docked-only `TabOptions` narrowed to their readers. |
| `mux/tmux` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | imperative tmux backend with shared quoting, `output_error`, `room_option_commands`, `Layout::tiled_geometry` and `Option<ControlLine>` behind its adapter seam. |
| `mux/zellij` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | Zellij backend over one `topology_listing` ladder, shared pane-target and JSON-read helpers, stepwise width convergence and test-gated presence probes. |
| `mux/capabilities` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | crate-internal backend capability predicates including `drops_desktop_osc` behind the mux seam. |
| `mux/width` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | width vocabulary public for integration and `cli`, with `WidthPermille::cols` private and client-size helpers at crate reach. |
| `mux/keymap` | holds | `f1f50e0afc` | 30 | crate-internal room-key registration delegating to `MuxBackend::apply_room_keymap`. |
| `mux/focus_anchor` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | public `execute_action` boundary and shared `execute_action_with` hook, with `FocusAnchor` fields, `load` and stamp helpers at crate reach. |
| `mux/reconcile` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | sidebar reconcile planner and executor over boolean `is_sidebar` and `occupied` flags, driven by the integration crate. |
| `mux/recovery` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | crate-internal orphan sweep and process cleanup using `proc::own_uid` and private kill grace. |
| `mux/command` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | `CommandSpec` bounded subprocess verbs public for integration and `cli`, with mux timeouts and `restore_process_user_tmpdir` scoped to `mux`. |
| `mux/selection` | holds | `f1f50e0afc` | 30 | public backend selection and environment detection for the CLI. |
| `mux/domain` | holds | `f1f50e0afc` | 30 | process-domain ownership checks driven by the integration proc suite. |
| `mux/binaries` | holds | `f1f50e0afc` | 30 | multiplexer binary discovery and version probing read by `cli/doctor`. |
| `mux/width_target` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | room width intent store whose `NonZeroU16` `pin` entry returns the persisted `SidebarTarget`. |
| `mux/tab_name` | holds | `f1f50e0afc` | 30 | crate-internal tab-title and window-name rules shared by both backends. |
| `mux/mount_proof` | holds | `f1f50e0afc` | 30 | sidebar mount-proof sentinel shared by both backends. |
| `mux/pane_writer` | holds | `f1f50e0afc` | 30 | per-pane write lock serialized across `pane send` callers. |
| `mux/typing` | holds | `f1f50e0afc` | 30 | crate-internal pane typing-hold tracker exposing `TypingRecord` and `InputSource::observe_deadline`. |
| `mux/room_settings` | holds; landed pass-34-mux | `f1f50e0afc` | 30 | room-settings drift tracker with public query types and mux-internal `record_birth` and `record_live` writers. |
| `mux/winsize` | holds | `f1f50e0afc` | 30 | public zero-winsize tty repair loop over `MuxBackend::pane_content_size`. |
| `mux/popup` | holds | `f1f50e0afc` | 30 | mux-internal popup sizing rules shared by both backends. |
| `packs` | holds; landed pass-r1-005 | `c4679ab997` | 30 | record, manifest, claims, two-phase `Transaction`, layout GC, source grammar, bounded git client and installed workflows stay in place, with `Record` owning lookups, `InstalledSource::git_source` owning URL defaulting, `Exclusions::fate` and `ItemType::ALL` owning fate and type tables, `layout.rs` owning on-disk names, and one manifest RimZ-range check. |
| `pane` | holds; landed pass-24a; pass-r1-003 | `03a73e5a81` | 30 | owns `ClientPaneView`; `proc` cycle by intent; typing-attention clock lives in `mux/typing`. |
| `proc` | holds; landed pass-25; pass-r1-004 | `bc5f5592f` | 30 | platform seams, shared procfs readers, bounded execution and pane-probe abstention hold. |
| `reload` | holds; landed pass-23c | `1830bd0c6` | 30 | one durable staged-build path. |
| `remote` | holds; landed pass-21a; pass-29d | `85448a2f5` | 30 | pure transitions here, drivers in `cli/remote`; recovery frame owns the panel's row model. |
| `remote_control` | holds; landed pass-15c | `944c8120e` | 30 | one enable preflight; typed snapshot and batch toggle. |
| `room` | holds; landed pass-28f | `f4084e548` | 30 | owns live-tab admission and managed birth with source-specific ownership. |
| `sandbox` | holds; landed pass-28f; pass-31d | `2f84d791a` | 30 | launch preflight admits skills before probing isolation; callers run `plan` then `apply`. |
| `sidebar` | landed pass-4 | — | — | fusion, host refresh lanes, own cadences; interiors have rows. |
| `sidebar/(root)` | holds; landed pass-23c; pass-33f | `30f5ddab5` | 30 | one data plane; final folds reconcile runtime records only through `engine::reconcile_final_fold`, and `attention` is private; `pub` items are binary, bench or integration reached, or signature floors. |
| `sidebar/refresh` | holds; landed pass-29e | `eb03b2204` | 30 | one rate-limit transaction and one `pub` account-cache publish entry, sharing keyed fusion behind one producer/login boundary. |
| `sidebar/consumer` | holds; landed pass-23c | `1830bd0c6` | 30 | published-cache readers; renderer adoption and its bench retired. |
| `sidebar/frame` | holds; landed pass-23c | `1830bd0c6` | 30 | `PaneFrame` wire public field by field. |
| `sidebar/produce` | holds; landed pass-17a | `78fa580ea` | 30 | named entries, no fold-mode core. |
| `sidebar/enrich` | holds; landed pass-20b | `b96a0f293` | 30 | ordered fold spine (fold order is an invariant). |
| `sidebar/observe` | holds; landed pass-20b | `b96a0f293` | 30 | `observe_into` owns detection, send and drop accounting. |
| `sidebar/presence` | holds; landed pass-20b | `b96a0f293` | 30 | `ingest_zellij_wake` is one transaction. |
| `sidebar/notify` | holds; landed pass-20b | `b96a0f293` | 30 | debounce, link-health episodes and delivery are distinct policies. |
| `sidebar/timing` | holds; landed pass-23c; pass-24c; pass-33f | `30f5ddab5` | 30 | the cadences and TTLs the lanes and the renderer share; a bound one module owns lives with it. |
| `sidebar/cache` | holds; landed pass-23c | `1830bd0c6` | 30 | with `sidebar/(root)`. |
| `sidebar/unread` | holds; landed pass-23c; pass-33f | `30f5ddab5` | 30 | the reconciler and `UnreadEpisodes::reconcile` are `pub(super)`; `ReconcileOutcome` floors the entry. |
| `sidebar/read_marks` | holds; landed pass-23c | `1830bd0c6` | 30 | with `sidebar/(root)`. |
| `sidebar/fuse` | holds; landed pass-23c; pass-33b | `fa35aa62a` | 30 | command events reach rows only through the snapshot's tenant transition, so fusion keeps no carry list. |
| `sidebar/meter` | holds; landed pass-23c | `1830bd0c6` | 30 | with `sidebar/(root)`. |
| `sidebar/event_store` | holds; landed pass-23c | `1830bd0c6` | 30 | with `sidebar/(root)`. |
| `sidebar/body_filter` | holds; landed pass-23c | `1830bd0c6` | 30 | with `sidebar/(root)`. |
| `sidebar/agent_projection` | holds; landed pass-23c | `1830bd0c6` | 30 | with `sidebar/(root)`. |
| `sidebar/workspace_projection` | holds; landed pass-23c | `1830bd0c6` | 30 | with `sidebar/(root)`. |
| `sidebar_pane/app` | holds; landed pass-26b; pass-33e; pass-33f | `30f5ddab5` | 30 | loop clock mechanics consume one render animation answer; selection dispatch arms issue every viewport request and its helpers stay private; fetch and playback reach final-fold reconciliation through one sidebar entry; work budgets live with their readers. |
| `sidebar_pane/pets` | holds; landed pass-22a | `1b6ece679` | 30 | preview types `pub` for the CLI. |
| `sidebar_pane/pixel` | holds; landed pass-22a; pass-28b | `83b184ffb` | 30 | placeholder encoding lives in the leaf `pixel_wire`. |
| `sidebar_pane/supervise` | holds; landed pass-22a | `1b6ece679` | 30 | supervisor entry points `pub` for the CLI. |
| `sidebar_pane/render/chrome` | holds; landed pass-22a | `1b6ece679` | 30 | bottom-chrome builders are `compose`'s vocabulary. |
| `sidebar_pane/render/labels` | holds; landed pass-22a | `1b6ece679` | 30 | glyph and meter vocabulary at render reach. |
| `sidebar_pane/render/theme` | holds; landed pass-22a | `1b6ece679` | 30 | the Layer-3/4 carrier the color invariant exempts. |
| `sidebar_pane/render/animation` | holds; landed pass-26b | `be91f3434` | 30 | cadence decision is now render's, contradicting pass 23c. |
| `sidebar_pane/render/(root)` | holds; landed pass-26b | `be91f3434` | 30 | one live draw entry and pane-reach selectors. |
| `sidebar_pane/render/compose` | holds; landed pass-18b | `045f8bfe6` | 30 | render bundle; frame types at pane reach. |
| `sidebar_pane/render/sections` | holds; landed pass-33d | `a62790d7e` | 30 | provider bars and the card's latest call draw a reading resolved in the snapshot. |
| `sidebar_pane/(root)` | holds; landed pass-24c | `e083557ba` | 30 | declarations and re-exports. |
| `sidebar_pane/view` | holds; landed pass-24c | `e083557ba` | 30 | the pane's body projection; row cap read by the CLI fixture. |
| `sidebar_pane/render/ui_state` | holds; landed pass-26b; pass-33e | `527ef6853` | 30 | pane-reach state owns the active roster projection; one-paint viewport facts go through `ViewState::request` and user toggles through `PresentationToggles`. |
| `sidebar_pane/render/interaction` | holds; landed pass-24c | `e083557ba` | 30 | hit map pane-internal. |
| `sidebar_pane/render/odometer` | holds; landed pass-24c | `e083557ba` | 30 | `Roll` floored by `TallyAnim`. |
| `sidebar_pane/render/scrollbar` | holds; landed pass-24c | `e083557ba` | 30 | pane-internal. |
| `sidebar_pane/render/fmt` | holds; landed pass-24c | `e083557ba` | 30 | label formatters are the render vocabulary. |
| `sidebar_pane/render/layout` | holds; landed pass-24c | `e083557ba` | 30 | width vocabulary at render reach. |
| `sidebar_pane/render/ansi` | holds; landed pass-24c | `e083557ba` | 30 | the one ANSI writer. |
| `store` | landed pass-1; pass-7; pass-8; pass-15a; pass-16; pass-17b; pass-21b; pass-27b | — | — | owns every record it persists, imports nothing above it. |
| `store/(root)` | holds; landed pass-24c | `e083557ba` | 30 | `snapshot` `pub` for the integration crate. |
| `store/snapshot` | holds; landed pass-28d | `b93ab174a` | 30 | view model crate-wide because the renderer decodes it; local-bind cascade and lifecycle fold inherent. |
| `store/snapshot/view` | holds; landed pass-33b; pass-33d | `a62790d7e` | 30 | a command overlay keeps a row whose tenant stays and starts a new tenant with only the pane slot; `SidebarProviderPanel::budget` is the one quota reading, derived per call over the panel. |
| `store/snapshot/row` | holds; landed pass-33d | `a62790d7e` | 30 | `AgentCard::call_split` composes the latest call, rich-correlated before lifecycle. |
| `store/writer` | holds; landed pass-27b | `52b2358b0` | 30 | one log boundary; one queue terminal step; one lifecycle staging path. |
| `store/event` | holds; landed pass-21b | `5e6580fb0` | 30 | legacy `message.removed` parse holds. |
| `store/message` | holds; landed pass-21b; pass-29g | `0df251b8a` | 30 | submitted-prompt classifier, header grammar and codec hold; author vocabulary lives in `transcript`. |
| `store/gc` | holds; landed pass-21b | `5e6580fb0` | 30 | exporter check pinned by `b58b6594c`. |
| `store/event_log` | holds; landed pass-25 | `4a82d6b28` | 30 | the store's own write path; incremental read `pub(crate)` for the reply poll. |
| `store/sidecar` | holds; landed pass-23a | `250f10820` | 30 | store-internal; digest `pub(crate)` for the harness. |
| `store/session_death` | holds; landed pass-23a | `250f10820` | 30 | `same_agent_instance` `pub(crate)` for the address resolver. |
| `store/runtime` | holds; landed pass-23a | `250f10820` | 30 | two owner constructors serve distinct paths. |
| `store/live_roster` | holds; landed pass-23a | `250f10820` | 30 | `publish` `pub` for two integration suites. |
| `store/follow` | holds | `250f10820` | 30 | floored by the follower signatures. |
| `store/agent_context` | holds; landed pass-25 | `4a82d6b28` | 30 | rest-certificate guard is store-owned and `pub`. |
| `store/subagent_context` | holds | `250f10820` | 30 | reached by integration and sidebar enrichment. |
| `store/run` | holds; landed pass-31d | `2f84d791a` | 30 | `WakeupFrame` is the pinned run-wake wire; `RunStatus` owns the one human label. |
| `store/active_time` | holds | `250f10820` | 30 | floored by `read_for_keys`. |
| `theme` | holds; landed pass-22b; pass-r1-006 | `3b986d19ff` | 30 | `Palette` owns ramp sampling with `pub` slot fields and private raw/OKLab blends, status heads keep only their four primitives, and every re-export has an outside reader. |
| `transcript` | holds; landed pass-24a; pass-29g; pass-r1-003 | `03a73e5a81` | 30 | `SectionOrigin` and its entry encoding sit beside `origin()`; owns the recent-answer scan (`has_recent_answer`). |
| `trust` | holds; landed pass-22b; pass-r1-006 | `3b986d19ff` | 30 | one strict TOML reader and `TrustErr::Parse` with opaque `pub` `ProjectConfig` and private projection types, and explicit `_with_roots` seams (`status_with_roots` `pub`, `repo_workflows_with_roots` and `grant_with_roots` `pub(crate)`, rest private). |
| `wakeup` | holds; landed pass-24a; pass-r1-003 | `03a73e5a81` | 30 | the sidebar wire at L2 below `store`; owns the one fresh-heartbeat reader (`read_fresh_heartbeats`). |
| `web` | holds; landed pass-28b | `83b184ffb` | 30 | `pixel_ttyd_pids` is the renderer's one read of current-page ttyd daemons. |
| `pixel_wire` | holds; landed pass-28b | `67e525bf6` | 30 | leaf kitty placeholder encoding shared by native and browser renderers. |
| `workspace` | holds; landed pass-22b; pass-r1-003 | `03a73e5a81` | 30 | owns the room identity pin keys, the verified env-pin reader (`verified_env_pin`) and `workspace.json`. |
| `worktree` | holds; landed pass-8; pass-23b | `25faa1bf6` | 30 | landed proof at crate reach; request types named by `cli/worktree.rs`. |
| `forge` | holds; landed pass-8; pass-24c | `e083557ba` | 30 | URL forwarders deleted; `PrLink` floored by `RefreshedLanes::pr_states`. |
| `osc` | holds; landed pass-8; pass-24c | `e083557ba` | 30 | one escape writer. |
| `build_id` | holds; landed pass-8; pass-24c; pass-34a | `ccd385fc2` | 30 | one short-hex descriptor step (`short_build_id`) behind `of_file` and `of_bytes`; `warm` crate-internal; `current_if_ready` deferred. |
| `(root)` | holds; landed pass-24c | `e083557ba` | 30 | `lib.rs` declarations and public re-exports. |
| `channel` | holds; landed pass-24c | `e083557ba` | 30 | record types named by `cli/channel.rs`. |
| `daemon_content` | holds; landed pass-24c | `e083557ba` | 30 | stats supervisor and Claude host wrapper. |
| `lane` | holds; landed pass-24c; pass-34a | `ccd385fc2` | 30 | `WorkLane` and crate-internal counters are the observability lane's vocabulary. |
| `observability` | holds; landed pass-24c | `e083557ba` | 30 | entry points reached from `main.rs`. |
| `sock` | holds; landed pass-24c; pass-34a | `ccd385fc2` | 30 | `SocketPathTooLong` is a `disk::paths` error variant; `SockBudget` checks AF_UNIX path bounds and `SocketGuard` removes the socket on drop. |
| `tui` | holds; landed pass-24c; pass-34a | `ccd385fc2` | 30 | `TuiLogWriter` built in `main.rs`; `TerminalModeGuard` holds its four exits behind one mouse-mode writer and private `restore_terminal`. |
| `uninstall` | holds; landed pass-24c | `e083557ba` | 30 | machine-wide entry points `pub` for the CLI. |
| `update` | holds; landed pass-24c; pass-34a | `ccd385fc2` | 30 | error, release and stage entry points serve the CLI spinner with deduplicated local error constructors. |
| `utils` | holds; landed pass-24c; pass-34a | `ccd385fc2` | 30 | leaf helpers hold with `filter` internals and `time::Result` crate-internal (`TermError` floored) and `tokens::estimate` public for integration probes. |
| `blocker` | holds | `ccd385fc2` | 30 | `Blocker`, `Fix` and `Surface` carry start-precondition problems and sensitive-surface tags for the library and CLI. |
| `testkit` | holds | `ccd385fc2` | 30 | `#[cfg(feature = "testkit")]`, no production surface. |

## Admission intents

One row per intended upward edge, `` `from` → `to` `` with an optional `to::{a,b}` group. `survey` lists an admitted edge with no row as `unreviewed`. An edge a pass closes loses its admission and its row; a `close` intent names the pass that will close it.

| from → to | sites | intent | reason / seam |
| --- | ---: | --- | --- |
| `store` → `agents` | 134 | keep | the store folds the agent model |
| `config` → `agents` | 17 | keep | catalog and spec vocabulary are the shared language below the store |
| `theme` → `agents` | 8 | keep | same; provider specs, emblems, status/phase, rate-limit window and pace reading |
| `proc` → `agents` | 4 | keep | same; pane-probe classification needs the catalog |
| `config` → `store::message` | 3 | keep | `AutoCompact` is persisted record data; the persisted home wins |
| `config` → `harness::spec` | 9 | keep | harness owns layout validation and resolution |
| `config` → `harness::budget` | 4 | keep | budget parsing is harness policy |
| `config` → `harness::schedule` | 4 | keep | trigger and surplus grammar are harness policy |
| `config` → `harness::team_prompt` | 2 | keep | the harness owns the built-in consensus text and its copy path |
| `agents` → `address` | 1 | keep | `agent_handle` is the canonical routable address |
| `daemon_view` → `sidebar::timing` | 1 | keep | `EVENT_PANE_TTL` is the sidebar's event-mode cadence |
| `daemon_view` → `sidebar::frame` | 1 | keep | the host reads the published `PaneFrame` as disposable topology truth |
| `daemon_view` → `sidebar::cache` | 2 | keep | a stale frame never suppresses repair |
| `room` → `sidebar` | 3 | keep | birth purges rebirth heartbeats; teardown orders the orphan sweep |
| `room` → `sidebar::body_filter` | 1 | keep | pristine birth resets presentation state (`0e3b80c55`) |
| `room` → `reload` | 1 | keep | ownership stages through reload's durable-build path (`f7e1b4153`) |
| `message` → `harness::ancestry` | 2 | keep | `@all` sender exclusion needs durable launch identity |
| `message` → `sidebar::produce` | 4 | keep | dispatch picks a rollup-only or full fold after inspecting pending records |
| `message` → `harness::auto_continue` | 1 | keep | `ResumeUnrecovered` re-verifies a `Resume` park at delivery |
| `message` → `harness::run` | 1 | keep | the subagent-digest join guard |
| `message` → `harness::assist_log` | 3 | keep | the auto-compact assist is observable only where the command reaches `Sent` |
| `message` → `harness::schedule::pending` | 1 | keep | the reply view attaches scheduler-owned turn waits (`4f3adcd90`) |
| `mcp` → `harness::block` | 17 | keep | a tool and a workflow script share one block type, four `Booked` impls and one schema generator, so a field is defined once |

## Open deferrals

Refactor candidates a pass judged real but could not land, each with its concrete blocker. Pace is not a blocker: a candidate in a module under feature work is picked, and its conflicts are resolved at merge. Compiler-refused narrowings (atlas caveat 13) are never deferrals; do not re-plan them from `inspect`'s `narrow to` column.

- `harness/team_stage` ↔ `cli/teams`: trusted team loading remains duplicated; sharing it needs a typed harness error and a pass owning the CLI flip caller.
- `agents`: `_rimz_managed` spelled in `managed_source`, `managed_json_hooks`, `managed_statusline`; one owner measured line-neutral. Waits for a marker change or a relayer of the managed trio.
- `agents` ↔ `launcher`: launch admission (health, then hook policy, then folder trust under the login env) is assembled above `agents` at six CLI sites, with three functions named `preflight_hooks` at three layers. Waits for the launcher and launch-interaction seam pass.
- `agents/(root)`: the root re-exports 132 names that `pub` children also export, read through the root at 3,742 sites; one spelling per name rewrites imports in about 600 files. Waits for its own pass.
- `harness/resume` ↔ `config/tiers`: the resume `--tier` row pick duplicates `TierConfig::walk` bounded to one row, and the stamp-effort rule (definition effort, else model default) has three spellings, two in resume and one in `config/effective`; sharing needs `config::tiers` to export a row-bounded pick (two escaping items, `walk` and `TierPick`, and a row bound in `walk` today). Waits for a pass that owns `config::tiers`.
- `harness/resume` ↔ `launcher`: `launch_resume_layout` and `resume.rs` both assemble `plan_cohort_resume` then `restore_routed_cells`, and the former's stages I and J mirror `materialize_team_restore_tab`. Waits for a pass owning `harness/resume.rs` with its launcher caller.
- `cli/supervised` ↔ `launcher`: the supervised run driver (`crates/rimz/src/cli/supervised/run.rs::run_supervised`) retains waits, streaming, verify re-prompts, retry decisions, joins and cleanup. Both launch front ends now prepare in `launcher` and reach its shared identity, compiler and placement tail; retries retain the first preparation and room. The workflow host uses the launcher directly for layouts with turn or session leaders. The separate preflight recipes preserve refusal order and policy.
- `harness/plan` ↔ `launcher`: `crates/rimz/src/launcher/resolve.rs::resolve_finalized_layout` and `crates/rimz/src/harness/plan.rs::plan_supervised_launch` both route, resolve and finalize one launch; one `harness::plan` entry needs mode flags for their different error precedence (prompt-file validation between resolve and finalize), scope, permission default and name cardinality. The separate resolvers preserve these recipes; the launcher owns their orchestration.
- `store/writer` ↔ `harness/rebirth`: `record_agents_ended` repeats reap's `append_ended_sessions`; batching them changes partial-failure shape. Waits for a rebirth pass that owns both.
- `message`: `compact_idle` absorbing idle preflight needs `CompactErr` to separate a pre-queue refusal-check failure from a publication failure (dropping the preflight today changes assist records on a raced refusal and on a store read failure).
- `store/message` ↔ `address`: header literals spelled on both sides; a store-owned composer measured line-neutral. Waits for a header grammar change.
- `disk`: `StatePaths::under_named` can narrow to `pub(crate)` once `crates/rimz/benches/hotpath.rs` stops calling it; `PathErr` stays `pub` (`crates/rimz/src/cli/loop_timer.rs`, `crates/rimz/src/cli/room/mod.rs`, and public error conversions).
- `agent_activity` ↔ `store/sidecar`: `agent_activity::read_for_keys_with_holds` and `store::sidecar::read_for_keys_with_holds` are near-duplicate keyed stat-gated readers (per-path stamp, deferred holds, prune to the queried keys); the copy that drifted kept a `(mtime, len)` key and made the held-sidecar enrich test flaky. One keyed stamp cache in `disk::parse_cache` needs a crate-visible type and atlas admissions, and the store keeps its sidecar cache private. Waits for a pass that owns `disk::parse_cache` with both callers.
- `disk/parse_cache` ↔ callers: keyed stat-gated parse caches outside `disk` (`crates/rimz/src/agent_activity.rs`, `crates/rimz/src/store/sidecar.rs`, `crates/rimz/src/worktree.rs::MarkerParses`, and the `SEGMENTS` maps in `crates/rimz/src/agents/spending/session_roles.rs` and `crates/rimz/src/agents/spending/session_effort.rs`) can share one type in `disk::parse_cache`, alongside one loader for the eight single-slot `get_stamped`/`store_stamped` miss-load-store sites. Waits for a pass owning `disk::parse_cache` with those callers.
- `disk/lock` ↔ callers: hand-rolled lock guards outside `disk` (`crates/rimz/src/store/sidecar.rs::RecordLock`, `crates/rimz/src/message/deliver.rs::SweepRunGuard`), the zero-timeout acquire in `crates/rimz/src/sidebar/mod.rs::heal_session`, and `coordinate` used as a try-lock in `crates/rimz/src/agents/spending/service.rs` wait for passes owning those callers; inside `disk`, `crates/rimz/src/disk/lease.rs::Lease` (whose `Drop` unlocks before calling `remove_if_free`) remains outside `disk::lock::LockFile`.
- `disk/atomic` ↔ callers: atomic publication hand-rolled outside `disk/atomic.rs` (`crates/rimz/src/update.rs::install_over`, and in packs only `crates/rimz/src/packs/transaction.rs::Transaction::stage_selected`, which pairs `create_dir_all` with `sync_dir` per created parent because `disk::atomic` offers only explicit-mode directory creation), the redundant `create_dir_all` in `crates/rimz/src/store/ingress.rs::write_cursor`, and the temp-sibling sweep duplicated by `crates/rimz/src/store/gc/temp_sweep.rs` wait for passes owning those callers or extending `disk::atomic`.
- `disk/retention` ↔ callers: six machine logs hard-code a 4 MiB rotating cap (`crates/rimz/src/diag/focus_repair.rs`, `crates/rimz/src/diag/hook_feed.rs`, `crates/rimz/src/diag/lsp.rs`, `crates/rimz/src/harness/assist_log.rs`, `crates/rimz/src/harness/schedule/run_log.rs`, `crates/rimz/src/lsp/history.rs`) that a named constant in `disk::retention` can carry; whether `TRACE_MAX_BYTES` shares one policy with `ROTATING_LOG_MAX_BYTES` is a product question.
- `disk/paths` ↔ `workflow_run`: `crates/rimz/src/disk/paths.rs::WorkflowRunPaths::files` is `#[cfg(test)] pub(crate)` because `crates/rimz/src/harness/workflow_run/files.rs`, `crates/rimz/src/harness/workflow_run/mod.rs`, and `crates/rimz/src/store/workflow_run.rs` join `"files"` by hand; those three callers should adopt the accessor and lift its test gate.
- `docs/internals`: sentences about `disk` constants owned by other passes stay in place until their owning passes land (`docs/internals/store.md` Write classes parenthetical on `write_bytes_atomically_mode` for spending, `docs/internals/diagnostics.md` Audit retention values for store gc, and `docs/internals/performance.md` keyed-cache user list sentences about message history and sidecars for store).
- `build_id::current_if_ready`: its only reader is behind a non-default feature. Waits for atlas to index feature-gated items.
- `ids` ↔ `harness/plan`: `crates/rimz/src/ids.rs::AgentSessionId::is_provisional`, `crates/rimz/src/harness/plan.rs::mint_launch_id` and `crates/rimz/src/testkit/mod.rs::seed_live_launch_text` each spell the `launch_` prefix; owning it in one `AgentSessionId` constructor edits `harness` beyond migrating a caller. Waits for a `harness/plan` pass.
- `testkit` ↔ `xtask`: `crates/rimz/src/testkit/sandbox.rs::sandbox_processes` and `xtask/src/sandbox.rs::sandbox_processes` are parallel process-tree walkers with matching rules; merging them needs an `xtask` edit outside the library pass.
- `sidebar/scenario` ↔ `cli/stats` ↔ `xtask`: hand-rolled ANSI strippers remain in `crates/rimz/src/sidebar/scenario/tests/coverage.rs::strip_sgr`, `crates/rimz/src/cli/stats/tests.rs::strip_ansi` and `xtask/src/gates.rs::strip_ansi_csi`; each lies outside the `tui` pass and waits for its owning area.
- `sidebar_pane/app/fetch` ↔ `sidebar/engine`: notification evaluation and delivery and the room reminder (`RemindState`) stay in `FetchWorker::publish_fold`; moving them needs the engine to own notification and reminder state, and `remind.rs` is selected by file name in `xtask/src/invariants.rs::ensure_sidebar_loop_runtime_uses_driver_clock`, so a move reworks that gate. Waits for the round-34 room engine.
- `sidebar_pane/app/fetch` ↔ `sidebar/engine`: the produced-only live-roster derivation and write is a post-publication effect gated on the fold's source and a mux listing; it needs an effect-plan shape, and playback publishes as `Produced` and must not write it. Waits for the round-34 room engine.
- `sidebar_pane/app/fetch` ↔ `sidebar/engine`: `publish_produced_fold`'s tab names and duplicate-sidebar healing, the cycle stall stamp, and the decision that a fold is final are room policy outside the entry; the last two need the fold phase type inside `sidebar/`. Waits for the round-34 fold types.
- `agents/state`: eleven `pub` items reached only inside the crate (`ATTENTION_AGE_CEILING_SECS`, `RaisedAsk::detail`, `ContextSeverity::classify`, `usable_description`, and the `AgentState` methods `observe_prompt`, `last_request_recorded`, `lane_checkout`, `parent_is`, `compaction_unprompted`, `compacted_since_prompt`, `lifecycle`) can be `pub(crate)`. Narrowing does not lower `esc`, and their `crates/rimz/src/agents/mod.rs` re-exports belong to the `agents-root` pass. Waits for that pass to land.
- `mux/zellij`: delete `crates/rimz/src/mux/zellij/session.rs::recorded_rimz_bin`, the `KnownWorkspace` synthesis in `crates/rimz/src/mux/zellij/session.rs::resolve_topology_workspace`, and `crates/rimz/src/workspace.rs::KnownWorkspace`'s `rimz_bin` field (which has no other reader and goes with it); blocked because the incidental `workspace::record::read` sets the process-wide host pid-namespace authority latch (since `1085030cd1`), needing proof that every process reading cached Zellij topology gains that authority elsewhere and a shape preserving two error-only divergences.
- `mux/zellij`: replace `crates/rimz/src/mux/zellij/parse.rs::strip_ansi` with `anstream`; blocked because `anstream` is not byte-identical on OSC payloads, C0 controls and DEL, SOS/PM/APC bodies, or ESC before a multibyte character, needing a recorded Zellij sample or a ruling that those inputs cannot reach its five callers.
- `mux/zellij`: share the override and exe-sibling steps of `crates/rimz/src/mux/zellij/presence.rs::presence_plugin_path` and `crates/rimz/src/mux/zellij/presence.rs::ensure_presence_plugin_artifact`; blocked because no unit test pins that an invalid override refuses fallback.
- `mux/typing`: deepen `crates/rimz/src/mux/typing.rs` behind three entry points with private record types; blocked because `mux` does not import `sidebar`, the two absorbed bodies differ on the `frame.client_views` fallback, three tests pin lock-release order and per-call clock reads, and tests in `sidebar` name `crates/rimz/src/mux/typing.rs::TypingRecord`.
- `mux/tab_name` ↔ `sidebar_pane/app`: collapse `crates/rimz/src/mux/tab_name.rs::TabNameIntent` variants `Status` and `Rest` (indistinguishable to both backends since `f87c097e37`); blocked because `crates/rimz/src/sidebar_pane/app/fetch.rs` debug-logs the intent value, changing a log field and needing a product ruling.
- `mux/tmux` ↔ `mux/zellij`: share one live-tab shape collector between `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::confirm_resume_tabs` (which filters panes by owned windows from `listing.views`, while `crates/rimz/src/mux/tmux/window.rs::TmuxBackend::owned_window_names` stays private for `seed_resume_windows`) and `crates/rimz/src/mux/zellij/backend.rs::live_tab_shapes`; blocked because the tmux per-tab work-pane count has no unit pin.
- `mux/focus_anchor` ↔ `sidebar_pane/app`: collapse `use_user_request` in `crates/rimz/src/sidebar_pane/app/focus.rs::run_focus_job`; blocked because it rests on a caller premise in the `sidebar_pane` area.
- `mux/(root)` ↔ callers: merge single-purpose `crates/rimz/src/mux/mod.rs::MuxBackend` methods into request types (attach mode, pane input, focus route, reconcile request) and move tmux-only lagging and fit methods off the trait; blocked because it is unverified against both backend implementations and edits call sites in eight subsystems.
- `mux/tmux` ↔ `mux/zellij` ↔ `sidebar_pane/app`: unify `crates/rimz/src/mux/tmux.rs::WidthMemo` and `crates/rimz/src/mux/zellij/raw_pane.rs::WidthMemo`; blocked because it edits `crates/rimz/src/sidebar_pane/app/plane.rs`, `crates/rimz/src/sidebar_pane/app/loop_state.rs` and `crates/rimz/src/sidebar_pane/app/width_control.rs` in another area.
- `mux/focus_anchor`: delete the `rimz.focus-anchor.v3` legacy reader in `crates/rimz/src/mux/focus_anchor.rs::load`; blocked until the next release ships.
- `mux/selection` ↔ `osc`: unify enclosing-mux environment detection between `crates/rimz/src/osc.rs::detect_local_mux` and `crates/rimz/src/mux/selection.rs::enclosing_mux` (reversed precedence); blocked because it edits `crates/rimz/src/osc.rs` in another area.
- `mux` ↔ `sidebar`: delete the `crates/rimz/src/sidebar/mod.rs::SidebarMux` forwarding trait (kept for `crates/rimz/src/sidebar/tests/launch.rs`); blocked because it edits `crates/rimz/src/sidebar/mod.rs` and `crates/rimz/src/sidebar/tests/launch.rs` in another area.
- `mux/(root)` ↔ callers: split single-backend methods (17 single-backend methods plus `crates/rimz/src/mux/mod.rs::MuxBackend::session_accepts_agent_close`) off `crates/rimz/src/mux/mod.rs::MuxBackend`; blocked because it edits call sites in eight subsystems outside `mux`.
- `mux/tmux` ↔ `cli/doctor`: add `has_ignore_size_client` in `crates/rimz/src/mux/tmux.rs` for `crates/rimz/src/cli/doctor/runtime.rs::tmux_watch_client_attached`; blocked because it edits `crates/rimz/src/cli/doctor/runtime.rs` and doctor mocks in another area.
- `mux/tmux` ↔ `cli/doctor`: delete `crates/rimz/src/mux/tmux.rs::TmuxCapabilities::popup_supported` (always equals `meets_min_version`); blocked because it is a frozen doctor JSON field and edits `crates/rimz/src/cli/doctor/runtime.rs`, `crates/rimz/src/cli/doctor/model.rs`, `crates/rimz/src/cli/doctor/render.rs`, `crates/rimz/src/cli/doctor/render/tests.rs` and `crates/rimz/src/cli/room/tests.rs` in another area.
- `mux/(root)` ↔ callers: narrow `crates/rimz/src/mux/mod.rs::ClientFocusOptions` field `session_name` from `Option<String>` to `&str` (only `crates/rimz/src/mux/zellij/tests.rs` uses `ClientFocusOptions::default()` for `None`); blocked because it edits `client_view` callers across `cli/`, `harness/`, `hook_drain/`, `launcher/`, `message/` and `sidebar/` outside `mux`.
- `mux/(root)` ↔ callers: reopen the `mux::TabOptions` single-pane constructor verdict in `refactor-target.toml` (`crates/rimz/src/cli/supervised/pane.rs` holds neither `TabOptions` nor `LayoutPane`, while single-pane `LayoutColumn` literals live in `crates/rimz/src/room/views.rs`, `crates/rimz/src/launcher/placement/zone.rs` and `crates/rimz/src/cli/agents_cmd/fork.rs`); blocked because adopting a constructor edits those caller files in other areas.
- `mux/tmux` ↔ `mux/zellij` ↔ `launcher`: narrow `crates/rimz/src/mux/tmux/parse.rs::parse_client_view` and `crates/rimz/src/mux/zellij/parse.rs::parse_client_view` to `pub(super)`; blocked because `crates/rimz/src/launcher/answer.rs` test `unplaced_tmux_readonly_share_and_zellij_dash_pane_hold` reads both in another area.
- `mux/tmux` ↔ `sidebar/presence`: unify sidebar-chrome classification with `crates/rimz/src/sidebar/presence/tmux.rs::TmuxPresenceState::apply_subscription`; blocked because it edits `crates/rimz/src/sidebar/presence/tmux.rs` in another area.
- `mux/zellij` ↔ `reload`: introduce a Zellij presence upgrade and probe facade for `crates/rimz/src/reload.rs::upgrade_live` and `crates/rimz/src/reload.rs::repair_live`; blocked because it edits `crates/rimz/src/reload.rs`, `crates/rimz/src/mux/mod.rs` and integration tests in another area.
- `mux/zellij` ↔ `cli/room`: make `crates/rimz/src/mux/zellij/reap.rs::reap_lineage_clients` infallible; blocked because it edits `crates/rimz/src/cli/room/attach_exec.rs` and `crates/rimz/tests/integration/backend/zellij/reap.rs` in another area.
- `mux/zellij` ↔ `sidebar/presence`: rehome `crates/rimz/src/sidebar/presence.rs::topology_pane_is_sidebar`, `crates/rimz/src/sidebar/presence.rs::zellij_view_cols` (which lacks the detached-seed check of `crates/rimz/src/mux/zellij/raw_pane.rs::tab_extent_cols`) and inline foreground-command filtering matching `crates/rimz/src/mux/zellij/pane_topology.rs::PaneTopologyPane::foreground_command` onto `mux/zellij`; blocked because it edits `crates/rimz/src/sidebar/presence.rs` in another area.
- `mux/zellij` ↔ `sidebar/presence`: own the topology writer lock in `crates/rimz/src/mux/zellij/pane_topology.rs` for `crates/rimz/src/sidebar/presence.rs::ingest_zellij_wake`; blocked because it edits `crates/rimz/src/sidebar/presence.rs` in another area.
- `mux/recovery` ↔ `reload` ↔ `room` ↔ `sandbox` ↔ `proc`: rehome mux-agnostic helpers out of `crates/rimz/src/mux/recovery.rs` (`crates/rimz/src/mux/recovery.rs::reload_stats_dashboards` family to `crates/rimz/src/reload.rs`, `crates/rimz/src/mux/recovery.rs::temp_unit_holders` to `crates/rimz/src/room/birth.rs` or `sandbox/`, and `crates/rimz/src/mux/recovery.rs::protected_pids` plus `crates/rimz/src/mux/recovery.rs::kill_pids` to `proc/`); blocked because it edits files across those four areas.
- `mux/command` ↔ callers: move non-mux `crates/rimz/src/mux/command.rs::CommandSpec` users (`crates/rimz/src/sidebar_pane/supervise.rs::preflight_supervisor`, the sole outside reader keeping `crates/rimz/src/mux/command.rs::CommandSpec::output_raw_with_timeout` at `pub(crate)`, plus `crates/rimz/src/cli/remote/clipboard.rs`, `crates/rimz/src/cli/remote/supervisor.rs`, `crates/rimz/src/remote/` and `crates/rimz/src/web/ttyd.rs`) onto `crates/rimz/src/proc/bounded.rs::run_bounded_output`; blocked because it edits callers in four other areas.
- `mux/command` ↔ `harness/throttle` ↔ `sidebar` ↔ `disk`: collapse the four `duration_ms` copies (`crates/rimz/src/mux/command.rs::duration_ms`, `crates/rimz/src/harness/throttle.rs::duration_ms`, `crates/rimz/src/sidebar/meter.rs::duration_ms`, `crates/rimz/src/sidebar/refresh/trace.rs::duration_ms`) into `crates/rimz/src/utils/time.rs`, and replace `crates/rimz/src/disk/paths.rs::current_uid` with `crates/rimz/src/proc/mod.rs::own_uid`; blocked because it edits files in `utils`, `harness`, `sidebar` and `disk`.
- `mux/width` ↔ `cli/render`: route `crates/rimz/src/cli/render/mod.rs::terminal_columns` and `crates/rimz/src/cli/render/mod.rs::terminal_rows` through `crates/rimz/src/mux/width.rs::detect_terminal_size`; blocked because it edits `crates/rimz/src/cli/render/mod.rs` in another area.
- `mux/tab_name` ↔ `mux/(root)`: narrow `crates/rimz/src/mux/tab_name.rs::ViewNaming` once `crates/rimz/src/mux/mod.rs::PaneListing` narrows; blocked on narrowing `PaneListing` across outside callers.
- `mux/width` ↔ `cli` ↔ `launcher`: extract a combined `crates/rimz/src/mux/width.rs::detect_terminal_size` plus `crates/rimz/src/mux/width.rs::split_along_longer_edge` helper for `crates/rimz/src/cli/agents_cmd/resume.rs`, `crates/rimz/src/cli/pane.rs`, `crates/rimz/src/launcher/placement.rs` and `crates/rimz/src/launcher/swap.rs`; blocked because it edits callers in `cli` and `launcher`.
- `mux/tmux` ↔ `mux/zellij` ↔ `config/keys`: rehome shared keymap argv and direction-word mapping to `crates/rimz/src/config/keys.rs`; blocked because it edits `crates/rimz/src/config/keys.rs` in another area.
- `pane` ↔ `cli/pane`: the bandwidth sampling workflow is orchestrated in `crates/rimz/src/cli/pane/bandwidth.rs::run`; rehoming it is an edge-layer move for the pass owning `cli/pane`.
- `workspace` ↔ callers: `ResolvedWorkspace` is built from a record by hand at six sites (`crates/rimz/src/cli/ctx.rs`, `crates/rimz/src/cli/agents_cmd/refresh_context.rs`, `crates/rimz/src/launcher/workflow_host.rs`, `crates/rimz/src/mcp_tools/room.rs`, `crates/rimz/src/room/mod.rs`, `crates/rimz/src/reload.rs`); four stamp the caller's lookup id instead of the record's and three compute `worktree_root` differently, so one constructor changes behaviour on a mismatched record. Waits for a pass that may settle which id wins.
- `workspace` ↔ `store/snapshot`: `default_root_class` has a twin in `crates/rimz/src/store/snapshot/view.rs`; one `Default` on `RootClass` needs an edit in the store area.
- `proc` ↔ `sidebar`, `mux/zellij`: process-tree walker twins in `crates/rimz/src/sidebar/produce/metrics.rs` and `crates/rimz/src/mux/zellij/pane_pid.rs`, seen from `pane/bandwidth.rs`; both sit in other areas.
- `proc`: delete the 20 `#[cfg(not(any(target_os = "linux", target_os = "macos")))]` third-platform stubs in `crates/rimz/src/proc/mod.rs` (about 85 lines; recommendation delete); blocked on a product-intent decision on whether RimZ must keep compiling on a third Unix beyond Linux and macOS.
- `proc/cgroup` ↔ `child_process` ↔ `cli` ↔ `daemon_content` ↔ `mux`: fold the four thaw-before-SIGTERM sites (`crates/rimz/src/child_process.rs::SupervisedChild::signal_term`, `crates/rimz/src/cli/agents_cmd/exec/supervisor.rs::ProviderChild::signal_term_unix`, `crates/rimz/src/daemon_content.rs::stop_child_tree`, `crates/rimz/src/mux/recovery.rs::kill_pids`) behind a shared `thaw_pid` helper; blocked because it adds an escaping item, saves no lines, and edits `cli`, `daemon_content`, and `mux` in other areas.
- `child_process` ↔ `cli`: narrow `crates/rimz/src/child_process.rs::register_signal_wake` from `pub` to `pub(crate)`; blocked until the `cli` pass deletes its dead `#[cfg(not(unix))]` caller in `crates/rimz/src/cli/agents_cmd/exec/supervisor.rs`.
- `child_process` ↔ `sandbox`: collapse `crates/rimz/src/sandbox/bind_guard/linux.rs::adopt` onto `crates/rimz/src/child_process.rs::adopt_inherited_fd_matching`; blocked because it edits `sandbox` in another area.
- `child_process` ↔ `cli`: share the `waitpid` `ExitStatus` packing duplicated between `crates/rimz/src/child_process.rs::wait_pid` and `crates/rimz/src/cli/agents_cmd/exec/supervisor.rs::ProviderChild::try_wait_unix`; blocked because it edits `cli` in another area.
- `child_process` ↔ `harness`: unify the three `systemd-run --user --scope` argv builders across `crates/rimz/src/child_process.rs`, `crates/rimz/src/harness/hibernate.rs`, and `crates/rimz/src/harness/schedule/fire.rs`; blocked because it edits `harness` beyond migrating callers.
- `proc/cgroup` ↔ `harness/hibernate`: move raw `cgroup.freeze` and `cgroup.events` reads and `crates/rimz/src/harness/hibernate/wake.rs::recorded_scope` into `crates/rimz/src/proc/cgroup.rs`, and fold the four `ReclaimReport` `before.saturating_sub(after)` computations in `crates/rimz/src/harness/hibernate/execute.rs`; blocked because it edits `harness/hibernate` in another area.
- `child_process` ↔ `mux/command`: share user-temp-env restoration duplicated between `crates/rimz/src/child_process.rs::apply_user_temp_env` and `crates/rimz/src/mux/command.rs::CommandSpec::restore_user_tmpdir`; blocked because it edits `mux` in another area.
- `proc` ↔ `lsp/memory`: collapse the double process-tree walk in `crates/rimz/src/lsp/memory.rs::tree` (calling both `crates/rimz/src/proc/mod.rs::tree_memory_kb` and `crates/rimz/src/proc/mod.rs::tree_totals`); blocked because it edits `lsp` in another area.
- `proc` ↔ `agents/registry`: share the descent-depth cap duplicated between `crates/rimz/src/proc/pane_probe.rs::PANE_AGENT_DESCENT_DEPTH` and `crates/rimz/src/agents/registry.rs::PROCESS_DESCENT_DEPTH`, and stop re-deriving launcher status in `crates/rimz/src/agents/registry.rs::resume_hop`; blocked because it edits `agents` beyond migrating callers.
- `proc/pane_probe` ↔ `sidebar/produce`: delete or gate the test seam `crates/rimz/src/proc/pane_probe.rs::in_pane_agent_starts_with_stdio`, which has no production caller and is held by one test in `crates/rimz/src/sidebar/produce/panes/tests/fields.rs`; blocked because removing it hollows or rewrites a `sidebar` test in another area.
- `proc` ↔ `child_process` ↔ tests/benches: narrow `crates/rimz/src/proc/mod.rs::process_liveness`, `crates/rimz/src/proc/mod.rs::pid_namespace_id`, `crates/rimz/src/proc/mod.rs::shell_pane_name`, `crates/rimz/src/proc/mod.rs::comm`, `crates/rimz/src/proc/pane_probe.rs::hosted_agent_process_for_root`, and `crates/rimz/src/child_process.rs::agent_helper_argv` from `pub` to `pub(crate)`; blocked because integration tests under `crates/rimz/tests` and benches under `crates/rimz/benches` import them through the library crate's `pub` API.
- `packs` ↔ `utils`: `crates/rimz/src/packs/mod.rs::one_line` and `crates/rimz/src/packs/mod.rs::breaks_line` are a general terminal-line sanitizer whose production callers sit mostly outside packs (fix `2405350e90` must survive); blocked because rehoming to `utils` waits for a pass that may add the helpers there.
- `packs` ↔ `harness`: `crates/rimz/src/packs/workflows.rs::require_script` and `crates/rimz/src/packs/workflows.rs::refuse_embedded_trees` have no caller inside packs; blocked because rehoming them to the workflow owner under `harness` (which with `one_line` closes `packs` in `harness/workflow_run`'s allowed dependencies) edits another area.
- `mcp` ↔ `mcp_tools` ↔ `xtask`: `crates/rimz/src/mcp_tools/mod.rs::restore_parent_env` is server lifecycle and belongs beside `crates/rimz/src/mcp/server.rs::Server::replace`; blocked because the move edits area 056 and two `xtask` invariant allowlists naming the file.
- `mcp` ↔ `mcp_tools` ↔ `harness/block`: `crates/rimz/src/mcp/catalog.rs::WorkflowArgs` validation is duplicated in `crates/rimz/src/mcp_tools/schedule.rs` and `crates/rimz/src/harness/block/mod.rs::Workflow`; blocked because unifying them edits `mcp_tools` and `harness/block` in other areas.
- `mcp` ↔ `harness/block`: `crates/rimz/src/mcp/catalog.rs::parse_schedule` swaps the schedule's tool to bypass the carried-block check; blocked because removing the workaround needs `crates/rimz/src/harness/block/mod.rs::Schedule` to expose its top-level refusal (the same pass can export `crates/rimz/src/harness/block/mod.rs::blank_field`).
- `mcp` ↔ `harness/board`: `crates/rimz/src/mcp/catalog.rs::RecordSection` duplicates `crates/rimz/src/harness/board.rs::BoardSection` (fix `5b4a552c21` must survive); blocked because sharing it needs an `mcp` → `harness::board` admission and cross-area edits.
- `mcp` ↔ `cli/stats` ↔ `sidebar_pane/app` ↔ `lsp/broker`: panic-payload message extraction is written four times (`crates/rimz/src/mcp/server.rs::run_isolated`, `crates/rimz/src/cli/stats/hold.rs`, `crates/rimz/src/sidebar_pane/app.rs`, `crates/rimz/src/lsp/broker.rs`); blocked because sharing one helper edits three other areas.
- `packs` ↔ `config` ↔ `cli/packs` ↔ `agents/skills`: pack layout names, keys, commands and lookups remain spelled outside packs (`crates/rimz/src/config.rs::ConfigStamp::from_inputs` spells `installed.json` and `rimz-packs.toml`, `crates/rimz/src/cli/packs.rs` spells `rimz-packs.toml`, `crates/rimz/src/config/definitions/inventory.rs::PackInventory::pack` builds `PackErr::UnknownPack` by hand over its own view, `crates/rimz/src/cli/packs.rs::source_label` rebuilds `GitSource` from loose fields to serve `PackView` too, and the pack item key `<pack>:<name>`, `rimz packs <verb> <key> --type <kind>` command, and tree entry files `SKILL.md` and `workflow.js` are spelled across `crates/rimz/src/config/definitions/customization.rs`, `crates/rimz/src/cli/packs.rs`, `crates/rimz/src/config/definitions/inventory.rs`, `crates/rimz/src/agents/skills.rs` and `crates/rimz/src/packs/workflows.rs` rather than methods on `crates/rimz/src/packs/mod.rs::ItemType` and `crates/rimz/src/packs/mod.rs::PackItem`); blocked because each fix edits those other areas beyond caller migration.
- `mcp` ↔ `cli/mcp`: `crates/rimz/src/mcp/launch_env.rs::read` returns a selection that `crates/rimz/src/cli/mcp.rs` unzips into `serve`'s two slices; blocked because deepening it edits `crates/rimz/src/cli/mcp.rs` in area 081 while that pass is in flight (must preserve the absent-versus-empty `RIMZ_MCP_SERVE` distinction and exact stderr text).
- `config/definitions/(root)` ↔ `harness` ↔ `launcher` ↔ `cli/agents_cmd`: `crates/rimz/src/config/definitions/mod.rs::hook_trust_fix` reads no private item of the module and multiplexes fresh, recorded-relaunch and team-seat callers through six parameters; blocked because the fix moves it to `harness` and rewrites 14 call sites across `launcher`, `harness/rebirth` and `cli/agents_cmd`.
- `config/definitions/agent` ↔ `config/definitions/team`: seat lowering builds a one-entry `Namespace` and four seat-only `Resolver` fields (`crates/rimz/src/config/definitions/agent.rs::Resolver::with_seat`); blocked because a direct seat entry point restructures `crates/rimz/src/config/definitions/team.rs::SeatLoader::load` in area 009.
- `config/definitions/agent` ↔ `config/definitions/team`: the `subagents:` entry qualification loop is spelled in both `crates/rimz/src/config/definitions/agent.rs::Resolver::materialize` and `crates/rimz/src/config/definitions/team.rs::SeatLoader::load`; blocked because unifying them edits `team.rs` in area 009.
- `config/definitions` ↔ `cli`: the four-argument unpacking of `MachineConfig` into `crates/rimz/src/config/definitions/mod.rs::load`, `crates/rimz/src/config/definitions/mod.rs::load_resolved` and `crates/rimz/src/config/definitions/inventory.rs::PackInventory::load` repeats in `crates/rimz/src/cli/agents_cmd/validate.rs::load`, `crates/rimz/src/cli/teams/list.rs`, `crates/rimz/src/cli/packs.rs::load_inventory` and `crates/rimz/src/config/definitions/review.rs::compare`; blocked because taking `&MachineConfig` edits callers across `cli` and area 009.
- `config/definitions/customization` ↔ `disk/atomic` ↔ `store/workflow_run` ↔ `store/notes` ↔ `harness/workflow_run`: staged directory publication (`sync_tree` and `publish_staged_no_replace`, paired with a staging directory and drop or error removal in `crates/rimz/src/config/definitions/customization.rs::PackOverride::stage`, `crates/rimz/src/store/workflow_run.rs::seal`, `crates/rimz/src/harness/workflow_run/mod.rs::create` and `crates/rimz/src/harness/workflow_run/mod.rs::resume`, plus `sync_tree` and `publish_staged_no_replace` in `crates/rimz/src/store/workflow_run.rs::create` and `crates/rimz/src/store/notes.rs::migrate_legacy`) repeats across callers; blocked because introducing a staged-directory guard in `crates/rimz/src/disk/atomic.rs` edits five areas.
- `config/definitions/contest` ↔ `harness/launch` ↔ `harness/launch_plan`: `crates/rimz/src/config/definitions/contest.rs::Contested::rimz` and `crates/rimz/src/harness/launch.rs::ExecRequest::rimz_claim` both classify named and blanket RimZ claims, and `crates/rimz/src/config/definitions/contest.rs::warning` and `crates/rimz/src/harness/launch_plan.rs::blanket_source` both spell "RimZ's default (no `mcps`)"; blocked because sharing them edits `harness/launch` and `harness/launch_plan` in other areas.
- `config/definitions/catalog` ↔ `config/definitions/project`: the harness-base file rule (an `agents/` file whose stem is a kind or alias) is spelled in `crates/rimz/src/config/definitions/catalog.rs::kind_base`, `crates/rimz/src/config/definitions/catalog.rs::Catalog::new`, `crates/rimz/src/config/definitions/project.rs::probe_repo_claimed_names` and `crates/rimz/src/config/definitions/project.rs::resolve_repo_definitions`; blocked because unifying them edits `project.rs` in area 009.
- `config/definitions/builtin` ↔ `agents`: `crates/rimz/src/agents/tools.rs::system_prompt_appends` (re-exported as `crate::agents::system_prompt_appends`) has `crates/rimz/src/config/definitions/builtin.rs::text` as its sole caller; blocked because reading the spec field directly in `builtin.rs` orphans the helper in `agents` (another area).
- `config/definitions/customization` ↔ `packs`: the `crates/rimz/src/utils/env.rs::absolute_path` plus `crates/rimz/src/utils/path.rs::normalize_path_lexical` idiom repeats in `crates/rimz/src/config/definitions/customization.rs::PackOverride::own_path` and `crates/rimz/src/packs/{layout.rs,transaction.rs,mod.rs}`; blocked because extracting one shared helper edits `utils` and `packs` in other areas.
- `theme/fmt` ↔ `room/judgment`: `crates/rimz/src/room/judgment.rs::one_line` copies `crates/rimz/src/theme/fmt.rs::one_line`; blocked because replacing it edits `room` in another area.
- `theme/fmt` ↔ `room/judgment` ↔ `cli/render`: `crates/rimz/src/room/judgment.rs::home_relative_path_to` re-spells the home-relative rule and `crates/rimz/src/cli/render/mod.rs::home_relative_path` and `crates/rimz/src/cli/render/mod.rs::home_relative_path_to` duplicate the `normalize_path_lexical` wrapper over `crates/rimz/src/theme/fmt.rs::home_relative_to`; blocked because unifying them edits `room` and `cli/render` in other areas.
- `config/definitions/project` ↔ `config/effective`: `crates/rimz/src/config/effective.rs::load_with_roots` sequences `crates/rimz/src/config/definitions/project.rs::resolve_repo_definitions` then `crates/rimz/src/config/definitions/project.rs::resolve_repo_workflows`, threads five outputs of the first back into the second (`agents_tree`, `subagents_tree`, `repo_first_traits`, the resolved project subagent set and its failed rows), and merges both into machine tables with two `set_failed_rows` passes; one entry taking workflow folders too would hide the two-phase pipeline and let `crates/rimz/src/config/definitions/mod.rs::Namespace` leave `pub(in crate::config)`; blocked because it restructures `load_with_roots` (area 010) beyond migrating a call.
- `config/definitions/team` ↔ `config/definitions/(root)` ↔ `config/effective`: `crates/rimz/src/config/definitions/team.rs::load` and `crates/rimz/src/config/definitions/team.rs::load_repo` drive one `load_team_file` but write two state shapes (`crates/rimz/src/config/definitions/mod.rs::LoadedDefinitions` and `crates/rimz/src/config/definitions/team.rs::RepoTeamsOutput`), each with its own row-removal and fixpoint bookkeeping; blocked because one driver needs one output shape defined in `mod.rs` (area 008), where `crates/rimz/src/config/definitions/project.rs::resolve_repo_definitions` folds `RepoTeamsOutput` into `RepoDefinitionsOutput` for `effective.rs` (area 010) to read.
- `config/definitions/project` ↔ `config/definitions/agent`: both resolvers in `crates/rimz/src/config/definitions/project.rs` repeat the namespace-pair sequence (subagents, the agents context, agents, foreign errors folded into agents) because `crates/rimz/src/config/definitions/agent.rs::resolve_repo_namespace` and `crates/rimz/src/config/definitions/agent.rs::resolve_embedded_namespace` are near-duplicates differing in the name filter; blocked because collapsing them edits `agent.rs` (area 008).
- `config/definitions/frontmatter` ↔ `config/definitions/customization`: `crates/rimz/src/config/definitions/customization.rs::PackOverride::inheriting_stub` declares a throwaway serde struct with an empty `Frontmatter` impl to read one key through `crates/rimz/src/config/definitions/frontmatter.rs::parse`, `crates/rimz/src/config/definitions/customization.rs::PackOverride::diff` declares another throwaway struct for `crates/rimz/src/config/definitions/frontmatter.rs::from_yaml`, and three callers in `mod.rs` and `customization.rs` repeat `check_plus` after parsing; blocked because those callers sit in area 008 and inside area 009 alone the change measured at zero to minus four lines.
- Reported, not fixed: substring daemon classification, per-attempt refresh budget.
