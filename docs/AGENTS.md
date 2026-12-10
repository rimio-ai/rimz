# Documentation

Local contract for `docs/`, and for the [README.md](../README.md), [DESIGN.md](../DESIGN.md), and [ARCHITECTURE.md](../ARCHITECTURE.md) that head it. Extends the root [AGENTS.md](../AGENTS.md). [guide/AGENTS.md](./guide/AGENTS.md) extends this one for the user guides.

## Who each tree is for

Write for the reader of the tree you are in. A page that serves two of these serves neither.

| Tree | Reader | What the page owes them |
| --- | --- | --- |
| `guide/` | A developer who found RimZ an hour ago and will not read source to fill a gap. | The daily path, taught front to back, every feature carrying its why. |
| `interface/` | The same reader, at the screen. | Every drawing exactly as it renders. |
| `reference/` | Someone already running RimZ who needs one flag, field, or exit code. | Complete facts in a fixed order. Nothing taught. |
| `internals/` | Someone who reads the code. | What code and tests cannot carry: design rationale, accepted gaps, and cross-module rules, anchored by path and symbol ([Where knowledge lives](../AGENTS.md#where-knowledge-lives)). |
| `externals/` | The same reader, at an upstream surface. | Protocol facts pinned to an upstream version and source. |
| `contributing/` | Someone about to change RimZ. | The workflow, the gates, and what a change must keep true. |

## One home per fact

Each fact has one owning page. Every other page links to it with a half-line of orientation. When a section accumulates detail another page owns, move the detail and retarget every inbound link.

Every `AGENTS.md` is in its reader's window on every turn, so each holds only what all work under its directory needs, and the root [AGENTS.md](../AGENTS.md) only what work of every kind needs. A trap tied to one function or type goes in a test, not an `AGENTS.md` or a doc comment ([Where knowledge lives](../AGENTS.md#where-knowledge-lives)). A rule for one tree goes in that tree's `AGENTS.md`. A rule for one kind of change goes in the contributing page that owns that kind, and the `AGENTS.md` of the tree where such a change is made routes to it.

## Mechanics

- Write each paragraph, bullet, and table row on one line, never hard-wrapped.
- Use no em or en dashes in prose; use a period, comma, colon, or parentheses.
- State what the product does now; keep change-relative words ("unchanged", "now", "no longer") in the PR.
- When moving or rewording a heading, grep the repo for the old anchor, and run `cargo xtask docs-links` after Markdown changes (`cargo xtask lint` skips Markdown).
- List a new page in its index: [docs/README.md](./README.md) for user docs, the tree's README for `reference/`, `internals/`, and `externals/`, and [the documentation map](#documentation-map) for `contributing/` pages or a new subsystem folder.
- Edit `AGENTS.md` (never `CLAUDE.md`, which symlinks to it), and give every new `AGENTS.md` its `CLAUDE.md` symlink.
- When deleting or moving a page, retarget its [CHANGELOG.md](../CHANGELOG.md) links (`rg -n -F '<page>.md' CHANGELOG.md`).

## Sentences about the code

- Check every claim about the code against all sources it covers: conditions against their full boolean expression, triggering commands via `rimz lsp callers` up to every CLI `run`, multi-function paths via `rimz lsp callees`, and quantified sets (`every`, `only`, `most`) member by member.
- Verify a claim about a command in a named setup or with an example value by running it that way or reading every refusal from its CLI `run` to the behaviour.
- Before editing a paragraph, check the whole paragraph against the code and fix any stale or wrong statement in it.
- Read the function before writing a sentence: a subagent's summary is not grounded.
- Keep `sh` blocks copy-runnable, check every documented flag against clap, run any written or rewritten procedure end to end on the setup it names, and carry created file paths across multi-block recipes.
- Capture `console` blocks verbatim from the command as [Console blocks](./contributing/probes.md#console-blocks) describes; never invent or hand-edit them.

## Sweeps

How to find the sentences a change made false.

- Grep the prose verbs describing a changed or removed mechanism (and, when a new input shares an outcome, the old key beside those verbs in both orders), not only identifiers or phrases from the plan.
- When a command's behaviour on a surface changes, grep the command name across the surface's page and its reference page so known-gaps and limits lists are checked too.
- When a set gains or loses a member, grep two existing members in both orders (`A.*B` and `B.*A`), the old count beside the set's noun, and a member as a table cell.
- When a list is renumbered, update citations by number; when a page gains a new kind of content, update its summary on every linking page.
- Leave a sentence covered by a new general rule as written unless it contradicts that rule.
- Pass a path to `rg` (stdin is not a terminal), pass `--no-ignore-dot -g '!examples/**'` (plus `--hidden` or `.github` for workflows) on tree-wide sweeps, and scan single-line Markdown paragraphs with `rg -o '.{0,80}PATTERN.{0,80}'` instead of `cut -c`.

## Documentation map

**Root**: [README.md](../README.md) (product entry), [docs/README.md](./README.md) (user doc index), [DESIGN.md](../DESIGN.md), [ARCHITECTURE.md](../ARCHITECTURE.md), [CHANGELOG.md](../CHANGELOG.md).

**Guide**: `docs/guide/` ([docs/README.md](./README.md)). Update the owning guide for user-visible behaviour changes; read `docs/internals/` for working knowledge.

**Interface**: [sidebar.md](./interface/sidebar.md) (on-screen sidebar drawings, rendered frames, glyph legend).

**Reference**: `docs/reference/` ([README](./reference/README.md), [cli.md](./reference/cli.md) over `cli/`).

**Internals**: `docs/internals/` ([README](./internals/README.md); folders for `agents/`, `harness/`, `sidebar/`, flat files elsewhere).

**Externals**: `docs/externals/` ([README](./externals/README.md); `agent-adapter/` and `mux-adapter/`).

**Contributing**: `docs/contributing/`
- [rust-conventions.md](./contributing/rust-conventions.md): Rust style, clocks, test shapes, dependency budget.
- [gates.md](./contributing/gates.md): gate stack, run budgets, pre-commit hook, test profiles, invariants, compatibility surface.
- [build-and-ci.md](./contributing/build-and-ci.md): toolchain, compile cache, installs, CI, release packaging.
- [running-gates.md](./contributing/running-gates.md): running gates and tests, rebasing, surface ratchet, tests outside the change.
- [probes.md](./contributing/probes.md): hand-built probes, live checks, `console` block captures.
- [integration-tests.md](./contributing/integration-tests.md): integration-suite requirements by kind.
- [flakes.md](./contributing/flakes.md): live test runs, failure reporting, stressing and tracing flakes.
- [cli-scenes.md](./contributing/cli-scenes.md): shared CLI scene grammar, history-list rules, rendered-output checks.
- [agent-adapters.md](./contributing/agent-adapters.md): built-in adapter integration playbook and shipped-adapter checks.
- [model-upgrades.md](./contributing/model-upgrades.md): adding a provider model.
- [dependabot-loop.md](./contributing/dependabot-loop.md): worktree-isolated dependency repair loop.
- [atlas.md](./contributing/atlas.md): `cargo xtask atlas` and `refactor-target.toml` schema.
- [refactor-program.md](./contributing/refactor-program.md): whole-repository refactor passes and [refactor-ledger.md](./contributing/refactor-ledger.md) status.
- [sidebar-screenshots.md](./contributing/sidebar-screenshots.md): sidebar scenario playback and PNG/contact-sheet/MP4/GIF exports, plus palette fixture PNG exports.
- [sandbox-rooms.md](./contributing/sandbox-rooms.md): disposable rooms, agent commands, host rooms for real provider turns.
- [sidebar-live-check.md](./contributing/sidebar-live-check.md): pre-hand-off live sidebar check, kitty-graphics captures, and `scripts/live-check/`.
