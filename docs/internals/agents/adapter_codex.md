# Codex adapter

> Read [model.md](./model.md) for the provider-neutral agent model and [adapter.md](./adapter.md) for the integration layer every adapter implements. Binding, same-pane ownership, and session death are in [instances.md](./instances.md); accounts and balances are in [providers.md](./providers.md), spend and pricing in [spending.md](./spending.md); the raw upstream protocol is in [codex-reference.md](../../externals/agent-adapter/codex-reference.md).

RimZ reads live Codex session state from Codex's own files and from `codex app-server`, not from Codex's status line. The rollout gives context occupancy, turn markers, and live spend. `session_index.jsonl` gives thread titles. `models_cache.json` and `config.toml` give the context limits (`crates/rimz/src/agents/adapters/codex/transcript.rs::refresh_local_context`). The read-only `codex app-server` gives account limits, plan, display name, thread preview, and version.

## Hooks and lifecycle

Hook stdout carries no decision, so permission and question prompts stay in Codex's own UI (`crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::decode_hook`). RimZ adds only context, in two hook replies. `UserPromptSubmit` carries the [Environment block](../harness/fleet.md#environment-at-prompt-submit). The root agent's `PostToolUse` carries a supervised run's deadline notice and the smart-compaction reminder (`crates/rimz/src/cli/hooks.rs::attach_context`).

`SessionEnd` stays unwired. Upstream also fires it when the app-server unloads an idle thread, so it does not prove that the session ended ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#events)). RimZ relies on its own [proofs of session death](./instances.md#session-death) instead.

Accepted gap: `Stop` carries no background-task list, and Codex has no `Notification` hook. A Codex turn therefore never reads as parked on background work, and background shells are not tracked.

### Tool events

The lifecycle signal of an ordinary `PreToolUse` leaves out the tool name, and `PostToolUse` carries it. Replay counts every named tool signal ([model.md](./model.md#the-state-machine)), so naming both would count each call twice (`crates/rimz/src/agents/adapters/codex/mod.rs::map_codex_lifecycle_signal`).

Tool hooks are a progress signal, not an enforcement boundary. Web search and code-mode `exec`/`wait` cells bypass them, and a nested code-mode call can finish after `Stop` with the closed turn's id ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#code-mode-and-background-terminals)). Two rules follow:

- Ordinary tool signals, `Stop`, and `Interrupt` carry `turn_id`, so a late nested call does not reopen a closed turn ([model.md](./model.md#the-state-machine)).
- The [spend parser](#cost) counts tool calls from the rollout, not from hooks.

### Turn endings

`Stop` has no error field ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#events)), so the decoder reads the rollout tail before it calls the turn a success (`crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::decode_hook`). The same read finds a finished plan ([plan-approval marker](#plan-approval-marker)).

`Interrupt` trust is advisory for launch checks: it is `optional_for_preflight` in `crates/rimz/src/agents/adapters/codex/mod.rs::CODEX_HOOKS`. Without the hook, the rollout's [interruption marker](#turn-interruption-marker) still settles the turn, so an untrusted `Interrupt` is no reason to refuse a run.

[The interrupt key](../harness/messaging.md#the-interrupt-key) owns how a message interrupts a turn and what an unconfirmed stop means. One gap is Codex's own ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#interrupting-a-turn)): the editor can take the Escape first, as in Vim insert mode or with a popup open, and then the turn keeps running.

### Asks and answers

`crates/rimz/src/agents/adapters/codex/ask.rs` drives only the dialogs whose key sequence was verified: blocking single-select questions and the default plan approval ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#questions-and-plan-approval)). The rest is an accepted gap and is answered in Codex's pane: permissions, multi-select questions, free text, the `Other` and `None of the above` options, every plan choice except the default approval, and async questions.

Accepted gap: the plan prompt is client-side and emits no hook ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#questions-and-plan-approval)), so dismissing it leaves the plan ask open until a later hook closes it.

Codex keeps working after it asks an async question (`request_user_input_async`). RimZ therefore records the question as an edit to the agent's ask queue and does not show the agent as waiting ([questions while Codex works](../../reference/cli/asks.md#questions-while-codex-works)).

Accepted gap: the hook looks the same for a reply from the question editor and for a reply envelope pasted into the composer. A pasted envelope counts as an answer.

`PermissionRequest` fires before Guardian reviews the request, and its payload does not name the reviewer. The hook cannot prove that a person will be asked. RimZ therefore declares `auto-approve` unsupported on Codex and maps it to `auto` (`crates/rimz/src/agents/adapters/codex/mod.rs::CODEX_DESCRIPTOR`). For the same reason, a row launched in either mode shows the ask as waiting only after a review window ([waiting and asks](./model.md#waiting-and-asks)). The rollout can close the ask sooner, when it shows that the code-mode cell behind the request finished (`crates/rimz/src/agents/adapters/codex/transcript.rs::permission_settle_from_tail`, read by the [local refresh](#local-refresh)).

Accepted gap: the review window follows the recorded launch mode, which is intent and not Codex's live setting.

- Switching `/permissions` to a human reviewer in an `auto` or `auto-approve` launch still delays each prompt by the window.
- Switching an `ask` launch to automatic review still shows waiting at once.
- A row without a recorded launch mode, such as a provider-native child, shows its permission asks as waiting at once.

### Install

The installed hook definition is frozen (`crates/rimz/src/agents/adapters/codex/install.rs::frozen_hook_group`). Codex trusts a hook by its hash, so any change to a hashed field asks every account for trust again and stalls unattended launches until the user reviews it. The golden `crates/rimz/src/agents/adapters/codex/tests/install.rs::installed_hook_hashes_are_frozen` fails on such a change.

To verify or re-pin the golden, install with the branch binary under an isolated home. Then start `codex app-server` over stdio, send `initialize` and `initialized`, ask for `hooks/list`, and compare each `currentHash`.

`config.toml` has no field that marks a handler as RimZ's, so RimZ recognizes its handlers by command text. It uses two different matches:

- "Installed" needs the exact current command for every event, so an older form counts as missing hooks (`crates/rimz/src/agents/adapters/codex/install.rs::is_current_rimz_hook_handler`).
- Install and uninstall remove every handler that contains the RimZ marker, so older forms never pile up (`crates/rimz/src/agents/adapters/codex/install.rs::is_rimz_doc_handler`).

A reinstall removes the managed group and appends it again. User groups that were added after it then move to earlier slots, and RimZ's own group moves to the last one. Codex keys trust by slot, so the user must trust both again.

Hook install, hook trust, room-root grants, and directory trust all resolve `config.toml` through `crates/rimz/src/agents/adapters/codex/install.rs::codex_config_path`. It reads the login env that its caller passes, never the process env. Two accounts can still share one file: a named account's `config.toml` is a link to the native one ([logins.md](./logins.md#what-happens-to-each-entry)), and an exported `RIMZ_CODEX_CONFIG` replaces the path for the default account while named accounts drop it.

### Hook trust

Codex silently skips a hook that the user has not trusted ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#trust-state)). Only the user grants that trust, in Codex's startup review or `/hooks`. RimZ never computes a trust entry to write and never passes the bypass flag. It only copies entries the user already granted, when a named account's config joins a shared one ([logins.md](./logins.md#what-happens-to-each-entry)).

`crates/rimz/src/agents/adapters/codex/install.rs::untrusted_hook_events_at` mirrors Codex's own check. Two details are easy to break:

- Codex canonicalizes an explicit `CODEX_HOME`. The mirror accepts the account's home as written or canonicalized, and never the target of a linked `config.toml`, so another account's entry in a shared file does not count.
- `crates/rimz/src/agents/adapters/codex/install.rs::hook_hash` hashes ordered maps. A plain `serde_json` map changes its key order when another crate turns on a `serde_json` feature, and the hash would change with it.

A launch that a person watches can go ahead with untrusted hooks. Codex's startup review comes before any event that needs a hook, so the notice can name the choice to pick (`crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::hook_trust_choice`). An unattended launch refuses. [The account check at launch](../../reference/cli/agents.md#the-account-check-at-launch) lists what each launch does.

`crates/rimz/src/config/definitions/mod.rs::hook_trust_fix` picks the command that lets the user reach that review:

- For a team launch, and for a resume of a team seat, it names the bare kind. The team or role would start another unattended team launch, which refuses the same hooks again. A refused restart or fork names its own `@<handle>` command instead.
- For a profile with a model tier it also names the bare kind. Such a profile can walk to another provider and never open Codex.

### Routine command rules

`allow_routine_rimz` adds a second managed file, `rules/rimz.rules` in the Codex home (`crates/rimz/src/agents/adapters/codex/install.rs::RULES_SOURCE`). A file without RimZ's marker line is the user's own. RimZ never writes or removes it, and it does not count as drift.

The `rules` directory is shared even for a standalone account (`crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::shared_home_entries`). Codex writes its own `default.rules` amendments there, and those belong with the shared settings.

## Launch

Managed panes run Codex with `--no-daemon`, so hooks come from the process in the pane and not from the shared daemon. `crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::rejected_extra_arg` refuses `--remote` for the same reason. Managed launches also need a Codex release with embedded sessions and Guardian review (`crates/rimz/src/agents/adapters/codex/mod.rs::MIN_MANAGED_LAUNCH`). A version that RimZ cannot read passes.

- `tui.question_esc_back=false` makes Escape interrupt the turn. By default Escape only collapses an expanded question editor. The setting comes before the user's own arguments, so a user override wins.
- `crates/rimz/src/agents/adapters/codex/mod.rs::CODEX_DESCRIPTOR` sets no default model, so a launch that names no model leaves the choice to Codex.
- `process_names` includes `node`, because the npm build starts Codex through a `node` launcher that can stay running as its parent ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#launch-prompt-resume-and-fork)).
- When a definition turns off native delegation or native asks, `crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::configure_launch_args` first removes earlier flags that turn them on, then appends the `=false` override. A user's tool flag cannot turn them back on.
- Host skill suppression parses the `SKILL.md` frontmatter `name:` field, recovering a column-0 `name:` value when another frontmatter field breaks strict YAML parsing before falling back to the directory name (`crates/rimz/src/agents/adapters/codex/mod.rs::host_skill_key`). Codex repairs scalar frontmatter fields and loads nameless skills under their directory name the same way. A `SKILL.md` that RimZ cannot read still refuses. [Host mode](../sandbox.md#host-mode) owns the rest.
- `crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::mcp_server_args` puts its table of disabled MCP servers before every dotted `mcp_servers.*` override. Codex applies `-c` in order, and a table replaces the dotted overrides that came before it ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#cli-config-overrides)).

### Room-root grants

Codex runs its own command sandbox at every isolation level unless the launch selects full access, so the room's directories must be granted to it. `crates/rimz/src/agents/adapters/codex/mod.rs::configure_room_permissions` adds them, and any `add_dirs`, on top of the sandbox the user selected. [Provider command sandboxes](../sandbox.md#provider-command-sandboxes) says when RimZ selects one itself.

A read-only or full-access selection gets no grant. Full access needs none. With read-only, Codex refuses to start, because it rejects an added directory when its permission profile cannot write the working directory ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#permission-profiles-and-approval-review)).

A killed Linux sandbox supervisor can leave empty protected folders behind ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#permission-profiles-and-approval-review)). `crates/rimz/src/agents/empty_dir.rs::CODEX_SANDBOX_STUBS` copies Codex's list of those names, so an empty-directory check can ignore them. No test compares the two lists. Extend it when a Codex upgrade adds a name.

Accepted limits:

- RimZ reads the resolved `config.toml`, the selected profile's file, and the trusted project layers. It does not read system config or managed requirements. A `workspace-write` grant therefore replaces roots that those layers set, and an explicit `:workspace` under a managed read-only fallback can still make Codex refuse to start.
- A permission profile other than `:workspace` whose name is not a bare TOML key gets no grant. Codex splits a `-c` key on `.` and does not unquote it ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#cli-config-overrides)).
- A resumed or forked session gets the same grants. Codex treats them as an explicit override of the thread's saved permissions.

### Model catalog resolution

Which models exist depends on the account. Config load therefore keeps the alias as the user wrote it, and the exec wrapper resolves it once it knows the login (`crates/rimz/src/agents/capabilities.rs::LaunchCapability::resolve_model_alias`). [The launch plan](../harness/fleet.md#the-launch-plan) owns the order of that step, and [adapter.md](./adapter.md#the-model-catalog) owns what the cached catalog answers elsewhere.

`crates/rimz/src/agents/adapters/codex/model_alias.rs::resolve` never fails a launch because the catalog is unavailable. It falls back to an old cached catalog, then to the id built into RimZ. `crates/rimz/src/agents/adapters/codex/model_alias.rs::select` takes the releases of the alias's family from newest to oldest. Each release stands for the model at the end of its upgrade chain in the catalog, which can belong to another family. The alias picks the first of these models that supports the requested effort, and warns when that is not the newest release's model. When none supports the effort, it uses the newest release's model and warns.

The recorded target is always the newest release's model, reached through the same upgrades, even when a launch skips that model because of its effort. A launch that falls back to the built-in id records nothing. The release history then follows releases and not one launch's effort.

### Directory trust preflight

Codex stops at its trust screen before the first prompt when a directory has no trust decision. A supervised run started there would sit in `Pending` until its deadline. `crates/rimz/src/launcher/supervised.rs::prepare` therefore checks the directory before it writes the run record. A `--worktree` launch has already created its tree by then.

`crates/rimz/src/agents/adapters/codex/project_trust.rs::trust_gap_at` follows [upstream's rules](../../externals/agent-adapter/codex-reference.md#project-directory-trust) and only reads. A folder that the user saved as untrusted is `Restricted` and gets no grant preview, because RimZ never changes that decision. A grant is keyed on the main repository root when there is one, so it also covers every linked worktree. [fleet.md](../harness/fleet.md#every-path-that-builds-a-launch-layout) lists what each launch does with each verdict, and [trust.md](../harness/trust.md#provider-folder-trust) owns grants.

Accepted limit: RimZ reads one resolved `config.toml`, not Codex's merged layers. It does not model `--cd`/`-C`, `-c` overrides, or environment changes made for one launch.

## Session registration and launch quirks

Codex fires no hook until the first prompt, so a plain launch shows the [idle placeholder row](./instances.md#before-a-session-binds) until then.

RimZ launches Codex embedded, so a managed pane fires its own hooks. A `codex` started by hand, or a session started from the phone, can fire them from the shared per-user app-server daemon instead. Those hooks carry the daemon's pid and environment, which say nothing about the pane ([how such a hook finds its room](./adapter.md#hooks-resolve-the-room-they-live-in), [how it finds its pane](./instances.md#binding-a-session)).

RimZ also starts app-servers of its own, and their hooks must not count. A refresh starts an app-server, that server's `SessionStart` would ask for another refresh, and the loop would never end. `crates/rimz/src/agents/adapters/codex/mod.rs::hook_ingress_decision` therefore ignores a server RimZ started before it asks whether the hook came from a daemon.

Several root sessions can share one Codex pane, and the rollout header says how a new one relates to the old. Without a header that names the session, `crates/rimz/src/agents/adapters/codex/transcript.rs::session_lineage` reports nothing, so lineage retires no session on a guess. The header does not say why a fork was made. RimZ takes a fork that follows an errored turn as a retry, so a fork retires only an errored predecessor ([supersession](./instances.md#supersession)) and otherwise [`KeepPrimary`](./instances.md#same-pane-ownership) picks the pane's owner.

RimZ takes a session start as a side conversation when its source is `fork`, its hook has no transcript path, and no rollout for the thread exists on disk (`crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::decode_hook`). The missing path alone is not enough, because the rollout of a persistent fork may still be flushing. Three gaps are accepted:

- The installed `SessionStart` matcher omits `fork`, so this start reaches no installed hook.
- Later hooks of a side thread carry no source, so nothing in them marks the thread ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#events)).
- A persistent `/side` thread has a rollout with `forked_from_id`, so it reads as a fork and is not quarantined.

### Local session discovery

Discovery reads rollout headers for the shared [local session observations](./instances.md#local-session-observations). That section owns the admission, clock and cap rules.

Codex names its day folders and rollout files in local time. The scan does not know the writer's zone, so it includes the UTC dates on both sides of its window (`crates/rimz/src/agents/adapters/codex/local_sessions.rs::enumerate_window_rollouts`).

A thread the user reverts gets another rollout, so one session can own several files. The full scan behind `rimz agents resume` groups them by the thread id in the filename, which spares it a header read per revision (`crates/rimz/src/agents/adapters/codex/local_sessions.rs::CodexDiscoverySnapshot::fold_candidates`). Per-pane discovery has read the headers already and groups by them. In both, the header decides the session id.

A match on working directory does not prove which session a pane runs, and discovery never reads the store to find out. The snapshot fold decides that.

## Subagents

A child's `SubagentStop` hook carries the `transcript_path` of its immediate parent ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#subagents)). Reading that file would show the parent's usage and model on the child's card. `crates/rimz/src/agents/adapters/codex/transcript.rs::observe_hook` therefore accepts `transcript_path` for a child only when the file's header names the child.

Codex hooks report the root session as the parent of every descendant, however deep. Descendants therefore render flat under the root card, and `agent_path` shows the nesting ([model.md](./model.md#subagents)).

## Context and transcript

When RimZ has no usable transcript path, it looks the rollout up by session id. That lookup visits only the newest day folders, so that a hook never stalls on a large history (`crates/rimz/src/agents/adapters/codex/local_sessions.rs::find_session_transcript_under`). A session in an older folder is not found this way. A search for a full id in `rimz agents resume` has no such bound (`crates/rimz/src/agents/adapters/codex/local_sessions.rs::locate`).

A new rollout record kind that spend must read is added in two places. `crates/rimz/src/agents/adapters/codex/rollout.rs::decode_line` decodes it, and `crates/rimz/src/agents/adapters/codex/spend/parse.rs::codex_line_kind` must also let the line through. That second function picks lines by their bytes before decoding. It skips a kind it does not know without an error.

The gauge uses only `last_token_usage`, under the shared [reading rules](./adapter.md#reading-rules) (`crates/rimz/src/agents/adapters/codex/transcript.rs::reading_from_info`). A child's `total_token_usage` includes the parent history copied into its rollout, so it is not the child's own usage.

A `configuration_update` that Codex wrote replaces the effort of the turn before it. The exception is a turn that names `ultra` or `persistent`: Codex sends another value to the model for those, so the update would hide the effort the user chose (`crates/rimz/src/agents/adapters/codex/transcript.rs::scan_transcript_record`).

### Local refresh

Every refresh that returns a value writes the sidecar and wakes the sidebar. A pass that finds nothing new must therefore return `None` (`crates/rimz/src/agents/adapters/codex/transcript.rs::refresh_transcript_context`).

A refresh on an unchanged rollout (for a reprice or a permission proof) patches only cost, the spend fold, and `permission_settle`, leaving the rest of the record untouched. The stored turn error may already hold the reason read from the pane, and rebuilding it from the tail would lose that reason.

A session already priced keeps its rates when the price book changes, for as long as its sidecar keeps the fold. The new prices replay only a fold that met an unpriced model ([spending.md](./spending.md#token-pricing)).

The local refresh reads the session title from `session_index.jsonl`, and a file stamp is enough to know when to parse it again (`crates/rimz/src/agents/adapters/codex/session_index.rs::IndexCache::current`). A rename appends a row and a deletion rewrites the file, so each change to the index alters the stamp. The stamp is taken before the file is read, so a row appended during the read is parsed at the next refresh.

The model catalog and `config.toml` can change while a session rests. The context limits read from them have their own gate, separate from the rollout's stat, so a change lands without a new turn (`crates/rimz/src/agents/adapters/codex/transcript.rs::refresh_local_context`). The catalog comes from the account's own home even when `RIMZ_CODEX_CONFIG` moves `config.toml`, because the catalog belongs to the login.

### App-server enrichment

RimZ asks `codex app-server` for what the rollout lacks or holds only in part: the account's windows, plan and credits, the model's display name, and the thread's name and preview. The rollout has only a rate-limit snapshot per request, and its `plan_type` is set only over WebSocket ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#responses-rate-limit-headers)).

`crates/rimz/src/agents/adapters/codex/app_server.rs::CodexAppServer` calls read methods only. `thread/resume` or `turn/start` would take over the user's live thread. Live token usage needs a subscription to that thread, so the rollout tail owns the context gauge ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#read-methods)). `model/list` reports a default effort for each model. It is not the session's effort, so RimZ does not read it.

Hooks start this refresh in a detached process, and only when a session starts, a prompt is submitted, or a turn stops (`crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::context_refresh_spawn`). A refresh can start an app-server, which is too much work for every tool call. The throttle reads the time of the last app-server reading, not of the last sidecar write, so frequent transcript refreshes do not hold it back (`crates/rimz/src/agents/adapters/codex/app_server.rs::app_server_due`).

An RPC error on the rate-limit read is tolerated unless `auth.json` selects an OAuth login (`crates/rimz/src/agents/adapters/codex/oauth_usage.rs::has_oauth_credentials`). All `auth.json` readers share `crates/rimz/src/agents/adapters/codex/account.rs::CodexAuth::classify`: `auth_mode` decides when set, and without it a non-empty API key wins over OAuth tokens in the same file. After a tolerated error, the stored account fields stay as they were, and the other fields still update. For an OAuth login, the same error fails the attempt, because the next server on the ladder may answer (`crates/rimz/src/agents/adapters/codex/app_server.rs::CodexAppServer::observe`). An attempt that fails stores nothing, so the previous reading stays.

The ladder goes from warm to cold (`crates/rimz/src/agents/adapters/codex/app_server.rs::attempts_for`):

1. The room's broker.
2. The per-user remote-control daemon.
3. A new `codex app-server`, so that a machine with neither still gets a reading.

Context refresh and the realtime usage read offer the broker only to the room's default login. The model catalog offers it to any login (`crates/rimz/src/agents/adapters/codex/model_alias.rs::fetch_catalog`) and relies on the identity check below. Broker and client each derive the socket path from the workspace, so they agree without an environment variable (`crates/rimz/src/disk/paths.rs::RuntimePaths::codex_app_server_socket_path`). Observation reads give each ladder step its own budget (`crates/rimz/src/agents/adapters/codex/app_server.rs::observe_from_attempts`, summed in `crates/rimz/src/agents/adapters/codex/app_server.rs::max_observe_duration`) so a stalled broker or daemon cannot starve the cold start; model-catalog fetches share one deadline across the ladder (`crates/rimz/src/agents/adapters/codex/app_server.rs::catalog_from_attempts`) because launches fall back to the cached or built-in catalog.

The broker only makes the ladder faster. When the broker cannot start its Codex child, `crates/rimz/src/agents/adapters/codex/broker.rs::serve` ends without an error, its pane closes, and readers go on to the later steps. The broker needs no opt-in, because it is local and allows only read methods.

A broker that was killed leaves its socket file behind, and `SocketGuard` runs only on a clean exit, so `crates/rimz/src/agents/adapters/codex/broker.rs::serve` removes the file before it binds. One client thread that panics must not stop the broker, so `crates/rimz/src/agents/adapters/codex/broker.rs::lock` takes the child back from a poisoned mutex.

`crates/rimz/src/agents/adapters/codex/broker.rs::serve_listener` puts each accepted stream back into blocking mode. BSD-derived systems let a stream inherit the listener's non-blocking flag. Linux does not, so no Linux test fails without that call.

The broker's child may have started under an earlier login of the room. The broker resolves the home once when the child starts, passes that resolved `CODEX_HOME` to the child, and pins the resulting `rimzServedBy` identity on the child; each answer carries that pinned identity as long as the home resolved, and a retargeted link triggers a respawn. The client drops the whole attempt when one answer lacks that member or does not match its own login (`crates/rimz/src/agents/adapters/codex/app_server/transport.rs::recv_response`). The daemon and a new server need no such check: the daemon's default socket lies in the login's own home, and a new server runs under the login's environment.

`RIMZ_CODEX_APP_SERVER_SOCK` replaces the daemon socket and belongs to no login. Every connection ladder and the loaded-thread reaper honour it (`crates/rimz/src/agents/adapters/codex/app_server.rs::daemon_socket`). The [live-writer gate](./logins.md#the-live-writer-gate) ignores it, because it could name another account's daemon.

The list of loaded threads is read only from the daemon (`crates/rimz/src/agents/adapters/codex/app_server.rs::loaded_daemon_threads`). A new server has no threads loaded. Its empty list would look like proof that the daemon holds no session, and RimZ would drop live rows. For the same reason a reply of an unknown shape is an error and never an empty list (`crates/rimz/src/agents/adapters/codex/app_server/wire.rs::parse_loaded_threads`).

`RIMZ_CODEX_BIN` selects the binary for the servers RimZ starts itself and for `codex login status`, with no fallback when it is set (`crates/rimz/src/agents/adapters/codex/app_server/transport.rs::codex_bin`). It does not select the remote-control daemon's binary ([Remote control](#remote-control)) or the `codex` that runs in a pane.

Every Codex child that RimZ starts to read an account or control its daemon loses the `CODEX_HOME` and `CODEX_SQLITE_HOME` that RimZ inherited before it gets the login's own (`crates/rimz/src/agents/adapters/codex/mod.rs::forward_login_env`). Without that, the default login would read another account's home.

### Resting-turn markers

Some turns end without the hook that should close them, which would leave the row `running`. `crates/rimz/src/agents/adapters/codex/transcript.rs::scan_transcript_tail` reads from the rollout how the newest turn rests. The refresh stores the result as a marker, and the marker settles the row. The projection uses a marker only while it is newer than the row's last activity, so the next prompt retires it ([displayed status](./model.md#displayed-status)).

A `task_complete` whose `error` field is present but empty proves neither success nor failure, so it sets no marker.

#### Plan-approval marker

Codex runs `Stop` before it writes `task_complete` ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#events)). When a plan-mode turn stops, the rollout holds the plan but not the end of the turn. `crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::decode_hook` therefore looks for the plan by turn id and does not wait for `task_complete`. Both messages that report the end of the turn leave the plan out, so the rollout is its only source. The ask makes a supervised `-p` run wait. Without it the run would finish, and its answer would leave the plan out.

When `Stop` was missed, the refresh stores the plan as a marker once the turn completes. This marker opens no durable ask. It shows the row as `waiting`, which keeps message delivery away from the plan prompt.

#### Turn-death marker

Only an error that ends the turn may release an open ask, because Codex can recover from an error in the middle of a turn. The marker records which kind it is in `ended_turn` (`crates/rimz/src/agents/adapters/codex/transcript.rs::turn_error_from_record`, [model.md](./model.md#waiting-and-asks)).

Codex 0.142 could also end a turn on a capacity or usage limit with no error in the rollout and no `Stop`. This has not been seen again on 0.177.1. Only the TUI shows the warning ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#rollout-records)). What remains is a `task_complete` without a final message, which RimZ records as a death of unknown cause. Two steps then try to name the cause:

1. RimZ reads the warning from the pane (`crates/rimz/src/agents/adapters/codex/transcript.rs::death_warning_from_frame_scan`). A line counts only when it starts with `⚠` or `■`, or reads as a limit. Without that rule, an agent that writes about server errors would look like a provider warning.
2. When the pane proves nothing, a spent rate-limit window counts as the cause (`crates/rimz/src/agents/adapters/codex/transcript.rs::infer_turn_death_from_spent_window`). RimZ reads no per-model window from Codex, so this check and the auto-continue deadline read the same windows and agree (`crates/rimz/src/agents/account.rs::AgentState::limit_refill`).

Both steps repeat for a while, because the pane or the usage reading can arrive after the marker.

#### Turn-completion marker

A turn can end in the rollout while its `Stop` hook never arrives. The marker settles such a row as complete when `task_complete` carries a final message (`crates/rimz/src/agents/adapters/codex/transcript.rs::completed_turn_fallback`), or when the same turn exited `/review` with a non-null `review_output` (`crates/rimz/src/agents/adapters/codex/transcript.rs::scan_outcome_record`). Without either, the record looks like the silent limit described above.

#### Turn-interruption marker

An aborted turn without an error settles as interrupted. It is the fallback when the [`Interrupt` hook](#turn-endings) is missing or untrusted. An abort that carries an error is a turn death, because Codex stopped the turn and the user did not.

## Remote control

Managed panes run embedded. They never join the daemon and never appear in the mobile app. The remote-control toggle serves sessions started from the phone or outside RimZ, and the Codex `⇅ rc` badge says only that the daemon is alive.

The daemon is started only from a binary Codex manages under `$CODEX_HOME` (`crates/rimz/src/agents/adapters/codex/app_server/daemon.rs::readiness`). `PATH` and `RIMZ_CODEX_BIN` are not consulted, because Codex's own updater restarts the daemon from that managed copy.

On Codex 0.144.4 and earlier, an app-server that died under a live updater stayed a zombie that still counted as running, and that could block a later start ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#app-server-daemon)). Recovery signals a process RimZ did not start, so `crates/rimz/src/agents/adapters/codex/app_server/daemon.rs::stale_updater_pid` requires every sign of the known broken shape to match and otherwise leaves the process alone. When the remote-control toggle fails to start the daemon, RimZ waits a moment and tries once more, because upstream's own stop can still be running (`crates/rimz/src/agents/adapters/codex/app_server/daemon.rs::reconcile`). The start at room birth is not retried.

An updater that runs an old release is reported by `rimz doctor` and never restarted (`crates/rimz/src/agents/adapters/codex/app_server/daemon.rs::updater_skew`). A restart disconnects the sessions the daemon holds, and the user chooses when that happens. The advice names `app-server daemon bootstrap --remote-control`, because `remote-control stop` and `start` restart only the app-server and leave the old updater running.

Two features read the daemon's loaded threads. The [loaded-thread reaper](./instances.md#session-death) uses the socket an override can move. The account-link [live-writer gate](./logins.md#the-live-writer-gate) uses only the home's own socket (`crates/rimz/src/agents/adapters/codex/app_server/daemon.rs::writes_history`). When it cannot read that daemon's state it answers `Unknown`, because a wrong `Clear` would move history away from a running writer.

## Account and balance

Codex has two usage sources: the app-server and a direct OAuth query. Both feed the shared model in [providers.md](./providers.md), which owns the [refresh cadences](./providers.md#refresh-cadences) and [plan precedence](./providers.md#producer-aggregation). Plan names and their capacities are in [plans.md](./plans.md#capacity-tables).

The direct query uses the tokens in `auth.json` as they are. It never refreshes them and never writes the file, because Codex owns it (`crates/rimz/src/agents/adapters/codex/oauth_usage.rs::probe_usage`). It reads `chatgpt_base_url` only from `<config_home>/config.toml` and ignores `RIMZ_CODEX_CONFIG` (`crates/rimz/src/agents/adapters/codex/oauth_usage.rs::configured_base_url`), so the login's token goes only to the base URL that Codex itself reads from the login's own `config.toml`. A login kept in the OS keyring has no tokens there, so the direct query reports no credentials for it. A failed read of the reset credits leaves the usage reading in place (`crates/rimz/src/agents/adapters/codex/oauth_usage.rs::fetch_usage_with_reset_credits`).

The account probe reads `auth.json` first, which saves a `codex` process. It runs `codex login status` only when the file is absent, to cover a keyring login (`crates/rimz/src/agents/adapters/codex/account.rs::probe`). A file that does not parse counts as logged out and not as unavailable. The next login rewrites a corrupt file, and a retry would not repair it.

The account id in `auth.json` serves as both the account's key and its shown id (`crates/rimz/src/agents/adapters/codex/account.rs::parse_codex_auth`). For a login the probe reads as OAuth, the usage query takes the same id from the file (`crates/rimz/src/agents/adapters/codex/oauth_usage.rs::parse_credentials`), so both name the same owner.

Codex reports its balance in credits. RimZ shows dollars at 25 credits to the dollar (`crates/rimz/src/agents/adapters/codex/account.rs::normalize_credits`). That rate comes from one account a user reported, where 62,500 credits stood against $2,500. It has no upstream source.

## Cost

Card cost and [cost history](./spending.md#cost-history) use one line parser (`crates/rimz/src/agents/adapters/codex/spend/parse.rs::parse_codex_session`), so a live session and its history agree.

Codex resumes a rollout wherever it lies, so the history walk covers the whole Codex home and not only its two session folders. It skips folders such as caches, worktrees and set-aside files, whose contents would otherwise count as sessions (`crates/rimz/src/agents/adapters/codex/spend.rs::legacy_spend_relative`).

Guardian, `/review` and memory-consolidation rollouts do not count as spend ([spending.md](./spending.md#schema-versions)). Codex before 0.78.0 also copied a review's token counts into the parent's rollout. Later versions drop them in [`forward_events`](https://github.com/openai/codex/blob/rust-v0.166.0/codex-rs/core/src/codex_delegate.rs#L364). RimZ accepts that old parent files keep those rows.

A forked or child rollout can open with a copy of its parent's history, which must not count twice. `crates/rimz/src/agents/adapters/codex/spend/parse.rs::probe_replay` recognises the copy by usage records that share one second, leaves the probe open across incremental reads until two timestamped usage records appear, and replays from byte zero with `SpendUpdate::Replace` if a resumed read proves the copy late. A copy that holds a single usage record cannot be told from real use, so it is counted. A paginated fork copies nothing, because it points at the parent's history ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#rollout-files)).

Each request is priced from the rate-limit snapshot in its own `token_count` record (`crates/rimz/src/agents/adapters/codex/spend.rs::pricing_rates`). A snapshot that names a plan prices the request at base rates, and one without a plan at list rates. Included allowance and purchased credits use different Fast multipliers, and one session can move from the first to the second. A rate kept from an earlier record would therefore misprice the later ones.

Accepted miss: a ChatGPT session that received only HTTP rate-limit headers can lack `plan_type`, and stays at list price ([codex-reference.md](../../externals/agent-adapter/codex-reference.md#responses-rate-limit-headers)).
