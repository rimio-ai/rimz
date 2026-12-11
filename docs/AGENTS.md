# Documentation

Contract for `docs/`, [README.md](../README.md), [DESIGN.md](../DESIGN.md), [ARCHITECTURE.md](../ARCHITECTURE.md), and `AGENTS.md` files; [guide/AGENTS.md](./guide/AGENTS.md) extends it for `docs/guide/`.

## Who each tree is for

Write for one tree's reader; move content meant for another reader into that tree.

| Tree | Reader | What the page owes them |
| --- | --- | --- |
| `guide/` | A developer who found RimZ an hour ago and will not read source to fill a gap. | The daily path, taught front to back, every feature carrying its why; update the owning guide for user-visible behaviour changes. |
| `interface/` | The same reader, at the screen. | Every drawing exactly as it renders. |
| `reference/` | Someone already running RimZ who needs one flag, field, or exit code. | Complete facts in a fixed order; nothing taught. |
| `internals/` | Someone who reads the code. | Design rationale, accepted gaps, and cross-module rules ([Where knowledge lives](../AGENTS.md#where-knowledge-lives)). Keep one page per subsystem or topic, not per file; do not narrate call flows, list fields, or copy constant values. |
| `externals/` | The same reader, at an upstream surface. | Upstream protocol facts pinned to version and source. |
| `contributing/` | Someone about to change RimZ. | The workflow, the gates, and what a change must keep true. |

## One home per fact

Each fact has one owning page; other pages link to it with a brief gloss. Before adding prose, search first: if code, a test, or another page already carries the fact, link to it or write nothing. When a section grows detail another page owns, move the detail and retarget inbound links.

Keep each `AGENTS.md` to rules every turn under its directory needs (root [AGENTS.md](../AGENTS.md) for repo-wide rules only): put tree-specific rules in that tree's `AGENTS.md`, one-kind-of-change rules in the owning `contributing/` page (linked from the tree's `AGENTS.md`), and item-level traps in tests ([Where knowledge lives](../AGENTS.md#where-knowledge-lives)).

## Mechanics

- Write each paragraph, bullet, and table row on one line, never hard-wrapped.
- Use no em or en dashes in prose; use a period, comma, colon, or parentheses.
- State current behaviour; keep change-relative words ("unchanged", "now", "no longer") out of docs.
- Run `cargo xtask docs-links` after Markdown changes (`cargo xtask lint` skips Markdown).
- When moving, renaming, or deleting a page or heading, grep the repo for old links or anchors, including [CHANGELOG.md](../CHANGELOG.md) for moved or deleted pages.
- List a new page in its index: [docs/README.md](./README.md) for user docs, the tree's README for `reference/`, `internals/`, and `externals/`, and [the documentation map](#documentation-map) for `contributing/` pages or a new subsystem folder.
- Edit `AGENTS.md` (never its `CLAUDE.md` symlink), and add a `CLAUDE.md` symlink beside every new `AGENTS.md`.

## Sentences about the code

- Check every claim about code against all sources it covers: full boolean expressions, triggering commands via `rimz lsp callers` up to every CLI `run`, multi-function paths via `rimz lsp callees`, and quantified sets (`every`, `only`, `most`) member by member.
- Verify any claim about a command in a named setup or with an example value by running it that way or reading every refusal from its CLI `run` to the behaviour.
- Read the function yourself before writing a sentence (a subagent's summary is not grounded), and check the whole paragraph against code before editing any part of it.
- Keep `sh` blocks copy-runnable (carrying file paths across multi-block recipes), check documented flags against clap, and run written or rewritten procedures end to end on the setup they name.
- Capture `console` blocks verbatim as [Console blocks](./contributing/probes.md#console-blocks) describes; never invent or hand-edit them.

## Sweeps

- Grep the prose verbs describing a changed or removed mechanism (and any old key sharing the outcome), not only identifiers or plan phrases.
- When a command's behaviour on a surface changes, grep the command across that surface's page and its reference page, including known-gaps and limits lists.
- When a set gains or loses a member, grep two existing members in both orders (`A.*B` and `B.*A`), the old count beside the set's noun, and a member as a table cell.
- Update numbered citations when renumbering a list, and update linking-page summaries when a page gains a new kind of content.
- On tree-wide sweeps, run `rg --no-ignore-dot -g '!examples/**'` (add `--hidden` or `.github` for workflows).

## Documentation map

**Root**: [README.md](../README.md) (product entry), [docs/README.md](./README.md) (user doc index), [DESIGN.md](../DESIGN.md), [ARCHITECTURE.md](../ARCHITECTURE.md), [CHANGELOG.md](../CHANGELOG.md).

**Guide**: `docs/guide/` ([docs/README.md](./README.md), [guide/AGENTS.md](./guide/AGENTS.md)).

**Interface**: [sidebar.md](./interface/sidebar.md) (on-screen sidebar drawings, rendered frames, glyph legend).

**Reference**: `docs/reference/` ([README](./reference/README.md), [cli.md](./reference/cli.md) over `cli/`).

**Internals**: `docs/internals/` ([README](./internals/README.md); folders for `agents/`, `harness/`, `sidebar/`, flat files elsewhere).

**Externals**: `docs/externals/` ([README](./externals/README.md); `agent-adapter/`, `mux-adapter/`, and `forge/`).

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
- [sidebar-screenshots.md](./contributing/sidebar-screenshots.md): sidebar scenario playback, PNG/contact-sheet/MP4/GIF exports, and palette fixture PNG exports.
- [sandbox-rooms.md](./contributing/sandbox-rooms.md): disposable rooms, agent commands, host rooms for real provider turns.
- [sidebar-live-check.md](./contributing/sidebar-live-check.md): pre-hand-off live sidebar check, kitty-graphics captures, and `scripts/live-check/`.
