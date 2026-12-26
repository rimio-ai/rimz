# Remote attach and link health

`rimz remote connect` attaches to a room that lives on another host. The local process is an SSH launcher and a link supervisor: it parses the target, compiles an `ssh` command, keeps that connection alive across sleeps and network changes, and measures the link. Everything room-shaped (workspace resolution, session birth, the sidebar, the store, the health gate) runs on the remote host's own `rimz`, and the room paints locally because `ssh -t` carries the terminal.

The [remote guide](../guide/remote.md) shows what a user sees, and the [CLI reference](../reference/cli/remote.md) lists the command surface. The shared browser daemon and its credential are [web.md](./web.md), and the backend contracts behind session attach are [multiplexers.md](./multiplexers.md).

## Where the code lives

Two splits shape the code. The first is local versus remote. The local side owns the SSH child, reconnect decisions, terminal hygiene, the connection panel, link measurement, and port forwards. The remote side owns the room. The local process never opens the remote store; the remote room learns its supervisor's forward record over the probe stream, in addition to the environment variables the launch snippet exports.

The second split is library versus process. [`crates/rimz/src/remote/`](../../crates/rimz/src/remote/) parses targets, builds [`CommandSpec`](../../crates/rimz/src/mux/command.rs) values, classifies exits, and advances state machines from times the caller supplies. It spawns nothing, reads no clock, and writes no terminal. Its I/O is limited to two places: `remote/aliases.rs` reads and writes `remote.toml`, and `remote/web.rs` binds loopback ports ([invariants](#invariants-worth-preserving)). The CLI layer owns every process, timer, thread, and terminal write, mostly in [`crates/rimz/src/cli/remote/`](../../crates/rimz/src/cli/remote/). A new decision belongs in the library with a unit test, and only its execution belongs in the CLI.

| Path | Owns |
| --- | --- |
| [`remote/mod.rs`](../../crates/rimz/src/remote/mod.rs) | Target grammar, the guarded remote shell snippet, `TermPlan`, `SshAttachPlan` (attach, master, and path-preflight argv), lineage derivation, `ReconnectPolicy`, exit-code constants, and `ReconnectState` with its `Verdict`. |
| [`remote/aliases.rs`](../../crates/rimz/src/remote/aliases.rs) | Saved aliases in `remote.toml`: schema, validation, and atomic CRUD. |
| [`remote/link.rs`](../../crates/rimz/src/remote/link.rs) | The `rimz.link.v1` probe protocol, `ProbeWindow` and `LinkMonitor` accounting, the `SessionLinkState` machine, health-tier classification and badge heat, the sidecar and control-socket paths, and the `-O check` and probe-stream argv. |
| [`remote/reachability.rs`](../../crates/rimz/src/remote/reachability.rs) | `ssh -G` endpoint discovery, TUN-interface classification, and the `AttemptPacer`. |
| [`remote/recovery.rs`](../../crates/rimz/src/remote/recovery.rs) | `RecoveryPanel` checkpoint state, final panel rows and stage enums, panel timing, and the internet checkpoint endpoint. |
| [`remote/forward.rs`](../../crates/rimz/src/remote/forward.rs) | Listener parsing from procfs, the `PortSync` diff state, and the forward and cancel argv. |
| [`remote/web.rs`](../../crates/rimz/src/remote/web.rs) | Web prep, tunnel, and control-forward argv, and local relay port selection. |
| [`remote/setup.rs`](../../crates/rimz/src/remote/setup.rs) | The `rimz remote setup` installer snippet. |
| [`remote/tty.rs`](../../crates/rimz/src/remote/tty.rs) | Termios damage detection, flag repair, the DSR status-reply and supervised-output scanners, and the emulator reset string. |
| [`remote/version.rs`](../../crates/rimz/src/remote/version.rs) | Client/host version-skew classification. |
| [`remote/paste.rs`](../../crates/rimz/src/remote/paste.rs) | The keyboard-input scanner (Ctrl+V in its three encodings, bracketed pastes held while they can still be a path list) and the Ghostty drop-path codec. |
| [`remote/upload.rs`](../../crates/rimz/src/remote/upload.rs) | The upload wire lines and the room's upload lane record. |
| [`remote/browser.rs`](../../crates/rimz/src/remote/browser.rs) | The browser relay: the http(s) URL rule, the helper script and pane `BROWSER` pair, the opener's environment restore, the `rimz.open.v1` socket wire and naming, relay order, and the OSC 52 bytes. |
| [`cli/remote.rs`](../../crates/rimz/src/cli/remote.rs) | The clap surface, alias resolution, and the print, one-shot, and supervise fork. |
| [`cli/remote/supervisor.rs`](../../crates/rimz/src/cli/remote/supervisor.rs) | The supervision loop: background masters, foreground attach, probe threads, reachability workers, forwards, local notifications, and the `LinkSupervisor` shared by terminal attaches and web tunnels. |
| [`cli/remote/outage_ui.rs`](../../crates/rimz/src/cli/remote/outage_ui.rs) | The alternate-screen connection panel and its plain-line fallback. |
| [`cli/remote/relay.rs`](../../crates/rimz/src/cli/remote/relay.rs) | Per-attach stdout relay, bounded output drain, scrollback framing, and screen-aware session-end cleanup. |
| [`cli/remote/keyboard.rs`](../../crates/rimz/src/cli/remote/keyboard.rs) | Per-attach keyboard relay: the pty pair in front of SSH, raw-follows-slave, resize, and input dispatch. |
| [`cli/remote/web.rs`](../../crates/rimz/src/cli/remote/web.rs) | Web prep and the one-shot and supervised tunnels. The local auth relay it starts is in [`web/gate.rs`](../../crates/rimz/src/web/gate.rs). |
| [`cli/remote/link_stats.rs`](../../crates/rimz/src/cli/remote/link_stats.rs) | The remote-side `rimz remote link-stats ingest` service, listener sampling, and the browser relay's open socket. |
| [`cli/remote/open_url.rs`](../../crates/rimz/src/cli/remote/open_url.rs) | The hidden `rimz remote open-url` browser helper: relay, the exec of the user's saved browser, the platform opener, and clipboard fallback. |
| [`cli/remote/upload_receiver.rs`](../../crates/rimz/src/cli/remote/upload_receiver.rs) | The remote-side `rimz remote upload` receiver behind a paste upload, and the upload lane it publishes. |
| [`cli/remote/ports.rs`](../../crates/rimz/src/cli/remote/ports.rs) | The lifetime-locked local forward record and the machine/connection views of `rimz remote ports`. |
| [`cli/remote/tty.rs`](../../crates/rimz/src/cli/remote/tty.rs) | `TtyGuard`: local termios snapshot, restore, reply fence, and emulator reset. |
| [`cli/remote/setup.rs`](../../crates/rimz/src/cli/remote/setup.rs), [`cli/remote/list.rs`](../../crates/rimz/src/cli/remote/list.rs) | Install and alias listing handlers. |

Collaborators outside the module run on the remote host or in the sidebar:

- [`cli/room/attach_exec.rs`](../../crates/rimz/src/cli/room/attach_exec.rs) reads the launch variables when the remote `rimz` launches its mux client. It drives the predecessor reap, writes the room-open sentinel and scroll bracket, and runs the session-loss watchdog (`RemoteRoomWatchdog`).
- [`mux/zellij/reap.rs`](../../crates/rimz/src/mux/zellij/reap.rs) retires an orphaned predecessor client.
- [`cli/room/start_notice.rs`](../../crates/rimz/src/cli/room/start_notice.rs) runs the version-skew gate at room entry.
- [`sidebar/enrich.rs`](../../crates/rimz/src/sidebar/enrich.rs) folds the link sidecar onto the snapshot, and [`sidebar/notify.rs`](../../crates/rimz/src/sidebar/notify.rs) bounds health episodes.
- [`sidebar_pane/render/chrome.rs`](../../crates/rimz/src/sidebar_pane/render/chrome.rs) paints the footer link badge.

## Targets and aliases

A remote target is `[user@]host:<session-or-path>`, a RimZ grammar spelled like `scp`. The suffix after the colon decides which remote command RimZ compiles. An ambiguous suffix is resolved on the remote host, never against the local filesystem.

| Suffix shape | `RemoteSpec` | Resolution | Remote command |
| --- | --- | --- | --- |
| `session:<name>` | `Session` | Explicit session, even when a directory has the same name. | `rimz attach --attach -- <name>` |
| Contains `/`, or starts with `~` | `Path` | Explicit path. A missing directory fails. | `rimz start --attach -- <dir>` |
| Anything else, including `.agents` and bare names | `Auto` | An existing directory under remote `HOME` wins, otherwise session attach. | `rimz start --attach -- <dir>` or `rimz attach --attach -- <name>` |

Relative paths are anchored to remote `HOME`, whatever the SSH startup directory. Terminal attach, web prep, link probes, and paste uploads compile the same `crates/rimz/src/remote/mod.rs::RemoteTarget::exec_snippet`, so a directory target selects the workspace in each of them instead of having its suffix read as a session name.

An `Auto` target is resolved again each time a snippet runs. If a same-named directory appears or disappears between two runs, an attach and its link probe can select different workspaces. An explicit `session:` or path target pins the choice.

`crates/rimz/src/remote/mod.rs::RemoteTarget::parse` returns a `crates/rimz/src/remote/mod.rs::RemoteTargetError` whose message carries the expected shape or a fix. Four cases matter before you change the parser:

- A bracketed IPv6 host may open the string or follow the `@` that ends the user prefix (`crates/rimz/src/remote/mod.rs::parse_destination`). An `@[` after the first colon belongs to the suffix.
- For a non-bracketed destination, `crates/rimz/src/remote/mod.rs::parse_destination` splits user from host at the last `@`, matching `ssh` so usernames containing `@` keep the host clean.
- `~` and `~/…` normalize to `$HOME`, and `crates/rimz/src/remote/mod.rs::quote_remote_path` keeps an exact `$HOME` or leading `$HOME/` component outside the single quotes so the remote shell expands it while paths like `$HOMEBREW/x` stay literal under remote `HOME`.
- `~user` is rejected, because the single-quoted snippet would carry it literally into a junk path.

`crates/rimz/src/remote/mod.rs::SshDestination::parse` handles the colon-less `[user@]host` form that `rimz remote setup` accepts.

Aliases persist per machine at `$RIMZ_HOME/remote.toml` (`~/.rimz/remote.toml` by default), one `[[remote]]` table per entry, sorted by name and written with temp-file-plus-rename (`crates/rimz/src/remote/aliases.rs::RemoteAliases`). Unknown keys at the top level or inside a `[[remote]]` table fail the load (`crates/rimz/src/remote/aliases.rs::RemoteAliases`, `crates/rimz/src/remote/aliases.rs::RemoteAlias`).

| Field | Default | Effect |
| --- | --- | --- |
| `name` | required | Unique 1 to 64 ASCII alphanumerics, `-`, or `_`, never a leading `-`. Syntax and uniqueness are checked on every add, update, rename, load, and save. |
| `target` | required | Parsed through `RemoteTarget::parse` on add and update. Load checks names only, so a hand-edited bad target fails when `rimz remote connect` resolves it. |
| `reconnect` | `true` | `false` runs `ssh` with no supervisor. |
| `resume` | `true` | `false` passes `--no-resume` to the remote room. |
| `mux` | unset | Pins `--mux` for this alias's terminal attach. |
| `auto_forward` | `true` | `false` disables listener forwarding for this alias. |

`resolve_connect` in [`cli/remote.rs`](../../crates/rimz/src/cli/remote.rs) merges the alias with the invocation. An input containing `:` is a raw target and starts from all-true settings. A paired setting flag overrides the saved value only when passed, and the last flag in each pair wins. `--mux` on the command line wins over the alias. `update` (`resolve_update`) uses the same setting merge, keeps an omitted target, and takes `--no-mux` to clear the backend pin.

## The command RimZ runs on the host

Every remote command invocation ships one shell word to the remote login shell. The terminal attach (`crates/rimz/src/remote/mod.rs::guarded_snippet`) and the web prep one-shot (`crates/rimz/src/remote/web.rs::web_prep_spec`) both build it through `crates/rimz/src/remote/mod.rs::remote_exec_snippet`, in a fixed order:

1. Repair `PATH`, because a non-login shell often lacks `~/.cargo/bin`, `~/.local/bin`, `/opt/homebrew/bin`, and `/usr/local/bin`.
2. Run `command -v rimz`, or print the install fix and exit `127`. The supervisor maps that exit to `rimz remote setup <original-input>`.
3. For a `Path` target, run `test -d`, or name the missing path and exit `67`. The guard lives in the snippet so that one-shot connections, the interactive fallback, and any remote RimZ version refuse a missing explicit path before room birth.
4. Export the environment the remote room reads.
5. `exec` into `rimz`, testing for the directory first for an `Auto` target, so no shell survives between SSH and the room.

The probe stream (`crates/rimz/src/remote/link.rs::probe_stream_spec`) and the paste-upload channel (`crates/rimz/src/remote/upload.rs::upload_stream_spec`) share `crates/rimz/src/remote/mod.rs::control_helper`, which repairs `PATH` and execs `rimz remote <helper>` with the same target resolution. Both skip the missing-binary and path guards: a helper stream that cannot start is best-effort and must not print into the user's session. The remote installer (`crates/rimz/src/remote/setup.rs::install_snippet`) stages its download under `$HOME/.local/bin` and moves `rimz` into place with `mv` rather than copying, because copying a just-written file can stall on a filesystem block clone.

Test a snippet the remote login shell runs by executing the generated text under `sh`, and under `zsh` when present, with the network commands stubbed: a substring test cannot see a zsh-only reserved word such as `status`.

The host strips the seven `RIMZ_*` names (`mux::REMOTE_CLIENT_ENV`) at mux server birth, so room panes never inherit the remote client's attach context ([the identity pin](./multiplexers.md#the-identity-pin)). The host's launching `rimz start` and its attach client keep them through attach. `TERM` and `COLORTERM` stay as pane capabilities. The web prep snippet exports the subset marked in the last column.

| Variable | Carries | Web prep |
| --- | --- | --- |
| `RIMZ_REMOTE_LINEAGE` | A non-secret 16-hex identity for this local user and host plus this target, so a replacement attach can retire its own orphan ([retiring the predecessor](#retiring-the-predecessor-client)). | no |
| `RIMZ_REMOTE_SUPERVISED` | Set when the local reconnect supervisor owns the attach's stdout relay and interprets the session-loss exit. The host writes the private OSC `ESC ] 7717 ; rimz-room-open BEL` once, and flushes it after its mode-1007 bracket and immediately before it launches the mux client, even when stdout is not a terminal or color is off. | no |
| `RIMZ_REMOTE_CLIENT_VERSION` | The local binary's semantic version, for the skew gate. | yes |
| `RIMZ_REMOTE_FORCE_VERSION` | Set by `--force-version`, which downgrades a minor refusal to a warning. | yes |
| `RIMZ_REMOTE_RECONNECT` | Set on retry attempts only. It selects the room's [reconnect posture](#reconnect-posture). | no |
| `RIMZ_OUTER_SCROLL_BRACKET` | Set on a one-shot attach whose local launcher already owns the alternate-scroll bracket. | no |
| `RIMZ_CLIENT_SIZE` | Locally probed `<cols>x<rows>`, which seeds the sidebar when the remote birth has no pty. | yes |
| `COLORTERM` | `truecolor` when the local terminal advertises 24-bit color, which SSH does not forward. Web prep always exports it. | yes |
| `TERM` | Set by the `TermPlan` below. Web prep always exports `xterm-256color`. | yes |

`crates/rimz/src/remote/mod.rs::TermPlan` decides how the remote session resolves the local terminal. `ssh -t` carries `$TERM` across, and a remote mux client aborts when its terminfo entry is missing.

| Plan | When | Snippet |
| --- | --- | --- |
| `Keep` | `$TERM` is unset, empty, or one of the 14 names in `crates/rimz/src/remote/mod.rs::term_needs_terminfo_copy`: `xterm`, `xterm-color`, `xterm-16color`, `xterm-256color`, `screen`, `screen-256color`, `tmux`, `tmux-256color`, `vt100`, `vt102`, `vt220`, `ansi`, `linux`, `dumb`. | Nothing. |
| `Copy` | Any other name, and local `infocmp -x` produced a source. | Export `xterm-256color`, pipe the source through remote `tic -x -` with stdout and stderr discarded, then export the real name on success. |
| `Downgrade` | Any other name, and no usable `infocmp` source. | Export `xterm-256color`. |

### Reconnect posture

Room entry reads its posture once, in `StartPosture::detect` ([`cli/room/mod.rs`](../../crates/rimz/src/cli/room/mod.rs)), and the posture decides which prompts and notices a reconnect replays. A non-empty `RIMZ_REMOTE_RECONNECT` selects `Reconnect`. Without it, terminal stdin selects `Attended` and anything else selects `NoTerminal`.

`Reconnect` skips consent questions, the first-run multiplexer question and defaults line, and the resume prompt. It also skips version warnings and build drift, the non-repository root notice, untrusted-hook warnings, and restricted or undecided folder-trust notices. Version refusals and the resume, reset, web-daemon, and unresumable reports still print. A reborn room that needs hooks keeps the intro and table, but prints `Not asked on a reconnect` with the pointer to `rimz hooks install` in a room pane and to `rimz doctor` for missing hooks. `NoTerminal` keeps its `No terminal input` notice. A reattach to a live room skips hook detection whatever the posture.

### Version skew

The gate runs on the host, in `report_version_mismatch_notices`, and compares `RIMZ_REMOTE_CLIENT_VERSION` against the host binary. `crates/rimz/src/remote/version.rs::classify` treats identical strings as `Match`, otherwise compares the first differing numeric component of the `major.minor.patch` core and ignores prerelease and build suffixes. A client that exports no version produces no notice.

| Skew | Behavior | Exit |
| --- | --- | --- |
| `Match` | Silent. | none |
| `Patch` | Warn and proceed. Silent on reconnect. | none |
| `Unparseable` (either core is not `major.minor.patch`) | Warn and proceed. Silent on reconnect. | none |
| `Minor` | Refuse, unless `--force-version` downgrades it to a warning (silent on reconnect). | `65` (`REMOTE_VERSION_SKEW_EXIT`) |
| `Major` | Refuse. `--force-version` does not apply. | `66` (`REMOTE_VERSION_INCOMPATIBLE_EXIT`) |

Both exits reach the local side as fatal verdicts, and `known_remote_exit_message` names the upgrade fix. Under `RIMZ_REMOTE_SUPERVISED`, the host's refusal names both versions and the minor or major tier without generic setup advice, because the local line carries the fix for the target as typed. Without supervision the host prints the full upgrade advice.

### Retiring the predecessor client

On Zellij through 0.45.1 a client id can be reused before the queued removal of the old client drains, which leaves a reconnect painting into a dead client slot ([zellij-reference.md](../externals/mux-adapter/zellij-reference.md#cli-action-reply-association)). Before an executable Zellij attach, the remote `rimz` reaps the clients of its own lineage (`crates/rimz/src/cli/room/attach_exec.rs::reap_remote_zellij_predecessors`).

`crates/rimz/src/remote/mod.rs::remote_lineage` hashes a domain tag plus the length-prefixed local hostname, local user, remote host (`host_display`, without the remote user or IPv6 brackets), spec kind, and spec value with SHA-256, and hex-encodes the first eight bytes; length-prefixing keeps the field boundaries unambiguous. The same inputs always give the same value. A second attach from one machine and user to one target therefore moves the room, while attachments with different hostnames or users coexist. The hash sees the target text, never the resolved room: `host:repo` and `host:~/repo` can open one directory under two lineages, and two machines that share a hostname and user share a lineage. The remote user is not hashed, but the reaper only selects processes of its own uid, so two remote accounts never retire each other's clients.

`crates/rimz/src/mux/zellij/reap.rs::reap_lineage_clients` signals same-lineage `rimz` Zellij attach processes with `SIGTERM`, escalates to `SIGKILL`, and polls `zellij --session <name> action list-clients` until the human-client count falls (within `crates/rimz/src/mux/zellij/reap.rs::REAP_TIMEOUT`). That successful reply is the ordering fence: Zellij's screen worker has processed the predecessor's removal before the replacement attach registers. A predecessor started by an older binary that attached with the creation flag is not selected across an upgrade, and it dies with its SSH link.

The reap is best-effort. It is skipped in four cases: tmux, an attach invoked from inside the target multiplexer (so an explicit nested `--attach` cannot retire the outer client that displays that pane), an empty or missing `RIMZ_REMOTE_LINEAGE`, and platforms without a readable process environment. When the room has a workspace id, each reap records a `client_reaped` diagnostic with the killed pids, the client counts before and after, and settlement or timeout. A reap that does not settle prints `rimz: Zellij predecessor cleanup did not settle; attaching anyway` and attaches.

### The session-loss watchdog

Both tmux and Zellij can exit `0` when their attached session is destroyed, exactly as for a detach, so the exit code alone cannot tell the two apart. When `RIMZ_REMOTE_SUPERVISED` is set, the remote RimZ runs `RemoteRoomWatchdog` beside the mux client:

1. Every two seconds (`REMOTE_ROOM_WATCHDOG_INTERVAL`) it queries `session_liveness`. A `Live` answer arms the watchdog.
2. Once armed, a missing or exited session makes it kill and reap the attach client and exit `68`.
3. When the mux client exits on its own, the watchdog checks once more to cover the race between the last poll and the exit. It exits `68` only if it was armed.

A failed liveness query is unknown and preserves the client's status, so uncertain evidence never overrides an intentional detach. One-shot `--no-reconnect` attaches do not export the variable and keep the mux client's status.

## The connect loop

`supervise_remote` uses `LinkSupervisor::connect` for the first connection and `LinkSupervisor::recover` for every recovery. Both prove the transport out of sight, then hand the proven connection to a visible attach. `LinkSupervisor` owns the master, the held screen, and the outage state across terminal and web rounds.

```text
supervise_remote
     │
     ▼
 LinkSupervisor::connect ... wait_for_master behind the connection panel
     │                       reachability workers pace the attempts
     │                       ssh -M -N -o BatchMode=yes, then -O check
     │
     ├── Connected ───────►  initial Path target? test -d over the socket
     │                            │
     │                            ▼
     │                       start the probe stream, then ssh -t on the socket
     │                            │
     │                            ▼
     │                       Verdict::CleanExit → return to the caller
     │                       Verdict::Fatal     → typed error with mapped message and status
     │                       Verdict::Retry     → LinkSupervisor::recover
     │                       Verdict::Reattach  → new ssh -t on the live master
     │
     └── NeedsInteractive ►  one foreground ssh -t, initial connect only
                             (prompts are usable, and a failure there is fatal)
```

### Proving the transport

The background master proves transport and authentication before anything paints, so the panel never shows an all-healthy frame it cannot back. RimZ launches `SshAttachPlan::master` (`ssh -M -N -o BatchMode=yes`, stderr piped) on the control socket `<runtime home>/rimz/link/link-<pid>.sock` (`link::validated_control_path`, which refuses a path over the socket length limit). It then runs `ssh -S <socket> -O check` every 200ms with a 500ms timeout (`ReconnectPolicy::control_check_timeout`). On the initial connection, a `Path` target next runs `test -d` over the same socket (`SshAttachPlan::path_preflight`). Exit `1` is the one conclusive missing-path result: the connect fails with exit `67` and the path fix before the panel hands off. Any other exit, or a preflight that cannot start, defers to the normal attach, whose snippet guard checks again. The visible `ssh -t` reuses the socket.

`MasterState` in `cli/remote/supervisor.rs` has three variants, and each tick yields one outcome:

| State | Tick outcome | Condition |
| --- | --- | --- |
| `Idle` | enter `Connecting` | An attempt is due (immediately on the initial connection, then when the pacer allows) and the control directory prepares cleanly. |
| `Connecting` | connected | `-O check` succeeds and the panel's minimum display has elapsed. |
| `Connecting` | enter `Ready` | `-O check` succeeds while the panel still owes display time. |
| `Connecting` | failed | The child exits (checked before `-O check` and again before the deadline kill), or `master_deadline` (30 seconds) passes while the child is still running. |
| `Ready` | connected | The panel's release time arrives. |
| `Ready` | failed | The child exits. |

The pinned SSH options keep the attach alive only while the master is. The hidden master (`crates/rimz/src/remote/mod.rs::SshAttachPlan::master`) pins `ControlPersist=no`, `ConnectionAttempts=1`, and `ClearAllForwardings=yes`; when given a control path, `crates/rimz/src/remote/mod.rs::SshAttachPlan::attach`, `crates/rimz/src/remote/mod.rs::SshAttachPlan::path_preflight`, and `crates/rimz/src/remote/web.rs::web_prep_spec` share `crates/rimz/src/remote/mod.rs::control_options` to pin `ControlMaster=auto` with `ControlPersist=no`, so an attach that creates its own master stays tied to the supervised child rather than an inherited `ControlPersist` background process. An inherited `ControlPersist`, `ConnectionAttempts`, or forward therefore does not reach the hidden master. The pins do not cover `ForkAfterAuthentication`, so a user config that sets it to `yes` can send the master to the background, outside the supervised child. Identities, proxies, host-key policy, and authentication stay user-owned. Every attach and master sets `Compression=yes`, `ServerAliveInterval=5`, and `ServerAliveCountMax=3`. The master's `ConnectTimeout` is `master_connect_timeout` (5 seconds), and the visible attach keeps `ConnectTimeout=10`.

### The interactive fallback

A batch-mode master cannot answer a password, two-factor, or host-key prompt. On the initial connection, a master child that exits with stderr that `crates/rimz/src/remote/mod.rs::transport_failure` does not recognize releases the panel for exactly one foreground interactive attach. A master that times out never does. The fallback inherits stderr, so authentication prompts, banners, and host-key warnings stay usable.

A failure in that attach is fatal, so RimZ never loops a password prompt. The exception is an established `255`, which enters recovery. With no confirmed master, `settle` gets no evidence, and the attach is itself the master (`ControlMaster=auto`), so `~.` there ends the whole connection and reads exactly as a drop. Its stderr is inherited, so `attach_interrupted` never sees `Killed by signal 2.` either: a Ctrl-C that kills the remote command after establishment also reads as a drop and enters recovery. Recovery stays batch-only and retries until Ctrl-C.

### The handoff

The handoff keeps the alternate screen and click and wheel mouse reporting alive from panel to multiplexer. When the master is confirmed, the panel turns its checkpoints green and animates the yellow Multiplexer `attaching…` row for the rest of the minimum display. The final frame freezes that row with an arrow, parks the cursor on its symbol cell, and releases raw input without leaving the alternate screen or dropping mouse capture. The attached multiplexer paints directly over that frame, and residual scroll momentum stays a mouse event instead of becoming an arrow key.

`crates/rimz/src/remote/recovery.rs::RecoveryPanel::frame` derives each row's final status and detail for the current phase. `Active` selects the spinner (or the frozen handoff arrow), `Waiting` is dimmed, and `Checking` is an undimmed unknown checkpoint. On master confirmation every non-handoff row becomes `Ok` with the server's non-suspect detail, and the handoff row becomes `Active`. The CLI maps these statuses to glyphs and colors without reinterpreting stages or parsing detail text.

### The output relay

Every supervised attach pipes SSH stdout through `OutputRelay` in `cli/remote/relay.rs`, including the interactive fallback and connections too fast to show a panel. The relay decides whether host output is speech for the main screen or the start of the room.

Before the host's room-open sentinel or its first alternate-screen entry, printable text, CR, LF, or TAB counts as speech and releases the held panel. The relay then writes a separator and the host bytes on the main screen, where the text stays selectable in scrollback. Attaches after the first add `reconnected` to the separator. Redirected stdout gets no separator.

The separator (`separator_label`) is `── <target> · <HH:MM>[ · reconnected] `, with the target as typed, padded with `─` to 48 cells or the terminal width, whichever is narrower. A target too wide for the terminal is cut at a cell boundary and ends in `…`, so the time and the reconnect mark show whenever the terminal is wider than them. It starts at column zero and ends with CRLF. Its color comes from the CLI rule palette, and it is plain under `NO_COLOR`.

On a silent connect, the relay strips the room-open sentinel and, when a panel was held and color is on, draws a green ✓ at the panel's parked cursor. The multiplexer takes over without a main-screen flash. Escape-only output is held in order up to 16 KiB, and overflow surfaces it as speech. The sentinel ends the speech watch. Text after it is kept as an 8 KiB escape-free tail until the first alternate-screen entry, so a multiplexer that fails before painting has its error replayed on the main screen instead of lost with the panel.

An attach over a confirmed master also pipes and drains SSH stderr, so control-client diagnostics cannot paint over the frame. `attach_error_summary` filters direct and shared-connection close notices and maps `mux_client` and control-socket errors to `SSH control connection dropped`. A `255` exit over a confirmed master with no remaining diagnostic gets the same summary. That summary carries into recovery or the fatal message. A clean exit with captured stderr, the `~.` escape included, prints `rimz: detached from <host>`.

A local relay failure kills SSH and fails the connect instead of reconnecting.

A one-shot `--no-reconnect` attach runs no relay. It owns the alternate-scroll (mode 1007) save, disable, and restore bracket in the local process and exports `RIMZ_OUTER_SCROLL_BRACKET`, so the remote does not nest a second bracket. Under reconnect supervision the local side sets no bracket, and the remote RimZ owns it.

### The keyboard relay

With `[remote] paste` on (the default) and a terminal on stdin, every supervised attach runs SSH on a pty pair that `KeyboardPty` in `cli/remote/keyboard.rs` opens before the spawn. SSH's stdin is the slave; its stdout and stderr stay as above. The slave starts with the `TtyGuard` snapshot and the terminal's size, so SSH reads the shell's modes and size from it as it would from the terminal. The child is not moved to a new session: `/dev/tty` stays the real terminal, so a password or host-key prompt reads the keyboard itself. With `paste = false`, or stdin not a terminal, no pty exists and SSH inherits stdin. A pty or relay-thread start failure prints `rimz: keyboard relay unavailable, ssh reads the terminal: <error>` and the session runs on inherited stdin.

The relay thread owns the terminal only while SSH holds the slave raw (its `ICANON` flag clear). It checks the slave every 10ms while cooked and every 100ms while raw. On the raw flip it makes the terminal raw (`cfmakeraw` of the snapshot), copies the terminal's size to the slave, and sends SSH `SIGWINCH`, so a resize that arrived while cooked applies then. While raw it reads the terminal and writes the master, sampling the slave again when the terminal turns readable, so a key typed just after SSH left raw waits for SSH's prompt; a resize copies the size and signals SSH again. When SSH leaves raw mode the relay gives the terminal back in the snapshot's modes and stops reading it, so a prompt SSH then writes through `/dev/tty` reads the terminal unrelayed. Anything written to the slave is copied to stdout: SSH writes nothing there, but a local client such as `tmux attach` in the test shim paints through its stdin terminal.

The master is checked before the terminal on every wake. A master read that returns 0 or an error, or a failed master write, is the hangup: the relay stops in that pass, so input typed after the session ends stays queued for the shell. `run_ssh_session` drops its copy of the slave right after the spawn, since an open slave would hide the hangup. It stops the relay (`KeyboardRelay::finish`) before the output drain, so nothing reads the terminal while `TtyGuard::restore`, the reply fence, or the connection panel run. Any other relay error stops the relay, and the session loop (`check_keyboard`) reads it while the session runs: when SSH is still running 100 ms later, the attach fails as a stopped output relay does (SSH is killed, the terminal restored, no reconnect), with an error naming the keyboard relay, its cause, and `[remote] paste = false` as the way to connect without it, since a session left running would draw and take no key. When SSH has already exited, the error is one `rimz: keyboard relay stopped: <error>` line and the session's outcome stands.

Input passes through `crates/rimz/src/remote/paste.rs::InputScanner`, which holds a lone escape, a CSI sequence while it has only digits, `;`, and `:` (at most 32 bytes), and a bracketed paste while it can still be a path list (starts with `/`, no ASCII control bytes, at most 64 KiB counting its opening marker). When nothing more arrives within the hold the scanner asks for (`hold_deadline`: 50ms for an escape or CSI sequence, 200ms for a paste), it releases the held bytes as ordinary input. The relay starts that wait only once it has dispatched the last read. `Relay::dispatch` writes each scanned input unchanged and in order, except the two triggers an upload takes on an attach with a control socket ([the upload client](#the-upload-client)):

| Input | Written to the session |
| --- | --- |
| `Forward` (every byte outside a trigger) | always |
| `CtrlV` (`0x16`, `ESC[118;5u` as a press or repeat, or `ESC[27;5;118~`, the last two also with lock keys on, outside a paste; `ESC 0x16`, a legacy Alt+Ctrl+V, is `Forward`) | unless `Uploads::ctrl_v` takes it |
| `Paste` (a whole held bracketed paste) | unless `Uploads::paste` takes it |

`Relay::write_result` writes an upload's paste result at once when no bracketed paste is open in the input, and otherwise right after the byte that closes the open one, ahead of anything the same read typed after it, so a result never lands inside the user's paste or behind the Enter that follows it.

### Classifying the end

`crates/rimz/src/remote/mod.rs::ReconnectState::settle` turns a finished `ssh` into a `crates/rimz/src/remote/mod.rs::Verdict`, checking rows in this order. `crates/rimz/src/remote/mod.rs::attach_interrupted` checks the Ctrl-C row before `settle` runs, and only when the relay captured stderr (an attach over a confirmed master). The evidence is `(control alive, lived past gatetime)`, supplied by terminal attaches when a master exists (web tunnels pass `None`).

| Exit | Evidence | Verdict |
| --- | --- | --- |
| `255` with OpenSSH's `Killed by signal 2.` | any | Explicit Ctrl-C: return to the caller without retrying. |
| `0` | any | `CleanExit`: return to the caller. |
| remote RimZ precondition sentinel (`65`, `66`, `67`, `127`) | any | `Fatal`: surface the version, path, or install fix and keep the status through the typed CLI error. |
| session-loss sentinel (`68`) | any | `CleanExit`: report `remote room on <host> ended` and return. |
| `255` | established, master alive (process running and `-O check` passes) | `CleanExit`: the session closed without an exit status over a live connection, as `~.` does, whatever the gatetime. |
| `255` | established, and the master ended, the check failed, or there is no evidence | `Retry`: enter background recovery. |
| other nonzero | established, and the master ended or the check failed | `Retry`: SSH liveness outranks the attach status. |
| other nonzero | master alive, and the attach lived past gatetime | `Reattach`: print `rimz: remote session on <host> disconnected[ — <summary>] — reattaching` and replace only the multiplexer client over the existing SSH connection. |
| any other status | anything else | `Fatal`: report the status without reconnecting. |
| signal death | any | `Fatal`: treated as a deliberate kill of `ssh`. |

`MasterGuard::is_alive` requires a running child and a successful `ssh -O check` within `ReconnectPolicy::control_check_timeout` (500ms by default), and any check failure means not alive. The mux listener can close before its process exits during transport shutdown, so a process-only poll could mistake a real drop for `~.`.

A signal-killed remote `rimz` or a remote command exiting `255` can produce the same status over a live master. These also end the connect. The room survives, and the user can run `rimz remote connect` again.

A session counts as established once its link probe receives the first ack, once a master (initial or recovery) is confirmed, or once the foreground attach lives past the gatetime (30 seconds by default). Living past the gatetime is also the evidence that the multiplexer attach ran instead of failing at launch. `crates/rimz/src/remote/mod.rs::ReconnectState` keeps establishment across sessions, and `crates/rimz/src/remote/mod.rs::ReconnectState::settle_zombie_kill` records an intentional kill without classifying its signal exit as fatal.

`fatal_session_message` words an unknown fatal status. It names `ssh to <host>` when the attach was not established or died by signal. Otherwise it names `rimz on <host>`, and adds `before the room opened` unless the relay saw the sentinel or an alternate-screen entry. Known version, path, and install failures keep their specific fixes. The local report does not repeat the host's last stdout line.

## Terminal hygiene

`TtyGuard` in `cli/remote/tty.rs` keeps the local terminal usable across every session boundary. At connect it snapshots termios, first repairing a leftover raw tty (`crates/rimz/src/remote/tty.rs::termios_damaged`, `crates/rimz/src/remote/tty.rs::sanitize_flags`). After each SSH session it restores the snapshot. Without a snapshot (stdin is not a terminal, or its modes could not be read or repaired), the restore, the reply fence, and the emulator reset do nothing, and the emulator reset also needs stderr to be a terminal.

### The reply fence

Before every replacement attach, `settle_terminal_replies` fences off replies addressed to the dead SSH generation. It puts the tty in raw mode, writes a DSR status query (`crates/rimz/src/remote/tty.rs::STATUS_QUERY`, `ESC[5n`) to stderr, and discards input one byte at a time through the terminal's status answer (`ESC[0n`, or `ESC[3n` from a terminal that reports a malfunction, as `crates/rimz/src/remote/tty.rs::StatusReplyScanner` matches both). Terminals answer queries in order, so every DA1, DA2, or XTVERSION reply for the dead generation comes before the fence reply, and type-ahead after it reaches the replacement byte-exact. Without the fence, tmux passes a duplicate reply to the focused pane as keystrokes. The fence uses DSR because the dead client's outstanding DA1 reply would be indistinguishable from a DA1 fence reply, while a tmux client [sends no DSR 5 of its own](../externals/mux-adapter/tmux-reference.md#outer-terminal-queries).

The fence has three bounds:

- A terminal that ignores `ESC[5n` costs the full two-second cap (`SETTLE_MAX`) on every replacement attach. RimZ then flushes input and loses the type-ahead from that interval. A reply that arrives after the cap can still reach the replacement client: the cap bounds RimZ's wait, and this residual is accepted.
- When stderr is not a terminal, the query cannot be written. RimZ drains until 250ms of quiet (`SETTLE_QUIET`) and flushes. Ctrl-C ends this quiet-window drain at once, and during a fence it is discarded like any other byte.
- Keystrokes typed during an outage are discarded, because no session owns them.

Exit paths and the initial attach never drain terminal input, so the shell that regains the terminal keeps its type-ahead. The live `backend::tmux::remote_reconnect` integration suite exercises the fence against a real query-producing tmux client.

### Session end

Every session end runs one fixed sequence, in `run_ssh_session` and `RelayOutput::complete`:

1. Stop the keyboard relay, which leaves the terminal in the snapshot's modes.
2. Drain SSH pipe reads to EOF or a 200ms deadline. The bound does not cover synchronous stdout writes: a consumer that stops reading can block the relay, as it blocked SSH when stdout was inherited.
3. Restore the termios snapshot.
4. Resolve the panel guard's terminal modes without flushing its captured logs. If the host never entered the alternate screen, the guard restores its modes. Otherwise it is disarmed without writing terminal modes.
5. Leave the alternate screen when the relay's tracked screen is alternate or unknown (a non-saving alternate-screen exit or an output failure loses track of it).
6. Write `crates/rimz/src/remote/tty.rs::EMULATOR_RESET`. It pops kitty keyboard enhancement, disables bracketed paste, focus, and mouse reporting, enables autowrap, shows the cursor, resets the scroll region inside a cursor save and restore, resets SGR, and selects the normal keypad. It carries no alternate-screen leave and no cursor move.
7. Replay captured logs to stderr on the main screen from column 0, then any unpainted mux tail behind a separator, then the local end line. A CRLF is supplied wherever those writes leave an unfinished line.

While a panel guard owns the terminal, the tracing writer buffers warnings instead of writing through the frame. When the connect showed a panel, the relay keeps that log capture for the whole session, even after host speech steps off the panel, so step 7 replays it. A connection that lands inside the grace shows no panel and captures nothing, so its warnings write live through the multiplexer's frame. Fatal failures return immediately with their error in scrollback, without waiting for input.

## Reconnect pacing and reachability

`crates/rimz/src/remote/reachability.rs::AttemptPacer` decides when the next master attempt may start. It fuses the configured checkpoints under one rule: any positive result means the network is up, the network is down only after every configured checkpoint reports down, and an unknown first result stays optimistic. With no checkpoint configured, the network counts as up.

| Network | Pacing |
| --- | --- |
| Up | `reachable_retry` (2s) for `flat_window` (3 minutes), then doubling once per minute to `backoff_cap` (30s). |
| Down | `1s, 2s, 3s, …, 10s`, then `20s`, then `30s` for every later attempt. |

`wait_for_master` in `cli/remote/supervisor.rs` builds a fresh pacer for each wait, the initial connect and every recovery. Both ladders and the flat window therefore count from the start of the current wait and start over after every lost attach, however long the link has been flapping. Within a wait, two edges reset both ladders and the flat window and schedule an immediate attempt: a down-to-up network transition, and a change in the local route fingerprint. The fingerprint is the source address the kernel selects for a UDP route lookup toward `1.1.1.1:443`, and the lookup sends no packet.

Endpoint discovery (`resolve_dial_plan`) runs once per connect, in `LinkSupervisor::connect`, for terminal and web connects alike. `ssh -G -- <destination>`, bounded at five seconds (`SSH_CONFIG_QUERY_TIMEOUT`), reports the effective `hostname` and `port` after user config applies, and `crates/rimz/src/remote/reachability.rs::parse_dial_plan` turns them into a `crates/rimz/src/remote/reachability.rs::DialPlan`. A configured `ProxyJump` or `ProxyCommand` yields no plan, because a direct dial would not test the path SSH uses. A failed query or unparseable output also yields none. Without a plan there is no Server checkpoint and no zombie guard, and the internet checkpoint and route fingerprint pace attempts alone. DNS resolution stays per-dial, so a network change can supply a fresh address.

During initial connect and during an outage, the reachability workers run every second (`RIMZ_REMOTE_DIAL_MS`). Each round samples the route fingerprint, dials the endpoint with a two-second TCP timeout (`DIAL_TIMEOUT`), and, unless the connect is plain-line, fetches the internet checkpoint with a one-second HTTP timeout. A plain-line connect has no internet checkpoint, so the Server dial and the route fingerprint pace it alone. Before each dial, a packet-free route lookup finds the owning local interface. `crates/rimz/src/remote/reachability.rs::is_tun_interface` treats a name starting with `tun`, `utun`, `wg`, or `tailscale`, and any point-to-point interface, as reachable without a dial, because a direct probe can blackhole over such a route while SSH succeeds through it.

These workers drive presentation and pacing and never decide truth. The background master stays the end-to-end proof.

| `crates/rimz/src/remote/mod.rs::ReconnectPolicy` field | Default | Meaning |
| --- | --- | --- |
| `gatetime` | `30s` | Lifetime that makes an unconfirmed session count as established. |
| `reachable_retry` | `2s` | Flat retry delay while the network is up. |
| `flat_window` | `3min` | How long flat pacing lasts before it gives way to doubling. |
| `backoff_cap` | `30s` | Ceiling for both ladders. |
| `master_connect_timeout` | `5s` | Per-attempt TCP connect and SSH banner budget. |
| `master_deadline` | `30s` | Total lifetime of one background master attempt. |
| `control_check_timeout` | `500ms` | Timeout for each `ssh -O check` ControlMaster liveness probe. |

## The connection panel

An interactive terminal gets a full-screen panel for the initial connection and for each outage, shown after a 500ms grace (`RECOVERY_GRACE`). `panel_allowed` falls back to plain stderr lines when stdout is not a terminal, `RIMZ_NO_PROGRESS` is `1` or `true`, `TERM` is `dumb`, or an agent owns the terminal.

The panel has up to four rows, one per pipeline stage. Network rows hold their last settled result across attempts, including a regression to unreachable. The last row stays present throughout, so the centered layout is stable at handoff.

| Row | Checkpoint |
| --- | --- |
| Internet | `GET http://cp.cloudflare.com/generate_204` returning status `204`, with no redirects followed. Omitted when `RIMZ_REMOTE_INTERNET_PROBE` is empty, `0`, or not a valid HTTP or HTTPS URL (`crates/rimz/src/remote/recovery.rs::internet_probe_from_env`). |
| Server | The effective SSH endpoint from `ssh -G`. Omitted when there is no dial plan. |
| SSH session | The next master attempt. |
| Multiplexer (`Web tunnel` under `--web`) | Waiting until the master confirms, then `attaching…` (`opening…` for the web tunnel). |

`crates/rimz/src/remote/recovery.rs::StageStatus::Suspect` is the one non-obvious status. Once an SSH attempt has failed, a Server row that still answers TCP reads yellow with `answers TCP · SSH failing`, instead of green beside a failing connection. A TUN route reads `via TUN <interface> · TCP check skipped`, and becomes `via TUN <interface> · SSH failing` under the same condition.

Exactly one row animates (`crates/rimz/src/remote/recovery.rs::RecoveryPanel::frame`): the Internet row while waiting for the network (or the SSH session row when no Internet row is configured), the SSH session row while the network is up and the master is unconfirmed, and the last row after confirmation. The countdown and final OpenSSH stderr line fold into the SSH session row. The headline reads `⚡ Connecting to <host>` on the initial connection and `⚡ Connection to <host> lost` in recovery, above a dim line with the attempt number, elapsed time, and `Ctrl-C stops`. Once the master confirms, it turns green as `⚡ Connected to <host>`. The outage state (elapsed time and attempt count) lives on `LinkSupervisor` and spans every failed session until one is established, while the pacer restarts with each wait. The block is centered, with left-aligned rows and fixed label columns.

Once shown, the panel releases a confirmed connection no sooner than 1.5s after it appeared (`RECOVERY_MIN_DISPLAY`), so a fast reconnect spends the remaining hold on the attaching animation instead of flashing. A connection that lands inside the grace never shows a panel, a local ✓, or a handoff frame. Fatal failures release the panel and return their error and fix directly to scrollback, after the host startup text the relay surfaced.

Ctrl-C is polled as a terminal event in raw mode while the panel owns the terminal. It kills a pending master, restores the terminal, prints `rimz: connect to <host> stopped` (or `reconnect`) with the last error, and stops the supervisor. Once SSH owns the session's input (the keyboard relay forwards Ctrl-C as a byte, as the terminal did), OpenSSH reports a remote command interrupted by Ctrl-C as status 255 plus `Killed by signal 2.`, which `attach_interrupted` recognizes before transport classification when the stderr was captured ([the interactive fallback](#the-interactive-fallback) is the exception).

## Link health

When reconnect is enabled, the supervisor runs a long-lived probe stream over the same ControlMaster connection as the attach, so its measurements describe the user's session path instead of an ICMP round trip:

```text
ssh -S <control-sock> -o BatchMode=yes -- <host> '<PATH repair>; exec rimz remote link-stats ingest --session=<name>|--dir=<path>'
```

The local side writes one JSON line every two seconds (`LINK_PROBE_INTERVAL`), plus a stats-refresh line whenever the displayed RTT changes. The remote `ingest` replies with one JSON ack per line and republishes a sidecar file. A session's first stream skips this wait only when it starts on a confirmed master. Every other stream, the interactive fallback's first and every respawn, first waits for `crates/rimz/src/remote/link.rs::control_check_spec` to succeed: `ssh -S <path>` without `-O check` would open a fresh TCP connection when the socket is absent and measure a link nobody uses.

### Protocol

All four shapes carry the schema version `rimz.link.v1`. `LinkProbe` carries `seq`, `sent_at_ms`, and the stats settled before this line, so the remote file always holds a complete window. Its optional `forwards` field repeats the local supervisor's current forward record on every line, including stats refreshes, and its optional `opens_urls`, `idle_ms`, and `interval_ms` fields offer the laptop's browser to [the browser relay](#the-browser-relay). Besides acks, the remote `ingest` writes `LinkOpen` lines, `{"v":"rimz.link.v1","open":"<url>"}`, only to a laptop that set `opens_urls`. `LinkAck` carries `seq`, an optional `ports` array, and `ports_scope: "room"` whenever that array comes from room-scoped discovery. An ack without `ports` omits `ports_scope` too. `LinkStatsFile` carries the remote `received_at_ms`, the SSH client identity (`SSH_CONNECTION`), the latest stats, and the probe's optional `forwards` record. A probe lacking that field clears the previous value. Unknown forward-state tags normalize to `unknown` without discarding the record or link stats.

The `ports`, `ports_scope`, `forwards`, `opens_urls`, `idle_ms`, and `interval_ms` fields are optional so both skew directions keep working: an older peer can omit them, and readers ignore unknown fields. A scope-less port report or an unknown scope retains the legacy first-report baseline; a room-scoped report forwards listeners already present at attach. A probe whose version the remote rejects makes `ingest` exit `2`. The local probe loop treats exit `2` or `127` as terminal and stops probing for that session without touching the room.

### Measurement

`crates/rimz/src/remote/link.rs::ProbeWindow` keeps the latest 30 probes sent (`LINK_WINDOW`), unanswered ones included, and ignores an ack whose probe has already left the window. Loss is the miss percentage over settled probes. Stats-refresh lines (`crates/rimz/src/remote/link.rs::LinkMonitor::stats_refresh_probe`) are not measurement samples, and the window ignores their acks.

Misses and blackouts start counting only after the first accepted ack. Before it, `crates/rimz/src/remote/link.rs::LinkMonitor::check_blackout` returns at once: pending probes do not expire, and no blackout fires however long the stream stays silent. After it, a pending probe expires into a miss after the two-second timeout, and a late ack for an already-missed probe is ignored.

RTT is an EWMA whose smoothing factor adapts. A sample within 8% of the current value uses `alpha = 0.15`, and the factor ramps to `0.60` as the relative deviation approaches 50%, so a real path change moves the number quickly while jitter does not. The displayed value holds until the smoothed value moves at least 8ms, which keeps the badge steady. Each new probe stream discards its first ack sample without clearing the EWMA or displayed RTT (`crates/rimz/src/remote/link.rs::ProbeWindow::begin_stream`), because the stream execs a fresh remote `ingest` whose spawn cost would read as latency. A respawn keeps showing the last steady value until real samples arrive.

`crates/rimz/src/remote/link.rs::LinkMonitor` wraps the window and emits three `LinkEvent`s: `FirstAck` on the first accepted ack, `Blackout(duration)` when eight seconds (`LINK_BLACKOUT_AFTER`) pass after the last ack, latched so one outage produces one event, and `Recovered` on the next accepted ack after a latched blackout.

### The probe stream's lifetime

Each attach session starts its own probe thread (`probe_loop`) with a fresh `LinkMonitor`. Within the session, a stream that ends is respawned: after 1s when it had acked, otherwise on a doubling backoff from 1s to 30s. Once three streams in a row have ended without an ack (`PROBE_STREAM_BLACKOUT_FAILURES`), the loop also runs the blackout check between streams, so a stream that keeps dying after an earlier ack still raises its blackout. The thread stops when the session ends or on exit `2` or `127`, and `RIMZ_REMOTE_PROBE_MS=0` starts none.

### The session link machine

`crates/rimz/src/remote/link.rs::SessionLinkState` reduces gatetime, link events, and session boundaries into actions the supervisor renders. Outage state spans reconnects, and session-local state resets through `begin_session`.

| Input | Effect | Action |
| --- | --- | --- |
| `begin_session` | Clears session-local state, remembers whether an outage is open. | none |
| Elapsed reaches gatetime | Marks established. | `Restore`, when the outage open at `begin_session` is still open |
| `FirstAck` | Marks established, clears the zombie watch. | `Restore`, when an outage was open |
| `Blackout(d)` | Arms the zombie watch, opens a blackout outage when clear. | `NotifyBlackout(d)`, when no outage was open |
| `Recovered` | Clears the zombie watch. | `Restore`, when an outage was open |
| `transport_lost` | Marks the outage transport-lost, escalating from clear or blackout. | `NotifyTransportLoss`, once per outage |
| Zombie watch armed and established | Schedules the next check. | `VerifyZombie` |
| `finish` | Settles an exited child. | none |

`crates/rimz/src/remote/link.rs::SessionLinkState::finish` emits nothing on purpose: child exit outranks link presentation, so a session that ends while a blackout notification is queued reports its exit instead of a stall.

### The zombie guard

A suspended laptop or a NAT rebind can leave an SSH child holding the tty on a transport that will never carry another byte. OpenSSH keepalives (`ServerAliveInterval=5`, `ServerAliveCountMax=3`) reach exit `255` in roughly fifteen seconds for a hard loss, but a zombie transport can outlive them.

`verify_zombie` replaces the session only when three conditions hold: the session is established, its probe stayed silent past the blackout threshold, and a fresh endpoint dial succeeds (a TUN route satisfies the dial without one). If any one fails, RimZ waits, because a slow link and a dead link look identical from the blackout alone. When all three hold, RimZ kills the child with `SIGKILL` so the replacement can claim the terminal, prints `rimz: link to <host> confirmed dead — host reachable, session silent; reconnecting now`, and enters recovery. While the watch stays armed, the check repeats at the dial cadence (one second by default). The guard needs a dial plan and a nonzero dial cadence, so proxied configurations, `--no-reconnect`, disabled probes, probe version skew, and a stream that never acked rely on OpenSSH keepalive death alone.

### Publication and freshness

`ingest` writes the sidecar `<runtime>/lanes/link-stats.json` (`crates/rimz/src/remote/link.rs::stats_path`, through `RuntimePaths::lane_path`) with temp-file-plus-rename cache semantics, and the sidebar reads it on every enrichment fold. When the probe stream ends, `ingest` removes the sidecar if its `client` still matches this connection's `SSH_CONNECTION`. Age expiry covers hard drops where no shutdown ran. `crates/rimz/src/remote/link.rs::LINK_STATS_EXPIRE` supplies the same 120-second expiry to the sidebar and `remote ports`. Local rooms never have the file, so their footer shows no badge.

| Age | Freshness | Footer |
| --- | --- | --- |
| Up to 10s | Fresh | The measured badge, or `⇄ …` while RTT is still warming. |
| 10s to 120s | Stale | `⇄ stale` in the muted tone. |
| Past 120s or stamped ahead of the host clock | Expired | No badge. |

### Two health scales

The module keeps a stepped scale for alerting and a continuous one for the badge. Mixing them up is an easy bug.

`LinkTier` is the stepped scale. The type lives in `ids` beside the other shared classification enums, and the snapshot's `SidebarLinkHealth` record embeds it. `crates/rimz/src/remote/link.rs::link_tier` owns the thresholds and takes the worse of the two axes:

| Axis | Good | Degraded | Bad |
| --- | --- | --- | --- |
| RTT | up to 150ms | 151 to 400ms | above 400ms |
| Loss | 0% | 1% to 10% | above 10% |

`crates/rimz/src/remote/link.rs::link_badge_heat` is the continuous scale: latency maps linearly over `100..=400ms`, loss over `0..=30%`, and the badge takes the worse axis. The renderer turns that `0.0..=1.0` value into a tone through `Theme::heat_tone` ([theme.md](./theme.md)), which keeps the link module theme-free, and adds bold at the red end so a critical link stays loud without color. A warming badge with no RTT sample returns `None` and paints the neutral resting tone. The badge appends `{n}%` only when loss exceeds 10%.

The scales disagree on purpose: low nonzero loss can open an alert episode while the badge still reads close to green.

### Alerts

Alerts split across two delivery paths, by who can still reach the user. The delivery channels for each event are tabled in [sidebar/notifications.md](./sidebar/notifications.md#remote-link-alerts).

The local supervisor owns outage alerts, because a dead link cannot rely on the remote-rendered sidebar. On a terminal attach, the first confirmed transport loss in an outage (an OpenSSH drop or a zombie kill, including one that follows a probe blackout) and every link-restored edge emit terminal-local OSC and BEL (when stderr is a terminal) plus notification handlers, each as far as the `[notifications]` settings allow. A probe blackout emits the terminal-local signals only, because it is a local stall and not a confirmed drop.

The remote sidebar owns degraded-but-alive links. They surface through the footer badge alone and raise no bell or handler. `LinkNotificationState` in `sidebar/notify.rs` still bounds a health episode for the record: ten seconds of fresh degraded or bad stats opens one, thirty seconds of fresh good stats closes it, and stale stats pause both clocks. An expired or missing sidecar closes an open episode at once. Each edge writes a `link_alert` diagnostic carrying the tier, RTT, miss percentage, episode start, and recovery duration.

## Paste uploads

### The receiver

`rimz remote upload (--session <name> | --dir <path>)` is hidden, resolves the room as `link-stats ingest` does (`room_store` in `cli/remote/link_stats.rs`), and refuses when the room has no store. Its wire is four steps, each line JSON, and both sides ignore unknown fields:

1. The laptop sends `{"v":"rimz.upload.v1","limit":<bytes>,"files":[{"name":"<base name>","size":<bytes>}, ...]}`.
2. The receiver answers `{"ok":true}` when ready, or `{"error":"<reason>"}`. A header of another version exits 2 without a line, as an older receiver's unknown subcommand does.
3. The laptop sends each file's bytes in header order, exactly `size` each, then closes stdin.
4. The receiver answers `{"ok":true,"paths":["<absolute path>", ...]}`, or `{"error":"<reason>"}`.

The receiver judges the limit from the header alone: a transfer whose sizes sum above `limit` is refused before a byte is read, with a reason that names both sizes and `paste_max`. Each transfer lands in its own temp unit, `<room state>/tmp/_upload-<id>/` (`StatePaths::ensure_upload_unit`), where `<id>` is the receiver's start time in hex and its pid. A file keeps its base name with control characters replaced by `_`; an empty, `.` or `..` name becomes `file`, and a repeated name is numbered before its extension (`same-2.png`). A stream that ends before its last byte, or sends nothing for 30 s, removes the unit and its lane row and exits non-zero without a result line. The paths are sent only once every file is complete and still on disk.

### The upload client

`Uploads` in `cli/remote/upload_client.rs` holds one attach's triggers. `supervise_remote` hands it an `UploadRoute` (target, control path, and `[remote] paste_max`) through `KeyboardPty::open`; a plain attach, whose `ProbeHandle` has no control path, gets none, and its Ctrl+V and pastes are written as typed. Every decision runs on the relay thread, so later keystrokes keep their order behind it:

| Input | State | Outcome |
| --- | --- | --- |
| Ctrl+V | an upload running, less than 1 s (`REPEAT_WINDOW`) since its ready line | swallowed as a key repeat |
| Ctrl+V | an upload running, later | the upload's ssh child is killed and nothing is pasted |
| Ctrl+V | an empty clipboard read less than 0.5 s ago (`NOTHING_REUSE`) | written as typed, without a new read |
| Ctrl+V | otherwise | [the clipboard](#the-clipboard-reader) is read; files or an image upload, anything else is written as typed |
| `Paste` | no upload running, and `parse_drop` reads its payload as paths that each open as a regular file | those files upload |
| `Paste` | otherwise | written as typed |

An upload opens every file before it starts, without blocking and without taking a controlling tty (`O_NONBLOCK | O_NOCTTY`), and checks the opened handle is a regular file, so a FIFO or a device path cannot stall the relay; a file it cannot open, or one that is not a regular file, writes the trigger as typed. It then runs `crates/rimz/src/remote/upload.rs::upload_stream_spec`, `ssh -S <control path> -o BatchMode=yes -T -- <dest> <receiver snippet>` (`-T` overrides a `RequestTTY` in the user's ssh config, since a remote tty would rewrite the binary stream), with stderr on `/dev/null` (the fallback attach inherits the terminal's) and waits up to 5 s (`READY_WAIT`) for the receiver's ready line. An exit, a timeout, or anything other than a ready or error line makes the receiver unusable: the child is killed and the trigger is written as typed, which is also what an older receiver (exit 2) or a host without rimz (exit 127) gives. An error line takes the trigger and pastes nothing, and the child is left to exit after the receiver's failure hold. Once ready, a `remote-upload` thread streams each file's bytes, closes stdin, reads the result, and reports it through a channel and a wake pipe that `Relay::wait` selects on. A file that shrank while it streamed closes the stream short, which the receiver reads as a cancel. The relay writes `drop_paste` of the returned paths through `Relay::write_result`. Dropping `Uploads` at the session's end kills a running upload, so its paste never lands; finished and killed children are reaped on their own threads.

### The clipboard reader

`cli/remote/clipboard.rs` runs one reader per Ctrl+V, bounded at 2 s (`CLIPBOARD_WAIT`, then the reader is killed), with the path of a fresh PNG in a private `rimz-paste-<pid>-<time>` directory under the temp dir as its argument. Its stdout is `files` and one absolute path per line, `image` and the PNG's path, or `none`; anything else, a failure, or a timeout reads as nothing to upload. On macOS the reader is `osascript -l JavaScript` running `MAC_CLIPBOARD_SCRIPT`, which checks file URLs before image data because Finder publishes a copied file's icon beside its URL, and converts a TIFF-only image to PNG. `RIMZ_REMOTE_CLIPBOARD_BIN` replaces it, and elsewhere it is the only reader. The PNG is opened and unlinked before its upload starts, and goes up as `clipboard-<local time>.png`.

### The upload lane

The receiver alone writes `<runtime>/lanes/upload.json` (`crates/rimz/src/remote/upload.rs::lane_path`), atomically, followed by a sidebar store-delta wake. The record (`crates/rimz/src/remote/upload.rs::UploadLane`, version `rimz.upload-lane.v1`) carries the transfer id, `running` or `failed`, the bytes received, the total, a failure reason, and the receiver's clock in milliseconds. A running record is written when the transfer is accepted and then at most every 250 ms while bytes arrive. A finished or cut transfer removes the record, with a wake, only while it still carries its own id: two transfers into one room share the lane, last writer wins. A failure record stays for 8 s (`crates/rimz/src/remote/upload.rs::UPLOAD_FAILED_HOLD`, covering the 5 s `crates/rimz/src/sidebar/timing.rs::UNWATCHED_FOLD_INTERVAL` plus one pass), while `crates/rimz/src/cli/remote/upload_receiver.rs::Lane::fail` also records `DiagEvent::UploadFailed` for `rimz doctor`, then the receiver removes the lane record the same way. The sidebar's fold (`sidebar::enrich::fold_upload`, through `crates/rimz/src/remote/upload.rs::UploadLane::live_at`) drops a running record older than 10 s (`crates/rimz/src/remote/upload.rs::UPLOAD_RUNNING_STALE`, so that a dead receiver's row does not stay), a failed one older than 8 s, a record stamped ahead of the host clock, and an unreadable or other-version file, and carries the rest as `SidebarSnapshot::upload`: a running upload draws the [paste upload row](../interface/sidebar.md#paste-upload-row) above the footer, and a failed upload draws the `upload failed` chip on the footer.

## The browser relay

A room pane's `BROWSER` is the helper script `<state>/rimz-browser` (`StatePaths::browser_helper`), which `room::browser_env` rewrites at each `RoomContext::new` when its text differs (`crates/rimz/src/remote/browser.rs::helper_script`, a shell script so `BROWSER` stays a single program path) and which execs `rimz remote open-url -- "$@"` through the room's `room_bin` copy when one exists. It sits beside `room_bin` outside every lifetime class, so a reset (`rimz reset`, or the recovery reset inside `RoomContext::ensure_healthy`, which reuses its context) never leaves a pane's `BROWSER` naming a missing file. `room::browser_env` sets `BROWSER` and `RIMZ_USER_BROWSER` in the pane environment through `crates/rimz/src/remote/browser.rs::room_env`: the ambient `BROWSER` is saved unless it is already a helper (a room started from a pane), in which case the ambient saved value carries forward. `RIMZ_USER_BROWSER` is in `SessionOptions::birth_env_keys`, so the tmux re-stamp of a live session's environment (`TmuxBackend::ensure_session`) skips it once `show-environment` finds it, keeping the value of birth; a session from before the key gets it at its first ensure. Zellij stamps the environment only at server birth. `BROWSER` must be one absolute path with no `:` or `%` (`crates/rimz/src/remote/browser.rs::browser_value`), since openers read it as a `:` list with `%s` substitution. Every opener a room process spawns, the helper's own and `cli::launch_browser`'s, runs `crates/rimz/src/remote/browser.rs::restore_user_browser_env`, so `xdg-open` reading `BROWSER` never reaches the helper again.

### The open stream

A laptop that can open pages (`cli::can_open_pages`: not an SSH session without a display, and its platform opener on `PATH`) sets `opens_urls` on every probe, with `idle_ms`, how long ago its terminal last took input (the atime of the stdin tty), and `interval_ms`, its probe interval. On the first such probe, the host's `ingest` starts a thread that binds `<runtime>/sock/link-open-<pid>.sock` (`crates/rimz/src/remote/browser.rs::socket_path`, mode 0600), first removing every `link-open-*.sock` whose pid is gone (`kill(pid, 0)` is `ESRCH`). That thread serves the socket, one helper at a time, each connection bounded by a 2 s read and write timeout; it polls the listener at most a second at a time, retries interrupted and aborted accepts, waits out descriptor exhaustion, and binds the socket again whenever its file is gone and `sock/` exists, as after a room reset, so a link up across a reset relays again without reconnecting. It removes its own socket when it exits. An old laptop never sets the field, so its `ingest` binds nothing.

The socket speaks `rimz.open.v1`, one JSON line each way per step:

1. `ingest` writes `{"v":"rimz.open.v1","active_at_ms":<ms>}`, the probe's receive time on the host clock minus its `idle_ms` (`crates/rimz/src/remote/browser.rs::active_at_ms`), `active_at_ms` omitted when the laptop sent no idle time. A link whose last capable probe is older than three of its intervals (`crates/rimz/src/remote/browser.rs::open_fresh_for`, 6 s for a probe with an absent or zero `interval_ms`) writes nothing and closes: a laptop that slept or lost its network leaves the stream open with nobody reading it.
2. The helper writes `{"v":"rimz.open.v1","url":"<url>"}`, or closes without one.
3. `ingest` checks the URL with `crates/rimz/src/remote/browser.rs::web_url`, writes `{"v":"rimz.link.v1","open":"<url>"}` (`crates/rimz/src/remote/link.rs::LinkOpen`) on the probe stream's stdout under the same lock as its acks, and answers `{"v":"rimz.open.v1"}`, or `{"v":"rimz.open.v1","error":"<reason>"}` when the URL is refused, the link went quiet since step 1, or the stdout write fails.

The helper (`cli/remote/open_url.rs`) reads the status of every `link-open-*.sock` in the room's `sock/` directory, each on a connection of its own closed within 500 ms, and offers the URL to one link at a time in `crates/rimz/src/remote/browser.rs::relay_order`: latest `active_at_ms` first, links without one last. Each offer connects again, reads a fresh status within 3 s (none means the link went quiet, and the helper moves on), sends the URL, and waits up to 3 s for the reply, so no ingest's server waits on a helper busy with a link ahead of it. It stops at the first reply that names no error. A dead socket refuses the connect, a quiet link sends no status, and a stream whose SSH channel has closed fails the stdout write, so each one moves the helper to the next link. With none left, and unless `cli::ssh_without_display` holds, it execs the user's saved `RIMZ_USER_BROWSER` with `BROWSER` and `TMPDIR` restored, so the caller gets that program's stdio and exit status: `crates/rimz/src/remote/browser.rs::user_browser_argvs` lists the candidates, each non-blank `:` entry in turn, trying an entry containing `/` and no `%s` first as one program path and then split as shell words (substituting `%s` or appending the URL), never a helper, and the helper tries the next when an exec fails. A failed exec, no saved browser, or an SSH session without a display carries on to `cli::launch_browser`, which skips that session too, then copies by OSC 52 (`crates/rimz/src/remote/browser.rs::clipboard_sequence`, base64-encoded so no raw URL byte reaches the terminal) to `/dev/tty` and exits 0, and exits 1 when the copy fails or the URL is refused. A URL `crates/rimz/src/remote/browser.rs::web_url` refuses (a control character or whitespace, checked before `url::Url::parse` because that parser silently strips tabs and newlines; malformed syntax; a scheme other than http or https; or no host) is never offered and never copied.

The laptop's probe reader parses each host line with `crates/rimz/src/remote/link.rs::parse_host_line`: an ack feeds the `LinkMonitor` as before, and an open line goes to `crates/rimz/src/cli/remote/supervisor.rs::open_relayed_url`, outside health accounting. That function checks the URL with `web_url` again, opens it with `cli::launch_browser`, which starts the opener through `child_process::spawn_detached_reaped` so a long-lived connection leaves no zombie, and appends an `Assist::LinkOpen` with the host, the URL's scheme and host (omitting path and query because sign-in links can carry secrets), and the opener's error. A refused URL opens nothing and appends nothing. An open line never parses as a `LinkAck`, so an older laptop drops one, and an older host sends none.

## Port auto-forwarding

A dev server started in a room pane, before or after attach, becomes reachable on a local loopback port, with no second SSH command. Discovery rides the probe ack, so the feature needs the supervised link and is off under `--no-reconnect` and `--web`.

On the host, `ingest` samples `/proc/net/tcp` and `/proc/net/tcp6` at most every five seconds. `crates/rimz/src/remote/forward.rs::candidate_listeners` parses the socket inode and keeps listeners in state `0A`, owned by the room user's uid, on port 1024 or above, and bound to a loopback or wildcard address. For previously unseen inodes, `crates/rimz/src/proc/mod.rs::socket_inodes_for_env` walks same-uid processes once per sweep, reads their socket fds (at most 4096 per process), and checks `RIMZ_WORKSPACE_ID` in their environments. Any owner with this room's pin qualifies; another room's pin, no pin, and unreadable or unresolved owners do not. Positive and negative verdicts stay cached until the inode leaves the candidate tables. `crates/rimz/src/remote/forward.rs::candidate_ports` filters by those verdicts before deduplicating, sorting, and taking at most 32 ports. Each ack repeats that array with `ports_scope: "room"`. Non-Linux hosts, or unreadable procfs tables, send neither field; the connection is otherwise unaffected.

Agent CLIs' own room-started listeners qualify too, including OpenCode's loopback server and Antigravity's local API. No agent-specific or ephemeral-port exclusion applies. A nested `rimz remote connect` run from a room pane qualifies the same way: the `--web` relay its process binds (`crates/rimz/src/remote/web.rs::bind_local_relay`) and the `ssh -L` forwards of its child inherit the pin. They are forwards the user started, so no exe or argv0 rule excludes them. A server that strips its inherited environment cannot qualify. RimZ's ttyd daemons, web gate, and temporary stock-index ttyd start through `without_ttyd_launch_context`, which removes the room pin. A gate started by an older RimZ keeps its inherited pin until `rimz web restart`.

Locally, `crates/rimz/src/remote/forward.rs::PortSync` diffs the reports:

- A room-scoped report opens its ports immediately, including the first report, up to 16 active forwards.
- A scope-less or unknown-scope report (`crates/rimz/src/remote/forward.rs::PortSync::observe`) takes a permanent first-report baseline and opens ports absent from that baseline. The report that takes the baseline opens and closes nothing, and the rules below do not count it as a report. A room-scoped report never inherits the legacy baseline.
- An active forward missing from three consecutive reports is dropped, while `limit`, `refused`, and `no_local_port` entries drop on the first report that omits them.
- An open whose `ssh -O forward` fails is held until that listener disappears from a report and later returns. Its state keeps the error line of an SSH that exited with one, and RimZ's own error otherwise. Listeners over the cap wait for a slot in port order, and a failed local-port allocation is retried in the same order.

Each remote port pins a local port for the whole connection, even while its listener is stopped. `crates/rimz/src/remote/forward.rs::PortSync::choose_local_port` tries the pin, or the remote port when it has no pin, then the next sixteen higher ports, then an OS-assigned loopback port. Another remote port never takes a pinned local port, even an inactive one. A pin moves only when its own port is busy at reopen. `local_forward_port_available` treats a candidate as busy when binding `127.0.0.1:<local>` fails, or a TCP connect to `127.0.0.1:<local>` or `[::1]:<local>` succeeds (each connect has a 50 ms timeout). Connect checks precede the bind probe: a concurrent SSH fork can inherit the temporary listener until exec, which would make a later connect reach the probe itself. The bind is released before SSH's own bind, so a race can still become an SSH refusal.

Only a successful remap raises a local terminal notification, respecting notification preferences and running no handlers. Its title is `RimZ: port remapped` and its body is `Port {remote} forwarded to localhost:{local} ({tried} is busy here)`, where `tried` is the pin or remote port tried first. A same-port open, a refusal, and the cap send none. The forward is `ssh -O forward -L 127.0.0.1:<local>:localhost:<remote>` (`crates/rimz/src/remote/forward.rs::open_spec`) on the live master with a two-second timeout, and `ssh -O cancel` with the identical pair closes it (`crates/rimz/src/remote/forward.rs::cancel_spec`), so the local side never listens on a public address.

The legacy baseline and active set live for the whole `rimz remote connect`, across probe-stream and transport replacements. Each active forward is held on the current master or lost. Immediately before transport recovery replaces the master, `supervise_remote` marks its forwards lost. The next attach session's probe thread reopens only those lost forwards before reports resume (`reopen_port_forwards`). A `Reattach` keeps the healthy master and its held forwards untouched: no local bind check, new forward request, or notice. They remain tracked and close when their listeners disappear. The master's exit tears every forward down at detach. Restarting `rimz remote connect` takes a new legacy baseline, when the host sends scope-less reports.

`crates/rimz/src/remote/forward.rs::ForwardRecord` carries the original target, displayed host, supervisor pid, supervisor-start and publication timestamps, `auto_forward`, and tracked listeners. Entries carry the remote port, optional local pin, state (`forwarded`, `reopening`, `limit`, `refused`, `no_local_port`, or `unknown` for an unrecognized peer state), the state's `since_ms`, and an error only for `refused`. Only an existing forward lost with its master is `reopening`; report-driven opens stay out of the record until they settle. `crates/rimz/src/remote/forward.rs::PortSync` receives timestamps from its caller; an unchanged state keeps its age.

From the start of `supervise_remote`, including the wait for the first master, the supervisor holds a `WorkspaceLock` on `<runtime_rimz_root()>/link/forwards/<pid>.lock` before publishing `<pid>.json`, and removes both on return, including an interrupted connect. The directory comes from `disk::paths::forward_records_dir` and uses the control socket's private-runtime hardening. Publication uses `write_temp_then_rename_cache` when the snapshot changes. A directory, lock, or publication failure warns at most once per connection and disables only its machine file; forwarding and probe-line records continue from memory. If creation failed at start, the supervisor retries it once, silently, after the initial connect wait. The supervisor-start timestamp never resets when the master comes up. The lock stays close-on-exec, so SSH children cannot keep a dead supervisor visible. Machine readers show only locked records; acquiring a free lock lets them remove a dead record and its lock. Even `--no-auto-forward` publishes an empty record, while `--web` and `--no-reconnect` publish none.

`rimz remote ports` uses a fresh (neither expired nor stamped ahead of the host clock), version-compatible participant-room sidecar for connection scope, otherwise the machine's live records, oldest supervisor first. Multiple connections to one room follow the sidecar's last-writer rule. A legacy sidecar without `forwards` reports no forward data. Local ages are `now - since_ms`; in-room ages are `(at_ms - since_ms) + (now - received_at_ms)`, never a subtraction between machines' clocks. Its JSON replaces each entry's `since_ms` with `age_secs`; the [reference](../reference/cli/remote.md#inspect-forwarded-ports) defines the human view.

The laptop appends a `port_forward` assist for each report-driven SSH open attempt (`PortAction::Open`), including when a listener returns after being closed, and once when that listener enters `no_local_port`. Allocation retries keep that state's age and repeat neither its held assist nor its warning; a later successful open still appends its assist. Successful opens carry the local port; failed attempts omit it and carry an error. `PortAction::Reopen`, including allocation retries after a master replacement, and over-limit listeners append nothing. The record follows the observer, so it appears in the laptop's `rimz stats`, not the host's. The host never appends on receipt, avoiding replay on each probe or stream restart. `crates/rimz/src/harness/assist_log.rs::Assist` owns the record schema ([stats.md § Assist events](../reference/cli/stats.md#assist-events)).

## Web tunnels

`rimz remote connect <target> --web` opens the remote room in a local browser and stays in the foreground supervising the tunnel. The tunnel target, the local auth relay, and its security boundary belong to [web.md](./web.md#remote-rooms). This section covers only how the tunnel rides the SSH supervision above.

`run_supervised_web` creates a `LinkSupervisor`, which establishes the initial master through `wait_for_master` with a Web tunnel row in place of Multiplexer. `WebRounds` keeps the relay port and target together and runs each round with either a master control forward or an owned tunnel child. Each round runs three steps over the confirmed master:

1. Run remote `rimz web open --print --json` as a non-PTY one-shot with stderr inherited. A prep exit of `255` is a transport failure: it enters recovery when the round has a confirmed master, and is fatal in the masterless round below. `127`, `65`, `66`, and `67` get the same fatal messages as terminal attach. Any other failure aborts.
2. Reserve a fresh ephemeral local port and install `-L 127.0.0.1:<ephemeral>:127.0.0.1:<tunnel_port>` through `ssh -O forward` on the master (`crates/rimz/src/remote/web.rs::web_control_forward_spec`). The first round binds the user-facing relay port, and later rounds retarget the relay at the new forward.
3. On the first round, print the URL to stdout, open the browser best-effort, and print `rimz: tunnel up` to stderr. Later rounds print `rimz: tunnel to <host> restored`. Then wait on the master until Ctrl-C or transport exit.

Every round returns one exit record (code and port readiness), including a prep transport failure and a readiness exit, and the loop settles it once. The confirmed master or the accepting local port marks a round established, so a transport exit `255` after either proof calls `LinkSupervisor::recover`, which runs `wait_for_master` again behind the panel. Recovery repeats prep so a changed remote port or credential is picked up, and the browser URL stays stable because only the relay's upstream changes. The `-O forward` client exits once the master confirms the listener, so its clean exit is not a detach. The web path runs no probe stream, zombie guard, or port auto-forwarding.

An initial connection that needs interactive authentication runs one round without a master: prep uses a direct connection, and the tunnel is a separate `ssh -N` child (`crates/rimz/src/remote/web.rs::web_tunnel_spec`). Recovery after it is batch-only. `--no-reconnect` (`run_direct_web`) skips the supervisor and panel entirely and uses the same direct prep and tunnel child. The tunnel pins `ControlMaster=no`, `ControlPath=none`, and `ControlPersist=no` so ambient SSH multiplexing cannot move the forward away from its foreground child, and the command exits when that child ends.

## Bandwidth attribution

`rimz pane bandwidth --secs 5` measures what a room costs its link. It samples the room it runs in and reports each pane's Linux process write-rate, plus the SSH wire-rate when an SSH client is attached. It must run on the Linux host serving the room, as the room's user, and without `sudo`, because privilege escalation resets backend and socket resolution away from the room. The accounting lives with the pane primitives in [`pane/bandwidth.rs`](../../crates/rimz/src/pane/bandwidth.rs), and [`cli/pane/bandwidth.rs`](../../crates/rimz/src/cli/pane/bandwidth.rs) owns sampling and presentation. This page documents it because the `WIRE(ssh)` rows describe the remote transport.

The command resolves the current workspace session, lists panes through the selected backend, pins each pane's root process tree at the start of the window, and reads `/proc/<pid>/io` `wchar` before and after the sleep. For a remote room it also matches the attached mux client's `SSH_CONNECTION` tuple to its socket and reads `ss` TCP_INFO counters (`bytes_acked`, `bytes_received`) over the same window. These print as `WIRE(ssh↑)` for egress to the client and `WIRE(ssh↓)` for ingress.

The two numbers measure different points in the pipeline, which is why the command reports both. Per-pane rows are producer write-rate, including non-pty writes such as transcript files. Between there and the socket, the multiplexer diffs and throttles output to the focused tab, and SSH compresses the payload. `WIRE(ssh)` is what crosses the link, and it is normally far below the per-pane sum.

Three notices replace the report when the host cannot support it: no Linux write-rate counters, panes that resolve to no root process, and unreadable `/proc/<pid>/io` entries. macOS process disk counters stay out on purpose, because they would misrepresent terminal output. `WIRE(ssh)` is omitted for local rooms, for rooms with no attached SSH mux client in the process table, and where `ss` is unavailable.

tmux reports pane root pids natively. Zellij pane pids come from the process table through the same matcher the sidebar metrics path uses, so an active uniquely named foreground command binds while an idle look-alike shell abstains. Because the sampler pins the process tree at the first snapshot, short-lived children born mid-window can escape the sample. A longer window catches persistent high-churn TUIs.

## Test seams

Attach behaviour that needs a subprocess lives in [`tests/integration/`](../../crates/rimz/tests/integration/AGENTS.md), and rendered outage and reconnect flows belong to the [journey tier](../contributing/gates.md#test-profiles).

The table lists the module's test overrides. Every other duration is fixed, so a test satisfies it or waits it out. A test passes the two-second DSR fence (`SETTLE_MAX`) at once by answering `ESC[5n` with `ESC[0n`. The fallback quiet window (`SETTLE_QUIET`, 250ms), the panel tick (`PANEL_TICK`, 80ms), and the control-master check interval (`CONTROL_MASTER_CHECK_INTERVAL`, 200ms) are waited out.

| Variable | Controls |
| --- | --- |
| `RIMZ_SSH_BIN`, `RIMZ_INFOCMP_BIN` | Binary overrides. Every remote `ssh` invocation resolves through `crates/rimz/src/remote/mod.rs::ssh_program`. `crates/rimz/tests/fixtures/ssh-trace` is the standard shim; on an upload channel it runs the real receiver named by `RIMZ_TEST_SSH_UPLOAD_RIMZ` against `RIMZ_TEST_SSH_UPLOAD_DIR`. |
| `RIMZ_REMOTE_CLIPBOARD_BIN` | The [clipboard reader](#the-clipboard-reader) a Ctrl+V runs, in place of macOS's `osascript`; elsewhere the only reader. Not testkit-only: it is the off-Mac way to give Ctrl+V a clipboard. |
| `RIMZ_REMOTE_GATETIME_MS` | Establishment threshold. |
| `RIMZ_REMOTE_MASTER_CONNECT_MS`, `RIMZ_REMOTE_MASTER_TIMEOUT_MS` | Background master connect and total deadlines. |
| `RIMZ_REMOTE_CONTROL_CHECK_MS` | Timeout for each `ssh -O check` ControlMaster liveness probe (default 500ms). |
| `RIMZ_REMOTE_REACHABLE_RETRY_MS`, `RIMZ_REMOTE_FLAT_WINDOW_MS`, `RIMZ_REMOTE_BACKOFF_CAP_MS` | Retry pacing. |
| `RIMZ_REMOTE_GRACE_MS`, `RIMZ_REMOTE_MIN_DISPLAY_MS` | Panel grace and minimum display. |
| `RIMZ_REMOTE_PROBE_MS`, `RIMZ_REMOTE_PROBE_TIMEOUT_MS`, `RIMZ_REMOTE_BLACKOUT_MS` | Probe cadence, timeout, and blackout threshold. `RIMZ_REMOTE_PROBE_MS=0` disables probing. |
| `RIMZ_REMOTE_WATCHDOG_MS` | Session-liveness check interval of the supervised attach, read once per attach. The first check is immediate. Only a positive integer in milliseconds replaces the 2s default, and unset, `0`, or invalid values keep it. |
| `RIMZ_REMOTE_DIAL_MS` | Reachability cadence. `0` disables endpoint discovery, every TCP dial, the internet checkpoint, and fingerprint resets. |
| `RIMZ_REMOTE_TUN` | Forces a TUN interface name for route classification. |
| `RIMZ_REMOTE_INTERNET_PROBE` | Replaces the internet checkpoint with an HTTP or HTTPS URL that must return `204`. Empty or `0` disables the row. |
| `RIMZ_PORTS_SWEEP_MS`, `RIMZ_PROC_ROOT` | Remote listener sampling cadence and the procfs root containing `net/tcp`, `net/tcp6`, `<pid>/fd/*`, and `<pid>/environ`. |

## Invariants worth preserving

- Keep `remote/` free of processes, threads, clocks, and terminal writes. Parsing, argv, classification, and state machines belong there with unit tests, and their drivers belong in `cli/remote/`. Two kinds of I/O are admitted. `remote/aliases.rs` loads and saves `remote.toml`. `remote/web.rs` binds loopback listeners in `bind_local_relay` and `reserve_forward_port` to pick free local ports: the relay keeps the listener it bound, and the forward port is probed and released for SSH to bind.
- Compile every SSH invocation to a [`mux::command::CommandSpec`](../../crates/rimz/src/mux/command.rs).
- Prove the transport before painting success. The background master's `-O check` is the proof, and the reachability workers' dials are presentation and pacing only.
- Keep the attach alive only while the master is. The pinned `ControlPersist=no`, `ConnectionAttempts=1`, and `ClearAllForwardings=yes` options exist so inherited SSH configuration cannot break that ([the `ForkAfterAuthentication` gap](#proving-the-transport)).
- Require all three guards before killing a session as a zombie: established, blacked out, and independently reachable.
- Restore the terminal on every exit path: snapshot termios at connect, restore after each session, fence terminal replies before each replacement attach, and write the emulator reset at every session end.
- Keep new ack, probe, and sidecar fields optional, so each is invisible to a peer on the other side of a version skew, and give every enum on those shapes a `#[serde(other)]` fallback. A new value is not a new field: a reader that cannot parse it loses the whole line, and the laptop skips that ack while the host's `ingest` exits on that probe.
- Deliver a relayed URL once and only as http(s). The helper stops at the first link that answers, every hop rechecks `web_url`, and every opener a room process spawns restores the user's `BROWSER`, so the helper never runs itself.
- Let the remote host own the room. Put a new remote capability behind a `rimz` subcommand the snippet execs, so the local side keeps reaching the host through the one channel it already supervises.
