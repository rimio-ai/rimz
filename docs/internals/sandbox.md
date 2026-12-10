# Agent scoped mount views

Scoped isolation runs each agent's provider process inside Linux bubblewrap with a rearranged filesystem view. It is machine policy, `agents.isolation = "scoped"` in `config.toml`, and the default is `host`. The view gives every agent a private `/tmp` and `/var/tmp` that its subagents share ([temp units](#temp-units)) and lets a profile decide which skills the model may call ([profile skill views](#profile-skill-views)). Raw command panes and the room's multiplexer stay on the host.

The view is not containment. The host root stays bound read-write except for the [protected paths](#protected-paths), and credentials stay visible. The PID, network, and IPC namespaces are shared, so a process an agent starts can outlive it and keep running inside the view. Trust decides what a repository may run, and a view does not make an untrusted command safe ([trust.md](./harness/trust.md#the-executable-surface)).

The code lives in `crates/rimz/src/sandbox/`:

| File | Owns |
| --- | --- |
| `mod.rs` | `plan` (mounts, environment pins, copies), `plan_account_view`, `protected_paths`, `apply`, `apply_account_view`, `bwrap_argv`, `preflight` and `preflight_launch`, `TmpView`, `SandboxErr`. |
| `linux.rs` | The bubblewrap probe and the `rimz doctor` diagnosis. |
| `skills.rs` | The scoped skill view: the provider root merged with the project tier and the library and pack chain, alias checks, omissions. |
| `rewrite.rs` | User-only skill copies and system SSH-config mirrors: capture, digest, rewrite, atomic apply. |
| `bind_guard.rs` | `BindGuard` and `BindGuardErr`, the platform-neutral face of the [live repair](#live-protected-bind-repair) of protected binds that a host rename detached. |
| `bind_guard/linux.rs` | The guard's inotify worker, view discovery, and the namespace-joining repair helper. |

`harness/launch_plan.rs` is the one production caller of `sandbox::plan`, `sandbox::plan_account_view`, `sandbox::apply`, `sandbox::apply_account_view`, and `sandbox::bwrap_argv`. Two other places read a view back to host paths through `crates/rimz/src/sandbox/view.rs::CallerView`: `crates/rimz/src/sandbox/view.rs::map_caller_path` for paths a scoped caller passes to a forwarded launch ([paths a caller names](#paths-a-caller-names)), and `crates/rimz/src/hook_drain/apply.rs::map_sandbox_paths` for hook frames ([hook frames](#hook-frames)).

## Mounted account homes

A provider that cannot be pointed at another home declares `LaunchCapability::mounted_home_target` (Antigravity). A standalone named account binds its whole directory over that target, so atomic renames inside it stay visible. A shared named account of a provider declaring `LaunchCapability::mounted_login_files` runs on the default directory with single-file binds for its login files (`antigravity-oauth-token` always, and `installation_id` when both directories hold a regular file). In the scoped view those file binds are appended after `/tmp` reachability, protected-path overlays, and skill views (`crates/rimz/src/sandbox/mod.rs::plan`) so an ancestor mount cannot cover them; at host or sandbox isolation `crates/rimz/src/sandbox/mod.rs::plan_account_view` builds an `AccountView` holding the directory bind or those file binds followed by the [system SSH-config mirror](#system-ssh-config-mirror) when the host config has a readable Include graph, and `crates/rimz/src/harness/launch_plan.rs::compile` probes bubblewrap (`sandbox::preflight(Isolation::Scoped)`), lowers the mounts with `sandbox::bwrap_argv`, and carries the view in `LaunchPlan.account_view` beside `sandbox: None`. Both planners reject a symlink or directory at a file-bind target (`crates/rimz/src/sandbox/mod.rs::check_file_bind_target`) and create nothing, while `sandbox::apply` and `launch_plan::prepare_exec` create a missing target directory and an absent target token file at mode `0600` through `crates/rimz/src/agents/provider_file.rs::create_empty_if_absent` (never leaving bubblewrap's read-only `0444` mountpoint behind), and `crates/rimz/src/sandbox/mod.rs::apply_account_view` writes only the account view's planned SSH-config mirror copy. Because `antigravity-oauth-token` and `installation_id` are single-file binds and the live guard re-binds only protected identity entries, unlinking or renaming over `~/.gemini/antigravity-cli/antigravity-oauth-token` on the host (for instance `/logout` on `default` with a normal token) detaches the bind in running shared panes, exposing `default`'s token file to them until restarted; in-place writes and token refreshes keep the inode and do not detach the bind ([adapter_antigravity.md](./agents/adapter_antigravity.md#shared-history-login-mounts)).

## Choosing the isolation

A launch resolves its level through `Isolation::resolve`: the recorded `--isolation` override wins, then the profile's `isolation: host|scoped|sandbox`, then the machine's `agents.isolation`. Trusted repository profiles under `.rimz/{agents,subagents}/` and `.rimz/workflows/<name>/{agents,subagents}/` accept `isolation` on the same terms as home definitions and enter the trust hash with their file; machine definitions, machine policy, and flags stay outside the trust hash. Team roles inherit the named definition's default and cannot declare their own.

The profile default travels beside `skills` as `isolation_default` through `ResolvedProfile`, `AgentCell`, `ResumeLaunchPosture`, and `ExecRequest`, and it never enters `LaunchParams.isolation`. Restart, fork, resume, and rebirth re-read the profile, so an edited default changes the next launch unless a recorded override wins.

Single-session resume (`resume @handle`, `--resume=<ID>`), the provider picker, and cohort resume on both `rimz agents` and `rimz teams` accept `--isolation host|scoped|sandbox`. An exact or cohort resume replaces the stored override when the flag is given and keeps it when the flag is omitted. A picked session keeps the picker's settings. Every path preflights on its resolved level before it opens or takes over a pane. Single-session resume gets the resolved level and skills presence back from the planner for its CLI preflight, and warns when the recorded effective-isolation stamp differs.

The exec wrapper stamps `effective_isolation` on `agent.attached` before the provider starts, independently of the recorded override. Observers read the stamp through `AgentState::runs_in(machine)`, which falls back to the override and then machine policy for rows without one. Relaunches resolve the current definition and never replay the stamp.

### The subagent cap

A subagent launched without its own `--isolation` inherits its parent's recorded override, not its profile default. Without one, it follows its own definition, then machine policy. Under a `sandbox` parent, `crates/rimz/src/harness/plan.rs::cap_child_isolation` caps a looser choice (`host` or `scoped`) to `sandbox`, at supervised child launch and at parent-message child resume:

| Source of a looser level | Result |
| --- | --- |
| Explicit `--isolation`, or a recorded override | Refused. |
| Profile default, or machine policy | Clamped to `sandbox`, with a note naming both levels and the source. The clamped level is recorded as the override, so restart and resume keep it. |

A host or scoped parent, or a parent with no ambient isolation, imposes no isolation cap: the child's own resolution stands, untouched and unrecorded. The cap keeps a sandboxed agent tree consistent and is not containment: ordinary agent launches, teams, forks, and loops are outside it. Each scoped child opens its own pane through the multiplexer, builds its own view from its own profile, and shares the parent's temp unit.

The same planner caps the child's permission mode and notes a yolo child that resolves to scoped isolation. Both rules, and the launches outside either cap, are in [subagents.md](./harness/subagents.md#the-parent-caps-a-childs-posture).

## Provider command sandboxes

Each level also maps to provider flags, which the adapters own. The process compiler passes the resolved level to `LaunchCapability::configure_launch_args` and `LaunchCapability::configure_launch_settings` at every level. Only scoped isolation builds a scoped `SandboxPlan`, maps temp paths, or holds a host hook-drainer lease (named mounted accounts still build an `AccountView` at host or sandbox isolation). Its host wrapper reconnects without pane output and records lease gaps ([resident wrapper](./harness/fleet.md#resident-wrapper)). Provider sandbox hooks use host paths.

Codex keeps its native command sandbox under host and scoped isolation and adds only room-root write grants where the selected permissions support them ([adapter launch](./agents/adapter_codex.md#launch)). Under `sandbox`, it appends `--sandbox workspace-write` only when the launch's arguments and config select no mode. A selected mode stays, full access and Yolo included. RimZ never adds `--sandbox danger-full-access`.

Codex's Linux command sandbox gives each call its own PID namespace using bubblewrap's `--unshare-pid` and `--die-with-parent` ([Codex 0.166.0 source](https://github.com/openai/codex/blob/rust-v0.166.0/codex-rs/linux-sandbox/src/bwrap.rs)). When the call exits, that namespace is torn down, detached children included. RimZ's room-root grants also leave the home-wide `~/.rimz/loops` read-only. A 2026-11-02 probe on Codex 0.166.0 confirmed that a detached `setsid sleep` died after the sandboxed call returned, while the same host-side control survived. This is why the whole `rimz shell` and `rimz watch` verbs are routine commands, rather than another writable-root grant: it needs both the loops locks and a watcher that survives the call.

Claude's one merged `--settings` grants `sandbox.filesystem.allowWrite` for the room roots at every level, and adds routine `sandbox.excludedCommands` when `allow-routine-rimz` is on. Scoped launches add `enableWeakerNestedSandbox: true`. Sandbox launches add `enabled: true` and nothing else, so the user's other sandbox settings stay intact.

Antigravity's `configure_launch_args` appends `--sandbox` under `sandbox` only (when `permission_roots` is present), unless the argv already carries it. In `configure_launch_settings`, one `merge_settings` call applies its `--settings` rules together: when `allow-routine-rimz` is on, `apply_routine_rimz` unions `command(<prefix>)` rules for the shared routine prefixes into `permissions.allow` (allowing sandbox-bypassing calls to run outside agy's terminal sandbox with no prompt, without excluding default calls from the sandbox); `folder_trust::apply_bridge` carries saved `permissions.allow` rules and inherited workspace trust; `apply_write_dirs` unions `write_file(<resolved root>)` rules for active notes runs, the note store once it exists, and the three room roots into `permissions.allow` at every isolation level and permission mode (which covers native file edits and opens those roots to agy's terminal sandbox); and for a launch at a Git checkout's root (resolved from the working directory's own `.git` by `crates/rimz/src/worktree.rs::common_git_dir` without spawning Git, requiring an admin `HEAD` file and common `objects` and `refs` directories) `apply_read_dirs` unions one `read_file(<canonical common Git dir>)` rule (never `write_file`) so sandboxed commands can run Git reads across linked worktrees, submodules, and separate Git directories; that read rule exposes the common directory's `config`, refs, objects, and other worktrees' admin directories read-only to sandboxed commands, and is skipped when the launch working directory is not a checkout root or when its Git metadata does not resolve to a valid Git directory; beside that rule, `apply_read_dirs_as_written` also unions `read_file` rules (never `write_file`) for each distinct canonical parent folder and symlink-hop parent folder of the launch's resolved skills, filtered against broad and secret anchors ([permission rules](./agents/adapter_antigravity.md#permission-rules-sandbox-and-added-dirs)). Its Yolo vector keeps `--dangerously-skip-permissions`, which agy lets override the sandbox, so `LaunchCapability::native_sandbox_overridden` finds that flag in the compiled argv and the launch warns that sandbox isolation is not in effect ([adapter](./agents/adapter_antigravity.md#permission-rules-sandbox-and-added-dirs)).

RimZ owns this flag mapping and nothing past it. It adds no dependency check and no `failIfUnavailable`, and warns about a permission mode only where an adapter reports that the mode's flags override its sandbox, so the provider's own behaviour applies when its sandbox cannot start. A provider with no sandbox switch gets a launch warning and no flag.

Muse alone acts on `disable_native_sandbox` in `LaunchCapability::configure_launch_args`: it adds `--disable-sandbox` under scoped isolation, because its confinement check cannot reliably nest. Every other adapter leaves the native sandbox flag alone.

## Preflight

Every entry point that can start a scoped agent probes bubblewrap first and refuses with the fix. None falls back to host mode. `sandbox::preflight` runs `bwrap --bind / / --dev-bind /dev /dev --die-with-parent -- /usr/bin/true` with the `bwrap` found on `PATH`, and returns that binary's absolute path. Its errors are the `SandboxErr` variants `UnsupportedOs`, `MissingBwrap`, `ProbeFailed` (carrying the exit status and the probe's stderr, cut to 1,200 characters), and `Io` (the probe could not run), each ending with what to change. Off Linux, the config loader silently changes a configured `scoped` setting to `host` before launch resolution; only doctor's SANDBOX section names the affected settings, as uncounted information. Doctor's off-Linux probe row reports the diagnosis, not the refusal: scoped isolation needs Linux, with no fix. An explicit `--isolation scoped` still refuses.

Two callers soften the refusal. Room judgment (`crates/rimz/src/room/judgment.rs::judge`, run by room birth) records a failed probe of machine policy as an `agents.isolation` warning with fixes and opens the room, while scoped launches in it still refuse. Room recovery skips an unavailable candidate and leaves it resumable. The `Blocker` conversion in `sandbox/mod.rs` gives the cause fixes (install bubblewrap, check the user-namespace sysctls and LSM policy) as text only, and marks the `rimz config set agents.isolation host` fix as a security surface for the user to run.

| Entry point | When it probes |
| --- | --- |
| `rimz config set agents.isolation scoped` | Before writing the value. |
| Room birth (`rimz start`, and the detached room ensure in `cli/room/mod.rs`), through room judgment | When machine policy is scoped. A failure is a room warning, not a refusal. |
| Room recovery (`crates/rimz/src/harness/rebirth.rs::plan_recovery`) | When a candidate resolves to scoped from its override, current profile default, or machine policy. An unavailable scoped view skips that candidate. |
| Layout launches (`crates/rimz/src/launcher/mod.rs::prepare_layout`: `rimz agents launch`, a loop run, a workflow agent attempt), `restart`, `fork`, `molt`, supervised runs | For the launch's effective isolation. |
| Single-session resume and the provider picker (`cli/agents_cmd/resume.rs`) | For the resumed launch's effective isolation. |
| Cohort resume (`crates/rimz/src/launcher/mod.rs::launch_resume_layout`) | For each resumed agent's effective isolation. |
| Parent-message child resume (`launcher/child_resume.rs`) | For the child's effective isolation after re-reading its profile. |
| The exec wrapper (`crates/rimz/src/harness/launch_plan.rs::prepare_exec`) | For the launch's effective isolation. A failure marks the launch failed and fails its run with the refusal as its reason. |
| `rimz agents explain` | For the explained launch's isolation. |
| `rimz doctor` | Always. Reports mode, binary path, version, probe verdict, and a fix for a scoped-mode failure. In host mode the check is informational. |

Every launch entry point in the table, from room recovery down to `explain`, calls `sandbox::preflight_launch`, which checks skills before it probes. Room judgment and `config set` call `sandbox::preflight` directly. Every launch entry point runs on the host: a launch-bearing CLI command or MCP tool invoked inside a scoped view forwards through the calling agent's host relay (`RIMZ_HOST_RELAY`), and both `crates/rimz/src/sandbox/mod.rs::preflight_launch` and `crates/rimz/src/harness/launch.rs::compile_agent_process_in` refuse with a backstop (`SandboxErr::InMountView`, `AgentProcessCompileErr::InMountView`) if ever reached inside a mount view. Under scoped isolation it refuses a configured profile `skills` list when the adapter cannot mark skills user-only (`ManualSkillsUnsupported`), so that refusal needs no bubblewrap. Under `sandbox`, preflight probes nothing: the level only adds provider flags, and whether the provider's sandbox can start is the provider's behaviour. Saving `agents.isolation sandbox` probes nothing either.

## The launch plan

`sandbox::plan` reads the environment, paths, skill directories, and skill and system SSH-config bytes into a `SandboxPlan` and creates nothing. The plan holds the ordered `MountPlan`, the environment `pins`, the `skipped` skills, and the captured `copies` with their content-addressed targets. `sandbox::apply` writes the copies and ensures the private temp unit. Launch planning runs the two at different steps.

The exec wrapper drives the shared [launch plan](./harness/fleet.md#the-exec-wrapper). `launch_plan::compile` plans a view only for a ready provider process (`AgentProcessStage::Ready`), pins its environment into the compiled process for a scoped view, and lowers the mounts with `sandbox::bwrap_argv`. It creates nothing. `launch_plan::apply` creates the launch's temp unit and the room's `shared/`, both mode `0700`, at every level, then calls `sandbox::apply` on a scoped launch or `sandbox::apply_account_view` on a host or sandbox launch carrying `LaunchPlan.account_view`. On Linux with hibernation on, compile then prefixes the whole bubblewrap argv with `systemd-run --user --scope` (`harness::hibernate::scope_argv`). Qwen's login-shell reentry stage runs on the host without a view, and its finalized exec is the ready stage that builds one.

[`rimz agents explain`](../reference/cli/agents.md#explain-a-launch) prints the mounts, pins, copy targets, and omissions without applying them. From inside a scoped view it forwards through `RIMZ_HOST_RELAY` so it plans on the host with the caller's environment (view pins stripped, paths mapped) plus the launch overrides, which can still differ from a target pane's startup-file environment.

The wrapped process has four properties a contributor should expect:

- Each pane gets exactly one RimZ scoped view, never nested wrappers. The wrapper runs the absolute bubblewrap path its preflight probed, so a trusted provider `PATH` override does not change it.
- A scoped pane never resolves, judges, plans, or opens another launch from inside its view. Launch-bearing CLI commands and MCP tools forward over `RIMZ_HOST_RELAY` to the agent's host exec wrapper, which spawns a host `rimz` child carrying the caller's identity and view-to-host path map. Room birth and hook-drainer spawning also refuse inside a mount view, and `crates/rimz/src/sandbox/mod.rs::preflight_launch` and `crates/rimz/src/harness/launch.rs::compile_agent_process_in` enforce a host-only backstop.
- Bubblewrap forks the provider instead of becoming it. `--die-with-parent` makes the provider end when the supervised bubblewrap process ends.
- Bubblewrap sets `NoNewPrivs`, so `sudo` and setuid binaries cannot escalate inside the pane. Privileged work belongs in a host shell.

## Mount order

`sandbox::bwrap_argv` emits `bwrap --bind / / --dev-bind /dev /dev --die-with-parent`, then the plan's mounts in this order, then `--chdir <cwd> -- <provider argv>`:

1. The adapter's provider config home (`config_home`), bound at its own path (or over `mounted_home_target` for a standalone Antigravity account), when it exists. Built-ins resolve it from the effective launch environment, where a named account carries its home override (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, `GROK_HOME`, or `RIMZ_ANTIGRAVITY_HOME` for standalone Antigravity), so the bind follows that agent's account, including a one-shot `rimz agents --account` selection. A link-shared named account's home (Claude, Codex, Pi, Grok) holds links into the provider's own home (its settings, and for a shared account its history too), which resolve through the root bind or through the [reachable host paths](#reachable-host-paths) rebind when they lie under `/tmp`. A shared Antigravity account mounts `~/.gemini/antigravity-cli` at this step and overlays its login files at step 6. The account reconciler runs on the host before the view is built. Plugins declare no config home.
2. The launch's temp unit (`StatePaths::temp_unit_dir`) bound at `/tmp`, then the same unit at `/var/tmp`. Bubblewrap resolves each bind source against the host root, so the second bind shows the unit, not the first mount.
3. Host paths beneath `/tmp` or `/var/tmp` that must stay reachable, rebound at their original paths ([reachable host paths](#reachable-host-paths)).
4. Each [protected path](#protected-paths) that exists when the plan is built, read-only, kept so by the [live guard](#live-protected-bind-repair). Protected paths take `--ro-bind-try`, which bubblewrap skips when the source is gone at start; every other bind in this list fails the start on a missing source.
5. The skill view, when one is needed: a tmpfs over the resolved skill root, one entry per skill, and read-only shadows of rewritten skills at their canonical paths ([building the view](#building-the-view)). A protected path that contains the skill root is bound writable at step 4, and both it and the skill root get `--remount-ro` after the view is assembled. A read-only bind of the parent placed after the view would hide it.
6. Shared mounted login files (`ProviderHome::file_binds`), when present: single-file binds of the account's login files (`antigravity-oauth-token`, and `installation_id` when both homes hold a regular file) over the default directory's files ([mounted account homes](#mounted-account-homes)). Placed after step 5 so no ancestor mount covers them.
7. The [system SSH-config mirror](#system-ssh-config-mirror), when it has entries: one read-only bind of the rewritten system config at its canonical path. This follows every ancestor bind, skill-view remount, and login file bind so none can hide it.

An account-only view (`crates/rimz/src/sandbox/mod.rs::plan_account_view`, used for a named mounted account at `host` or provider `sandbox` isolation) emits only the account's directory bind or login-file binds in order, followed by step 7's system SSH-config mirror bind when present, with no temp-unit binds, protected-path overlays, skill views, or environment pins.

The command has no `--unshare-*` flag, no replacement `/proc`, and no cleared environment. `/dev` takes `--dev-bind` because an ordinary bind breaks device files such as `/dev/null`.

`sandbox::plan` and `sandbox::plan_account_view` check every path they mount or rebind with `validate_path`. A relative or non-UTF-8 path, such as a relative `XDG_CONFIG_HOME` in the launch environment, refuses the launch with `SandboxErr::InvalidPath`.

### Protected paths

`crates/rimz/src/sandbox/mod.rs::protected_paths` builds the list of configuration paths a scoped agent cannot write: shell startup files, `.gitconfig`, `.ssh`, and the systemd user directory under HOME, the checkout's Git `hooks` and `config`, the agent configuration entries (`.claude`, `.codex`, `.agents`, `.mcp.json`) at the checkout and the project root, and the RimZ Claude mod folder (`crates/rimz/src/disk/paths.rs::claude_mod_dir_in`, resolved from the launch's login env), a directory bind. The [security guide](../guide/security.md#scoped-isolation) owns the list and its operational costs. Five rules decide which entries become binds.

`launch_plan::compile` decides the checkout once, for protection. `worktree::discover_checkout` finds the first ancestor whose `.git` resolves to an admin directory with a `HEAD` file, skipping empty or stray metadata. An unreadable `.git` file refuses a scoped launch with `SandboxErr::Io`. A cwd under `StatePaths::empty_dir_root` has no checkout, also when the root and the cwd use different symlink spellings. Without a checkout, configuration protection uses the cwd and the room project root and protects no Git directory.

`worktree::git_admin_dir_from_checkout_metadata` resolves the Git directory, including gitdir files for submodules and separate Git directories. A `commondir` file moves the Git protection to the shared directory.

A path that does not exist when `sandbox::plan` runs is skipped, and no placeholder is created for it. A path that exists then can still be gone when bubblewrap starts: the plan is built at launch compile, and bubblewrap runs only after the pane's shell has started. Codex creates `.agents` and `.codex` in each writable root for a sandboxed command and removes them afterwards ([Codex reference](../externals/agent-adapter/codex-reference.md#permission-profiles-and-approval-review)), so a Codex agent in the same checkout opens that window around every tool call. Each protected bind is therefore planned as `Mount::RoBindTry` and lowered to `--ro-bind-try`, and an entry gone at start leaves the view without that bind instead of failing the launch. It stays in `guarded_entries` and in `RIMZ_SANDBOX_HOST_PATHS`. Every other bind stays strict: the temp unit, the rewritten skill copies, and the SSH mirror are written by `sandbox::apply`, a skipped skill entry or shadow would hide a selected skill or expose its unrewritten source, a vanished provider home or required path is a broken launch, and a skipped overlay parent would leave the later `--tmpfs` and `--remount-ro` acting on the host path.

An entry whose canonical path equals, lies inside, or contains the provider-home source, target, or default home is skipped silently, with an absent home normalized lexically. The exemption covers HOME startup files too.

A bind follows a symlinked protected entry and makes its target read-only. The link itself stays replaceable by a rename over it in its writable parent directory.

A protected file is a single-file bind, and the kernel detaches such a bind in every running view when the host renames a new file over its path. `git config --global` writes `~/.gitconfig` that way, as do most editors and package managers. The [live guard](#live-protected-bind-repair) binds the new file read-only again, normally within milliseconds, and the view sees it writable only in that interval. Protected directories (`.ssh`, the Git `hooks`) are not detached this way. A new bind should still target a directory, or a file that is rarely replaced, and its doc should say which.

## Live protected-bind repair

A host rename over a protected entry detaches the old dentry's bind in other mount namespaces, which exposes the replacement through the writable root. `crates/rimz/src/sandbox/mod.rs::SandboxPlan::guarded_entries` keeps exactly the protected identity `RoBindTry` entries at canonical paths, deduplicated in plan order. Provider-home exemptions, skill entries, the SSH mirror, and writable overlay parents later remounted read-only are not guarded. The [security guide](../guide/security.md#scoped-isolation) owns the user-facing limits and costs.

`crates/rimz/src/sandbox/bind_guard.rs::BindGuard` arms before the provider spawns. Its single inotify instance watches the guarded entries' parents for matching `IN_CREATE` and `IN_MOVED_TO` names. One read coalesces its events into one batch, and `IN_Q_OVERFLOW` checks every entry. Unrelated names spawn nothing. An empty set and a non-Linux launch create no instance. A failure to arm refuses the launch with the OS error (`BindGuardErr`), and for `EMFILE` or `ENOSPC` names the inotify sysctl to raise (`fs.inotify.max_user_instances`, `fs.inotify.max_user_watches`). A later `poll` or read error on the instance reports one failure for every entry and ends the worker, so the agent runs unguarded from then on.

The exec wrapper (`cli/agents_cmd/exec.rs`) points the guard at the spawned provider and stops its worker for the park handoff. Until the guard is pointed, the worker leaves events queued on the instance, so a replacement during the park is repaired once the adopter points it. The fd, the entries, and the helper path travel in the optional `ParkState.bind_guard` field (`BindGuardHandoff` in `cli/agents_cmd/exec/supervisor.rs`), and a park state without it adopts no guard. Adoption receives the fd again with CLOEXEC set, restarts the worker, and points it at the retained provider. Every startup retry re-targets the same instance, and providers never inherit it. Dropping the guard joins its worker and closes the fd before returning.

`crates/rimz/src/sandbox/bind_guard/linux.rs::assembled_view` walks the descendants of the pointed pid breadth-first through `proc::children`, and stops at the first one whose mount namespace differs from the guard's own. It accepts that process only when its executable differs from its parent's, which means bubblewrap's child has exec'd the provider. Until then the lookup retries every 25 ms. With the [current argv](#mount-order), bubblewrap's monitor stays outside the new user and mount namespaces, and its child execs the provider only after assembly. A changed `/proc/<pid>/root` is not enough, because bubblewrap's first pivot precedes the mounts. These facts are pinned to `containers/bubblewrap@v0.11.1:bubblewrap.c::main` and `containers/bubblewrap@v0.11.1:bubblewrap.c::setup_newroot`. Adding `--dev`, a PID namespace, `--disable-userns`, lock files, or a sync fd means revisiting discovery. The view wait is bounded at 5 s. A dead pointed process repairs and records nothing, and a live process that never assembles reports failure.

Each batch starts one transient `rimz --scoped-bind-restore <view-pid> <absolute-path>...` helper, which never stays resident. `crates/rimz/src/main.rs::main` dispatches it before startup threads, since joining a user namespace requires a single-threaded caller. The helper joins the user namespace, then the mount namespace, and performs the mounts itself, because another exec would drop its capabilities. It skips absent and already read-only entries. For each other entry it binds the replacement onto itself and remounts it read-only with the existing `nosuid`, `nodev`, `noexec`, and atime flags from `statvfs`. Repeating the repair adds no stacked mount. Each failed entry, a relative path included, writes its quoted path and the OS error to stderr, and the helper exits 1. A missing or zero view pid exits 2. Its 5 s deadline kills and reaps it.

The guard returns batch outcomes to its executor, which writes `scoped_bind_restored` (`info`, doctor recovered) or `scoped_bind_restore_failed` (`error`, doctor investigate) with the agent identity and paths, plus the failure text on errors ([diagnostic taxonomy](./diagnostics.md#event-taxonomy)). A failed repair leaves the agent running. The sink rate-limits each event kind by agent kind, optional name, and paths.

The interval between the rename and the repair stays writable, normally for milliseconds. A guarded entry deleted and then recreated is repaired on creation, including one that was planned but gone when bubblewrap started, but an entry absent when the plan is built is never added. Watches follow the old parent inode, so a moved or replaced parent is not handled. Canonical paths protect symlink targets, not replaced links. A replaced overlay parent that contains the skill view stays writable until restart, since a plain bind would hide the overlay. A replaced root of the SSH mirror also needs a restart. These are mounts against mistakes, not containment.

## Reachable host paths

Replacing `/tmp` and `/var/tmp` would hide any RimZ state, socket, or project that lives under them on the host, so `sandbox::plan` rebinds those paths at their original locations. Paths stay identical inside and outside the view because process ownership comparisons and short Unix socket paths depend on it.

| Candidate | Source |
| --- | --- |
| `HOME`, `RIMZ_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR`, `RIMZ_AGENTS_HOME` | Each non-empty value in the launch environment. |
| RimZ home, runtime home, Zellij socket base, tmux socket directory | `mux::domain::ProcessDomain::required_paths`. |
| Working directory, project root, worktree, each `--add-dir` | The launch. |
| Provider config home | Mount step 1, when it exists. |
| A shared mounted-login account's own directory | The directory each `ProviderHome::file_binds` source lies in, so a `rimz` launch inside the view finds the account. |
| Provider's own home | A launch on a named account: `ProviderLogin::default_home`, which link-shared accounts link into and shared Antigravity accounts run on directly. |

Each candidate is normalized lexically, and a relative or non-UTF-8 one refuses with `SandboxErr::InvalidPath`. A candidate equal to `/tmp` or `/var/tmp` refuses the launch with `SandboxErr::TmpCollision`, whose message names the path. A candidate below either that exists is rebound, and a candidate nested under one already rebound is skipped. Candidates elsewhere need no mount, since the root bind already shows them.

The tmux endpoint is the server an inherited `$TMUX` names, or RimZ's managed server when `$TMUX` is absent. An unrelated tmux server under `/tmp/tmux-<uid>` is not rebound, so a command inside the pane that targets that default socket directory sees the temp unit instead.

Bubblewrap creates missing mount-point directories beneath the tmp binds. Empty directories named after host paths (`rimz-<uid>` and the like) therefore appear in the temp unit. They are mount points, not leaked host data.

## Environment pins

The plan pins every environment variable it consulted, so shell startup files cannot move provider discovery away from the mounted view, plus fixed values the view itself requires. `CompiledAgentProcess::pin_env` applies the pins as the top layer of the launch environment ([env application](./harness/trust.md#env-application)), after shell startup and before the provider starts.

| Key | Pin |
| --- | --- |
| `HOME`, `RIMZ_HOME`, the five `XDG_*` roots above, `RIMZ_AGENTS_HOME` | Reapplied with the planned value, or removed with `env -u` when absent. |
| `TMUX`, `ZELLIJ_SOCKET_DIR` | Same. The launch sets `ZELLIJ_SOCKET_DIR` first (below), so the pin keeps the wrapper's socket base. |
| The adapter's native override keys (`config_home_env_keys` and `shared_login_home_env_key`: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `QWEN_HOME`, `KIRO_HOME`, `RIMZ_ANTIGRAVITY_HOME`, `RIMZ_ANTIGRAVITY_LOGIN_HOME`, and others) | Same, so a room account's home and login-home keys are among them. |
| `TMPDIR` | Always `/tmp`. |
| `RIMZ_SANDBOX_HOST_PATHS` | JSON array of the plan's identity-bound paths, which [hook mapping](#hook-frames) and the host relay's path mapper leave alone. Together with a differing or absent `RIMZ_HOST_MNT_NS`, it marks a process as running inside a mount view on Linux (`crates/rimz/src/config/agents.rs::Isolation::in_mount_view`). |
| `RIMZ_HOST_MNT_NS` | The host wrapper's Linux mount-namespace id (`<dev>:<ino>` of `/proc/self/ns/mnt`), pinned beside `RIMZ_SANDBOX_HOST_PATHS` (and stamped by `crates/rimz/src/hook_drain/apply.rs::apply_command` with the drainer's own id). A process on Linux is inside a mount view when `RIMZ_SANDBOX_HOST_PATHS` is present and `RIMZ_HOST_MNT_NS` is absent or differs from its own mount namespace. |
| `RIMZ_HOST_RELAY` | Path to the wrapper's per-launch host relay Unix socket in the room runtime `sock/` directory. Launch-bearing CLI commands and MCP tools inside the view connect here to run on the host. |
| `RIMZ_USER_TMPDIR`, `RIMZ_TEMP_ROOT_KEYS` | Always removed, so a child started inside the view keeps `/tmp` (and the provider temp roots that name it), never a host path the view may lack. |
| `SCCACHE_CLIENT_SIDE` | Always `1`, so a shared sccache server never compiles in another view ([toolchain homes](#toolchain-homes)). |

A key present with an empty value is pinned to the empty value. To move a root, export it before launching RimZ or set it in trusted launch environment config: changing it only in the pane's startup files does not change the planned mounts. Finalized provider-account launches keep their raw argv and get the same pins without another shell.

Separately, every launch at every level sets these keys ([env application](./harness/trust.md#env-application), layer 6, plus `RIMZ_DEFINITION_ENV_KEYS` at layer 9):

| Key | Value |
| --- | --- |
| `RIMZ_ISOLATION` | `host`, `scoped`, or `sandbox`, from the resolved launch level. |
| `TMPDIR` | The temp unit as the agent sees it: the unit's host path, except under scoped isolation, whose pin replaces it with `/tmp`. Claude's sandboxed commands use Claude's own temp directory. |
| `RIMZ_USER_TMPDIR` | The `TMPDIR` this launch replaced, which every child that outlives the agent's call gets back: the mux chokepoints ([multiplexers.md](./multiplexers.md#the-identity-pin)), every detached child through `child_process::spawn_detached_reaped` (the language-server broker, rimz helpers, ttyd, the Codex daemon, notify handlers), a synchronous loop run, and the browser opener. The shell watcher is the one exception: it runs the agent's own command, so it keeps the unit. The value is the ambient `RIMZ_USER_TMPDIR` when present (a launch inside an agent's tree, whose `TMPDIR` is already a unit), else the ambient `TMPDIR`, else empty, which means the user had none. The scoped pin removes it. |
| The adapter's temp-root keys (`temp_dir_env_keys`: Claude's `CLAUDE_CODE_TMPDIR`) | The same value as `TMPDIR` as the agent sees it, so the provider's own temp files land in the unit on every platform. `/tmp` under scoped isolation. |
| `RIMZ_TEMP_ROOT_KEYS` | The temp-root keys this launch pointed at its unit, space-separated and sorted: the adapter's own keys, empty when it has none. A key the ambient list carries that the adapter does not own names the parent's unit, so the launch unsets it (`rimz agents explain` prints `unset: <KEY>`) unless it sets that key itself. A codex child of a Claude agent therefore has no `CLAUDE_CODE_TMPDIR`. Every restore drops each listed key beside `TMPDIR`. The scoped pin removes it. |
| `RIMZ_DEFINITION_ENV_KEYS` | The sorted, space-separated keys this launch set from home definition `env` (keys only, never values), or unset when the launch applies no definition `env`. A nested launch whose ambient environment carries this marker strips each valid listed key from its inherited login environment and unsets it (`rimz agents explain` prints `unset: <KEY>`) unless its own compiled env sets that key. Unlike `RIMZ_TEMP_ROOT_KEYS`, the scoped pin leaves it in place so `explain` and relayed host launches still see it. |
| `RIMZ_SHARED` | The host path of the room's `shared/`. The state root is already reachable in the view, so it needs no mount. |
| `ZELLIJ_SOCKET_DIR` | The Zellij socket base resolved from the exec wrapper's own environment (`ProcessDomain::zellij_socket_base`). Where Zellij ignores `XDG_RUNTIME_DIR` (macOS) it falls back to `TMPDIR` for its socket base. Pinning the base the wrapper resolved keeps the agent on the room's server, and keeps the kill guard's endpoint comparison (`ProcessDomain::same_mux_endpoint_as_process`) true when only `TMPDIR` moved. When a child spawns Zellij through `ZellijBackend::cmd`, RimZ strips a `ZELLIJ_SOCKET_DIR` that equals the child's default base so Zellij 0.46 clients stay on the default session index ([multiplexers.md](./multiplexers.md#the-identity-pin)). |

`Isolation::ambient` answers the calling agent's isolation level (for the subagent cap, hook-frame sender checks, and compiled-process stamps), giving `RIMZ_SANDBOX_HOST_PATHS` precedence over `RIMZ_ISOLATION`. Whether the current process's filesystem is a mount view is answered separately by `crates/rimz/src/config/agents.rs::Isolation::in_mount_view`: true on Linux only when `RIMZ_SANDBOX_HOST_PATHS` is set and `RIMZ_HOST_MNT_NS` is absent or differs from `/proc/self/ns/mnt`. False off Linux, false for the host `rimz hooks apply` worker (which starts from the room allowlist with `RIMZ_HOST_MNT_NS` stamped to the host namespace), and false for a helper spawned inside a scoped frame via `crates/rimz/src/child_process.rs::command` (which stamps the host's `RIMZ_HOST_MNT_NS` beside the frame's captured env).

### Hook frames

A hook fired inside a scoped view carries the view's paths, and the host drainer applies it. `crates/rimz/src/hook_drain/apply.rs::map_sandbox_paths` maps the frame back to host paths when its environment shows ambient scoped isolation, and refuses a scoped frame without `RIMZ_SANDBOX_HOST_PATHS`. It maps the frame cwd, each absolute environment value (`PATH` and the comma lists `CLAUDE_CONFIG_DIR` and `PI_AGENT_DIR` entry by entry, `TMUX` never), and the payload's path fields (`cwd`, `worktree_path`, the transcript paths, and the workspace paths, in each spelling). A path under one of the pinned host-bound paths stays as it is. Any other `/tmp` or `/var/tmp` path maps into `tmp/<RIMZ_AGENT_NAME>/`, the unit named after the frame's own handle. A subagent's view shows its parent's unit, so its `/tmp` paths map to a directory that does not exist (a known defect).

## Temp units

Every agent gets one temp unit, `~/.rimz/ws/<workspace-dir>/tmp/<handle>/`, created at mode `0700` (`StatePaths::temp_unit_dir`, `StatePaths::ensure_temp_unit`). A launch without a handle (a bare `rimz agents exec`, a resume of a row from before launch ids) uses `tmp/_unnamed/`, a name no handle can take. A scoped pane sees its unit at both `/tmp` and `/var/tmp`, and a host agent's `TMPDIR` names it.

### Who owns a unit

A child launched with `parent_agent_id` uses its parent's unit at every level. `launch_plan::compile` resolves the owner once from the parent's row (`address::launch_row`), so a restarted child keeps the unit through its recorded parent lineage. When the parent has no durable row (`Store::audit_rows`, which keeps ended rows and rows whose owner reads as dead; `LaunchPlanWarning::ParentUnitMissing`), or the room's rows cannot be read (`ParentUnitUnread`), the child falls back to its own unit and the launch warns. Its reminder still reads `You share it with your caller`, since a child launches no subagents. `launch_plan::agent_temp_unit` is the same resolution for `rimz agents show`. Peers never share a unit.

The room's `shared/` (`StatePaths.room_shared_dir`) is the one directory every agent in the room reaches, and `$RIMZ_SHARED` names it at its host path at every level. RimZ's result files live in the state `out/` class and print as host paths.

An applied `empty-dir` profile, explicit child `--empty-dir`, or undecided-cwd fallback moves only the process cwd, to its directory under `~/.rimz/empty/`. The temp-unit owner and `RIMZ_SHARED` stay, since a child's unit comes from its parent's durable row and never from a process cwd. `RIMZ_WORKTREE_PATH` carries the recorded checkout for lane-aware commands, while provider argv, bubblewrap `--chdir`, hooks, and language-server leases use the process cwd.

### Paths a caller names

`crates/rimz/src/sandbox/view.rs::map_caller_path` turns a path named by a forwarded scoped caller into the host path a launch needs (`--root`, `--cwd`, subagent `--add-dir`, `--system-prompt-file`, `--append-system-prompt-file`, `--prompt-file`, fanout `prompt_file`, `agents resume` scope/worktree, absolute `message --worktree`, `loop add --root`, `loop run --cwd`, `packs install`). A relative path joins onto the caller's unmapped view cwd before mapping and canonicalization.

The mapping uses the `crates/rimz/src/sandbox/view.rs::CallerView` handed once from the wrapper to its host child at request entry (and never inherited by spawned children): the host directory of the temp unit the caller's view actually mounts (a parent's unit for a subagent) and the view's host-bound paths. Any path under a host-bound root stays untouched; any other `/tmp/...` or `/var/tmp/...` maps through `crates/rimz/src/sandbox/mod.rs::TmpView::host_path` into that mounted unit. `CallerView` also drives `crates/rimz/src/hook_drain/apply.rs::map_sandbox_paths`, so host-bound roots and env path mapping share one rule. Outside a forwarded host child, `map_caller_path` returns the path unchanged.

Launch records and pane placement use the host path. Only the scoped provider's `--chdir` goes back through the launched agent's `TmpView::agent_path`. `TmpView` holds this one mapping, the owner's unit to `/tmp` and back. A path RimZ reports to a reader is never spelled through it, save a subagent's own result file in the texts that subagent reads (its launch text, its result reminder, and its deadline texts).

A scoped child of a host parent gets the same `/tmp` reminder line as any child, so a bare `/tmp/x` in its report names the unit only as the child sees it. The host parent finds the file under the unit's host path.

### Lifecycle

A unit is separate from host `/tmp`, not hidden from the host. The state path stays reachable inside and outside the view, and host processes can read the directory. `rimz agents show` prints the agent's unit host path (its parent's for a child) when it exists. A unit is not a store record and carries no fsync guarantee.

| Event | What happens to the unit |
| --- | --- |
| Restart or molt, resumed or fresh | Kept: the agent keeps its handle, which names the unit. |
| Teardown, `rimz uninstall`, a plain session exit, soft reset | Kept. |
| Hard reset | The processes still inside the room's views end, then `tmp/` is deleted ([below](#hard-reset-ends-the-processes-inside-a-view)). |
| GC | Removed after the configurable temp-unit grace (default 1 day). A shared unit is kept while its parent or any launched child is live or has not ended ([store.md](./store.md#what-is-on-disk)). |
| Disk-pressure eviction | May reclaim an ended or rowless unit before the grace, never one with a live or open hold ([automatic sweeps](../reference/cli/maintenance.md#automatic-sweeps)). |

Team memory is a different mechanism, linked from the checkout into room state ([teams.md](./harness/teams.md#the-run-archive)).

### Hard reset ends the processes inside a view

Bubblewrap's `--die-with-parent` reaches only its direct child. A detached descendant of an agent survives the session kill with the unit still mounted at its `/tmp`, and it would refill the tree a hard reset is deleting. After teardown, `rimz reset --hard` therefore ends every holder that `mux::recovery::temp_unit_holders` selects: a process of the caller's uid, outside the caller's own ancestry, whose `/proc/<pid>/root/tmp` has the `(dev, ino)` of a unit directory under `tmp/`, or under the `tmp.reset/` an earlier failed reset left.

The match is the mount, never lineage or the workspace pin. A host-isolation agent's background process, and a process that left the view, are untouched, and a process whose root cannot be read is spared. The match takes in RimZ's own detached daemons that a scoped agent's `rimz` call spawned: a language-server broker and its server, a loop run, a notify handler. The scoped pin removed the saved `TMPDIR`, so such a daemon keeps `TMPDIR=/tmp` in the agent's mount namespace, where `/tmp` is the unit. It can be the writer that fails the reset, and a hard reset run from a host shell ends it. A broker ended this way leaves a registry entry that the next `registry::sweep` keeps while any lease holder lives and removes otherwise, and a replacement broker adopts the kept leases ([lsp.md § Lost rows and revival](./lsp.md#lost-rows-and-revival)).

Holders get the orphan sweep's SIGTERM, grace, SIGKILL, and exit barrier, and the reset enumerates again. A survivor refuses the reset before the store opens. Soft reset, attended auto-reset, `rimz uninstall`, and incompatible-room replacement skip this step.

## System SSH-config mirror

Bubblewrap's unprivileged user namespace maps only the caller's uid. Root-owned files consequently appear owned by the overflow uid, but OpenSSH requires every `Include` target, at any depth and in any `Host` or `Match` block, to be owned by root or the caller and not writable by group or others. The top-level system config is exempt; its usual `Include /etc/ssh/ssh_config.d/*.conf` otherwise fails with `Bad owner or permissions`. Fedora/RHEL nest another checked include: `50-redhat.conf` includes `/etc/crypto-policies/back-ends/openssh.config`. Mirroring the whole Include graph keeps system configuration available to SSH, git over SSH, and scp without overriding the user's SSH command or configuration.

`SandboxInputs.ssh_config_file` and `AccountViewInputs.ssh_config_file` supply the system config file to walk; `crates/rimz/src/harness/launch_plan.rs::compile` passes one constant (`SYSTEM_SSH_CONFIG`, `/etc/ssh/ssh_config`) and `StatePaths.ssh_config_copies_dir`, constructed as `cache/ssh-config` by the disk path module, to both `crates/rimz/src/sandbox/mod.rs::plan` and `crates/rimz/src/sandbox/mod.rs::plan_account_view`, which share `crates/rimz/src/sandbox/mod.rs::append_ssh_config_mirror`. Planning captures a snapshot without writing, and application (`sandbox::apply` and `sandbox::apply_account_view`) uses the same `PlannedCopy` publisher (`rewrite::apply`) as rewritten skills. The source path remains as supplied in `copies[].source` (or `AccountView.ssh_config_copy`). The root and each reached regular file get a copy, and each canonical file is visited once so cycles terminate. Only the rewritten root is bound, read-only at its canonical path, as the last mount. Its Include lines name cache copies rather than host includes: binding each included file would detach that file's mount whenever a package upgrade renamed a replacement over it.

The Include reader matches the first token in any case, separated from arguments by whitespace or `=`. The `shlex` crate splits the arguments on whitespace and honours single and double quotes, and each argument is globbed. Relative arguments resolve against the input root's directory (`/etc/ssh` in production), not the including file's directory. Every Include line is followed without evaluating `Host` or `Match`. A line whose arguments `shlex` cannot split, such as one with an unbalanced quote, keeps its bytes and is not followed. This reader does not reproduce OpenSSH's tokenizer byte for byte; escaped input paths are not supported.

Each Include line in every copy becomes one `Include` line, with matches in glob order per argument. Mirrored matches name their absolute cache paths; unmirrored matches keep their absolute host paths. Paths are double-quoted, with glob metacharacters escaped, `"` written as `\"`, and a backslash as four backslashes for SSH's tokenizer and glob expansion. An argument matching nothing is dropped. An argument starting with `~` is not globbed or mirrored and keeps its spelling, but it is quoted and escaped like every other path, so a glob in it (`~/.ssh/config.d/*`) matches only a literal `*` (a known defect). A line left with no paths becomes a comment holding the original line. Non-Include lines keep their bytes, and cycles remain cycles among the copies.

| Input or Include match | Mirror behaviour |
| --- | --- |
| Input absent, non-regular, unreadable, or reaching no mirrorable file | No copy or mount. |
| Argument matching nothing | No copy; drop from the rewritten line. |
| Argument starting with `~` | No copy; keep its spelling, quoted and glob-escaped. |
| Regular file | Copy its bytes with Include lines rewritten and mode `& !0o022`. |
| Symlink to a regular file | Copy its target's bytes and masked mode as a regular file, with Include lines rewritten. |
| Dangling symlink | No copy; keep its host path. |
| Directory, FIFO, socket, or device, including through a symlink | No copy or read; keep its host path. |
| Unreadable regular file | No copy; keep its host path; other readable entries remain. |

Copies live at `cache/ssh-config/<sha256>/`, shared by all launches in the room, outside the writable temp unit. Each filename hashes its source's canonical path, avoiding basename collisions across directories. The digest covers entry names, masked modes, and bytes rewritten against a fixed placeholder directory, in canonical-source order under the `ssh-config-v1` domain. This includes kept host paths, so a new dangling glob match changes the digest. The files are then rewritten against the final cache target. `rewrite::apply` ensures the private (`0700`) parent, builds a temporary sibling, and renames it into place. An existing target is reused. Both resets clear these cache-class copies, and GC never age-sweeps them. Their host paths remain writable, like skill-copy sources: the view is not containment.

Changes to included files reach an agent at its next launch or restart: a running view keeps its snapshot across in-place edits, package replacements, and new glob matches. The exception is the root system config itself. If a package or an admin tool renames a replacement over `/etc/ssh/ssh_config`, its bind detaches and SSH reads the host's root-owned includes again, failing with `Bad owner or permissions` until the agent restarts. Includes in the user's own `~/.ssh/config` are not walked. Skipped sources or entries add no launch warning or doctor row. For scoped launches, `rimz agents explain` lists the copy and one root mount without publishing them; for named mounted accounts at host or provider `sandbox` isolation, `explain` shows the mirror's `--ro-bind` in the wrapped argv without publishing the copy. Host and provider `sandbox` launches without a mounted-account bubblewrap view never build this mirror.

## Launch reminder

Every compiled launch names its temp unit and the room's shared dir in the Environment section of its launch reminder (`harness/launch_reminders.rs`, from `LaunchReminders.files`). The two lines follow the `lsp` bullet. A team's memory-file listing follows them where the reminder carries one:

> - tmp: /tmp (`$TMPDIR`): every temporary file you make. Your subagents share it; no other agent sees it.
> - shared: /home/you/.rimz/ws/room/shared (`$RIMZ_SHARED`): files a peer or teammate must read, in a `<task>/` subdirectory you name.

The value after `tmp:` is `/tmp` under scoped isolation and the unit's host path otherwise. The value after `shared:` is always the absolute host path. A launch whose unit belongs to its parent reads `You share it with your caller` in place of `Your subagents share it`. `shared/` is room-scoped, since every worktree of a repo collapses into one workspace, which is why the line asks for a task-named subdirectory. The reminder names no `out/` path, because every wait message and subagent report carries its own, and it makes no promise about deletion.

A harness keeps its own temp files under the `tmp:` value too. Claude Code reads `CLAUDE_CODE_TMPDIR`, which the launch sets beside `TMPDIR` on every platform, and puts its per-session directory, the scratchpad's parent, at `<unit>/claude-<uid>/<project>/<session>/` (observed on Claude Code 2.1.309).

Claude's routine-permission settings carry the same two directories as `additionalDirectories` and in their `autoMode.environment` text ([adapter_claude.md](./agents/adapter_claude.md)). The reminder's position among the sections, and the providers that receive it, are owned by [fleet.md](./harness/fleet.md#launch-reminders).

## Toolchain homes

The view neither pins nor binds `CARGO_HOME` or `RUSTUP_HOME`. The agent keeps the host `HOME`, so the root bind shows the host toolchain at its host paths: an exported `CARGO_HOME` and `RUSTUP_HOME`, or `~/.cargo` and `~/.rustup` when they are unset. Both stay read-write on purpose. Cargo writes its registry, git checkouts, and installed binaries under `CARGO_HOME` during a build, and rustup writes toolchains and components under `RUSTUP_HOME` when it installs them. A scoped agent can therefore modify the host toolchain, as it can any other host file it can write.

An exported `CARGO_HOME` or `RUSTUP_HOME` below host `/tmp` is not itself a [reachable host path](#reachable-host-paths) candidate. The temp unit hides it unless a rebound candidate such as `HOME` or the worktree contains it. A default `~/.cargo` under a rebound `HOME` stays visible.

A compiler cache wrapper crosses views. Every sccache client forwards compiles to one server over its socket (`SCCACHE_SERVER_UDS`, or TCP port 4226), which the view shares with the host because `/run/user` is not rebound and the network is not unshared. A server-side compile runs rustc in the mount namespace of whichever process spawned the server. A scoped pane's `/tmp` paths then resolve against another view, or against a temp unit that is already gone, and the build fails with `error writing dependencies ... No such file or directory` or exit status 254.

The view therefore pins `SCCACHE_CLIENT_SIDE=1` ([environment pins](#environment-pins)). sccache 0.17 or later then runs rustc inside the client, in the pane's own view, and uses the shared server only for cache storage, so every view still shares one cache. Three conditions bring the failure back: an older sccache, which ignores the key, and a set `SCCACHE_ERROR_LOG` or a configured distributed-compilation scheduler, either of which turns client-side mode off. A client reuses a server that is already running, and a pre-0.17 server does not understand the client-side storage handshake, so run `sccache --stop-server` once after upgrading.

Host launches are not pinned, so a host shell's server-side compile can still land on a server a scoped pane spawned. Set `client_side_mode = true` in the sccache config, or export `SCCACHE_CLIENT_SIDE=1` machine-wide, to close that too. To reproduce the failure, build a fresh crate under `/tmp` with `CARGO_INCREMENTAL=0`, so that every compile goes through sccache.

## Profile skill views

A profile `skills` list decides which user skills the model may invoke on its own. Scoped isolation applies a filesystem view, and host and sandbox isolation use a provider switch where one exists. Config parsing rejects duplicate and invalid names at every level.

### What a list means

`skills = ["merge", "review"]` lists bare skill names, and listed skills stay model-callable. In the scoped view, unlisted skills that RimZ can prepare stay visible but become user-invoked only, and `skills = []` makes every available skill user-invoked only. On the host, the provider switch decides ([host mode](#host-mode)).

An omitted list inherits the parent profile's, and a child's list replaces its parent's instead of extending it. Once a profile in the chain configures a list, no descendant can return to unconfigured behaviour. When no profile in the chain configures one, invocation behaviour is native, except that a launched subagent withholds `rimz-subagents`, `rimz-agents`, and `rimz-teams`, and a profile with `subagents = []` withholds `rimz-subagents`, wherever skill restrictions are supported ([child policy](./harness/subagents.md#children-cannot-delegate-again)) and a launch that registers RimZ's MCP tools withholds the skill of each served capability ([host mode](#host-mode)).

Listing a skill never lifts a native user-only marker. In the scoped view, listed skills are bound with their host metadata unparsed, so an author's own invocation restrictions still apply.

### Host mode

Claude uses one `--settings` value with `skillOverrides[<directory name>] = "user-invocable-only"` for unlisted skills, so explicit `/skill` invocation stays available. Codex uses `-c skills.config=[{name="<frontmatter name>",enabled=false},…]`, falling back to the directory name when the frontmatter has no name, and hides unlisted skills completely, explicit `$skill` invocation included. Other providers and plugins warn that the list is unenforced, then run unrestricted, except that a listed skill found only in a project folder the provider does not read refuses the launch. The warning appears before the provider starts, in `explain`, and in `validate` for host definitions.

`crates/rimz/src/harness/launch.rs::ExecRequest::settle_seat_skills` first settles an optional seat-added `rimz-message` (`seat_consensus_skill`) against the launch's kind, effective environment (login plus trusted project `[[agents]]` env and definition `env`, with named-login overrides winning), and skill inventory, dropping it silently when missing, unreadable, conflicting, or user-only. `crates/rimz/src/harness/launch.rs::ExecRequest::launch_skills` then derives the launch selection without changing the profile's stored list. It drops the excluded names of `crates/rimz/src/harness/launch_reminders.rs::LaunchReminders::withheld_skills`, which are also carried into `crates/rimz/src/agents/skills.rs::HostSkills::apply` and the scoped `SkillInputs`: the skill of each capability the launch is denied (`crates/rimz/src/harness/launch_reminders.rs::LaunchReminders::denied_capabilities`: `rimz-subagents`, `rimz-agents`, and `rimz-teams` on a subagent child, `rimz-subagents` on a profile with `subagents = []`, `rimz-ask` on a launched subagent or a team seat other than its leader), and `crates/rimz/src/harness/launch_reminders.rs::LaunchReminders::hidden_skills`, the skill named after each capability whose MCP tools the launch serves, on a scoped launch or a kind whose host has `HostSkills::Switch`: the server is handed over and no launch argument switches it off (`LaunchCapability::rimz_server_switched_off`, which Codex reads from its `-c` overrides and Pi from `--no-mcp`, `--no-extensions`, or `-ne`) ([mcp.md](./mcp.md)), Antigravity's plugin server included ([adapter_antigravity.md](./agents/adapter_antigravity.md#mcp-servers)). An explicit list also drops those names, and a launch with no list keeps `None`. The same selection feeds listed-skill permission grants, so a profile list does not add a grant for an excluded skill. Routine permission grants do not lift its invocation restriction. An unconfigured host launch emits a switch only when an excluded skill is installed, and on Codex that switch replaces any `skills.config` override in the profile's arguments. Without a provider switch it emits no unenforced-list warning, and an unavailable optional host view keeps native discovery with a debug diagnostic. Only the profile's own list, or a RimZ grant (`crates/rimz/src/harness/launch.rs::ExecRequest::skill_grant`, from which each enforcer withholds the skill it enumerates of each capability the grant leaves out, through `crates/rimz/src/agents/skills.rs::launch_callable`), makes enforcement required. Under a grant a skill root that cannot be read fails the launch, a kind with no skill root plans as with no grant, and a scoped kind that cannot mark skills user-only refuses (`SandboxErr::GrantNeedsView`) only when its inventory holds the skill of a capability the grant leaves out, and refuses a skill the launch withholds (`SandboxErr::ManualSkillsUnsupported`, a non-leader team seat's `rimz-ask`) only when its inventory holds that skill.

`crates/rimz/src/agents/skills.rs::enumerate` reads the launch environment's provider skill root, then one project folder, then the library, then installed packs through `crates/rimz/src/agents/skills.rs::SkillChain`. RimZ-owned provider-root links are skipped, foreign links retain provider priority, and broken provider links are skipped. In a project folder every link is the project's own skill, wherever it points; a project folder that is the provider root is read as that root alone, and no project folder supplies a `rimz-*` name, so RimZ's own skills, the reminder inventory, Claude's routine `Skill(<name>)` grants for them (`ClaudeAdapter::configure_launch_settings`), and the seat `rimz-message` settle (`crates/rimz/src/agents/skills.rs::is_model_callable_on_disk`) come from the provider root and the chain only. `crates/rimz/src/agents/skills.rs::launch_inventory` is the launch's order: the kind's native project folder on the host; in a scoped view the tier, then the chain, then the kind's native folder below every copy the view holds. The library hides same-named pack skills, even when its entry is a dangling symlink; that unavailable skill fails only if listed. Otherwise multiple non-excluded pack claims conflict. Definition loading and validation share this enumeration and the native marker check only where the list is enforced: scoped-resolved definitions of any kind, and host definitions with `HostSkills::Switch`. Resolution uses the inherited definition isolation default before machine policy. Host definitions without a switch check only that a listed name is not found solely in a project folder the kind does not read, reading only the listed names, and skip marker checks; read-only callers inside a mount view (`crates/rimz/src/config/agents.rs::Isolation::in_mount_view`) skip definition checks altogether, while launch-bearing commands, `validate`, `explain`, and `packs` forward to the host wrapper and run full host checks.

A listed name missing from that inventory refuses a switch-provider launch and lists the searched roots, which are the roots the kind reads (the provider root, its native project folder, and the chain); a conflicted pack name reports the conflict, and a listed name whose winning copy its author marks user-only refuses with `SkillErr::UserOnly`. When two directories share one provider key, their policies must agree, or the launch refuses instead of disabling a listed skill. Entry-point preflights supply runtime paths when the resolved isolation is host, and run the same skill resolution and settings rendering as the exec wrapper before launch allocation or pane mutation. The host gate carries the artifact paths it needs, and default reminders do not imply host isolation. Preflight only plans settings artifacts and leaves the writes to launch-plan apply. A scoped preflight resolves each listed name in `launch_inventory` and refuses a missing, conflicted, or author-marked user-only name with the view's own error, prefixed with the profile, before any pane, worktree, or run record exists. Every entry point that compiles the agent's own request runs it on the host (pane-requested launches forward over `RIMZ_HOST_RELAY` first): fresh and cohort launches (`crates/rimz/src/launcher/mod.rs::check_cell`), supervised preparation, fork, and restart, molt, and child resume before the old pane is replaced or resumed. Lane and single-session resume preflight each kind with a bare request and rebirth compiles nothing ahead of the wrapper, so they leave a resumed agent's list to the exec wrapper. Every preflight reads the project skills of the checkout the agent will run in (`crates/rimz/src/harness/launch.rs::PreflightCheckout`): an existing `-w` worktree's, and none for a worktree the launch creates after its preflight, which leaves its listed names to the exec wrapper's compile.

Claude keeps the last user `--settings` value, parsing inline JSON or a JSONC file relative to the provider's working directory. It preserves unrelated keys and listed-skill overrides and overlays the unlisted entries. When the user supplies settings, the single flag points to a content-addressed JSON file under `RuntimePaths::prompt_dir`, which launch-plan apply in the exec wrapper writes at mode `0600` in a directory enforced at `0700`. Compilation, `explain` included, only plans the file, and settings contents never enter provider or wrapped argv. Without user settings, the skill-only object stays inline. Unreadable or invalid settings refuse the launch.

Codex replaces CLI `-c` or `--config` overrides for `skills.config`. Entries from `[[skills.config]]` in the user's `config.toml` stay in effect, merged by Codex.

When a profile list is configured, directory names it cannot name, such as `odd name`, are still enumerated and always unlisted. Claude uses the raw directory name for their switch keys, and Codex still prefers the frontmatter name.

Neither provider has a wildcard, so skills installed after launch stay callable until restart. The switch enumerates the provider root, then the kind's native project folder under the launch checkout, then the library and packs, first copy winning. That is RimZ's order, not the provider's: host links put library and pack skills in the provider root, and Claude, Amp, OMP, and Qoder load that copy over a project skill of the same name, while Codex lists both and its name selector covers both (each adapter reference has the provider's precedence). The checkout is the Git checkout enclosing the launch directory (a linked worktree's own), else that directory, and none under the empty-dir root. The native project folder is `<checkout>/.agents/skills` for a kind that reads it, and for Claude `<checkout>/.claude/skills`, or the main checkout's when a linked worktree of a non-bare repository has none (`crates/rimz/src/agents/skills.rs::ProjectTier::native_folder`). Codex's `$CODEX_HOME/skills` and other native roots outside that inventory keep native behaviour. Host skill files are never rewritten, nothing is written under the checkout, and project skills are never linked into the provider root.

A listed name whose only copy sits in `<checkout>/.agents/skills`, on a kind that does not read that folder (Claude, Kiro, Qoder, Hermes, plugins), refuses the host launch with `SkillErr::ProjectOnly`, switch or not. The fix names `<checkout>/<own folder>/<name>`, where a symlink to the project copy works, then scoped isolation for a kind with a user-only marker, then removing the name. On a kind without a switch only the listed names are read, so an unrelated unreadable skill never fails the launch, and a listed name no root holds stays unenforced.

### Skill roots and user-only markers

Each scoped launch overlays at most one user skill root, declared by the adapter's `skills_home`, and marks skills user-only with the adapter's `manual_skill`. Both appear in `agents/conformance.rs`.

| Provider | Skill root (`skills_home`) | User-only marker (`manual_skill`) |
| --- | --- | --- |
| Claude | First non-empty `CLAUDE_CONFIG_DIR` entry (default `$HOME/.claude`), plus `/skills` | `Frontmatter` |
| Qwen | `QWEN_HOME` (default `$HOME/.qwen`), plus `/skills` | `Frontmatter` |
| Qoder | `QODER_CONFIG_DIR` (default `$HOME/.qoder`), plus `/skills` | `Frontmatter` |
| OMP | `$HOME/.omp/agent/skills` | `Frontmatter` |
| Codex | `$HOME/.agents/skills` | `OpenAiPolicy` |
| Copilot, Droid, Kimi, Pi | `$HOME/.agents/skills` | `Frontmatter` |
| Kiro | `KIRO_HOME` (default `$HOME/.kiro`), plus `/skills` | `Unsupported` |
| Hermes | `HERMES_HOME` (default `$HOME/.hermes`), plus `/skills` | `Unsupported` |
| Muse | `$XDG_CONFIG_HOME/muse/skills` (default `$HOME/.config/muse/skills`) | `Unsupported` |
| Antigravity | `$HOME/.gemini/config/skills` | `Frontmatter` |
| Amp, OpenCode, Grok | `$HOME/.agents/skills` | `Unsupported` |
| MiniMax | None | `Unsupported` |
| DeepSeek | None | `Unsupported` |
| Plugins | None | `Unsupported` |

A provider marked `Unsupported`, or without a root, refuses every configured list under scoped isolation, whatever skills are installed. `Frontmatter` writes `disable-model-invocation: true` into `SKILL.md` frontmatter. `OpenAiPolicy` writes `policy.allow_implicit_invocation: false` into `agents/openai.yaml`.

The RimZ skill library at `agents_home()/skills` (by default `~/.rimz/skills/`) and installed pack skills merge below the provider's own entries. `RIMZ_HOME` relocates the home; `RIMZ_AGENTS_HOME` overrides it for the definition trees, library, and `packs/` together. Host-mode links into the library or packs are RimZ-owned and skipped as provider claims, so a stale link cannot revive an excluded skill or outrank a new library override. The planner retains an owned link only when it matches the current winner. Codex's `$CODEX_HOME/skills`, and Antigravity's `~/.gemini/antigravity-cli/skills`, `~/.gemini/skills`, and plugin `skills/` roots are outside the view and keep their native behaviour ([adapter_antigravity.md](./agents/adapter_antigravity.md#skills)).

The checkout's project tier, `<checkout>/.agents/skills` (checkout as in [host mode](#host-mode)), takes part with no trust gate, an untrusted project included. For a kind that does not read that folder itself (`ProjectSkills` other than `Native`, declared per adapter and pinned in `agents/conformance.rs`), the view merges its skills below the provider's own entries and above the library and packs, so an unlisted project skill gets the same user-only copy a library skill gets. For a kind that reads it, the folder stays native and the view drops the library and pack copies a project skill shadows. Either way the checkout's `.agents` stays a read-only mount (`protected_paths`), never overlaid or hidden. A project skill the kind reads natively (the tier for a native reader, Claude's `.claude/skills`, Kiro's `.kiro/skills`, Qoder's `.qoder/skills`) is beyond the view's rewrite, so one that a list, grant, or withheld set would make user-only stays model-callable, and the scoped launch warns `ProjectSkillsUngoverned` naming them and the fix. The warning skips a copy its author already marks user-only, and on a kind whose user root outranks its project folder (`ProjectSkills::Own` with `user_first`: Claude, Qoder) a name the view holds. A listed name found only in that native folder resolves, `rimz-*` aside: neither the merged tier nor the native folder supplies one, and the tier is skipped when it is the provider root itself. A listed name whose winning copy its author marks user-only refuses with `SkillErr::UserOnly`. The chain and exclusions are documented in [configuration](../guide/configuration.md#skills) and [packs](../reference/cli/packs.md).

Definition validation (`crates/rimz/src/config/definitions/agent.rs::skill_policy`) resolves each listed skill in the order the launch would, from the check's working directory, and checks the marker on the winning copy. Config load has no working directory, so a name no root holds passes and the launch decides it from its own checkout; a broken entry of that name (a dangling link, a directory without `SKILL.md`) still fails there, even where a project copy would win, except a RimZ-owned link or a broken link in the provider root, which discovery skips. `rimz agents validate` checks from its current directory. It shares `agents::skills` discovery, not `sandbox::skills::plan`, since `config` sits below `sandbox`. A named account's login home is checked when that account launches.

### Building the view

`crates/rimz/src/sandbox/skills.rs::plan_view` enumerates the provider root, the checkout's project tier, and the RimZ skill chain on the host, before any overlay hides them. A skill is a directory that contains `SKILL.md`. Other provider-owned entries, such as `_shared`, `AGENTS.md`, and `CLAUDE.md`, are carried into the view without copying or rewriting; non-skill library and pack entries are not. Broken provider symlinks are skipped with a debug log.

The view preserves the provider root's shape:

- The tmpfs covers the resolved root, since the root itself may be a symlink. A root that does not exist can be created empty on the host when bubblewrap mounts over it.
- A foreign symlink in the provider root, or an owned link matching the chain's current winner, is recreated with its literal target, so a skill script that resolves its own path still reaches its canonical parent and shared sibling modules. Its target is resolved before the overlay hides it.
- Every other selected entry, including library and pack skills without a matching owned link, is a read-only bind. A preserved symlink's canonical target is shadowed only when that skill needs a rewritten copy.

Unlisted skills are rewritten once per canonical directory. The copy of a project skill keeps only what lies inside its directory: a link out of it (`data -> /usr/share`) is left out of the copy with a debug log. A provider-root entry binds its rewritten copy directly. A skill reached through a preserved symlink instead gets one read-only shadow of the copy at its canonical path, which can lie outside the declared skill root. Aliases that resolve to the same skill directory must be all listed or all unlisted. A mix refuses the launch with `ConflictingSkillAliases`, naming both and the fix.

A view exists only when it changes something. With no chain entries to add, stale owned links to hide, or copies to make, there is no tmpfs and no snapshot of the host directory. A provider root holding exactly the chain's owned links needs no view. A scoped launch with no configured list still builds a view when the chain adds a library or pack skill the provider root does not link, so those skills reach the provider with native invocation. Without a configured list, only a launched child's exclusion of the skills that launch agents can require a user-only rewrite; all other skills keep native invocation. No root, an unsupported marker, or an unavailable optional view keeps native discovery without a new refusal. The scoped planner never rewrites or removes host skill files or symlinks.

### The user-only rewrite

The rewrite edits a full directory copy line by line and never touches the host source. `Frontmatter` sets the key in `SKILL.md` frontmatter, prepends a frontmatter block when the file has none, and leaves the document body untouched. `OpenAiPolicy` sets the key under `policy` in `agents/openai.yaml`, creating the file and its `agents/` directory when absent.

Both rewrites accept a limited YAML subset:

- block mappings and block sequences, without anchors, aliases, tags, or explicit `?` keys
- a flow collection (`[...]`, `{...}`) as a value, only when it opens and closes on one line with no anchor, alias, or tag
- quoted values on one line, with block scalars for multiline text
- one top-level indentation, in spaces, and spaces for the mapping that receives the key

Metadata outside the subset makes the skill unpreparable, and [omissions and refusals](#omissions-and-refusals) decide what happens to it. An unlisted skill is never bound unrewritten with implicit invocation still enabled. Tabs are checked only in those two indentations, so a tab-indented line nested deeper passes.

### Rewritten skill copies

Rewritten skills for every launch live in `cache/skills/<sha256>/` (`StatePaths.skills_dir`), shared by the room. Both resets clear it, and GC never age-sweeps the `cache/` class. Copies sit outside the writable temp unit and are bound read-only at the skill destinations.

`rewrite::digest` hashes the rewrite kind and, for each entry below the skill directory, its relative path, mode, file-or-directory flag, and source bytes, before the rewrite. A change to any of those produces a new copy. A change to the skill directory's own mode, to timestamps, or to a broken symlink inside it does not. A symlink inside the skill that resolves is copied as the file or directory it names. `rewrite::apply` builds a copy in a temporary sibling and renames it into place. Copied directories get at least mode `0700`. A target that already exists is kept, which deduplicates concurrent launches. `cache/skills/` is created only when a copy is needed.

Copies deduplicate across the room. Per-handle `owned/agents/<handle>/skills/` folders left by older versions drain through [owned GC](./store.md#garbage-collection). Storage reports count copies under the workspace state root.

### Omissions and refusals

Whether a problem refuses the launch or drops one skill depends on whether a list is configured and what failed.

| Situation | Result |
| --- | --- |
| No list configured, and the view cannot be built (an unreadable root, an undecodable entry name) | Native discovery unchanged, with a debug diagnostic only. |
| List configured, and the provider has no skill root or an `Unsupported` marker | Launch refused (`SkillsNeedRoot`, `ManualSkillsUnsupported`). |
| List configured, and a listed name is absent from the provider root, the project tier, the library, and packs | Launch refused (`UnknownSkill`, naming the searched roots). |
| List configured, and a listed name has conflicting pack claims with no higher-tier winner | Launch refused with the conflict and its fixes. |
| List configured, and aliases of one skill disagree | Launch refused (`ConflictingSkillAliases`). |
| A pack skill cannot be read | That pack's skills are withheld and its problem reaches validation, room entry, doctor, and pack inspection. Other packs and the library remain available; excluded and overridden copies are not read. |
| Host link planning encounters an unreadable library skill entry | Entry skipped, but its name still hides pack copies. Planning continues with the readable entries. |
| List configured, and listing the provider root or home library fails, or a provider or library entry cannot be resolved, such as a symlink loop (a broken symlink is skipped instead) | Launch refused with the read error. |
| List configured, and writing under `skills_dir` fails | Launch refused. |
| List configured, and an unlisted skill has an unreadable file or directory, a directory symlink cycle inside it, a non-file entry, or unsupported metadata | Skill omitted from this launch, and the others proceed. |

An omitted skill is hidden at its discovery path by the tmpfs. `SandboxPlan.skipped` carries a `SkippedSkill` for it, and the exec wrapper prints each one to the pane's stderr before the provider starts, as `rimz: starting without skill "<name>": RimZ cannot …`, naming the source path and the reason. The installed skill is untouched, and the remaining skills keep their invocation restrictions.

## Tests

Unit tests in `sandbox/mod.rs` and `sandbox/rewrite.rs` cover parsing, rewriting, and argv lowering, and those in `sandbox/bind_guard/linux.rs` cover event selection, the remount flags, and retargeting a dead pointed pid. Filesystem and real-bubblewrap tests live in `crates/rimz/tests/integration/sandbox.rs`, and room messaging and supervised handoff through a view live in the journey tier (`crates/rimz/tests/integration/journey/sandbox.rs`).

Every real-bubblewrap test self-skips when `sandbox::preflight` fails, with a reason starting `bubblewrap unusable:`. `.config/allowed-test-skips.txt` admits that reason because the CI container denies the user namespace. A property of the view itself is therefore proven only on a local non-root run, so a change that relies on one also gets a bubblewrap-free test of `plan` and `apply` (the `sandbox_ssh_config_captures_regular_targets_without_writes` shape). The SSH-mirror tests that run real `ssh` also skip when it is not on `PATH`.

A named mounted account's view at host or sandbox isolation is rendered inside `crates/rimz/src/harness/launch_plan.rs::compile`, which probes bubblewrap first, so a `compile` test of that view runs only where the probe passes; test what the view binds at `crates/rimz/src/sandbox/mod.rs::plan_account_view` (and `crates/rimz/src/sandbox/mod.rs::apply_account_view`), against a fixture SSH config, as the `sandbox::plan` mirror tests do.

A change to which paths a mount plan binds tests each entry kind in `crates/rimz/tests/integration/sandbox.rs`: a plain file, a directory, a symlink, a missing path, a `.git` file pointing elsewhere, and a linked worktree. A change to the SSH-config mirror covers a regular file, a symlink, a dangling symlink, a directory, a FIFO, a missing source, and a source root that is not a regular file.
