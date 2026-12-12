# RimZ externals

These pages record upstream surfaces for adapter and integration development: each coding agent's hooks, transcripts, and launch modes, each multiplexer's control API, and each forge CLI's command and wire surface. They record what upstream ships, pinned to source URLs and a refresh baseline, so a contributor can implement against it and check it for drift when upstream moves. They make no claim about what RimZ supports.

Available RimZ mappings are in the [internals](../internals/README.md): an external page says what upstream does, and its internals page says how RimZ maps it onto its own types. Per-agent support status is in [agent-support.md](../reference/agent-support.md). To use RimZ rather than change it, start at the [user documentation](../README.md).

## Keeping a mirror current

Each page names its upstream sources and the version or commit it was last refreshed against, and the tables below copy that version into a **Refreshed against** column. Before implementation work on a surface, compare the column to upstream's current release: the gap between the two is the release diff and changelog range to read, and re-fetching the page's sources closes it. A refresh updates the page's baseline and this column in the same change. Where upstream's docs and its source or installed binary disagree, the page follows the wire and flags the disagreement. A new built-in adapter starts with its reference page here; [agent-adapters.md](../contributing/agent-adapters.md) is the playbook.

## Agent adapters

`agent-adapter/` holds one page per coding agent: its hook events and decision channel, session identity and resume, transcripts, permissions, headless modes, authentication, and usage.

| Page | Upstream | Refreshed against | RimZ mapping |
| --- | --- | --- | --- |
| [claude-reference.md](./agent-adapter/claude-reference.md) | Claude Code | 2.1.345 (tag `v2.1.345`, 2026-12-10) | [adapter_claude.md](../internals/agents/adapter_claude.md) |
| [codex-reference.md](./agent-adapter/codex-reference.md) | Codex | 0.177.1 (tag `rust-v0.177.1`, 2026-12-11) | [adapter_codex.md](../internals/agents/adapter_codex.md) |
| [amp-reference.md](./agent-adapter/amp-reference.md) | Amp CLI | `@ampcode/cli` 0.0.1791849701-g1448da (2026-10-13) | [adapter_amp.md](../internals/agents/adapter_amp.md) |
| [antigravity-reference.md](./agent-adapter/antigravity-reference.md) | Antigravity CLI | 1.5.29 (2026-12-11, installed binary and live captures; official docs and repository baseline: tag `1.5.14`, 2026-11-22; account and quota probes: 1.5.12 and 1.5.14) | [adapter_antigravity.md](../internals/agents/adapter_antigravity.md) |
| [copilot-reference.md](./agent-adapter/copilot-reference.md) | GitHub Copilot CLI | 1.0.96 (tag `v1.0.96`, 2026-10-12) | [adapter_copilot.md](../internals/agents/adapter_copilot.md) |
| [deepseek-reference.md](./agent-adapter/deepseek-reference.md) | DeepSeek Harness (`dsh-tui` and `dsh`) | `@deepseek-ai/dsh` `0.2.2-rc.5`, `@deepseek-harness-tui/dsh-tui` `0.20.2` (2026-12-12, installed source and isolated live captures) | [adapter_deepseek.md](../internals/agents/adapter_deepseek.md) |
| [droid-reference.md](./agent-adapter/droid-reference.md) | Factory Droid CLI | 0.239.1 (JSON-RPC: `@factory/droid-sdk` 0.9.1) | [adapter_droid.md](../internals/agents/adapter_droid.md) |
| [grok-reference.md](./agent-adapter/grok-reference.md) | Grok Build | 2.0.15 unified (2026-12-12; extracted user guide and live captures; earlier 2.0.6 and 2.0.7 probes retained where not re-observed) | [adapter_grok.md](../internals/agents/adapter_grok.md) |
| [hermes-reference.md](./agent-adapter/hermes-reference.md) | Hermes Agent | v0.22.2 (2026-10-15, commit `d923a5eb487a17c0a68801bba9ef0f56c81040a8`) | [adapter_hermes.md](../internals/agents/adapter_hermes.md) |
| [kimi-reference.md](./agent-adapter/kimi-reference.md) | Kimi Code | 2.1.1 (tag `@moonshot-ai/kimi-code@2.1.1`, 2026-09-24) | [adapter_kimi.md](../internals/agents/adapter_kimi.md) |
| [kiro-reference.md](./agent-adapter/kiro-reference.md) | Kiro CLI | 2.30.0 (2026-10-12; engine `@kiro/agent` 0.66.33; turn-order captures: 2.12.1 and 2.21.4) | [adapter_kiro.md](../internals/agents/adapter_kiro.md) |
| [minimax-reference.md](./agent-adapter/minimax-reference.md) | MiniMax Code | commit `9a935605956c4500e9cb415f29258e2887e97817` (read 2026-10-15) | [adapter_minimax.md](../internals/agents/adapter_minimax.md) |
| [muse-reference.md](./agent-adapter/muse-reference.md) | Meta Muse Code | 1.4.9 echo captured; docs read 2026-10-15, SDK docs 1.4 (hook checks: 1.3.0) | [adapter_muse.md](../internals/agents/adapter_muse.md) |
| [opencode-reference.md](./agent-adapter/opencode-reference.md) | OpenCode | 2.5.1 (tag `v2.5.1`, 2026-12-12, source and isolated live captures; model-selection server: `v2.2.0`; client TUI store: `v2.1.4`; MCP probes: `v2.4.2`) | [adapter_opencode.md](../internals/agents/adapter_opencode.md) |
| [omp-reference.md](./agent-adapter/omp-reference.md) | OMP (Oh My Pi) | Source `13a3d52ea5cc8a2a210e4881e22bbe473ec9ed74` (18.11.0); installed 18.11.1 bundle and isolated live proof (checked 2026-10-15) | [adapter_omp.md](../internals/agents/adapter_omp.md) |
| [pi-reference.md](./agent-adapter/pi-reference.md) | Pi | 1.9.1 (tag `v1.9.1`, 2026-12-10; installed package and live captures checked 2026-12-12; source files not re-read stay at tag `v1.2.0`) | [adapter_pi.md](../internals/agents/adapter_pi.md) |
| [qwen-reference.md](./agent-adapter/qwen-reference.md) | Qwen Code | 0.25.1 (tag `v0.25.1`, 2026-10-11) | [adapter_qwen.md](../internals/agents/adapter_qwen.md) |
| [qoder-reference.md](./agent-adapter/qoder-reference.md) | Qoder CLI | 1.1.72 (no-login probes and installed-bundle trace) | [adapter_qoder.md](../internals/agents/adapter_qoder.md) |

The provider-neutral contracts every adapter page feeds are [model.md](../internals/agents/model.md) for lifecycle and status, [adapter.md](../internals/agents/adapter.md) for the adapter layer, and [providers.md](../internals/agents/providers.md) for accounts and spend.

## Multiplexer adapters

`mux-adapter/` holds one page per multiplexer backend. Both backends are first-class, so RimZ's core behaviour may rely only on what the two pages have in common.

| Page | Upstream | Refreshed against | RimZ mapping |
| --- | --- | --- | --- |
| [zellij-reference.md](./mux-adapter/zellij-reference.md) | Zellij: the wasm plugin API, CLI control surface, configuration, layout KDL, terminal graphics, and session serialization | 0.45.1 (tag `v0.45.1`, 2026-08-28) | [multiplexers.md](../internals/multiplexers.md), and [web.md](../internals/web.md) for browser access |
| [tmux-reference.md](./mux-adapter/tmux-reference.md) | tmux: the client/server and socket model, command verbs, format language, hooks, options, session environment, and control mode | 3.8 (tag `3.8`, 2026-09-09) | [multiplexers.md](../internals/multiplexers.md) |

## Forge CLIs

`forge/` holds upstream CLI references for forge integrations: repository and instance selection, structured output schemas, raw API passthrough, and exit codes.

| Page | Upstream | Refreshed against | RimZ mapping |
| --- | --- | --- | --- |
| [gt-reference.md](./forge/gt-reference.md) | Gitea CLI (`gt`): instance/repo selection, `pr list` JSON schema, `api` passthrough, exit codes, and non-interactive flags | 2.1.0 (tag `v2.1.0`, 2026-11-30) | [state.md](../internals/sidebar/state.md#pr-state) and [worktrees.md](../internals/harness/worktrees.md#from-a-pull-request) |
