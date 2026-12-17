# RimZ documentation

RimZ puts your coding agents in one Zellij or tmux room and routes your attention to whichever one needs you. This page maps the whole documentation set.

New here? Start with the [README](../README.md) for what RimZ is and why it exists, then read [installation](./guide/installation.md) and [set up your machine](./guide/setup.md) in that order. Once the room is running, the guides under [working with agents](#working-with-agents) and [harness engineering](#harness-engineering) cover the daily work, and the [reference](#reference) answers a specific flag or field when you need it.

## Getting started

- [Introduction](../README.md): what RimZ is, what it does, and the everyday moves, with a runnable get-started block.
- [Installation](./guide/installation.md): the install script, a current Zellij or tmux, and a clean `rimz doctor`, plus Homebrew, prebuilt archives, Cargo, source, Docker, updating, and uninstalling.
- [Set up your machine](./guide/setup.md): one run of `rimz setup`, question by question: the config it writes, the agent hooks it installs, the multiplexer and room keys, the color and glyph probes, the pet, what may run while you are away, the review that writes your answers, and your first room.

## Working with agents

- [Sidebar](./guide/sidebar.md): read the column that routes your attention, from the cockpit and the agent cards to the eight states a session moves through, and follow the ranking that decides which agent needs you next.
- [Agents](./guide/fleet.md): run the stock CLIs in the room, shape an agent for one job with a profile, compose several into one layout, and read and drive the running fleet.
- [Token insight](./guide/insight.md): read what the fleet costs and how hard it is working, across `rimz stats`, the live cockpit, and the provider dashboard, and how every figure is counted and priced.
- [Remote](./guide/remote.md): attach to a room on another host over SSH with a self-healing link, kept alive across reboots, inspect forwarded ports, open the host's links in your laptop's browser, and answer agent asks from the providers' own mobile apps.
- [Web](./guide/web.md): open a room in a browser behind one authenticated local address, on this machine or tunnelled from a server, pick among live rooms in the session manager, broadcast one room read-only, and put your own reverse proxy in front.

## Harness Engineering

- [Worktrees](./guide/worktrees.md): isolate a layout or team on its own Git branch so several run in parallel without clobbering each other.
- [Messaging](./guide/messaging.md): reach agents by handle, park text for the turn boundary or steer the live turn, and group the fleet into channels.
- [Teams](./guide/teams.md): pair models by role, launch the whole set with one name, follow and hand over the stages on its shared board, and reopen or retire the team as a single unit.
- [Scripting](./guide/scripting.md): drop an agent into a shell script, a cron line, or CI with `rimz agents -p`: one prompt, one exit code, JSON or streaming output, background runs to join later, and agents launching agents.
- [Subagents](./guide/subagents.md): let your agents hand bounded tasks to children that run in their own panes under a deadline, decide which children each agent may launch, and watch, answer, and stop them.
- [Loops](./guide/loops.md): run a command or start an agent on a clock, on a signal, or when a condition holds, read what a task did and undo it, let agents run commands and set their own alarms with `rimz shell` and `rimz watch`, and keep the fleet moving through rate limits and full contexts.
- [Workflows](./guide/workflows.md): shepherd long work such as a PR to merge as a durable graph of checks, agent steps, and command steps that survives dead agents and restarts, started by hand or from a loop, with failures routed to an agent or ending the run; keep notes and history, and add a reflection step before failure.
- [Notifications](./guide/notifications.md): the banner and bell you get for free, a handler that pushes to your phone or runs any command you like, and handlers that answer the routine prompt for you.
- [Budgets](./guide/budget.md): enforce dollar caps on one turn, one agent (a loop task's launch included), a room's fleet, or a provider account, and resume the work a cap parked.
- [Shared LSP](./guide/lsp.md): share one language server per checkout with every agent and your editor, within a memory budget, and see, query, and stop it from your shell.

## Customization

- [Configuration](./guide/configuration.md): every setting and the file that owns it, choosing model tiers and ordering their models, agent profiles and teams, loop tasks, and project trust.
- [Provider accounts](./guide/accounts.md): run a room's Claude, Codex, Pi, Antigravity, or Grok agents under a second account, with its own logins and limits and shared or standalone history; redeem a Claude or Codex reset credit by hand.
- [Theming](./guide/theme.md): the palette, color depth, color slots, glyph sets, status-head animations, the sidebar's sizing and meter stops, and provider branding.
- [Pets](./guide/pets.md): the animated companion on the dashboard: what it acts out, the built-in and petdex catalogs, your own sprite sheets, the pixel and cell-art render tiers, and what it fetches.
- [Zellij and tmux](./guide/multiplexer.md): what a room asserts in your multiplexer and what stays yours, which backend it picks, and a baseline config for the sessions you run outside it, shipped ready to adopt under [examples/](../examples/README.md).

## Help

- [Troubleshooting](./guide/troubleshooting.md): start with `rimz doctor`, then the symptom catalogue: a room or agent that will not start, an agent that will not report, a sidebar or terminal drawing wrong, notifications and messages that never arrive, scheduled work that never runs, a setting that did nothing, and resetting state.
- [Security and Trust](./guide/security.md): what RimZ changes on your machine and what reverses each change, the two places config can run a command (project trust and notification handlers), what the scoped view does and does not hide, and what leaves the box.

## Reference

- [Reference index](./reference/README.md): every reference page by topic.
- [Room keymaps](./reference/keymaps.md): the `rimz`, `tmux`, `zellij` and `vim` room keymaps, their modes, and every action they bind.
- [Palette](./reference/cli/palette.md): search live cards and closed agents, launch agents and teams, run commands, and look up keys in a terminal or popup.
- [Packs](./reference/cli/packs.md): install and update definition and skill packs from Git or link local checkouts, review effective grants and widening holds, inspect what loads, and exclude, restore, or remove packs.
- [CLI](./reference/cli.md): the command map and conventions, with a page per scene: [getting started](./reference/cli/getting-started.md), [remote](./reference/cli/remote.md), [web](./reference/cli/web.md), [agents](./reference/cli/agents.md), [subagents](./reference/cli/subagents.md), [teams](./reference/cli/teams.md), [asks](./reference/cli/asks.md), [message](./reference/cli/message.md), [shell](./reference/cli/shell.md), [watch](./reference/cli/watch.md), [transcript](./reference/cli/transcript.md), [notes](./reference/cli/notes.md), [MCP server](./reference/cli/mcp.md), [pane](./reference/cli/pane.md), [sidebar cards](./reference/cli/sidebar.md), [tab](./reference/cli/tab.md), [events](./reference/cli/events.md), [accounts](./reference/cli/accounts.md), [stats](./reference/cli/stats.md), [budget](./reference/cli/budget.md), [worktrees](./reference/cli/worktree.md), [loop](./reference/cli/loop.md), [workflow](./reference/cli/workflow.md), [language servers](./reference/cli/lsp.md), [hooks and trust](./reference/cli/hooks-trust.md), [config](./reference/cli/config.md), and [maintenance](./reference/cli/maintenance.md).
- [Agent support](./reference/agent-support.md): per-agent status, integration surface, and permission-mode mapping for every built-in adapter, including Kimi Code and Grok Build.
- [Launch middleware](./reference/middleware.md): machine-local JavaScript launch middleware: file loading, data sources and `rimz middleware refresh`, globals, request, plan, and context objects, composition, purity, limits, and results.
- [Agent plugins](./reference/agent-plugins.md): connect a third-party agent CLI with a bundle: registering and checking it, the manifest, the canonical event envelope, the shim, and the probe contracts. The surface is early and not ready for public use; its contracts change without notice.
- [Changelog](../CHANGELOG.md): what changed in each release, tagged and dated. RimZ is alpha, so read a release's "Changed" entries before you upgrade.

## How it works

[DESIGN.md](../DESIGN.md) states the attention problem, design pillars, and invariants. [ARCHITECTURE.md](../ARCHITECTURE.md) describes the runtime shape and on-disk state. The [internals](./internals/README.md) document each subsystem in depth. To contribute, start at [CONTRIBUTING.md](../CONTRIBUTING.md). The [upstream protocol references](./externals/README.md) support adapter development.
