# Documentation

Contract for `docs/`, top-level Markdown files, and `AGENTS.md` files; [guide/AGENTS.md](./guide/AGENTS.md) and [internals/AGENTS.md](./internals/AGENTS.md) extend it for their trees.

## Who each tree is for

Write for one tree's reader; move content meant for another reader into that tree.

| Tree | Reader | What the page owes them |
| --- | --- | --- |
| `guide/` | A developer new to RimZ who will not read source to fill a gap. | The daily path, taught with its why; update the owning guide for user-visible behaviour changes. |
| `interface/` | The same reader, at the screen. | Every drawing exactly as it renders. |
| `reference/` | Someone running RimZ who needs one flag, field, or exit code. | Complete facts in a fixed order; nothing taught. |
| `internals/` | Someone reading the code. | Design rationale, accepted gaps, and cross-module rules ([Where knowledge lives](../AGENTS.md#where-knowledge-lives)). |
| `externals/` | The same reader, at an upstream surface. | Upstream protocol facts pinned to version and source. |
| `contributing/` | Someone changing RimZ. | The workflow, the gates, and what a change must keep true. |

## One home per fact

Each fact has one owning page; other pages link to it with a brief gloss. Search before adding prose: if code, a test, or another page already carries the fact, link to it or write nothing. When a section grows detail another page owns, move it and retarget inbound links.

Keep each `AGENTS.md` to rules every turn under its directory needs (root [AGENTS.md](../AGENTS.md) for repo-wide rules only): put tree-specific rules in that tree's `AGENTS.md`, task-specific rules in the owning `contributing/` page (linked from the tree's `AGENTS.md`), and item traps in tests.

## Mechanics

- Write each paragraph, bullet, and table row on one line, never hard-wrapped.
- Use no em or en dashes in prose; use a period, comma, colon, or parentheses.
- State current behaviour; keep change-relative words ("unchanged", "now", "no longer") out of docs.
- Run `cargo xtask docs-links` after Markdown changes (`cargo xtask lint` skips Markdown).
- When moving, renaming, or deleting a page or heading, grep the repo for old links or anchors, including [CHANGELOG.md](../CHANGELOG.md) for moved or deleted pages.
- List a new page in its tree's index ([Documentation map](#documentation-map); `contributing/` pages are indexed there), and update linking-page summaries when a page gains a new kind of content.
- Edit `AGENTS.md` (never its `CLAUDE.md` symlink), and add a `CLAUDE.md` symlink beside every new `AGENTS.md`.

## Sentences about the code

- Read the code yourself before writing a sentence (a subagent's summary is not grounded), and check the whole paragraph against code before editing any part of it.
- Verify every code claim across all sources it covers: full boolean expressions, callers to CLI `run` and callees via `rimz lsp`, quantified sets (`every`, `only`, `most`) member by member, and negative claims (never happens, writes nothing, cannot fail) against every return (`?` included) of the deciding function.
- When a sentence says when an outcome holds ("X when Y", "no Y, so no X"), name every `match` arm and fallback (`or_else`, `chain`) that reaches it, or the condition they share.
- Check documented flags against clap; verify command claims on their named setup by running them or reading every refusal from CLI `run`; keep `sh` blocks copy-runnable and run written or rewritten procedures end to end on their setup.
- Capture `console` blocks verbatim per [Console blocks](./contributing/probes.md#console-blocks); never invent or hand-edit them.

## Sweeps

- Grep prose paraphrases, not only exact identifiers or error text: verbs for a changed or removed mechanism, old keys sharing the outcome, and commands an old refusal or fix named.
- When a command changes, grep it across its surface page and reference page, including known-gaps and limits lists.
- When a set gains or loses a member, grep two existing members in both orders (`A.*B` and `B.*A`), the old count beside the set's noun, and a member as a table cell.
- Run `rg` with `--no-ignore-dot -g '!examples/**'` on tree-wide sweeps (add `--hidden` or `.github` for workflows), and pipe through `cut -c1-200` to clip one-line paragraphs when grepping docs for locations rather than full sentences.

## Documentation map

**Root**: [README.md](../README.md) (product entry), [docs/README.md](./README.md) (user doc index), [DESIGN.md](../DESIGN.md), [ARCHITECTURE.md](../ARCHITECTURE.md), [CHANGELOG.md](../CHANGELOG.md).

**Trees**: `guide/` ([docs/README.md](./README.md), [guide/AGENTS.md](./guide/AGENTS.md)), `interface/` ([sidebar.md](./interface/sidebar.md)), `reference/` ([README](./reference/README.md), [cli.md](./reference/cli.md)), `internals/` ([README](./internals/README.md), [internals/AGENTS.md](./internals/AGENTS.md)), `externals/` ([README](./externals/README.md)).

**Contributing**: `docs/contributing/`
- [rust-conventions.md](./contributing/rust-conventions.md): Rust style, clocks, test shapes, dependency budget.
- [gates.md](./contributing/gates.md): gate stack, run budgets, pre-commit hook, test profiles, invariants, compatibility surface.
- [build-and-ci.md](./contributing/build-and-ci.md): toolchain, compile cache, installs, CI, release packaging.
- [running-gates.md](./contributing/running-gates.md): running gates and tests, rebasing, surface ratchet, tests outside the change.
- [probes.md](./contributing/probes.md): hand-built probes, live checks, adapter sample captures, `console` block captures.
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
