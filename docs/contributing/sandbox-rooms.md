# Sandbox rooms

A sandbox room is a disposable RimZ room built from your checkout. `cargo xtask sandbox room` starts it on a private tmux or Zellij server under a scratch root, prints a room card of ready-made commands, and holds it until a timer runs out. The room has its own `HOME`, `RIMZ_HOME`, and XDG roots, so it never touches your real rooms or multiplexer servers, and its stub provider holds no login. It is not a security boundary: your files and other environment variables stay reachable from inside it. Use one for any live check of a change: the [sidebar live check](./sidebar-live-check.md) is the most common, and hooks, loops, workflows, and hibernation are checked the same way. [probes.md](./probes.md) covers checks you build by hand without a room.

## Hold a room

The room verb is Linux-only. From an agent's tool-sandboxed shell, run every command on this page unsandboxed (escalated): inside the tool sandbox the build cannot reach the target directory, and tmux socket connects fail with `Operation not permitted`.

1. Build the testkit binary from the checkout root:

   ```sh
   cargo build -p rimz --bin rimz --features testkit
   ```

   With no binary at `target/debug/rimz`, `sandbox room` refuses with `development rimz missing`. A build without `--features testkit` fails the room's testkit preflight instead.

2. Hold the room:

   ```sh
   env -u NO_COLOR cargo xtask sandbox room --mux tmux
   ```

   `env -u NO_COLOR` keeps colours and the sidebar's pixel graphics when your shell exports `NO_COLOR`. Use `--mux zellij` for the other backend.

The room takes one to two minutes to start. The command then prints the room card and holds the room for 30 minutes. Pass `--for 45m` for another length, or `--for off` to hold it until you stop it. The command must keep running while you work in the room, so an agent starts it as a background command and reads the card from that command's output. Note the PID of the command you started: you stop the room by it. `RIMZ_BIN` names another `rimz` binary to run in place of `target/debug/rimz`.

Every held room has the same contents:

- a Git repository at `<root>/home/room`, the room's project
- the team `forge` launched on the worktree `<root>/home/room-worktrees/probe`, with `@coder#probe` and `@reviewer#probe`
- a board on the `Build` stage, owned by `coder`
- three tabs, each with a sidebar: `dashboard`, a shell tab, and `#probe` (the team); when `codex` is on `PATH`, a `rimzd` daemons tab opens at birth between the shell tab and `#probe`
- one terminal client, 200 columns by 50 rows, attached from a detached tmux session named `room-client` on the sandbox's own tmux server. To watch the room yourself, run `target/debug/xtask sandbox in "$ROOT" -- tmux attach -t room-client` in a terminal.
- a state directory at `$ROOT/home/.rimz/ws/<session>/`, which holds `audit/` and `log/`, and a runtime directory at `$ROOT/runtime/rimz/ws/<session>/`, which holds `live/` and `lanes/`, with `<session>` the card's `Session:` value
- a stub `claude` (`xtask/assets/sandbox-room/claude`) in place of the real provider: it answers `--version`, reports a `SessionStart` on `--resume <id>`, and never takes a turn; a copy of it shows another provider's card ([Act as an agent](#act-as-an-agent))

A room that fails to start keeps its sandbox root at the path the error prints, with the startup error in `<root>/kept`. Its servers and processes are already stopped. Remove the root with the printed `rm -rf` command when you are done reading it.

## Read the room card

The room card has one block per sidebar and one per agent. A tmux card reads like this (paths shortened):

```text
Sandbox root: /tmp/rimz-sandbox-AcUCxg
Mux: tmux  Session: room-6e59
Worktree: /tmp/rimz-sandbox-AcUCxg/home/room-worktrees/probe
Sidebar: tmux:%3  Tab: dashboard
  Look: target/debug/xtask sandbox in '/tmp/rimz-sandbox-AcUCxg' -- '…/target/debug/rimz' '--tmux' 'pane' 'focus' 'tmux:%3'
  Capture: target/debug/xtask sandbox in '/tmp/rimz-sandbox-AcUCxg' -- '…/target/debug/rimz' --tmux pane capture 'tmux:%3'
  Click: target/debug/xtask sandbox in '/tmp/rimz-sandbox-AcUCxg' -- '…/target/debug/rimz' --tmux sidebar click 'tmux:%3' 2 "${ROOM_ROW:?set ROOM_ROW to the 0-based pipeline row from a fresh capture}"
…
Role: @coder#probe  tmux:%6  pid 3452131
  As: target/debug/xtask sandbox in '/tmp/rimz-sandbox-AcUCxg' --as '@coder#probe' -- '…/target/debug/rimz' --tmux
…
Stage: Build  Owner: coder
Flip: target/debug/xtask sandbox in '/tmp/rimz-sandbox-AcUCxg' -- '…/target/debug/rimz' --tmux teams flip Review 'live check' --team forge
Focus: target/debug/xtask sandbox in '/tmp/rimz-sandbox-AcUCxg' -- tmux -S '/tmp/rimz-sandbox-AcUCxg/runtime/rimz/tmux/server' display -p '#{pane_id}'
Run a sidebar's Look first, then capture or click it: an unwatched sidebar can hold a stale frame.
```

| Line | What it gives you |
| --- | --- |
| `Sandbox root` | The scratch root. The room's homes, worktree, state, and sockets sit under it. |
| `Worktree` | The team's checkout, and the directory `sandbox in` runs in by default. |
| `Sidebar` | One sidebar pane and its tab. A tab can carry more than one sidebar, so address a sidebar by its pane id. |
| `Look` | Brings the sidebar's tab into the client's view: `pane focus` on tmux, `zellij action go-to-tab` on Zellij. |
| `Capture` | Prints the sidebar's current frame. Add `--ansi` to keep colours. |
| `Click` | Sends a click at column 2 of the sidebar row in `ROOM_ROW`, counted from zero. `sidebar click` is testkit-only: it goes through the host's room socket, so it tests hit testing and focus routing but skips terminal input. |
| `Role`, `As` | An agent's pane and the pid of that pane's process (`-` when the multiplexer reports none), and a prefix that runs a RimZ command as that agent. |
| `Stage`, `Flip` | The board's stage and owner, and a command that moves it to `Review`. |
| `Focus` | Reads which pane has focus from the multiplexer. Use it, not `rimz pane list`, which reports no focus on Zellij. On Zellij it lists every pane, and `is_focused` is per tab ([zellij-reference.md](../externals/mux-adapter/zellij-reference.md#types)), so it proves focus inside a tab, not which tab the client views. `zellij --session <session> action list-clients` names the pane the client views, and `go-to-tab-name <tab>` in its place moves the client, which [a focus sent from outside a pane does not do](./sidebar-live-check.md#the-check-sequence). |

A Zellij card prints pane ids as `zellij:terminal_<n>` and `--zellij` in place of `--tmux`. Its Look runs `zellij --session <session> action go-to-tab <n>`, and its Focus runs `zellij --session <session> action list-panes -a -j`.

Paste commands from your own room card, since the root, pane ids, and binary path differ per room. The room card spells the verb `target/debug/xtask` because the held `cargo xtask` owns Cargo's lock for as long as it runs: a second `cargo xtask` waits for the room to end.

## Run a command in the room

```text
target/debug/xtask sandbox in <root> [--cwd <dir>] [--as <@handle> | --as-ancestor <@handle>] [--] <command>
```

`sandbox in` runs one command with the room's `HOME`, `RIMZ_HOME`, and XDG roots. It starts in the room card's Worktree. A plain `rimz agents list` run there covers only that lane. To list an agent launched with another `-w`, add `-w <lane>` or `--all` to `agents list`, or point `--cwd` at that agent's worktree. Pass `--cwd "$ROOT/home/room"` to run in the room's project, which you also need once a check removes the worktree. The command's `PATH` starts with the stub directory, `$ROOT/home/bin`, then the directory of the room's `rimz`. A relative program path that contains `/` resolves from your checkout. A path inside `env` or `sh -c` resolves in that command instead, so pass the RimZ binary there by absolute path.

The environment drops your Zellij and tmux session keys and every ambient `RIMZ_*` variable, so a switch set in your shell never reaches the room, and drops `INVOCATION_ID` because it replaces `XDG_RUNTIME_DIR` with the room's runtime directory. Write room settings into the room's home instead ([Set up the room](#set-up-the-room-for-a-check)). Without `--as`, `sandbox in` also omits the room's identity pin (`RIMZ_WORKSPACE_ID` and `RIMZ_PROJECT_ROOT`), while `--as <@handle>` copies the agent's session keys including that pin. To check what a pane-side helper does from a directory outside the worktree without `--as`, pass `env RIMZ_WORKSPACE_ID="$WORKSPACE_ID" RIMZ_PROJECT_ROOT="$ROOT/home/room"` inside the sandboxed command (with `WORKSPACE_ID` from `room.json` below).

A command that exits nonzero makes `sandbox in` exit 1 and print `sandboxed command ... exited with ...`. To check an exit code, record it inside the sandbox: `-- sh -c '<command>; echo $? > <file>'`.

Two shell functions save typing for the rest of a check. Keep them as functions: zsh does not split an unquoted variable into words, so a prefix held in a variable fails as one unknown command.

```sh
ROOT=/tmp/rimz-sandbox-AcUCxg   # the room card's Sandbox root
BIN=$(jq -r .binary "$ROOT/room.json")
MUX=$(jq -r .mux "$ROOT/room.json")
SESSION=$(jq -r .session "$ROOT/room.json")
WORKSPACE_ID=$(jq -r .workspace_id "$ROOT/room.json")
STATE="$ROOT/home/.rimz/ws/$SESSION"
rz() { target/debug/xtask sandbox in "$ROOT" -- "$BIN" "--$MUX" "$@"; }
a() { target/debug/xtask sandbox in "$ROOT" --as '@coder#probe' -- "$BIN" "--$MUX" "$@"; }
```

`rz` runs RimZ as a user shell in the room, and `a` runs it as `@coder#probe`. `STATE` is the room's state directory.

## Act as an agent

A command that acts for its calling agent, such as starting a shell or launching a subagent, refuses from plain `sandbox in`:

```console
$ rz shell -- true
error: arming a shell is only available to an agent RimZ can identify; run this command from an agent pane
```

`--as <@handle>` copies that agent's session keys into the command's environment and sets `RIMZ_AGENT_PID` to the stub, so hooks it feeds are attributed to the agent. Use a qualified handle (`@coder#probe`) when the short form is ambiguous. A feed under `--as` with a session id the agent does not own moves the agent onto that session, so time or probe a feed from a plain `sandbox in` shell instead. `--as-ancestor <@handle>` is meant to run the command as a child of the stub with no agent keys, to exercise caller detection by process ancestry. It refuses with `agent pid <pid> has no serving seat`, because the stub creates its seat in its own temporary directory and `sandbox in` looks for it under `<root>/tmp`.

The stub never starts a fresh provider session, so the agent stays provisional until you feed one. A shell or a watch arms either way. Feed a session with [`scripts/live-check/feed-claude-turn.sh`](../../scripts/live-check/feed-claude-turn.sh). With no steps after the handle, it sends one finished turn: `SessionStart`, `UserPromptSubmit`, a statusline with a context reading, and `Stop`. The room applies a hook a moment after the feed returns:

```console
$ scripts/live-check/feed-claude-turn.sh "$ROOT" '@coder#probe'
session 799e5bee-31eb-4b8d-9db8-565b9a54398b
$ a shell -- true
armed shell-noble-canyon: shell: true → @coder#probe (check-in 20m)
@coder#probe (@fit-thicket) · 1 shell
  shell-noble-canyon  starting  true
```

That shell is a real one: its outcome comes back to the agent as a message, and a pending shell or watch shows on the card. Run `a shell cancel <name>` or `a watch cancel <name>` before a check that reads the card's shape. The script's header lists its other steps: `start` alone registers a session without a turn, `window` gives the meter a window size without a reading, and `compact=N` feeds a finished compaction that leaves `N` tokens. Set `SESSION` to feed more steps into the same session later. A SessionStart alone leaves the card in its fresh state, with no subagents or waits line. Feed a whole turn before you check either.

Read the messages the agent received with `a message list --system` (waits and signals are system traffic and stay hidden without `--system`; add `--limit 0` to show all rows) and `a message show <id>` for the full text and delivery timeline. A delivered prompt reads `sent` when RimZ types it into the pane and ends `timed_out` once reconciliation runs out of unconfirmed retries, because the stub never starts a turn to acknowledge it.

Other agent states take a hand-fed hook through `a hooks feed --source claude`:

- To raise an ask, feed a `PermissionRequest` event whose `tool_name` is an ordinary tool such as `Bash`. A `Notification` event changes nothing on the card.
- To drive a workflow step agent, feed it as its room handle from `rz agents list`, not the generated name `workflow show` prints. After a rest check sends a message back to the step, the next `UserPromptSubmit` must carry the pushed message's exact text as `prompt` (read it with `rz message show <id>`).
- To show another provider's card, copy the stub to `$ROOT/home/bin/<program>`, named for the provider's binary (`agy` for `antigravity`), and make its `--version` print a version that provider's adapter accepts. Then run `rz hooks install <kind>`, launch it with `rz agents launch <kind> --isolation host -w probe`, and feed it through the handle `rz agents list` lists. Feed its hooks with `a hooks feed --source <kind> --event <event>` and its statusline with `a statusline feed --source <kind>`.
- Session-death recovery needs a SessionStart for every agent. A room of provisional sessions publishes an empty live roster, so the next `rimz start` has nothing to recover.

To call an MCP tool as the agent, pipe JSON-RPC lines (`initialize`, `notifications/initialized`, then one `tools/call` per call) into `a mcp serve` and hold stdin open until the answers print, as in `(cat calls.jsonl; sleep 6) | a mcp serve`. The server stops at end of input, and a call still running then prints no answer. Each `tools/call` (other than `guide`) runs on its own thread, so calls piped in one session can answer out of order: put calls that depend on each other in separate runs. Without `--only` it serves every capability's tools, so it does not show what a launch withholds from a seat; pass the `--only`, `--always`, and `--deferred` flags for the capabilities and load modes `rz agents explain <target> --mcps` lists to match a launch's served set.

Closing a stub's pane ends its row, and its handle then matches no agent.

## Set up the room for a check

`rz config set <key> <value>` writes the room's own settings: `theme.*` keys go to `$ROOT/home/.rimz/theme.toml`, `loop.*` keys to `loop.toml` beside it, and the rest to `$ROOT/home/.rimz/config.toml`. `rz doctor` confirms both parse. A running room picks a setting up when the code that reads it next runs. A setting that must hold from the room's birth needs `RIMZ_BIN` to name a wrapper script that runs `config set` before it execs the real binary on `--tmux start` or `--zellij start`.

Each kind of launch has its own preconditions:

- The room installs hooks for `claude` only. Run `rz hooks install <kind>` before launching any other kind, and before a loop task's supervised launch fires.
- The room's project has no folder-trust decision, so a loop launch, an agent-started launch (`a agents claude ...`), or `a subagents claude ...` refuses with `claude has no trust decision`. Run `rz trust grant --harness claude` first. The same command run as a bare `rimz trust grant --harness claude` from your own shell writes your real provider config.
- An agent-started launch of a stub `codex` refuses with ``codex account `default` has untrusted RimZ hooks``, and `rz trust grant` does not clear it. For a second agent-started provider, use a stub `opencode`.
- The team runs with `--isolation host`, and `rimz agents restart` keeps a recorded isolation. For a scoped agent, launch a new one: `rz agents launch claude --isolation scoped -w probe`.
- `rimz agents restart` of a stub prints `restarted <handle> fresh` and resumes nothing, since the stub writes no conversation. Seed a transcript (below) to exercise RimZ's resume path, and use a [host room](#check-against-a-real-provider) to prove the conversation itself comes back.
- A language-server check needs a server the room can start. Build the stub beside the binary (`cargo build -p rimz --bin rimz --bin lsp-server-stub --features testkit`), add `[lsp.servers.stub]` to `$ROOT/home/.rimz/config.toml` with `command = ["<checkout>/target/debug/lsp-server-stub"]`, `extensions = ["rs"]`, `root-markers = ["Cargo.toml"]`, and `policy = "optional"`, and set `reserve-percent = 0` and `reserve-min = "0"` under `[lsp]`, so a query needs only the server's memory estimate free. Write an empty `Cargo.toml` and a `lib.rs` in the worktree. The team's agents launched before the config hold no lease: `rz agents restart @coder#probe` registers the broker, and `rz lsp hover lib.rs:1:4` answers `fixture hover`. A broker keeps the `[lsp]` memory values it started with, and its watchdog can stop any server in the room, so after a check that forces a memory refusal with a huge `reserve-min`, set the value back and end that broker by the `broker pid` that `rz lsp status` prints. `rz lsp stop` leaves the broker running. The next `rz lsp` query in that checkout starts a new one while an agent still holds the lease.
- An agent definition embedded in a workflow's folder that runs on `claude` must list `tools` or `capabilities`, as the room's `worker` does with `tools: []`: the room's home has its own `claude` harness base, so no built-in base stands in for it ([harness bases](../reference/definitions.md#harness-bases)), and a definition that lists neither refuses with ``lists neither `capabilities` nor `tools`, which claude needs``. A run that starts two agents shows the second step as `held <age> by the room: queued: 1 start ahead`, since the stub reports no session and the first start keeps its machine turn for its ceiling ([launch report and release](../internals/harness/loops.md#launch-report-and-release)). The held step tries again at the run's next pass, which [the tick](../internals/harness/workflow.md#the-tick) makes once a minute: poll `rz workflow show <run>` until both steps name an agent, or, once the ceiling has passed, feed the first step's agent a SessionStart by its room handle (`scripts/live-check/feed-claude-turn.sh "$ROOT" '<@handle>' start`), whose hook wakes a pass.

On Zellij, a command run without `--zellij` (such as a `Resume:` line a receipt prints) can pick tmux, since `sandbox in` drops the session keys. To run a printed command as a user would, add `default = "zellij"` under `[mux]` in `$ROOT/home/.rimz/config.toml`.

A check that needs a second room starts it in the same sandbox:

```sh
mkdir "$ROOT/home/probe2"
target/debug/xtask sandbox in "$ROOT" --cwd "$ROOT/home/probe2" -- git init -q .
target/debug/xtask sandbox in "$ROOT" --cwd "$ROOT/home/probe2" -- "$BIN" "--$MUX" start "$ROOT/home/probe2" --no-attach
```

Commands run with `--cwd "$ROOT/home/probe2"` then resolve that room. A Zellij room started with `--no-attach` has no client, and Zellij builds a new tab's panes only for an attached client, so tab launches into it fail with `layout panes did not materialize`. Attach a client first, for example from a detached tmux session running `"$BIN" --zellij attach <session>`.

To keep a room on a fixed build while the checkout rebuilds, copy `target/debug/rimz` and `target/debug/xtask` into a directory `P` as `P/debug/rimz` and `P/xtask`. Then run every sandbox verb as `CARGO_TARGET_DIR=P P/xtask sandbox ...`. Keep the copy's file name `rimz`: RimZ recognises an agent pane's `rimz agents exec` wrapper only under that name.

A resume check that seeds a Claude transcript writes it at `$ROOT/home/.claude/projects/<dir>/<id>.jsonl`. `<dir>` is the session's working directory with every byte other than an ASCII letter or digit replaced by `-`. `rimz agents resume` looks for the transcript in that folder and refuses one placed elsewhere with `no saved conversation`.

[hibernate.md](../internals/harness/hibernate.md#live-check) covers checking hibernation and waking in a sandbox room.

## Check against a real provider

A held room replaces `HOME`, so no provider login is reachable inside it and no real Claude or Codex turn can run there. Such a check runs in a host room started from the branch binary. An agent in a scoped pane cannot start one, since `rimz start` refuses to create a room under scoped isolation, so the user starts it. A plan that rests on a real turn raises it with the user first. From a host shell:

```sh
cargo build -p rimz --bin rimz
mkdir -p /var/tmp/rimz-livecheck/bin /var/tmp/rimz-livecheck/ws
cp target/debug/rimz /var/tmp/rimz-livecheck/bin/
export RIMZ_BIN=/var/tmp/rimz-livecheck/bin/rimz PATH=/var/tmp/rimz-livecheck/bin:$PATH
cd /var/tmp/rimz-livecheck/ws
rimz trust grant --harness claude,codex
rimz start --tmux
```

The trust grant writes your real provider config for that directory. When the check is done, run `rimz --tmux reset --yes --no-start /var/tmp/rimz-livecheck/ws`, remove `/var/tmp/rimz-livecheck`, and open a new shell to drop the exports.

Every `rimz` that room spawns must be the branch build: the shell that sends messages, the provider hooks (which resolve `rimz` from the agent's `PATH`), and the sidebar host (which runs the binary that started the room). Before you read a result, run `command -v rimz` and `rimz --version` in the sending shell. A shell rc that puts `~/.cargo/bin` first runs the installed release instead, and the check then passes or fails on the wrong binary.

An OpenCode turn can run in a held room once the user imports a login into it. OpenCode 2.x keeps its login in a SQLite database under `XDG_DATA_HOME`, so copying `auth.json` brings none. `opencode auth export` prints secrets, so the user runs the import from a host shell, with `R` the room root as the host sees it (`~/.rimz/ws/<workspace>/tmp/<agent temp unit>/rimz-sandbox-XXXXXX` for a room an agent holds):

```sh
opencode auth export | env HOME="$R/home" XDG_DATA_HOME="$R/data" XDG_CONFIG_HOME="$R/config" XDG_STATE_HOME="$R/state" XDG_CACHE_HOME="$R/cache" opencode auth import --standalone
```

Then write a harness base, the provider's default agent definition, with a nonempty body at `$ROOT/home/.rimz/agents/opencode.md`, and run `rz hooks install opencode` before the first `a subagents opencode`. The room root now holds the login: delete it after the check, and confirm the host path is gone too.

An Antigravity turn can run in a held room too. Seed `$ROOT/home/.gemini/antigravity-cli/` with `cache/onboarding.json` and a named account's `antigravity-oauth-token`, as for a [scratch agy home](./probes.md#provider-clis), then run `rz hooks install antigravity` and `rz trust grant --harness antigravity` before `rz agents launch antigravity`. A skill helper that runs through `uv` resolves its Python and cache under `$ROOT/data` and `$ROOT/cache` (the room's `XDG_DATA_HOME` and `XDG_CACHE_HOME`), not under `$ROOT/home`, so the agent's first run of it fails while `uv` tries to download Python: prime both with one `target/debug/xtask sandbox in "$ROOT" -- <helper> --help` first. The room root holds the login: delete it after the check.

## Stop the room

The room ends when `--for` runs out, or when you stop the `xtask sandbox room` process you started. An agent whose harness may refuse a signal to a process starts the room with a `--for` that covers its check and lets the timer end it. Ctrl-C works, and so does `kill -INT` to its PID or its process group, since the cleanup reaper runs outside that group. In a non-interactive shell script, `&` starts background jobs with `SIGINT` ignored, so stop the backgrounded `xtask` PID with `kill -TERM` instead of `kill -INT`. Killing a wrapper shell leaves the room running. `pgrep -x xtask` lists every held room on the machine, other agents' rooms included, so stop only the PID you noted at the start. Never use `pkill -f` or `pgrep -f`: the pattern also matches the shell that runs it, and the kill takes that shell down. Cleanup stops both multiplexer servers and the room processes it finds, then removes the root unless it carries a `kept` marker.

## Traps

- A live check of anything the host, a hook, or a loop fire spawns must run in a sandbox room. In your real room those children run the binary that room runs, usually the installed release, so the check passes or fails on the wrong build.
- Wrapping `sandbox room` in your own `bwrap` needs `--dev-bind /dev /dev`. Without it the room exits before it starts, with `starting sandbox cleanup reaper` and `Permission denied (os error 13)`.
- `ssh` reads `~/.ssh` from your passwd home, not `$HOME`, so an SSH command run in the room uses your real keys and config.
- To check a signal emitter from an agent's shell tool, keep the call alive until the run is recorded: `a events emit <signal>; sleep 2; a loop show <task> --json` in one call. An emit whose call ends at once can record no run, for a reason not established. Judge delivery by the run record or `rz message show <id>`, never by the emitter's `fired` count.
- A source checkout without the generated price snapshot embeds an empty table ([Price table precedence](../internals/agents/spending.md#price-table-precedence)), so a room prices no tokens until its spending walk has built `$ROOT/home/.rimz/cache/providers/pricing.v1.sqlite`. A cost under half a cent then still shows nothing on screen: the room header rounds it to `$0.00` and a card omits it. Read a small figure from `rz agents show <agent> --json`, under `agent.stats.cost_usd`.
- `rimz stats --refresh --hold` needs a terminal and refuses with `` `rimz stats --refresh` needs a terminal; use `rimz stats` for one snapshot `` under `sandbox in`. Give it one with `script -qfc '<bin> stats --refresh --hold' <file>` inside the sandbox.
