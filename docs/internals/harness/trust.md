# Project trust

> How RimZ decides whether a repository's `.rimz/config.toml` and `.rimz/workflows/` may run commands on this machine: the executable-surface hash, launch-time enforcement, the grant entry points, the stale-grant diff, and the records on disk. The code is `crates/rimz/src/trust.rs`, and [fleet.md](./fleet.md) is the map for this area. For users, [security.md](../../guide/security.md) owns the threat model, [configuration.md § Project config](../../guide/configuration.md#project-config) the config surface a repo ships, and the [`rimz trust` reference](../../reference/cli/hooks-trust.md#project-trust) the command.

Command-running project settings and repository workflows are inert until a human trusts them on this machine. A clone can ship agents, profiles, teams, loop tasks, hooks, language servers, account selections, and env in `<project_root>/.rimz/config.toml`, and claiming workflow folders under `<project_root>/.rimz/workflows/<name>/`, and each of those can run a command or change what one runs as. A grant pins a SHA-256 over every command-running field and hashed workflow file and stores the granted surface beside it. Every later trust read re-hashes the live surface. When the hash differs, the workspace is `stale` and the grant stops applying until someone grants again.

The pin covers the surface itself because agents in the room can write `.rimz/config.toml` and `.rimz/workflows/`. An agent's edit or a pulled change to any command-running field or workflow file breaks the hash, so neither can grant itself command execution at the next launch.

## States

[`TrustState`](../../../crates/rimz/src/trust.rs) is derived on every read from the live hash and the on-disk grant record. It is never stored.

| State | Condition | Effect |
| --- | --- | --- |
| `no_config` | Neither `.rimz/config.toml` nor any claiming `.rimz/workflows/<name>/` folder exists, or the project root's `.rimz` is the RimZ home itself (and any `.rimz/workflows/` that is the agents home's own workflows directory is excluded). | Nothing to gate. |
| `untrusted` | Config or claiming repository workflows present, no grant record on this machine. | Every command-running field and repository workflow is inert. |
| `trusted` | Grant record present, and its hash matches the live surface. | Trusted surfaces apply at launch. |
| `stale` | Grant record present, and its hash differs. | Same as `untrusted`. The report carries the [surface diff](#the-surface-diff). |

`trust::status` re-hashes on every call, so `stale` is the auto-revoke: drift shows on the next read of the workspace, with no background sweep. `rimz trust status`, `rimz doctor`, and every launch gate call it. `trust::blocked_fix` is the fix text every trust-gated refusal prints. Its `stale` variant says the surface changed since the last grant.

Before a grant, `config::effective::load_with_roots` checks only the [refused project keys](#refused-project-keys) it owns and reads the `[lsp.servers]` names, then returns before it parses the rest of the repo layer. A check that leaves a bad value for the launch load to report therefore reports nothing for it in an `untrusted` or `stale` workspace.

## The executable surface

`trust::ExecutableSurface` projects the fields and repository workflow trees that can cause a process to run, and only those enter the hash. Each entry's name is hashed with it, so renaming a profile, team, task, agent entry, server, or workflow drifts the grant.

| Surface | Hashed entries |
| --- | --- |
| `[[agents]]` | `name`, `launch_command`, `env` |
| `[profiles.<name>]` | `harness`, `extends`, the retired `agent` key (hashed as written, so a non-string old value still changes the hash and leaves trust status readable while the profile loader refuses that row alone), `skills`, `mcps`, `mode`, `model`, `effort`, `fast`, `code-mode`, `auto-compact`, `system-prompt-file`, `append-system-prompt-files`, `args` |
| `[subagents.profiles.<name>]` | the same keys as `[profiles.<name>]`, in the child-launch namespace |
| `[agents.teams.<name>]` | `layout`, `consensus-file`, `consensus` (the piece names), `append-system-prompt-files`. Per role: `role`, `profile`, `signals`, `mode`, `model`, `effort`, `fast`, `auto-compact`, `system-prompt-file`, `append-system-prompt-files`, `args` |
| `[tasks.<name>]` | `kind`, `target` and `args` (what each fire runs or launches), `worktree` (the RimZ-owned worktree each fire runs or launches in), `each-worktree` (per-worktree fan-out across RimZ-owned worktrees), the old `command` key, `timeout`, `at` and `every` (keys the loop loader refuses, hashed as written like `command`), `cron`, `when`, `for`, `signal` and `match` (which the loop loader refuses on a row outside a team binding), `repeat`. A shell fire runs the hashed argv as the one `shell` call of a built-in script run ([loops.md](./loops.md#the-commands-run)); a workflow, agent or team fire launches the hashed target with the hashed arguments. `kind`, `target`, `args`, `worktree`, `each-worktree`, `command`, `timeout`, `when`, `for`, and `repeat` are hashed as written, so a value of the wrong type still changes the hash and leaves the rest of the file loading; the loop loader refuses that row alone |
| `[[hooks]]` | `event`, `command` |
| `[env]` | every key and value |
| `[lsp.servers.<name>]` | `command` argv, `init-options` as canonical JSON with every object's keys sorted, and `editor-check-on-save` when set |
| `[accounts]` | every `<kind> = "<name>"` selection, because it redirects every agent's credentials |
| `.rimz/workflows/<name>/` | every entry under each claiming folder (a non-dot UTF-8 subfolder holding `workflow.js` or `workflow.toml`), keyed by `/`-separated path relative to the folder (with non-UTF-8 components encoded injectively as `/raw:<hex>`). Regular files hash as `sha256:<hex>` (with a `+x` suffix on Unix when any execute bit is set). Every symlink records its link target (using a `-raw` prefix with hex target bytes when non-UTF-8): in-folder directory links record `symlink-dir:<target>` and recurse unless the target is already in `seen`; in-folder file links record `symlink-file:<digest>:<target>`; in-folder special-file links record `symlink-special:<kind>:<target>`; refused links (escaping the folder, broken, or looping) record `symlink:<target>` instead of failing the trust read. Special files (FIFO, socket, device) record `special:<kind>` without opening them. Excluded when `<project_root>/.rimz` is the RimZ home or `<project_root>/.rimz/workflows` is the agents home's own workflows directory. |

The hash input is canonical JSON, and the wire format is `sha256:<hex>`. Struct field order is fixed, `BTreeMap` keys sort, and an unset `Option` serializes as `null`, so the same surface always hashes to the same bytes. A project with claiming repository workflows and no `.rimz/config.toml` hashes an empty config alongside `workflows`, so it still enters `untrusted`, `trusted`, and `stale` and never reads as `no_config`. `crates/rimz/src/trust.rs::repo_workflows` returns the trust state and claiming repository workflow folders together from the one listing the hash reads, so trust and workflow lookup agree on which folders exist.

A field added to the projection after grants existed is left out of the JSON while it is empty or unset, so that those grants keep their hash. Two profile and role keys also keep an older JSON name for the same reason.

| Projection | Left out when |
| --- | --- |
| top level | `lsp_servers`, `subagent_profiles`, `accounts`, and `workflows` are empty |
| profile and subagent profile | `harness`, `extends`, `skills`, `mcps`, `auto_compact`, `fast`, and `code_mode` are unset |
| team | `consensus_file` is unset, or `consensus` or `append_system_prompt_files` is empty |
| team role | `signals` is empty, or `auto_compact` and `fast` are unset |
| task | `kind`, `target`, `args`, `worktree`, `each-worktree`, `when`, `for`, and `repeat` are unset |
| language server | `editor_check_on_save` is unset |

A profile's and a role's `append-system-prompt-files` serialize under the singular key `append_system_prompt_file`. A team's list keeps the plural key. A profile's retired `agent` keeps its JSON key (serializing an absent key as `""`, a written empty string as `null` because that row refuses while a row without the key launches, and any other value raw, with TOML NaN and infinity also serializing as JSON `null` while still refusing their rows) while `harness` and `extends` serialize only when set, so an unconverted repository keeps its grant and each old row refuses singly, whereas converting a row or removing a stray `agent` line beside `harness` changes the hash. An explicit `fast = false` hashes differently from an absent `fast`, and `fast = "auto"` differently from both, because each shapes provider argv and cost; `code-mode` follows the same rule. Absent, `true`, and `false` hash as the boolean they were before the third state existed. The legacy spelling `"unset"` reads as `auto` and hashes as `"auto"`, so a project trusted while its profile wrote `"unset"` asks for trust again.

### What stays outside the hash

Every other key deserializes leniently in `trust::ProjectConfig` and never touches the hash. A key no project reader reads warns at room entry and in `rimz doctor` instead: `crates/rimz/src/config/project_file.rs::project_key_notices` runs `serde_ignored` over `ProjectFile`, the file's full declared shape, which the trusted launch reader also parses through. A table that fails that parse is checked again key by key, so a mistyped value silences only the keys inside it. Each notice names its key as a TOML dotted key, quoting and escaping any segment that is not a bare key, because the text comes from the repository and reaches the terminal before trust. On a trusted launch load, each `[profiles.<name>]` and `[subagents.profiles.<name>]` row resolves through the shared definition loader, so unknown keys inside a profile row refuse that row without invalidating the trust hash or breaking sibling rows. The project loaders accept the keys below, and the hash leaves them out because they shape RimZ's own policy, display, or scheduling, not the command that runs:

| Table | Unhashed keys |
| --- | --- |
| `[agents]` | `env-reminder`, which a trusted overlay applies |
| team | `keep-warm`, `leader`, `scratch-files`, `stages` |
| team role | `owns`, `budget`, `keep-warm`, `flip-compact`, `idle-compact`, `smart-compact` |
| profile and subagent profile | `budget`, `keep-warm`, `idle-compact`, `smart-compact`, `empty-dir`, `description`, `subagents`, `model-reminder` |
| task | `label`, `team`, `max-strikes`, `once-per-checkout`, `provider`, `account`, `overlap`, `overlap-limit` |
| language server | `kind`, `extensions`, `root-markers`, `policy`, `wait-timeout`, `memory-estimate` |
| `[packs]` | `expect` |

The overlap keys decide how many already-approved triggers run the approved command. They do not change the command, so editing them does not re-key a grant. A task's `provider` and `account` name whose usage windows its conditions read; the account a fire's launch runs on is the command's own (`--account` on `rimz agents`), and the command is hashed. The `Profile` rustdoc in `crates/rimz/src/config/agents.rs` states the rule for a new profile field: hash it, mark it `#[serde(skip)]`, or keep it off every command.

`crates/rimz/src/trust.rs::project_packs` reads `[packs]` through the same project reader in every trust state, preserving the exclusion of a `.rimz` that is the machine home. The table is retained as a lenient TOML value, so malformed expectations never fail the trust read. `crates/rimz/src/packs/mod.rs::expectation_warnings` checks the source grammar and installed names, and `crates/rimz/src/room/judgment.rs::judge` records its messages under `packs.expect` after definition warnings. An unreadable project config or installed-packs record adds no expectation warnings. Expectations execute nothing, and installing remains a separate reviewed command. The user-facing contract is [expected packs](../../guide/configuration.md#expected-packs).

Machine policy stays outside the hash because a repository cannot set it. Per-machine `[[notifications.handler]]` and `[notifications].command`, per-machine profiles, subagent profiles, and teams, per-machine loop `check` commands, `[agents.worktree.hooks]`, `agents.isolation`, `agents.runtime-env`, and `agents.shell` all live under `~/.rimz/` and are never trust-tracked. A project copy of any of these tables is ignored, and the trust tests pin that the notification, worktree-hook, and `runtime-env` copies leave the hash alone. A project `[throttle]` or `[keys]` table is also ignored. Room judgment (`crates/rimz/src/room/judgment.rs::judge`) and doctor warn about each such project copy as a key only the per-machine config reads, which `project_key_notices` decides by running the machine loader's own schema over a table holding that key alone.

A repository profile in either scope that sets `isolation` fails the trusted overlay with `RepoProfileSetsIsolation`, and setting `mode = "auto-approve"` fails it with `RepoProfileSetsAutoApprove` or `RepoSubagentProfileSetsAutoApprove`. An embedded definition under a trusted repository workflow's `agents/` or `subagents/` obeys the same rules in `crates/rimz/src/config/definitions/mod.rs::load_embedded_workflow_folder`, failing only its own stored row and recording the failure against that workflow (`rimz workflow validate <name>`). An untrusted workspace never reads repo profiles or repository workflow definitions, so these refusals appear once the grant makes them live. The fix is a machine Markdown definition or `--isolation` / `--auto-approve`. A repository therefore cannot choose host or scoped isolation or `auto-approve`. The [scoped mount view](../sandbox.md) is no substitute for trust: profile skill views do not make untrusted commands safe.

### Refused project keys

Some keys fail the read outright because they describe machine state or a retired shape. The When column says which reads check each one. The tier keys sit in the repo layer that only a grant makes live, so an untrusted workspace never reaches that check.

| Refused | Checked by | When | Message names |
| --- | --- | --- | --- |
| a `[layout]` table, including `[[layout.initial_panes]]` and `[layout.tmux]` | `trust::check_project_config_removed_tables` | every trust read | `placement` under `[agents]` in `~/.rimz/config.toml`, and teams in `<agents_home>/teams/<name>.md` |
| a retired key: `[agents]` `git-reminder` or `max-launch-depth`, a profile's or role's singular `append-system-prompt-file`, or a team-level `signals` | the same check, through `config::retired_agents_key` | every trust read | the key's replacement |
| `[tiers]`, `[models]` | `config::effective::load_with_roots` | any state with config | the move to `~/.rimz/config.toml` |
| `[lsp]` memory policy: `reserve-percent`, `reserve-min`, `idle-timeout`, `recycle-factor`, `recycle-min` | `config::effective::load_with_roots` | any state with config | the move to `~/.rimz/config.toml` ([language servers](../lsp.md#configuration)) |
| `tier` on a profile, subagent profile, or team role, or a tier name as its `model` | `reject_project_tier_key` and `reject_project_tier` in `crates/rimz/src/config/effective.rs` | `trusted` only | a concrete model |
| project task fields that make machine-local claims | `reject_project_task_state_fields` in `crates/rimz/src/config/effective.rs` | every project task load | [loops.md § Where tasks live](./loops.md#where-tasks-live) owns the list |

### How far the hash reaches

The hash covers repository definitions and what they reference by name, never the contents of a machine definition. A repo profile's `extends` may name only another repo profile (`RepoProfileEscapesTrust` otherwise), a repository workflow embedded definition's `extends` may name only another embedded definition of the same workflow or a repo TOML profile in `.rimz/config.toml` (enforced in `crates/rimz/src/config/definitions/project.rs::resolve_repo_workflows`, failing only that row), `harness` selects a registered runtime (which still uses its harness base), and a repo team role binds only repo profiles. On repository workflow embedded Markdown definitions, `allowed-tools` is allowed (repository TOML profile rows reject `allowed-tools` and `allowed_tools` as unknown keys), and a `subagents:` entry naming a machine subagent stays allowed as `subagents` does on repository TOML rows. A repo profile, repository workflow embedded definition, or repo team therefore extends only hashed definitions. A repo task runs at the project root, in the RimZ-owned worktree its hashed `worktree` names, or in each RimZ-owned worktree when its hashed `each-worktree` is set, and its `agent` may name a machine profile. The task's reference to it is hashed, and the machine profile's contents follow the machine config.

## Launch-time enforcement

Three gates apply trust at launch.

- The env gate is in the process compiler. `compile_agent_process_with_extra_env` in `crates/rimz/src/harness/launch.rs` resolves `[[agents]]` env through `trusted_agent_env`, and every compile path enters it. Interactive agents, supervised `-p` runs, and [resume-on-rebirth seeds](../sidebar/sidebar.md#resume-on-rebirth) compile there through `launch_plan::prepare_exec` in the hidden `rimz agents exec` wrapper ([`exec.rs`](../../../crates/rimz/src/cli/agents_cmd/exec.rs)). `preflight_agent_process` (restart, fork, molt, subagent resume, and the launcher's cell check) and `compile_managed_agent_process` (supervised preparation and the loop runner's managed spawn) compile the same way.
- The profile and team gate is `LaunchAgents::block_untrusted_reference` in `config::effective`, which `harness::plan` and `harness::team_stage` call when they resolve a spec.
- Loop tasks pass the task gate before firing.

| Surface | `trusted` | `untrusted` or `stale` |
| --- | --- | --- |
| `[[agents]]` `env` | injected into the agent process | launch refuses with the grant fix |
| `[profiles]` | overlaid on machine profiles, winning name collisions | a spec that uses a repo profile refuses |
| `[subagents.profiles]` | overlaid on machine subagent profiles, winning name collisions | a child spec that uses a repo subagent profile refuses |
| `[agents.teams]` | overlaid on machine teams | a spec that uses a repo team refuses |
| `[accounts]` | live account defaults for unpinned providers | resolution refuses each inheriting kind with the grant fix. Pinned kinds ignore the project. |
| `[tasks]` | overlaid on machine loop tasks and state instances, then gated by machine-local enablement | the project task is filtered out, and a same-named machine task keeps running |
| `[lsp.servers]` | overlaid on machine servers, whole entries by name | warns and stays inert, and same-named machine entries stay in effect |
| `.rimz/workflows/<name>/` | resolves by name ahead of home and pack copies at the room's or resolved workspace's `project_root` (in `launcher::workflow_start`, `WorkflowRoom::installed`, `rimz workflow catalog`, `validate`, `try`, bookings, and `Fire::hand_started_run`) | held: name lookup falls back to a same-named home or pack copy (warning on `rimz workflow run`, `rimz workflow validate`, and the MCP `workflow` tool), or refuses with `trust::blocked_fix` when none exists; `workflow catalog` marks `repo_held` without reading the script |
| `[[agents]]` `launch_command`, `[[hooks]]`, top-level `[env]` | hashed, not consumed | hashed, not consumed |

The last row is hashed ahead of use, so consuming those fields at launch will need no new grant.

`trust::agent_env` resolves the `[[agents]]` env for one kind. Entries sharing a name merge in declaration order, later entries win key collisions, and values pass literally with no shell expansion. It returns `AgentEnv::Blocked` only when an entry for that kind carries env and the workspace is untrusted or stale. A kind with no env entry launches in an untrusted checkout. `harness::launch::trusted_agent_env` turns `Blocked` into a `BlockedEnv` compile error, and the preflight runs the same compile, so the launch fails before any pane opens. Project config uses one `agents` shape at a time: the `[[agents]]` array for env entries, or the `[agents]` table for `[agents.teams]`.

The profile, team, and task overlays live in [`config::effective`](../../../crates/rimz/src/config/effective.rs). On a closed gate, `LaunchAgents::block_untrusted_reference` refuses only a spec that would consume a repo profile or team. Machine profiles and built-in kinds keep launching in an untrusted checkout that merely declares project config.

A trusted project task still needs its own arming. Trust approves the config contents, and `rimz loop enable <name>` approves that task for unattended execution on this machine. [loops.md § Where tasks live](./loops.md#where-tasks-live) owns that second approval.

### Env application

`harness::launch::compose_agent_env` layers the launch env, and the login-shell wrapper (`login_shell_argv_with`) delivers it. The wrapper runs the launch shell's startup files, then execs `/usr/bin/env` with RimZ's launch env as `KEY=VALUE` arguments, so the launch env wins over anything the rc files set. Precedence, lowest to highest:

1. pane env
2. shell rc and profile env
3. trusted project `[[agents]]` env
4. home definition `env` (the final kind's harness base overlaid per key by the launch profile's chain-merged `env`, resolved at compile time from current tables by `crates/rimz/src/harness/launch_reminders.rs::definition_env` and carried on `LaunchReminders::definition_env`; a relaunch whose posture degraded to bare carries `ExecRequest::degraded_to_bare` and takes only the final kind's base `env`)
5. adapter launch built-ins (`LaunchCapability::launch_env`)
6. launch-plan env from `launch_plan::compile`: the materialized system-prompt env, the account-home override, `RIMZ_WORKTREE_PATH` when the launch records a checkout, and the per-launch keys [sandbox.md § Environment pins](../sandbox.md#environment-pins) tables (`RIMZ_ISOLATION`, `TMPDIR`, `RIMZ_USER_TMPDIR`, the adapter's temp-root keys, `RIMZ_TEMP_ROOT_KEYS`, `RIMZ_SHARED`, `ZELLIJ_SOCKET_DIR`). When the machine sets `[agents] shell`, its keys go on top: `SHELL` and `CLAUDE_CODE_SHELL` name the resolved path (a full configured path, the room's matching saved lookup, or the launch's own PATH hit), and `RIMZ_USER_SHELL` keeps the user's own shell for shell panes a nested `rimz` opens.
7. launch identity from `exec_identity_env`: `RIMZ_AGENT_KIND`, `RIMZ_AGENT_ID`, `RIMZ_RUN_ID`, `RIMZ_AGENT_NAME`, and the env-backed launch parameters (`RIMZ_AGENT_ROLE`, `RIMZ_TEAM`, `RIMZ_LAUNCH_GROUP`, `RIMZ_LAUNCH_ORDINAL`, `RIMZ_AGENT_PROFILE`, `RIMZ_AGENT_MODEL`, `RIMZ_AGENT_EFFORT`, `RIMZ_AGENT_BUDGET`, and `RIMZ_AGENT_EPOCH`, written as `0` when the launch carries no epoch)
8. provider config env overrides: `LaunchCapability::finalize_launch_env` runs once for every managed launch. It reads the effective login env after the composed layers above, receives the native-delegation decision, the optional composed system-prompt artifact, the launch's effective code mode, and the MCP launch when the kind takes MCP servers, and writes all config edits together into the final env. It runs after the compiler's code-mode and MCP-selection env writes and before `mcp_server_args`. OpenCode's [adapter mapping](../agents/adapter_opencode.md#launch-and-resume) owns the `OPENCODE_CONFIG_CONTENT` prompt replacement and delegation restriction, the `OPENCODE_CLI_CONFIG_CONTENT` tab override, and their launch warnings.
9. the compiler's own switches: `RIMZ_DEFINITION_ENV_KEYS` holds the sorted, space-separated keys from layer 4 (keys only, never values) when definition `env` is non-empty, and is removed and listed in `unset` when empty; any valid key named in an inherited `RIMZ_DEFINITION_ENV_KEYS` is stripped from the inherited login environment and added to `unset` unless the launch's own compiled env sets it. `RIMZ_LAUNCH_REMINDERS`, the rendered launch reminders, for adapters whose extension carries them (`SystemTextChannel::ExtensionEnv`). `RIMZ_LAUNCH_FAST` is `1` when effective fast is on and the adapter uses `FastSwitch::ExtensionEnv` (Pi). Every other launch removes it and lists it in `unset`, including an inherited value. `RIMZ_LAUNCH_AUTO_APPROVE` is `1` when a frontend replaces its native auto-approve flag with once-only extension replies (OpenCode mini). Every other launch removes it and lists it in `unset`, including an inherited value. `RIMZ_RUNTIME_ENV` is `1` on a launch that gets its [Environment at prompt submit](./fleet.md#environment-at-prompt-submit) and unset on every other. A qualifying Pi keep-warm launch sets `PI_CACHE_RETENTION=long` and `RIMZ_LONG_CACHE_ENV=PI_CACHE_RETENTION=long` unless the retention is user-owned. A key set in trusted project `[[agents]]` env or home definition `env` is always user-owned, even when an inherited marker matches its value. The marker records `KEY=VALUE`, split at the first `=`. Any other inherited value is RimZ-owned only while that key still equals that value. Every launch strips an inherited RimZ-owned pair it does not request, preserves user values, and unsets the marker unless it sets it anew ([long prompt cache](../agents/adapter_pi.md#long-prompt-cache)). A code-mode launch of an adapter that declares a code-mode env pair (Claude, and Pi's `RIMZ_PI_CODEMODE_ONLY=1`) sets it and `RIMZ_CODE_MODE_ENV=<KEY>=<VALUE>`; ownership, the user-owned exception for trusted project and definition env, and the strip on every other launch follow the same rule, and the effective value overrides a user's on an on launch, and an off launch of an adapter that declares an off value (Claude's `0`) sets it over a user's, trusted-env, or definition-env value and stamps it the same way. An adapter whose switch is a provider-config member (OpenCode) writes the member's on or off value and records `RIMZ_CODE_MODE_CONFIG=<VAR>:<member>` instead, which a launch of any other kind passes through; a later auto launch of that adapter takes the member out of the inherited config and unsets the marker ([code mode](../../reference/agent-support.md#code-mode)). `RIMZ_TEAM` and `RIMZ_AGENT_ROLE` are unset when the identity has no team or no role, so a launch never carries its caller's.
10. launch-plan pins, at every level (`CompiledAgentProcess::pin_env` from `launch_plan::compile`): an inherited temp-root key the adapter does not own is unset unless the compiled env sets it, and `RIMZ_WORKFLOW_RUN`, `RIMZ_WORKFLOW_DIR`, `RIMZ_WORKFLOW_FILES`, `RIMZ_WORKFLOW_SHARED`, and `RIMZ_WORKFLOW_STEP` are unset, then `RIMZ_WORKFLOW_RUN` and `RIMZ_WORKFLOW_STEP` (`<step>.<attempt>`) are set again for a launch a workflow run's step makes, from its supervised run's `workflow_step` pin.
11. sandbox pins, on scoped launches only ([sandbox.md](../sandbox.md#environment-pins) owns the key list)

Layers 5 and above beat both trusted project `[[agents]]` env and home definition `env`. Neither can override the adapter's launch contract, the account binding, or RimZ identity.

Bash runs as `-i -c`, and POSIX shells and fish run as `-l -i -c`. The wrapper is skipped, and the provider argv runs directly with no shell rc env (layer 2), in four cases: there is no launch shell, `/usr/bin/env` is missing, a set or unset key cannot be written as an `env(1)` argument, or the shell is csh-family. The launch shell is the resolved machine `[agents] shell`, else `proc::user_shell()`. `resolve_agent_shell` applies a matching room lookup while its path is still a file, otherwise falling back to the launch's PATH, and validates the chosen path. It refuses relative paths containing a slash, missing programs, `false` or `nologin`, and csh-family shells. A valid configured shell still skips the wrapper when `/usr/bin/env` is missing. `compose_agent_env` refuses the launch at compile time with `InvalidEnvKey` when a key in layers 3 to 7 is empty, contains `=`, or starts with `-` (`invalid_env_key`). A key added after that check takes the skip path instead. [fleet.md § The exec wrapper](./fleet.md#the-exec-wrapper) owns the wrapper's lifecycle.

### Secret redaction

A project puts credentials in `[[agents]]` env and a user may put credentials in home definition `env`, so `CompiledAgentProcess` and `AgentProcessStage` implement `Debug` by hand. The env map prints each key against `<redacted>`, and each wrapper `argv` token `KEY=VALUE` whose key is in the env prints as `KEY=<redacted>` (`redact_env_tokens`). `provider_argv` prints unchanged, so a secret value that also appears as a bare provider argument or path is not hidden. Within that limit, a compiled process in a log line, a panic message, or an error context prints no launch env value. Redaction covers RimZ's own output only. The wrapper passes every launch env value as a `KEY=VALUE` argument to `/usr/bin/env`, so a same-user process listing shows the values while the shell starts. The `login_shell_argv_with` rustdoc records this, and names a two-stage re-exec as the fix a future secret source needs.

[`rimz agents explain`](../../reference/cli/agents.md#explain-a-launch) passes the same trust gate and redacts by key, only the keys in `CompiledAgentProcess.secret_keys`. Those are the trusted project `[[agents]]` env keys and the launch's definition `env` keys (`RIMZ_DEFINITION_ENV_KEYS` itself stays visible because it holds key names only). It redacts them across the env map, the provider and wrapper `KEY=VALUE` tokens, and sandbox set-pins. One exception: an env-map value equal to the resolved account home stays readable, since it is RimZ's own override and not the project or definition secret it shadows. Other launch env stays visible, and so do paths derived from a secret value. The reference owns the observable report.

## Granting trust

`rimz trust [status|grant|revoke] [--json]` is the direct surface ([`cli/trust.rs`](../../../crates/rimz/src/cli/trust.rs)), and `status` is the default. `grant` pins the live hash and surface, deletes `birth-prompt.toml`, and clears the folder-trust decline. It then prints the report, with the diff against any prior record, so a grant made over a stale record shows what it just approved. It asks nothing before the project grant. On a TTY it then offers folder trust for undecided kinds ([below](#provider-folder-trust)). On a project with neither config nor claiming repository workflows, `grant` records nothing and deletes no birth-prompt record, but still clears the folder-trust decline. `revoke` deletes `trust.toml`, which returns the workspace to `untrusted`, or `no_config` when neither config nor claiming repository workflows exist. It also stops any live broker running a project-only or project-overridden language server across the project's checkouts while leaving machine servers running ([shared language servers](../../guide/lsp.md#configure-a-server)).

Three other entry points grant on the user's behalf:

| Entry point | When it offers | Behaviour |
| --- | --- | --- |
| Birth prompt (`prompt_project_trust` in `cli/room/mod.rs`) | a `rimz start` that births a new room, attended (stdin is a TTY and the start is not a remote reconnect), for a workspace with no grant record and no dismissal for the live hash | lists the surface summary and asks, defaulting to no. A decline writes `birth-prompt.toml`. Errors log a warning and never block the room. |
| Inline offer (`offer_inline_grant` in `cli/trust.rs`) | a manual `rimz loop fire` on a TTY whose project task is gated, or a project task edit on a TTY that the re-pin below declined | prints the state and surface diff to stderr, then asks. A `no_config` state asks nothing. |
| Own-mutation re-pin (`regrant_own_mutation` in `cli/trust.rs`) | `rimz loop add --project`, or `rimz loop remove` or `rename` of a project task, changes the project config | grants the whole live surface without asking, when the state before the edit was `trusted` or `no_config` |

The birth prompt checks for a grant record at the time of the start, so a revoked workspace is offered again unless a dismissal matches the live hash. A `stale` workspace still has its record, and grants through `rimz trust grant` or an inline offer.

The re-pin rule rests on the state before the edit, not on a comparison of surfaces. The command trusts that a surface this machine had approved, plus its own edit, is what the user wants pinned. It grants the whole live config, so an unrelated edit made between the pre-edit read and the grant is pinned too. An `untrusted` or `stale` state before the edit falls through to the inline offer on a TTY, or to a message naming `rimz trust grant` otherwise.

## The surface diff

A `stale` report carries a field-level diff of the granted surface against the live one. `trust::executable_surface_diff` walks the two canonical JSON values and yields `added`, `removed`, and `changed` leaves with their paths, indexing arrays as `[n]`. `rimz trust status` and the inline offer render it under the state line (`~ tasks[2].prompt`, with a word-level diff for changed strings). `rimz trust grant` renders the diff it computed against the prior record. `--json` carries the entries in `surface_diff`.

## Storage

Trust records are per-machine, under `~/.rimz/trust/<workspace_id>/`, and each is written atomically through [`disk::atomic::write_bytes_atomically`](../../../crates/rimz/src/disk/atomic.rs).

| File | Fields | Written by | Removed by |
| --- | --- | --- | --- |
| `trust.toml` | `project_root`, `surface_hash`, `surface_json`, `granted_at` | every grant on a project with config or claiming repository workflows | `rimz trust revoke` |
| `birth-prompt.toml` | `dismissed_hash`, `dismissed_at` | a declined birth prompt | a grant on a project with config or claiming repository workflows |
| `folder-trust-prompt.toml` | `dismissed_kinds`, `dismissed_at` | an attended `rimz start` that declines the folder-trust offer, or that shows only undecided kinds it cannot grant and so records them without asking | `rimz trust grant` without `--empty-dir`, and an accepted folder-trust birth offer |

```toml
project_root = "/home/me/code/query-engine"
surface_hash = "sha256:..."
surface_json = '{"agents":[...],"profiles":[...],...}'
granted_at   = "2026-05-23T12:34:56Z"
```

`surface_json` is the canonical JSON the hash was computed over, kept so a stale grant can report what drifted. A record without `surface_json` fails to parse, and there is no hash-only fallback. `trust::granted_roots` scans these records to discover roots that have ever been granted. Its callers still re-check each root's live state before running anything.

The birth prompt stays suppressed while the live hash equals `dismissed_hash`, so any change to the surface offers it again.

The folder-trust decline merges kind names across declines, so a newly undecided kind gets an offer without reopening old declines. Library grants, including the re-pins `rimz loop` makes after its own edits, leave it standing. Missing or malformed dismissal data reads as no dismissal: it can cause another offer, never a grant. `trust::dismiss_folder_trust_prompt`, `trust::dismissed_folder_trust_kinds`, and `trust::clear_folder_trust_dismissal` own the record.

## Provider folder trust

Folder trust is a provider's own per-directory decision, such as Claude's accepted trust dialog or Codex's `trust_level`. It is separate from project trust. `rimz trust` reports both, and RimZ writes a folder-trust grant only through the agents capability layer (`InstallationCapability::folder_trust`, then each adapter's `folder_trust.rs`).

| Writer | What it grants |
| --- | --- |
| `rimz trust grant --harness [<kind>,...]` | the named kinds, or every undecided kind, at this project's grant key |
| `rimz trust grant` on a TTY | the undecided kinds the user confirms after the preview |
| `rimz trust grant --empty-dir` | the machine-wide empty-directory root, and not project trust |
| fresh eligible `empty-dir` profile, explicit child `--empty-dir`, or undecided-cwd fallback | an undecided, grantable account whose key is exactly the resolved empty root. The profile key or child launch is consent, with no question or diff prompt |
| attended `rimz start` | the undecided kinds the user accepts, offered after account resolution and before room birth judges remote-control readiness |

Explicit grants and attended birth offers preview the provider-file diff through the shared CLI file-diff renderer. A fresh eligible `empty-dir` launch instead prints the trusted folder, account, and changed provider file, and appends an `empty_dir_grant` assist. Every write checks that its preview is still fresh before an atomic replacement. Automatic empty-root grants re-read a changed file and retry at most three writes. Profile-only write errors or continued changes fall back with a notice, and an explicit child empty start or undecided-cwd fallback instead refuses. That check is not a compare-and-swap against a provider writing the file at the same time. Saved-untrusted decisions, non-grantable files, grant keys wider than the empty root, and providers whose `crates/rimz/src/agents/capabilities.rs::InstallationCapability::folder_trust_covers_children` is false (Grok, unless folder trust is off or an enclosing trusted Git root covers the empty root) stay manual, and `rimz trust grant --empty-dir` skips those exact-key rows. Re-entry never grants automatically.

Codex's saved-untrusted decision is `Restricted`, and no grant path writes over it. `rimz start` prints its fix on every start without asking and records no decline for it. `rimz doctor` and `rimz trust` resolve each kind's account as a launch would: room pins and live inherited defaults inside a room, else the trusted project, then the machine, then the provider default. A kind whose account fails to resolve does not hide its siblings' rows.

The verdict each launch class gets for an undecided or restricted folder (warn, refuse, or start privately for an explicit-cwd child) is owned by [fleet.md § Every path that builds a launch layout](./fleet.md#every-path-that-builds-a-launch-layout). Each provider's decision and grant key are on its adapter page: [Claude](../agents/adapter_claude.md#folder-trust), [Codex](../agents/adapter_codex.md#directory-trust-preflight), [Qoder](../agents/adapter_qoder.md#launch-preconditions-and-folder-trust), [Antigravity](../agents/adapter_antigravity.md#folder-trust), and [Grok](../agents/adapter_grok.md#folder-trust). The launcher owns both recipes: workflow leaders take the strict run-bearing recipe, and companions take the loop's verdicts (undecided warns, and Restricted and untrusted hooks refuse), naming the workflow in refusals.

## Adding a command-running field

A new field or repository file surface that can run a process must be projected into `ExecutableSurface`, with cases in the `hash_covers_every_documented_surface_field` unit test (`crates/rimz/src/trust/tests.rs`). The test hashes one surface per case (config fields and `workflows` entries alike) and fails when two cases collide, so a field dropped from the projection shows up as a collision.

A case proves its field only when another case is identical but for that field. Add a field as a pair: the bare case for its surface, and one that differs from it only in the new field. Add the pair once per surface that carries the field. The cases are hand-listed, so a projected field that nobody wrote a case for is the one gap this test cannot catch. A field left out of the projection on purpose gets an assertion that it does not move the hash, as the test does for profile `empty-dir`.

If the field must not re-key existing grants, skip it when unset or empty and add it to the [omission table](#the-executable-surface). Five tests pin literal hashes of existing configs, `lsp_default_trust_hash_is_unchanged`, `task_labels_do_not_change_the_executable_hash`, and `unconverted_profiles_and_profileless_configs_keep_pinned_hashes` in `crates/rimz/src/trust/tests.rs` plus `config_without_retired_prompt_field_keeps_legacy_surface_hash` and `config_without_auto_compact_keeps_subagent_and_role_surface_hashes` in `crates/rimz/tests/integration/trust.rs`, and fail when a projection change moves any of those hashes. They cover a language-server config, a task config, a hooks-only config, a subagent and role config, and an unconverted profiles config, not every surface. Nothing checks the docs automatically: add the field to the hashed-keys table above and to the operator list in [security.md](../../guide/security.md#project-trust) in the same change.
