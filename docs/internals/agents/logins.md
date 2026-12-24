# Logins and account homes

A provider home is an account. RimZ resolves a room's account selection into a login ([`ProviderLogin`](../../../crates/rimz/src/agents/login.rs)): a provider kind, an account name, and the environment that points the provider at that account's home. This page owns which login a room and each agent run on, the environment a login builds, and the reconciler that links a named account's home into the provider's own. What RimZ reads under a login (plan, windows, credits) is [providers.md](./providers.md).

A login never changes a process-wide variable. It is an override on an ambient environment map (`crates/rimz/src/agents/login.rs::ambient_env` via `crates/rimz/src/utils/env.rs::snapshot`): the hook frame's environment while one is being applied, or the process environment otherwise (dropping non-UTF-8 pairs because adapters resolve UTF-8 maps). Every host-side read of a provider home (launch, discovery, install, spending) resolves that map through the adapter's `config_home`, and for a mounted-login provider in shared mode, credential readers and mount planning resolve the account's login directory from that same map through the adapter's own credential resolution. A CI grep keeps every provider home and login-home key out of process-environment reads outside tests ([agents contract](../../../crates/rimz/src/agents/AGENTS.md#the-boundary)).

An adapter can refuse an invalid explicit provider home on a `default` login through `crates/rimz/src/agents/capabilities.rs::LaunchCapability::invalid_config_home`, so `crates/rimz/src/agents/login.rs::ProviderLogin::health` fails fast instead of reading a fallback directory. DeepSeek is the only one that does, for `DSH_HOME`; the default abstains.

## Terms

| Term | Means | Code |
| --- | --- | --- |
| login key | `<kind>@<name>`, as in `claude@work` or `codex@default`. Every account probe, account record, and stamp on these pages is keyed by it. A usage reading's claim, lease, and cache entry are keyed by the login plus the credential's scope ([the shared caches](./providers.md#the-shared-caches)) | `LoginKey` |
| `default` | the provider's own home, as the provider resolves it. It carries no path | `ProviderLogin::default_for` |
| named account | a declared `[accounts.<kind>.<name>]` home, selected through the kind's home variable (`config_home_env_keys`, or `shared_login_home_env_key` for a shared account with mounted login files) | `ProviderLogin::named` |
| history mode | `shared` (the default for kinds with `LaunchCapability::supports_shared_history`): the account shares the provider's own home (by linking everything but private and transient entries for Claude, Codex, and Pi, or by mounting only login files over the default home for Antigravity). `standalone`: it keeps its own sessions, linking settings alone for Claude, Codex, Pi, and Grok and mounting its whole directory for Antigravity. Kinds without shared history entries or mounted login files (Grok) resolve every named account to `standalone` through `crates/rimz/src/config/accounts.rs::AccountHistory::effective_for` | `crates/rimz/src/config/accounts.rs::AccountHistory` |
| history pool | where a login's sessions and spend live: `<kind>@default` for `default` and every shared account, the login's own key for a standalone account or an undeclared name | `LoginCatalog::pool` |
| stamp | the login recorded on an agent row (`AgentState::login`). `None` is `default` | `AgentState::login_key` |
| room default | the login the room launches a kind under now | `RoomLoginSet::default_login` |

`crates/rimz/src/ids.rs::LoginName` restricts account names to 1 to 32 characters of `a-z`, `0-9`, `_`, and `-` starting with a letter or digit because each name lands directly in file names such as `budget.account.<kind>@<name>.json` and in cache keys.

Named accounts exist for Claude (`CLAUDE_CONFIG_DIR`), Codex (`CODEX_HOME`), Pi (`PI_CODING_AGENT_DIR`), Antigravity (`RIMZ_ANTIGRAVITY_HOME` for standalone accounts and `RIMZ_ANTIGRAVITY_LOGIN_HOME` for shared accounts, which only RimZ reads: `LaunchCapability::mounted_home_target` names the path a launch mounts over), and Grok (`GROK_HOME`) only ([`AccountsConfig::named`](../../../crates/rimz/src/config/accounts.rs) lists them, and `ProviderLogin::named` also requires the adapter's `supports_named_logins` and exactly one `config_home_env_keys` entry). Every other kind has only `default`. An account without a configured `home` lives at `<RimZ home>/accounts/<kind>/<name>` (`crates/rimz/src/agents/login.rs::default_named_home`), and nothing in RimZ removes it because it holds provider credentials and history rather than RimZ-owned state.

`crates/rimz/src/config/accounts.rs::NamedAccount` uses `#[serde(deny_unknown_fields)]` so a mistyped `home` fails parsing instead of silently launching the account into the derived default home (an exception to [config.md § Unknown keys](../config.md#unknown-keys)).

`LoginCatalog::from_config` refuses a declaration named `default`, a relative home, a home containing `,` or ending in `projects`, a home two accounts share, and the provider's own home (`LoginConfigErr`). It compares homes after tilde expansion and lexical normalization, with the native home resolved from the process `HOME`. The reconciler adds a canonical check: a home that resolves to the native one refuses there (`crates/rimz/src/agents/account_links.rs::check_distinct_homes`, `ShareErr::SameHome`). A home that does not exist resolves through its nearest existing ancestor, so an alias of a native home the provider has not created refuses too (known gap: a home that is itself a dangling symlink to the native one passes). `from_config` fails the whole catalog on the first bad declaration. The read-side catalog (`LoginCatalog::room_view`) builds each kind on its own and drops only the kind whose declaration fails, so the other kinds keep their pools; `LoginCatalog::select` answers any account of the dropped kind with that declaration's error.

## Which login a room uses

[`room_accounts`](../../../crates/rimz/src/agents/login.rs) reads the room's `workspace.json` pins and delegates to `resolve_room_accounts`. Per kind, the first source that names an account wins:

| Order | Source | `LoginSource` |
| --- | --- | --- |
| 1 | the room's pin | `pinned` |
| 2 | the granted `account:<provider>` entry in `.rimz/config.toml` `[accounts]` | `project default` |
| 3 | the machine's live `[accounts.use]` | `machine default` |
| 4 | none | `provider default` (`default`) |

A resolution failure stays with the kinds it touches. Only an unreadable `workspace.json` fails the whole resolution. A held `account:<provider>` item refuses only that unpinned provider (naming `rimz trust grant account:<provider>`), leaving other providers and pinned providers working; an unreadable `.rimz/config.toml` refuses only unpinned providers that hold a prior `account:<provider>` grant while recording the config warning; a project trust read that fails outright refuses every unpinned kind. Within account resolution itself, an unreadable machine core refuses every kind except one pinned to `default`, and an undeclared name refuses only the kind that names it; a pin to `default` reads neither project nor machine config, and the project layer is not read at all when every kind is pinned. Launch entry points separately refuse an unreadable machine core before account resolution (`crates/rimz/src/config.rs::MachineConfig::require_readable_core_for_launch`), so a `default` pin keeps resolving for display readers without permitting launches. `RoomAccounts::account`, `name`, `source`, and `login` answer per kind, and a failed kind never becomes `default`: display readers omit its account and keep its healthy siblings.

The room records explicit pins and nothing else. Birth adds only the pins `--account` requested and preflights those accounts (`crates/rimz/src/room/mod.rs::resolve_birth_logins`). A requested account that differs from the room's existing pin refuses (`StoreErr::RoomLoginsFrozen`). `rimz accounts use` pins, `rimz accounts use --reset [KIND]` unpins one kind or every pinned kind atomically after checking each affected kind's inherited account and preflighting its login, and `rimz reset` clears every pin. `rimz accounts use` and its `--global` form both preflight a named account (`ProviderLogin::preflight`, which skips `default` because room start offers that account's hooks itself; [which path runs which check](../harness/fleet.md#every-path-that-builds-a-launch-layout)) before they write the pin or the machine's `[accounts.use]`, and refuse a named account of a kind with `LaunchCapability::mounted_home_target` where no mount view can be made. An unpinned kind follows the project and machine defaults live, and a change leaves running agents on their stamps. A `workspace.json` that carries the older `logins` map reads its named entries as pins and its `default` entries as inherited ([workspace record](../store.md#the-workspace-record)).

## The default login and exported homes

A pane born on a named account exports that account's home, so a provider child started from it would read the named home as `default`. A catalog-built `default` login (`LoginCatalog::select`, `session_login`, `RoomLoginSet::default_login`, and `in_use`) carries every declared home of its kind, and `ProviderLogin::env` drops an exported home variable that names one of them. Every caller in a named-account pane therefore reads the native home as `default` without opting in. `ProviderLogin::default_for` carries no declared homes on its own; `crates/rimz/src/agents/login.rs::RoomLoginSet::env` applies the same drop to a `default` login built outside the catalog, through the private `LoginCatalog::native_ambient`, which is idempotent on a catalog-built one.

The drop holds at launch too. A default launch pins a dropped home key unset for the provider process (`launch_plan::compile`), and the Claude remote-control host starts under `env -u CLAUDE_CONFIG_DIR` when the login env lacks the key (`crates/rimz/src/agents/adapters/claude/remote_control.rs::host_argv_with_login`). For `default`, only exports naming a declared home are dropped, so an undeclared export keeps its home selection; a named login drops its kind's home, login-home, and `LaunchCapability::named_login_unset_env_keys` variables (Grok's `GROK_AUTH_PATH`, Codex's `RIMZ_CODEX_CONFIG`) regardless of their ambient value before applying its own override, and `launch_plan::compile` pins `named_login_unset_env_keys` unset on every named launch whose granted project `[[agents]]` env or definition `env` does not set the key. A broken declaration leaves the bare `default` on the raw ambient environment. `rimz accounts add` refuses a named account whose home the ambient environment already exports, and `rimz doctor` reports one unless the room runs on it (`ProviderLogin::check_exported_home`), because named accounts are selected through RimZ rather than exported globally; `LoginCatalog::from_config` skips that check at load time because a room pane born on that account exports its home by design.

A shared account whose adapter names a database-home key (`shared_database_home_env_key`, Codex's `CODEX_SQLITE_HOME`) sets that key to the native home in its login env, unless the ambient environment sets it to a non-empty value (`ProviderLogin::overrides`). A symlink would leave the database's sidecar files in the account home. A standalone account sets no such key. The Codex app-server, daemon-control, and login-status children receive the key with `CODEX_HOME` (`crates/rimz/src/agents/adapters/codex/mod.rs::forward_login_env`). A shared account whose adapter names a login-home key (`shared_login_home_env_key`, Antigravity's `RIMZ_ANTIGRAVITY_LOGIN_HOME`) sets that key instead of its `config_home_env_keys` override, so `config_home` and every history or settings reader resolve to the default home while credential probes and the mount planner read the account directory from the login-home key; `ProviderLogin::env` drops any ambient home or login-home key for every named login regardless of its value (and drops keys naming a declared account for `default`) before applying overrides, and `ProviderLogin::check_exported_home` checks both keys.

## Login sets

[`RoomLoginSet`](../../../crates/rimz/src/agents/login.rs) is the room's logins, resolved once per refresh pass or fold over one ambient snapshot. A kind whose account does not resolve answers `None`, so a caller skips it and never reads another account's state.

| Method | Answers |
| --- | --- |
| `default_login`, `default_key` | the room default per kind |
| `current_keys` | `default_key` over every kind |
| `with_agents`, `in_use`, `keys_in_use` | the room defaults plus the stamps of live agents (no `ended_at`, provider-native subagents excluded) |
| `declared` | every login the machine catalog holds, `default` included. Empty when the set has no catalog (`RoomLoginSet::native`, or a runtime whose state paths do not resolve) |
| `pool` | the history pool of a login. The login's own key when the set has no catalog |
| `env` | the environment a login's provider state is read under |

An unresolvable named stamp is left out of `in_use`, and never becomes a native-home read. A reader that serves one session uses that agent's own stamp, never the room default.

An operation resolves its login once, where it is first checked, and carries it as `LaunchLogin::Pinned` (`crates/rimz/src/store/writer.rs::LaunchLogin`) to every later gate, batch, and connection. Supervised retries, preflight, and tier routing never re-read the room default mid-operation.

The Codex broker is the one shared reader that follows the room default. It re-resolves the default before each request, `initialize` included, respawns its child when the home or credentials move, and stamps every response its child produces, errors included, with the home and auth stamp of that child, as long as that home resolves. The consumer accepts a broker response only when that stamp names the canonical home and auth stamp it expects for the login, and discards the attempt otherwise. A broker that is old, or whose child runs another home, falls through to the daemon and the cold spawn, and no reading lands under another login's key. A context refresh for a Codex agent stamped with a login other than the room default bypasses the broker and connects under its own login.

## Agent stamps

The durable stamp is the login of the agent's latest process. Each launch path sets it this way:

| Path | Login |
| --- | --- |
| a fresh launch: peer, team member, loop, interactive | `LaunchLogin::RoomDefault`, resolved as pin-or-live under the launch batch's workspace lock, unless `SeatRequest::account` (`rimz agents --account`, or a machine launch middleware) pins one without changing the room default |
| a `rimz subagents` child of its parent's kind | `Pinned` on the parent's stamp (an unstamped parent counts as `default`), unless `SeatRequest::account` (a machine launch middleware) pins another without changing the room default |
| a `rimz subagents` child of another kind | the room default for its own kind, unless `SeatRequest::account` (a machine launch middleware) pins one without changing the room default |
| restart, resume, fork, same-kind molt, subagent follow-up, lane, team, and crash recovery | the session's own recorded stamp (absent stamp means `default`), resolved by [`harness::resume::relaunch_login`](../../../crates/rimz/src/harness/resume.rs), or an explicit `--account` override on `restart`, `resume @<ref>`, or single-provider `--continue` (which checks the history pool when resuming). Fresh refills under `--continue --account` take that named account; no-flag fresh seats in a team or lane restore take the room default; a cross-kind molt takes the room default for the replacement kind; machine launch middleware can override the account on `--continue` refills, lane resume fresh seats, and override molts (room rebirth skips middleware, and a fork's account is fixed) |
| a supervised retry | the preflighted login |
| a provider-native child | its known parent's, for the same provider, at ingress |
| a late hook adopting a provisional launch | the batch stamp |

`session_login` resolves the allocated stamp at exec, so a switch between allocation and exec cannot change the process home. Every relaunch path resolves its login through `relaunch_login` against the machine accounts config, without reading `room_accounts` unless it also opens unpinned fresh seats or performs a cross-kind molt; supervised layout resume (`crates/rimz/src/launcher/supervised.rs`) resolves through `relaunch_login` the same way. An undeclared recorded account refuses with `rimz accounts add` (and rebirth skips it as `account unavailable`). An explicit `--account` on `rimz agents restart`, `rimz agents resume @<ref>` (including ended launched children through `crates/rimz/src/launcher/relaunch.rs::relaunch_action`), or single-provider `rimz agents <spec> --continue` refuses a cross-pool account with `LoginMismatch` naming both accounts before any write. `resume_selected` reads `LaunchAvailability::read_as` pinned to the session's resolved login (explicit `--account` when given), while `launch_resume_layout`, `resume_lane`, and `rebirth::plan_settlement` read `LaunchAvailability::read_for` over the room defaults plus every restored seat's login and route each seat through `crates/rimz/src/config/engine.rs::Selection::for_login`, so each resumed seat reads its own stamp (or explicit `--account`) and each unpinned fresh refill reads the room default. Multi-provider `--continue --account` refuses in `crates/rimz/src/launcher/resolve.rs::validate_resolved_launch_inputs` and through `CohortResumeErr::MultipleAccountKinds` from `crates/rimz/src/harness/resume.rs::plan_cohort_resume`, formatted by `crates/rimz/src/launcher/resolve.rs::multi_provider_account_error`; provider `--resume` conflicts with `--account` in clap (`AgentLaunchArgs::resume`), lane `resume` refuses it with a usage error, and `rimz teams resume` and `rimz teams restart` omit `--account`. The relaunch paths and every fresh interactive launch then run `ProviderLogin::health` on the resolved login before any write ([fleet.md](../harness/fleet.md#every-path-that-builds-a-launch-layout)). Rebirth validates each login's budget and caches `ProviderLogin::health` per `LoginKey`, skipping each failing login's sessions as `account unavailable` (`crates/rimz/src/harness/rebirth.rs`). A supervised launch runs `ProviderLogin::preflight`, which checks named accounts only.

The wrapper's `agent.attached` carries the process login and keeps the stamp aligned with it. When `rimz agents restart --account`, `rimz agents resume @<ref> --account`, or `rimz agents <spec> --continue --account` moves a session to another account of its pool, the stamp moves to that account, and later reopens, billing, parking, and preflights follow it.

A session discovered in a provider home has no durable row until a hook or an attach creates one. Its [local session observation](./instances.md#local-session-observations) carries the account it was discovered under (`ProviderLogin::local_sessions` for a full scan, `ProviderLogin::pane_sessions` for a per-pane read), and the transient row a snapshot seeds for it takes that account. Restart and the in-use set then read it as the account it was discovered under, never as `default`. A prior row the observation binds to keeps its own stamp.

## The account-link reconciler

[`account_links::reconcile`](../../../crates/rimz/src/agents/account_links.rs) brings a named account's home to the link set its history mode asks for. It is the one writer of links between an account home and the provider's own home. `default` has no links.

| Caller | When |
| --- | --- |
| `crates/rimz/src/cli/accounts.rs::add` | `rimz accounts add` |
| `crates/rimz/src/cli/agents_cmd/exec.rs::launch_and_supervise` | the exec wrapper, through the `link_account` callback of `launch_plan::prepare_exec`, after `session_login` and before compile |

A launch reconciles before it compiles because the plan resolves the skill root through these links. `launch_plan::compile` and `rimz agents explain` never write. `accounts add` prints every warning, adoption note, moved entry, and unlinked entry (`ShareReport`'s `Display`). A launch uses `ShareReport::launch_warnings`: for link-shared kinds, set-asides of declared settings entries (`shared_home_entries`) and history directories (`history_home_entries`), plus entries left local across filesystems; for a shared mounted-login account (Antigravity), every set-aside entry warns at launch and none goes to `ShareReport::maintenance`. For link-shared kinds, other set-asides and removed links at unshared names go through `ShareReport::maintenance` into one `account_links_maintained` diagnostic per reconcile. `launch_plan::prepare_exec` builds that record alongside the launch lines, and the exec wrapper emits it before it reads the compilation outcome, so a launch that then fails still records it. Quiet maintenance from a reconcile that succeeds never reaches stderr or the card's `launch_warnings`. One that fails partway records no diagnostic and prints those lines with its error (`crates/rimz/src/agents/account_links.rs::finish_with_aside`). Adoption notes, moved entries, and links unlinked for a standalone account appear only in the `accounts add` report.

### The link set

| Mode | Links |
| --- | --- |
| `shared` | the adapter's `shared_home_entries` and `history_home_entries`, plus every other top-level name of either home that is not unshared |
| `standalone` | the adapter's `shared_home_entries` alone |

Every declared entry is planned whether or not either home holds it. A declared directory (a `SharedHomeKind::Dir` entry, and in shared mode each history entry) is created in the native home first unless it moves there, so a first session never writes history into the account home. A declared file that neither home holds is linked anyway, and the link dangles until the provider writes the native file. Top-level names that are not valid UTF-8 are ignored and left untouched (`crates/rimz/src/agents/account_links.rs::top_level`), since no provider uses them.

An unshared name is one the provider must own per home: an entry in the adapter's `private_home_entries`, the set-aside directory, either of those followed by `.` and more (the `.`-suffix rule, so `auth.json.bak` goes with `auth.json`), or a lock or temp file (`crates/rimz/src/agents/account_links.rs::is_unshared`).

| Kind | `shared_home_entries` | `private_home_entries` | `history_home_entries` |
| --- | --- | --- | --- |
| Claude | `settings.json`, `settings.local.json`, `CLAUDE.md`, `skills/`, `plugins/`, `agents/`, `commands/`, `output-styles/` | `.credentials.json`, `.claude.json`, `.oauth_refresh.lock`, `.last-update-result.json`, `policy-limits.json`, `remote-settings.json`, `mcp-needs-auth-cache.json`, `rm-guard` | `projects/` |
| Codex | `config.toml`, `AGENTS.md`, `rules/` | `auth.json`, `app-server-control`, `app-server-daemon`, `packages`, `models_cache.json`, `mention_usage.json` | `sessions/`, `archived_sessions/` |
| Pi | `settings.json`, `models.json`, `mcp.json`, `keybindings.json`, `trust.json`, `AGENTS.md`, `CLAUDE.md`, `SYSTEM.md`, `APPEND_SYSTEM.md`, `extensions/`, `skills/`, `prompts/`, `themes/`, `npm/`, `git/` | `auth.json`, `models-store.json`, `mcp-auth.json`, `oauth.json`, `mcp.log`, `crashes.json`, `pi-debug.log`, `pi-tui-debug.log`, `pi-tui-crash.log` | `sessions/` |
| Antigravity | (none: mounted-login sharing, no symlinks) | (none: `mounted_login_files` keeps exact names `antigravity-oauth-token` and `installation_id` without the `.`-suffix rule) | (none: shared runs on `~/.gemini/antigravity-cli`) |
| Grok | `config.toml`, `hooks-paths`, `trusted_folders.toml`, `keybindings.toml`, `sandbox.toml`, `hooks/`, `skills/`, `commands/`, `rules/` | `auth.json`, `mcp_credentials.json`, `agent-host`, `daemon`, `sessions`, `leader.sock`, `active_sessions.json`, `managed_config.toml`, `requirements.toml`, `worktrees.db`, `worktrees.db-shm`, `worktrees.db-wal` | (none: always standalone; sessions share `agent-host/` with live daemon state) |

For a shared account of a provider declaring `LaunchCapability::mounted_login_files` (Antigravity), `crates/rimz/src/agents/account_links.rs::reconcile_mounted_login` creates no links and touches nothing in the default home: it first checks every required login file slot so a non-regular entry refuses with `ShareErr::Io` before anything moves, then sets aside every UTF-8-named top-level entry of the account home other than those exact declared login file names (without the `.`-suffix rule) and `.rimz-aside` behind the live-writer gate, and creates each required login file (`antigravity-oauth-token`) that is missing, empty and owner-only, through `crates/rimz/src/agents/provider_file.rs::create_empty_if_absent`, which leaves an existing file's content and mode alone, so a launch never exposes the default account's login. In a standalone account of such a provider the reconciler changes nothing: RimZ makes no links there, so any link is the user's.

Codex keeps `models_cache.json` private because its local context refresh reads the catalog from the account's own home ([adapter_codex.md](./adapter_codex.md#local-refresh)).

### What happens to each entry

`crates/rimz/src/agents/account_links.rs::classify` decides per planned name. A link is current by its text alone, and a link with other text is kept only when it reaches the target's `(dev, ino)`:

| Account home holds | Action |
| --- | --- |
| nothing | link |
| a link with the expected text | current, untouched |
| a link with other text that reaches the same existing `(dev, ino)` | replace through `disk::atomic::symlink_atomically`, skipping the live-writer gate, set-aside, and skill migration |
| a real entry the native home lacks | move it into the native home, then link. Across filesystems it stays in the account home with a warning |
| any other entry | set it aside under `<home>/.rimz-aside/<UTC timestamp>/`, then link |

Any failed identity lookup takes the set-aside path, including a dangling absolute link. RimZ removes its own skill links from a `skills` directory before setting it aside, and only after a move into the native home succeeds, so a directory left local on another filesystem keeps them (`crates/rimz/src/agents/account_links.rs::unlink_owned_skills`). Before a file is set aside, the adapter may carry provider state across (`adopt_shared_file`): Codex copies `[hooks.state]` entries the native `config.toml` lacks, so hook trust survives.

For link-shared kinds, a link into the native home left in the account home at a name the mode does not share is stale and removed. A link that points anywhere else stays. A stale link at an unshared name is a defect in either mode: the provider must own that name per home. RimZ removes it without consulting the live-writer gate and reports a warning line, printed by `accounts add` (`ShareReport`'s `Display`) and recorded as diagnostic maintenance at launch. The reconciler removes nothing but links.

The reconciler holds one machine-wide lock per kind, `<RimZ home>/accounts/.locks/<kind>.lock` (`disk::paths::account_lock`), because every shared account of a kind moves entries into the same native home.

### The live-writer gate

A provider appends by path, so moving a directory out from under a running provider loses its writes. Before RimZ sets aside a directory or a link to one, or removes a stale link to one at a name the other mode shares (or sets aside any entry, file or directory, for a shared mounted-login account), it asks two questions in order. A converged home, a move into the native home, a replaced link, a removed link at an unshared name, and for link-shared kinds a change that sets aside only files ask neither. The gate is asked once per reconcile, for the first such entry (on a mounted login, the first directory or link to one ahead of any file), and its refusal names that entry.

1. Does another agent stamped with the account, in any live room, have a pane attached and a recorded process that is not dead (`crates/rimz/src/room/standing.rs::other_live_agents_on`)? Ended rows and provider-native subagents do not count, and the exec wrapper excludes the row it is launching and the session it attaches to. A seat of the same batch that has not started and a row a rebirth recovered have no pane. A launch that failed or was killed after its pane was bound stops counting once its process is gone, before the room records its end. A count, or live rooms that cannot be read, refuses (`ShareErr::LiveAgents`, `ShareErr::LiveAgentsUnlink`).
2. With the count at zero, does a provider daemon hold live sessions under the account home (`RuntimeControlCapability::runtime_control_writes_history`)? The answer is a `DaemonSessions`: `Clear` proceeds, and a session count or `Unknown` refuses before any entry changes (`ShareErr::LiveDaemon`, `ShareErr::LiveDaemonUnlink`). A running daemon that holds no session does not block and keeps running. Every kind but Codex answers `Clear`.

Codex answers from its daemon's own records and control socket, and ignores `RIMZ_CODEX_APP_SERVER_SOCK`, which could name another account's daemon ([adapter_codex.md](./adapter_codex.md#remote-control)). A pending restart handoff (`app-server-daemon/loaded-threads.json`) answers `Unknown` even with no daemon running. Both directories it reads are private entries, so the record and the socket belong to the account in both history modes. The loaded-thread set is the evidence, not the room's session rows: a daemon-served row has no pane, a closed remote conversation's row can outlive it, and a row's stamp is the room's default at creation, not the home of the daemon that served it. A thread stays loaded for the unload delay after its last subscriber leaves ([upstream](../../externals/agent-adapter/codex-reference.md#read-methods)), so the gate keeps refusing for that long after a conversation closes. With a session count the refusal names two ways to clear the daemon: close the sessions and rerun once it unloads them, or turn `remote_control.codex` off, rerun, and turn it back on, which restarts it under the new mode. With the sessions unknown it names only the toggle (`crates/rimz/src/agents/account_links.rs::daemon_writers`). Either way it also offers the account's other `history` mode.

The gate has four known gaps:

- At startup Codex deletes its restart handoff before serving and restores threads in the background, so the loaded list can be short during restoration.
- The lock serializes reconcilers only. An idle daemon can load a thread between its reply and the rename, and a conversation opened in that window writes into the set-aside directory or behind the removed link.
- Only sessions block. An idle daemon may still write a log through a link the switch removes.
- An idle daemon keeps the environment it started under. `forward_login_env` passes it `CODEX_SQLITE_HOME` only when the login sets it, which a shared login does and a standalone one does not. After a switch to standalone, its next conversation writes rollouts into the account home, and database rows into the native home if the app-server keeps the variable it inherited (provider behaviour, not observed). After a switch to shared, it runs without the variable. A `CODEX_SQLITE_HOME` the user exported reaches the daemon in either mode.

A failure after earlier entries were repaired, set aside, or left local carries those warning lines on the error (`crates/rimz/src/agents/account_links.rs::ShareErr::AfterSetAside`, built by `finish_with_aside`), since a rerun would not report a repaired or set-aside entry again.

A reconcile that succeeds at launch records its maintenance (`DiagEvent::AccountLinksMaintained`, [diagnostic taxonomy](../diagnostics.md#event-taxonomy)). A quiet name repeats when an earlier stamp directory under the same account's `.rimz-aside/` already holds that name (`has_prior_aside`). The check runs under the account lock, before the move. A dangling preserved link counts, a read error counts as no copy, and there is no time window. Copies that `accounts add` left count too. No diagnostic is read back. The record is Info, and doctor classes it Contained, unless a quiet name repeats: then it is Warn and Investigate. A repeat stays off the console as well. Set-asides of declared names never enter the quiet list.

### Link text

A link under `HOME` is relative, from the account home's real location to the configured native home. `crates/rimz/src/agents/account_links.rs::reconcile` takes the user's home from the ambient map's `HOME`, and `relative_prefix` makes a link relative when three things hold: both `HOME` and the account home canonicalize, the real account home is below the real user home, and the configured native home (absolute, lexically normalized) is below the configured `HOME` (normalized the same way). Otherwise the link is the configured absolute native path. The provider home is never canonicalized for this text, so a stowed native home stays in the link.

One canonical account home, resolved under the account lock, serves the link text, the stale scan, and set-aside (`check_distinct_homes` resolves its own before the lock). An account home that does not canonicalize gets absolute links, and its existing relative text is read from its configured path. The stale scan joins each link onto the real account home (an absolute link replaces it) and normalizes it lexically without requiring the target to exist, so dangling links into the native home are still removed. It checks the result against three spellings of the native home: the configured path, the path the link text reaches, and the canonical path, so a symlinked `HOME` or native home hides no link that names either end. A link that reaches the native home through any other symlink stays. A relative link set aside is rewritten as the real account home joined with its original text, without normalizing, so the kernel's physical resolution holds (`crates/rimz/src/agents/account_links.rs::set_aside`).

## See also

- [providers.md](./providers.md): balances per (login, scope), and each login's panel with Pi credential alternates.
- [spending.md](./spending.md#discovery): spend discovery across history pools.
- [store.md](../store.md#the-workspace-record): the `workspace.json` pins.
- [adapter_codex.md](./adapter_codex.md#remote-control): the Codex daemon the live-writer gate asks.
- [`rimz accounts`](../../reference/cli/accounts.md): the command surface for accounts.
