# Guide writing contract

Write for a strong developer who runs coding agents daily, knows their stack (git, cron, tmux or Zellij, `claude -p`), and trusts the workflow they have: every page has to earn the switch.

## How a guide teaches

- **Open from what the reader already runs.** Start each guide, and each major feature inside it, from the tool they already run (stock CLI, cron, a `while` loop, plain `ssh`): credit what it does well, name the gap it leaves, then present the RimZ command as the same contract without the gap.
- **State the why before any flag.** Name the problem the feature solves and the moment the reader reaches for it. A feature whose why does not survive one paragraph belongs in `docs/reference/`.
- **Show the mechanism.** For every command that acts on the reader's machine, state the exact steps they could run by hand (flags rendered, pane opened, files written and where), never bare assurances like "it's safe" or "it just works". Model on `fleet.md` ("The wrapper stays thin") and `loops.md` ("What a task does on your machine").
- **Teardown gets the care creation gets.** A command that changes state documents what changes, where it lands, and the one command that reverses it.
- **Detail goes last.** Put edge-case caveats and reference detail at the end of the page or one link away. Keep provider-specific exceptions to one plain sentence, and keep internals vocabulary (event classes, wire names, module paths) in `docs/internals/`.

## Who owns what

Guides teach the stable, dogfooded surface; early or still-shifting surfaces stay in `docs/reference/` until they harden. Each guide owns the topic its filename names (never name one `agents.md`, which collides with `AGENTS.md` on case-insensitive filesystems). These rows draw the boundaries a filename does not show.

| Owner | Owns |
| --- | --- |
| `sidebar.md` | The attention model and agent lifecycle; exact drawings, glyphs, and key and mouse tables live in `docs/interface/sidebar.md`. |
| `insight.md` | Token and dollar definitions, calculation, scopes, and windows. |
| `configuration.md` | Every config key and default outside `[theme]` (including `loop.toml`), choosing and binding model tiers, the `~/.rimz` layout, and rebirth resume. |
| `theme.md` | Every `[theme]` key table (until `docs/reference/` gains a theming page; move them there once it does). |
| `loops.md` | Scheduled work, agent `rimz shell` and `rimz watch`, and hands-off reflexes (auto-continue, auto-redeem, idle and smart compaction). |
| `troubleshooting.md` | Symptom-to-fix entries only: brief cause, fix command, and a link to the owning guide. |
| `security.md` | Threat model only. |
| `docs/reference/` | Flag catalogs, field tables, exact output shapes, and per-agent matrices. |

## One term per concept

Use the left column consistently across pages: synonyms, code-internal names, and shifted meanings are bugs.

| Term | Means |
| --- | --- |
| account | A provider login. |
| park | An agent or run held rather than progressing; a message held for the next turn boundary (opposite of `--steer`). |
| sleeping | An agent waiting on a watch or signal, including through a child. Never "parked". |
| hibernating | An agent whose provider RimZ stopped to free memory until needed. Never "sleeping". |
| reporting hooks | What `rimz hooks install` writes into an agent's own config. |
| the run | What `rimz agents -p` or a scheduled task starts. |
| channel, worktree | The two ways the fleet groups. Never "lane". |
| handle | `@name`. |
| profile, harness base | `agents/<kind>.md` or `agents/<alias>.md` is a harness base; every other file under `agents/` is a profile. |
| permission mode | What an agent may do without asking. Never "posture" (reserved in the reference for launch posture). |
| cohort | One live copy of a team. |
| the per-machine config | The `~/.rimz` TOML set. |
| project config | `<repo>/.rimz/config.toml`. |
| `~/.rimz/ws/<workspace-dir>/...` | A state directory. |

## Mechanics

On top of [documentation mechanics](../AGENTS.md#mechanics):

- Open every page with unheaded paragraphs under the H1, never a blockquote summary.
- Never lead a bullet with a bold label and a colon (`**Performance:** improved`); a bolded full sentence (`**A new turn does.**`) is fine in a list answering "which one" or "who does it".
- End every guide with a `## See also` list, each link carrying the reason to follow it after a colon, unless it is a terminal page like `installation.md` or `security.md`.
