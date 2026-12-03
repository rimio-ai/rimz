# Remote

A RimZ room is a plain Zellij or tmux session that lives on one host: a fleet on a server, or the room you left running on the machine at home. It keeps working headless while nobody is attached. `rimz remote connect` opens an SSH session to that host and attaches to the room there, so your local terminal renders exactly what the host is running, sidebar and agent panes alike. The room, its agents, and their transcripts never leave the host.

Two other ways in reach the same room. `rimz remote connect dev --web` opens it in a local browser instead of this terminal ([Web](./web.md)), and the providers' own mobile apps can answer an agent's questions without attaching at all ([answer asks from your phone](#answer-asks-from-your-phone)).

## Connect to a room on another host

You already have a way to do this: `ssh dev-box`, then `tmux attach`. RimZ keeps every part of it. The same `ssh` runs, so your `~/.ssh/config`, keys, agent, ports, and jump hosts apply exactly as they do for any `ssh` you type, and the far end runs the host's own `rimz`. What it adds is everything around the attach: one word instead of two commands and a remembered path, a link that reconnects itself, and a badge that tells you when the link is the slow part.

Point it at a target and it connects:

```sh
rimz remote connect dev-box:~/code/query-engine   # a path: that project's room
rimz remote connect dev-box:query-engine          # a bare name: resolved on the host
```

The target is `[user@]host:<session-or-path>`, spelled like an `scp` destination. A suffix containing `/` or starting with `~` is a path, and the host's `rimz` opens that project's room. A bare name is resolved on the host: a directory by that name under the remote `HOME` wins, and otherwise RimZ attaches to the session by that name. When a directory and a session share a name, `dev-box:session:query-engine` forces the session. The [remote CLI reference](../reference/cli/remote.md#targets) has the full table.

A connect that fails prints its own fix on stderr: a missing `rimz` on the host names the `rimz remote setup` command to run, and a path that does not exist names the target to correct.

If stdin or stdout is not a terminal, RimZ prints an SSH command instead and tells you that nothing was connected. Run the printed command in a terminal, or pass `--attach` to connect anyway. To inspect the command deliberately without that notice, use `--print` ([attach flags](../reference/cli/remote.md#connect-to-a-remote-room)).

Because you attach to the session the host is already running, everything you left is there: every agent in its `#channel` tab, every question still waiting in the sidebar, plus whatever finished while you were gone.

### Install rimz on the host

Run setup once, before the first connect, when the host has no `rimz` on its `PATH`:

```sh
rimz remote setup dev-box
rimz remote setup agent@prod-box:/srv/query-engine
rimz remote setup dev                           # a saved alias
```

It takes a saved alias, a raw target, or a bare `[user@]host`, and needs nothing but `ssh` locally. Over that connection it reads the host's OS and architecture with `uname`, downloads this client's release archive and its `SHA256SUMS` from GitHub, checks the archive against them, and installs the binary at `~/.local/bin/rimz`. That directory is on the `PATH` `remote connect` hands the host's `rimz`, so the next attach finds it. Prebuilt releases cover Linux x86_64 and macOS on arm64 and x86_64; any other platform stops with `no prebuilt for <os>/<arch>` and points at the [installation guide](./installation.md).

Running `setup` again matches the host to your client's release, dropping any development suffix from the version. To install the newest release instead, pass `--latest`; an unreleased development version's download error names that option. Setup announces the requested version before connecting and the installed version on success. RimZ compares versions before entering the room: a patch difference warns and proceeds (without repeating the warning on reconnect), a minor one refuses until you upgrade the older side or pass `--force-version` for that one attach, and a major one refuses outright ([version checks](../reference/cli/remote.md#version-checks)). To take RimZ off a host again, delete `~/.local/bin/rimz` and the `~/.rimz/` directory there.

### Save the target as an alias

Save the target once and the trip is one word. An alias carries the target and its connection defaults, so `rimz remote connect dev` is the whole journey:

```sh
rimz remote add dev dev-box:~/code/query-engine   # save the target as `dev`
rimz remote connect dev                           # open it, reconnecting link and all
rimz remote list                                  # every saved alias (alias: ls)
rimz remote ports                                 # local URLs and forwarding reasons
rimz remote update dev dev-box:~/code/api         # change the target, keep saved settings
rimz remote rename dev devbox                     # rename one
rimz remote rm devbox                             # forget one
```

Aliases live on your machine in `~/.rimz/remote.toml`, and none of these commands contacts the host. `rimz remote list` groups them under their SSH destination, so the same host under two users reads as two groups, and prints each alias's full target and only its non-default settings; `--json` prints one flat array instead. `update` changes only the target and settings you pass and keeps the rest. The field table is in the [alias reference](../reference/cli/remote.md#saved-aliases).

## A link that heals itself

A plain `ssh` ends the moment the connection does. `rimz remote connect` supervises the link instead: when the train wifi cuts out or the laptop sleeps, it reconnects on its own and reattaches to the untouched room on the host, so a flaky connection never costs you your place. Closing the room itself ends the command cleanly. The SSH escape `~.` (Enter, then `~` and `.`) ends it too, as it ends plain `ssh`, and leaves the room running, except in the password fallback described below.

One panel carries the first connection and every recovery after it, and four rows track the path to your room: end-to-end internet access over HTTP, the SSH server, the next SSH session, and the multiplexer attach that hands you the room. After a failed attempt, the SSH row keeps showing the last error verbatim while connecting again, and with the network down the panel waits without inventing a countdown. Ctrl-C stops the flow at any point, including while the host is asking an attended setup, hook-installation, or trust question. The server row behaves differently on two kinds of route: a proxied target drops it, because a direct dial would not test the path SSH takes, and a VPN or TUN route keeps it but skips its unreliable TCP check and lets SSH prove the path.

Retries pace themselves. While the network is up, RimZ opens an SSH connection in the background every couple of seconds for the first three minutes, then widens the gap toward thirty seconds as the outage drags on. A change in the local address your machine routes from, which is what a new wifi network or a VPN coming up looks like, resets that pacing and triggers an immediate attempt, so a laptop that wakes on a different network is back in seconds instead of waiting out a backoff.

Your terminal tells you on every edge, because a dead link cannot count on the remote sidebar to reach you. A probe that stalls raises a local terminal notification. A confirmed drop and a recovery raise one and also fire any [notification handler](./notifications.md) you configured, as the `link_lost` and `link_restored` kinds. All of it obeys your notification settings, so a machine with sound off stays quiet.

A retry runs unattended, and never waits for consent. Hook installation and project trust wait for a later attended room birth rather than parking the link on a prompt nobody is there to type into. Rebirth follows the [resume configuration](./configuration.md#resume); a running room only reports parked agents, never asks a recovery question. An initial password, two-factor, or host-key prompt is the exception: it falls back to one plain interactive `ssh` attempt so you can answer it. In that attempt `~.` closes the SSH connection itself, which RimZ cannot tell from a drop: once the session is up it starts reconnecting, and Ctrl-C stops it.

On Zellij, a reconnect retires an orphaned earlier attach that used the same target spelling from this machine, so opening the same room twice from one terminal moves it to the newer one, while attachments from different machines coexist.

Two flags tune the posture:

```sh
rimz remote connect dev --no-reconnect   # one ssh run, no supervisor, no health probe
rimz remote connect dev --no-resume      # no prior agents on birth; end parked agents in a running room
```

Save either choice with the same flags on `rimz remote add` or `rimz remote update`. `--resume`, `--reconnect`, and `--auto-forward` turn a saved opt-out back on for a connect; the last flag in each pair wins. With `--no-resume`, the host reports how many parked agents it ended, or says the running room had none.

## Reading the link badge

A supervised connection carries a health probe alongside your session: a small ping travels the same SSH link every two seconds, and its round trip drives a badge in the sidebar footer. The probe rides the real connection rather than ICMP, so the badge reflects what your session actually feels. A `--no-reconnect` run skips the probe and shows no badge.

- `⇄ 210ms` is the round trip to the host. It warms from `⇄ …` on the first samples, then shades from green at or under 100ms, through gold and amber, to red at 400ms and above.
- `⇄ 210ms 15%` appends probe loss once it passes 10 percent, measured over the last thirty probes as the share with no answer inside two seconds. A clean link shows no percentage, and that color climbs from green to red across 0 to 30 percent loss.
- `⇄ stale` means the reading went stale: no fresh sample for ten seconds, usually a struggling link or a reconnect in flight. Past two minutes the badge disappears.

The badge shows the worse of its two axes, so a link with a fast round trip and heavy loss still reads hot.

## Ports forward themselves

Attach normally, then start `python3 -m http.server 3000`, `pnpm serve`, or another dev server in a room pane on the host. Within seconds `http://localhost:3000` opens on your local machine if that local port is free, with no second flag and no second SSH command. If it is busy, RimZ picks a nearby higher port, or an OS-assigned port when none nearby is free. A terminal notification names the new local port, using the same notification settings as the link alerts.

The server must be started from the room, but it can already be running when you attach. RimZ recognizes the room environment it inherits; a server that strips that environment is not forwarded. Agent CLIs' own loopback servers, such as OpenCode's, are forwarded too. So are the ports of a `rimz remote connect` you run from a room pane to reach another host: its `--web` page and its own forwards reach your laptop through this connection. The listener must belong to your remote user, use port 1024 or above, and bind a loopback or wildcard address. The local side binds `127.0.0.1` only, so the forwarded service stays on your machine. Discovery keeps the thirty-two lowest qualifying room-started ports, and at most sixteen forwards stay open at once. Other rooms' servers do not crowd this room's out. With an older host that cannot identify room-started servers, only new listeners appearing after attach are forwarded.

A forward closes shortly after its server stops, reopens with the room after a link recovery, and every forward closes when you detach. Its chosen local port stays reserved for that remote port throughout the connection, so restarting a server keeps its URL. Only a local port that becomes busy at reopen moves the URL again, with another notification. An SSH refusal, unlike a busy local port, waits for the remote listener to disappear from a report and return before retrying.

Run `rimz remote ports` to find the local URL or why a listener has not been forwarded. On your laptop it lists the running connections; in a remote room it shows that room's connection. The table keeps the chosen local ports visible even after a notification is gone. See the [port view reference](../reference/cli/remote.md#inspect-forwarded-ports) for its states and JSON output.

`rimz remote connect dev --no-auto-forward` turns forwarding off for one connection, and `rimz remote add dev dev-box:~/code/query-engine --no-auto-forward` saves the switch. Forwarding needs the supervised link, so `--no-reconnect` and `--web` connections never forward, and listener discovery reads the host's `/proc`, so Linux hosts only. Other hosts keep the normal remote connection without automatic forwards.

## Links open on your laptop

Over plain `ssh`, a program on the host that wants a browser, such as `gh pr view --web`, `gh auth login --web`, or Python's `webbrowser`, runs the host's opener. The host has no display, so the page never opens, and you copy the URL from the pane by hand. Inside a room that `rimz remote connect` reaches, the page opens in your laptop's browser instead.

Every pane the room starts, on tmux and Zellij alike, carries `BROWSER` set to a three-line helper script, `~/.rimz/ws/<workspace-dir>/rimz-browser`, which runs `rimz remote open-url -- "$@"` and stays in place across `rimz reset`. The `BROWSER` the room was born with is saved in the pane as `RIMZ_USER_BROWSER`, empty when there was none, and a later start or attach from a shell with another `BROWSER` leaves it as it was. A program that reads `BROWSER` hands the helper one URL, and the helper tries these in order:

1. An http or https URL goes to a laptop attached to this room. When several are attached, the one whose terminal saw input most recently goes first, and when one cannot open it the next one takes it. A laptop that has sent no probe for three of its probe intervals (6 s by default), one that slept or lost its network, is skipped. That laptop's `rimz remote connect` opens the URL at once with `xdg-open` on Linux or `open` on macOS, and records the open under `Laptop links` in its own `rimz stats`, naming only the URL's scheme and host.
2. With no laptop to take it, on a host that can show a page, the helper becomes your saved `RIMZ_USER_BROWSER` when it names one: that browser runs with the URL and its own `BROWSER` and `TMPDIR`, and the program reads its output and exit status as it would without RimZ. Each `:` entry is tried in turn, and an entry naming a program path runs as that one program, spaces included. When none is saved, or none can start, the helper opens the URL with the host's own opener. A pane in an SSH session with no display runs neither, whatever the URL's scheme, since neither could show the page there.
3. An http or https URL that is still unopened is copied to your terminal's clipboard with an OSC 52 escape, when your terminal accepts one, and the helper exits 0.
4. Otherwise the helper exits non-zero, so the program falls back to printing the URL as it would without a browser.

"Most recently active" is coarse: the laptop reads its terminal's access time, which Linux moves at most every 8 s, and the host hears of it at the next probe. Two laptops used within the same 8 s can stay in the wrong order until one takes input again.

The URL crosses the link once, to one laptop. A URL holding a control character or whitespace never crosses, and neither does a scheme other than http or https: a `file://` or `vscode://` link only ever reaches your saved browser or the host's own opener, and the laptop refuses one that arrives. Only the supervised link relays, through its probe stream: a `--no-reconnect` or `--web` connection, or one with `RIMZ_REMOTE_PROBE_MS=0`, offers no browser. Neither does a laptop where `rimz remote connect` itself runs in an SSH session with no display, or one with no `xdg-open` (Linux) or `open` (macOS) on its `PATH`. Both ends need a RimZ that knows the relay: an older host sets no helper, and an older laptop never offers its browser, so the helper goes straight to step 2. `export BROWSER="$RIMZ_USER_BROWSER"` in a pane puts your own browser back for that shell.

## What crosses the link

The room crosses as a screen. The agents, their transcripts, the git work, and the store all run on the host; SSH carries the multiplexer's rendered output one way and your keystrokes the other, the same bytes a local attach would paint. The multiplexer redraws only the focused tab and diffs each frame, and every attach turns on SSH compression, so an idle room is nearly silent and a busy pane costs about what watching it locally would. Forwarded ports are the exception: that traffic is your own dev server's, and it flows only while you are attached. So is a URL a pane [opens on your laptop](#links-open-on-your-laptop), one short line per link.

Your keystrokes pass through `rimz remote connect` on the way out. While SSH holds the terminal raw, `rimz` reads the keyboard and hands SSH every byte unchanged and in order, mouse reports and pastes included, except the Ctrl+V and file drops that [paste files into the host](#paste-files-and-images-into-the-host); a password or host-key prompt reads the keyboard directly. `[remote] paste = false` leaves SSH reading the terminal itself ([remote connect paste](./configuration.md#remote-connect-paste)).

To measure the actual traffic, attach, then run `rimz pane bandwidth` from inside the remote shell. It belongs on the Linux host serving the room, where the write-rate counters live; from your own machine it has nothing to read. It samples for five seconds and attributes the output rate per pane, with the compressed SSH wire-rate alongside:

```sh
rimz pane bandwidth   # on the host: per-pane output and the SSH wire-rate over five seconds
```

The per-pane figures are raw producer output. The `WIRE(ssh↑)` and `WIRE(ssh↓)` rows are the compressed payload actually on the socket, normally far below the sum, because the multiplexer throttles to the focused tab before SSH compresses what is left. `--secs` widens the window, and the [pane reference](../reference/cli/pane.md) covers what the command prints when a host cannot measure.

## Paste files and images into the host

Locally, dropping a screenshot onto Claude Code or Codex attaches it, because the agent reads the file at the path your terminal pastes. Over plain `ssh` that path names a file on your laptop, so the agent on the host finds nothing there, and the workaround is an `scp` to the host and the remote path typed by hand. `rimz remote connect` does that copy for you: the file travels over the connection you already have, and the agent's pane receives the path on the host instead of yours.

Three things start an upload:

- **Ctrl+V uploads what the clipboard holds.** Copied Finder files upload as themselves; a copied image, such as a screenshot taken to the clipboard, uploads as one `clipboard-<date>-<time>.png`. Use Ctrl+V, not Cmd+V, for an image: Cmd+V is your terminal's own paste, and a terminal pastes nothing for an image. A clipboard holding only text, or no clipboard reader, sends Ctrl+V to the host as typed. RimZ reads the clipboard with `osascript` on macOS; on other systems Ctrl+V reads no clipboard and passes through, except as the cancel key of a running drop upload.
- **A file drop uploads the dropped files.** Dragging files onto the terminal pastes their paths, and RimZ uploads them when every path in the paste is a readable regular file on your laptop. A drop that includes a directory, or any paste that is not a list of file paths, reaches the host unchanged.
- **Cmd+V of copied Finder files counts as a drop.** The terminal pastes their paths the same way.

While the files travel, the remote sidebar shows a progress row above its footer with `(⌃V cancel)`. A second Ctrl+V cancels; one within the first second is taken for key repeat and ignored. A cancelled or failed upload pastes nothing, and a failure shows an amber `upload failed` chip on the footer for eight seconds, with the reason recorded in `rimz doctor`. One upload runs at a time: a paste made during an upload reaches the host as typed. One upload totals at most `paste_max` bytes (1 GiB by default), and a larger one fails before any byte is sent ([remote connect paste](./configuration.md#remote-connect-paste)).

When the upload completes, RimZ types the remote paths into the session as one paste, the way a local drop would arrive, so the pane that is focused at that moment receives them. Switching panes during a long upload moves the paste to the new pane, and a tmux pane in copy mode at that moment drops it. Claude Code attaches every image in such a paste. Codex attaches a paste only when it is exactly one image path, so paste images into Codex one at a time.

On the host, each upload lands in its own directory, `~/.rimz/ws/<workspace-dir>/tmp/_upload-<id>/`, with each file keeping its name (control characters replaced, a clash with another file in the same upload renamed). `rimz gc` removes the directory once its files are older than `gc.tmp_grace` (one day by default), as it does other temp folders ([retention](../reference/cli/maintenance.md#retention)).

Uploads ride the supervised link's background connection, so a `--no-reconnect` connection passes Ctrl+V and drops through as typed. `[remote] paste = false` on your laptop turns the feature off along with the keyboard relay.

## Continuity across reboots

The room and its state both live on the host, in durable flat files under `~/.rimz/` there, so the room survives a mux crash or a reboot of the host. At the next rebirth while you are present, the host's `rimz` asks whether to recover the agents it found and defaults to yes: they come back idle in their tabs, one prompt from where they stopped (`claude --resume`, `codex resume`, `pi --session`). An unattended rebirth recovers without asking and keeps agents it cannot resume parked; when a team seat is refilled, its old session is retired. A running room only reports what stays parked. A room you closed deliberately stays closed. A supervised reconnect after a host reboot takes the automatic rebirth path, and hook-installation and project-trust offers stay pending for a later attended birth.

To bring a room up empty instead, or to rebuild one that came back wrong, run `rimz` with `--no-resume` or `rimz reset` on the host ([reset and clean up](./troubleshooting.md#reset-and-clean-up)).

Recovery brings back root agents, not their subagent children; [rebirth recovery](./configuration.md#resume) explains how interrupted child work is reported to its parent.

Keeping the agent processes themselves alive across a reboot is not something RimZ does. Reach for systemd, tmux-resurrect, or Zellij resurrect on the host to carry them across a restart, and RimZ reattaches to whatever is still running ([DESIGN.md → Non-goals](../../DESIGN.md#non-goals)).

## Answer asks from your phone

A fleet that runs while you are out still stops to ask: a permission prompt, a plan approval, a question only you can decide. Claude Code and Codex each ship **remote control** (`claude remote-control` and `codex remote-control`), the bridge behind their official mobile apps: it links a machine to your account so the app can see and drive the sessions running on it. The feature is entirely the provider's. What RimZ adds is keeping it up, because the bridge only helps if it is already running when an agent stops to ask, and starting infrastructure with the room is a room's job.

Explicitly [raised asks](../reference/cli/asks.md#raise-or-withdraw-an-ask) are RimZ questions, not native mobile prompts. They notify through [RimZ handlers](./notifications.md); answer them with `rimz answer` or a human prompt in the pane.

Two per-machine toggles opt in. Both are off by default:

```sh
rimz config set remote_control.claude true    # keep `claude remote-control` up with the room
rimz config set remote_control.codex true     # keep Codex's remote-control daemon up
```

For sessions reachable through the provider's remote control, the ask reaches your phone as a push from its app, your answer lands in the same session on the machine running the room, and the turn continues as if you had typed it there. RimZ-launched Codex agents run embedded (`--no-daemon`) and do not appear in the app; the Codex toggle keeps the daemon up for sessions started from the phone or outside RimZ.

RimZ stays out of the path: each toggle starts the provider's own command with the room and nothing more. Exactly what runs:

- **Claude.** `claude remote-control --spawn worktree`, as a long-lived pane in the room's background `rimzd` tab, run from the project root, so a session you start from the phone is carved into its own on-demand worktree instead of touching your checkout. While the host is up, the Claude block on the [provider dashboard](./sidebar.md#the-provider-dashboard) wears a `⇅ rc` flag.
- **Codex.** `codex remote-control start`, which brings up Codex's own daemon with remote control enabled, one per Codex account and shared by every room on that account. It runs from Codex's managed install (dedicated or legacy standalone), not from whatever `codex` your `PATH` finds, so the toggle does nothing without that install; `rimz doctor` prints the installer command when it is missing.

Room entry checks remote-control readiness. An enabled toggle whose agent is not installed is skipped, and `rimz doctor` names the install fix. An installed host with a fixable misconfiguration (a Claude older than remote control, `disableRemoteControl` set) warns with the cause and ordered fixes, including copyable commands where available. Privacy and security fixes are marked; RimZ leaves them for you to run rather than changing your choices.

A blocked host is automatically off for this run, without a prompt or a change to `config.toml`. The sidebar shows a muted `⇅ rc off` and `rimz doctor` reads `off for this run`. Every birth of a stopped room judges each host afresh, attended or not; `rimz reset` forgets the waiver. Repair the cause before the next birth, or turn the setting off with `rimz config set remote_control.<agent> false`. Re-entering a live room warns about newly blocked hosts without changing the policy its running hosts were born with.

Claude also needs its traffic switches unset (`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` and `DISABLE_GROWTHBOOK`, including in settings `env`) and folder trust granted for the project under the room's Claude account. An attended `rimz start` offers folder trust before checking the host. Declining or dismissing the offer, or starting detached without that grant, leaves the host off for this run and prints the command to fix it rather than leaving the host waiting on a prompt.

Claude asks `Enable Remote Control? (y/n)` the first time its host runs on a machine, and records that the dialog ran as `remoteDialogSeen` in `~/.claude.json`. Turning the toggle on is you answering that question, so RimZ writes the record before the host starts and an unattended pane serves immediately instead of holding on a prompt nobody is there to type into. Set `remoteDialogSeen` to `false` by hand and RimZ keeps your word: it leaves the value alone, warns with the fix, and starts without the host.

The RimZ toggle covers the machine-level Claude host, and Claude's own `remoteControlAtStartup: true`, in `~/.claude/settings.json`, additionally makes every session you type into a pane reachable from the app. RimZ lights the `⇅ rc` flag for either one, reading Claude's own record of the process serving each project root, so a host whose server stopped reads as down rather than riding on a pane that outlived it.

Codex's own updater owns daemon upgrades, and one of its passes can disconnect daemon-hosted Codex sessions once, but not RimZ's embedded panes. `rimz doctor` warns while that is outstanding, and [troubleshooting](./troubleshooting.md#codex-sessions-drop-with-a-websocket-reset-about-hourly) covers choosing the timing yourself.

Undo is the same toggle set back to `false`: it closes the RimZ-managed Claude host panes in every running room, or stops the Codex daemon. One known gap: a session you spawn from the phone runs headless in its worktree with no local pane, and the sidebar does not render these remote agents.

What a live toggle does to a running room, and where the hosts sit in the daemon view, are in [configuration → remote control](./configuration.md#remote-control); which providers carry the surface at all is the `remote` row of the [wiring matrix](../reference/agent-support.md#the-wiring-matrix).

## See also

- [Web](./web.md): open the same room in a browser, locally or tunnelled from a server.
- [Agents](./fleet.md): what the room holds that you are reattaching to.
- [The sidebar](./sidebar.md): where the link badge sits, and how the cards you come back to are ranked.
- [Troubleshooting](./troubleshooting.md): a link that will not connect, a room that will not start, resetting state.
- [Remote CLI](../reference/cli/remote.md): every `rimz remote` flag, the target table, the alias fields, and the exit codes.
- [Configuration](./configuration.md): `remote.toml` and the remote-control keys.
