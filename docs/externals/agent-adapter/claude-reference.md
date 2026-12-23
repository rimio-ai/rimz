# Claude Code protocol reference

This page mirrors the Claude Code surfaces RimZ binds to: hook events with their stdin payloads and stdout decisions, the statusline JSON, the launch flags and folder trust, agent view, Remote Control, project storage and managed pricing, subscription plans, the auth and OAuth usage surface, and the transcript JSONL. It records what upstream ships. How RimZ maps each surface onto its own types is [adapter_claude.md](../../internals/agents/adapter_claude.md); the agent-neutral model is [model.md](../../internals/agents/model.md) and the account and spend model is [providers.md](../../internals/agents/providers.md).

Coverage is depth on what RimZ wires and breadth as an index. The hook events, statusline fields, and decision shapes the adapter parses or emits get full shapes; the rest of the upstream catalog is listed so a contributor wiring something new knows it exists.

**Baseline.** Claude Code 2.1.345, released 2026-12-10, checked and captured 2026-12-11. Tag [`v2.1.345`](https://github.com/anthropics/claude-code/releases/tag/v2.1.345) resolves to public release-repository commit `5efafcb7de1a3075ecef3e21e3097e7e9831417a`. The [npm release metadata](https://registry.npmjs.org/@anthropic-ai/claude-code/2.1.345) and GitHub release agree on the version. On 2026-12-11 the npm dist-tags were `latest` 2.1.341, `stable` 2.1.332, and `next` 2.1.346, so 2.1.345 was a published version under no dist-tag. This refresh checks the release changelog at the tag, the official docs pages in the table below, string literals in the native 2.1.345 Linux x64 build, and live captures of 2.1.345 sessions taken on 2026-12-11. That build stores its strings in a table apart from its code, so a byte search shows that a literal is present and does not show where it is used. Upstream does not publish the implementation as a source repository. Earlier binary observations and live captures retain their stated versions and dates.

## Upstream sources

`docs.claude.com/en/docs/claude-code/*` redirects to `code.claude.com/docs/en/*`; the `code.claude.com` form is canonical. Every page also serves raw markdown at the same URL with a `.md` suffix. The docs pages carry no version, so each row gives the date the page was read for this baseline.

| Surface | Source | Read |
| --- | --- | --- |
| Hooks: configuration, matchers, input, output, exit codes, every event | <https://code.claude.com/docs/en/hooks> | 2026-12-11 |
| Statusline JSON | <https://code.claude.com/docs/en/statusline> | 2026-12-11 |
| CLI flags | <https://code.claude.com/docs/en/cli-reference>, <https://code.claude.com/docs/en/cli-usage> | 2026-12-11 |
| Settings keys | <https://code.claude.com/docs/en/settings-reference>, <https://code.claude.com/docs/en/managed-settings> | 2026-12-11 |
| Environment variables | <https://code.claude.com/docs/en/env-vars> | 2026-12-11 |
| Auto-compaction window | <https://code.claude.com/docs/en/model-config#set-the-auto-compact-window> | 2026-12-11 |
| Effort levels by model, and the plan-mode model | <https://code.claude.com/docs/en/model-config#adjust-effort-level>, <https://code.claude.com/docs/en/model-config#opusplan-model-setting> | 2026-12-12 |
| Sessions, transcript location, project directory name | <https://code.claude.com/docs/en/sessions> | 2026-12-11 |
| Agent view | <https://code.claude.com/docs/en/agent-view> | 2026-12-11 |
| Remote Control | <https://code.claude.com/docs/en/remote-control> | 2026-12-11 |
| Credential storage | <https://code.claude.com/docs/en/authentication> | 2026-12-11 |
| Subagent tools and background launch | <https://code.claude.com/docs/en/sub-agents> | 2026-12-11 |
| Side questions and prompt suggestions | <https://code.claude.com/docs/en/interactive-mode> | 2026-12-12 |
| Built-in tools and commands | <https://code.claude.com/docs/en/tools-reference>, <https://code.claude.com/docs/en/commands> | 2026-12-11 |
| Release history and version boundaries | <https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md> | 2026-12-11 |
| Released implementation | [2.1.345 Linux x64 package](https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.345.tgz). Literals cited at 2.1.345 were read from the native Linux x64 build of that version on the capture host, whose `--version` prints `2.1.345 (Claude Code)` (sha256 `ae700e8ead0ca546017716bb07d708b13647de63e0cb9218eed14f3ec59139d6`). The page cites object layouts, constants, and comparisons decoded from it as the 2.1.345 binary, and its embedded `claude-code.d.ts` by name | 2026-12-11; the package URL was resolved, not unpacked |
| Released types | `package/sdk.d.ts` in [`@anthropic-ai/claude-agent-sdk` 0.3.345](https://registry.npmjs.org/@anthropic-ai/claude-agent-sdk/-/claude-agent-sdk-0.3.345.tgz) (tarball sha256 `bff7cd850854d7f696b312d969ec26f6b8651c17dd443df50b22e2ab669952c7`), whose manifest names the 2.1.345 Linux x64 build by the sha256 above. The page cites it as SDK 0.3.345 | 2026-12-22 |
| Live captures | 98 capture cases of 2.1.345 terminal and `-p` sessions on one Linux host: hook payloads, statusline frames, transcripts, and screens. The page cites them as 2.1.345 captures | 2026-12-11; three cases on 2026-12-12, dated inline |
| Earlier binary-only observations | [2.1.270 npm package](https://registry.npmjs.org/@anthropic-ai/claude-code/-/claude-code-2.1.270.tgz). Historical observations name their build inline. The Linux bridge schema below was rechecked at 2.1.296 and the auth status JSON at 2.1.345 | dated inline |

## Folder trust

Baseline for this section: Claude Code 2.1.285, as probed on 2026-09-30. Upstream describes the trust boundary in [security](https://code.claude.com/docs/en/security), the global config in [settings](https://code.claude.com/docs/en/settings), and configuration-home selection in [environment variables](https://code.claude.com/docs/en/env-vars). The persisted key and path-matching details below were observed in that build, not a published schema.

Interactive startup asks for folder trust before running project-controlled configuration. Acceptance is `projects["<absolute path>"].hasTrustDialogAccepted: true` in `${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json`. A `CLAUDE_CONFIG_DIR` probe wrote only under the selected directory. A Git repository uses its root, and a linked worktree uses the main checkout's root. Outside Git, acceptance for the start directory covers its subdirectories. Trust at `$HOME` is session-only and never persisted. Existing `false` entries do not count as acceptance.

`claude -p` does not show this dialog. `--dangerously-skip-permissions` has a separate first-run permission prompt; it is not documented as skipping folder trust. A folder-trust grant enables project-controlled configuration under the upstream trust boundary, not merely removal of a cosmetic screen.

In a 2.1.345 capture on 2026-12-11, a fresh configuration home whose settings name an `apiKeyHelper` showed the theme screen, the security notes, then the trust dialog for a folder holding `.claude/settings.json` hooks. The dialog named the folder, asked "Quick safety check: Is this a project you created or one you trust?", warned "This folder configures hooks that can run commands without asking, declared in .claude/settings.json", and offered `No, exit` (preselected) and `Yes, I trust this folder`. `.claude.json` held no `projects` key while the dialog was open or after `No, exit`, which printed "Claude Code didn't start because this folder isn't trusted." No hook fired and no transcript was written. A home with no login stopped at "Select login method" before any trust dialog.

## Hooks

A hook is a handler Claude Code runs at a lifecycle point. For a command handler, Claude Code writes the event's JSON payload to stdin and reads stdout and the exit code as the result ([hooks](https://code.claude.com/docs/en/hooks)).

### Configuration

Hooks live under `hooks.<EventName>[]` in user, project, local, and managed settings, in a plugin's `hooks/hooks.json`, and in skill or agent frontmatter. Each entry is a matcher group: an optional `matcher` and a `hooks` array of handlers. All matching handlers run in parallel, and an identical handler defined in several settings files runs once ([hook handler fields](https://code.claude.com/docs/en/hooks#hook-handler-fields)).

A matcher is evaluated by the characters it contains ([matcher patterns](https://code.claude.com/docs/en/hooks#matcher-patterns)):

| Matcher value | Evaluated as |
| --- | --- |
| `"*"`, `""`, or omitted | matches every occurrence |
| only letters, digits, `_`, `-`, spaces, `,`, and `\|` | an exact name, or a list of exact names separated by `\|` or `,`; commas need 2.1.191 and hyphens need 2.1.195 |
| anything else | an unanchored JavaScript regular expression |

`FileChanged` and `StopFailure` use a narrower exact set of letters, digits, `_`, and `|`. `UserPromptSubmit`, `Stop`, `PostToolBatch`, `TeammateIdle`, `TaskCreated`, `TaskCompleted`, `WorktreeCreate`, `WorktreeRemove`, `MessageDisplay`, and `CwdChanged` ignore matchers.

Handlers come in five types. `SessionStart` runs only `command` and `mcp_tool`. `PreModelSwitch` runs only `command`, `http`, and `mcp_tool`. Since 2.1.280, `PermissionRequest` reports an error and skips an `agent` handler when the event runs. It accepts `command`, `http`, `mcp_tool`, and `prompt` handlers ([PermissionRequest](https://code.claude.com/docs/en/hooks#permissionrequest)).

| `type` | Runs | Type-specific fields |
| --- | --- | --- |
| `command` | a shell command, or an executable when `args` is set | `command`, `args`, `async`, `asyncRewake`, `onFailure`, `shell` (`bash` or `powershell`) |
| `http` | a POST of the payload to a URL; the response body carries the JSON output | `url`, `headers`, `allowedEnvVars`, `onFailure` |
| `mcp_tool` | a tool on a connected MCP server; its text output is read like stdout | `server`, `tool`, `input` |
| `prompt` | a single-turn model evaluation | `prompt`, `model`, `continueOnBlock` |
| `agent` | a subagent with tool access (experimental) | `prompt`, `model` |

Every handler also accepts these fields ([common fields](https://code.claude.com/docs/en/hooks#common-fields)):

| Field | Meaning |
| --- | --- |
| `if` | one permission rule, such as `Bash(git *)`, evaluated only on tool events |
| `timeout` | seconds before cancel. Defaults: 600 for `command`, `http`, `mcp_tool`; 30 for `prompt`; 60 for `agent`. `UserPromptSubmit`, `PreModelSwitch`, and `PostModelSwitch` lower the first three to 30, and `MessageDisplay` to 10 |
| `statusMessage` | spinner text while the handler runs |
| `once` | remove after the first successful run; honored only in skill frontmatter |

A hook process inherits Claude Code's environment minus the `OTEL_*` exporter variables. `CLAUDE_EFFORT` carries the effort level, `CLAUDE_CODE_REMOTE` is `true` in cloud sessions, and `CLAUDE_CODE_BRIDGE_SESSION_ID` holds the `session_…` ID while a Remote Control connection is active (2.1.199 and later).

From 2.1.295, async handlers accept multiline JSON output. Background hook processes no longer inherit the background session's forced `FORCE_COLOR=3` ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21295)). From 2.1.296, hook output containing text resembling plugin hint tags passes through unchanged.

### Common input

Every event receives these fields beside its event-specific ones ([common input fields](https://code.claude.com/docs/en/hooks#common-input-fields)):

| Field | Meaning |
| --- | --- |
| `session_id` | current session ID |
| `prompt_id` | UUID of the user prompt being processed, equal to the OpenTelemetry `prompt.id`; absent before the first input; 2.1.196 and later |
| `transcript_path` | the session transcript; written asynchronously, so it can lag the current turn |
| `cwd` | working directory when the hook fires |
| `scratchpad_dir` | the session scratchpad directory, absent when there is none; 2.1.257 and later |
| `permission_mode` | `default`, `plan`, `acceptEdits`, `auto`, `dontAsk`, or `bypassPermissions`; Manual arrives as `default`; present on [`PermissionRequest`](https://code.claude.com/docs/en/hooks#permissionrequest-input) and updated on later events after a `Shift+Tab` mode switch, though not sent on every event. In 2.1.345 captures (2026-12-11) it arrived on `UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `PostToolUse`, `Stop`, and `SubagentStop` only, and a fork subagent's events carried `bubble`, a value the docs do not list |
| `effort` | `{ "level": "low" \| "medium" \| "high" \| "xhigh" \| "max" }`, the level actually run; sent on tool-use-context events (`PreToolUse`, `PostToolUse`, `Stop`, `SubagentStop`) when the model supports effort. From 2.1.288, file-access `InstructionsLoaded` events also report effort. In 2.1.345 captures (2026-12-11) every `PermissionRequest` and `StopFailure` payload carried it too |
| `hook_event_name` | the event that fired |
| `agent_id` | subagent ID; present only when the hook fires inside a subagent |
| `agent_type` | agent name; present inside a subagent or when the session runs with `--agent`; a subagent's type wins |

The docs name `SessionStart` as the one event that can receive `model`, and it can be omitted, for example after `/clear`. `PreModelSwitch` and `PostModelSwitch` carry `from_model` and `to_model` instead, so they are the upstream way to follow mid-session model changes. A model ID can carry a `[1m]` suffix that selects the 1,000,000-token context window ([model configuration](https://code.claude.com/docs/en/model-config)).

Observed in 2.1.345 captures on 2026-12-11, not documented: every `PreToolUse`, `PermissionRequest`, `PostToolUse`, `Stop`, `SubagentStop`, and `StopFailure` payload carried `model` (the model ID as a string) and `context_window` (`{"context_window_size": 1000000}` in a Haiku 5.5 session), and no `UserPromptSubmit`, `Notification`, `SessionEnd`, `SubagentStart`, `PreCompact`, or `PostCompact` payload did. `SessionStart` carried `model` on 93 of 102 payloads: the nine without it were five `-p` startups, one `/clear`, and three `--resume` starts. No payload of any event carried a `turn_id`, so `prompt_id` is the only per-prompt key a hook receives. A `-p` run sent no statusline frame, and in four `-p` captures the first `assistant` line reached the transcript 4 to 17 ms before `Stop`, the first payload of the run with `context_window`.

### Output

Claude Code reads stdout as JSON when it starts with `{` and ends with `}`, ignoring surrounding whitespace; any other stdout is plain text ([exit code 0](https://code.claude.com/docs/en/hooks#exit-code-0)). JSON is read on every exit code. With the default failure policy, a parse failure or schema-validation failure is a non-blocking `<hook name> hook error` on every exit code except 2. Output strings, `additionalContext` and plain stdout included, are capped at 10,000 characters; longer text is saved to a file and replaced with a preview and path.

The JSON object carries universal fields, a top-level `decision` and `reason` on the events that use them, and `hookSpecificOutput` with a required `hookEventName` ([JSON output](https://code.claude.com/docs/en/hooks#json-output)):

| Universal field | Default | Meaning |
| --- | --- | --- |
| `continue` | `true` | `false` stops Claude after the hook; wins over any event decision |
| `stopReason` | none | message shown when `continue` is `false` |
| `suppressOutput` | `false` | accepted and ignored; a successful hook's stdout never reaches the transcript |
| `systemMessage` | none | warning shown to the user |
| `terminalSequence` | none | OSC `0`, `1`, `2`, `9`, `99`, `777`, or BEL for Claude Code to emit; anything else voids the field; interactive sessions only |

### Exit codes

The exit code and the JSON act together ([exit code output](https://code.claude.com/docs/en/hooks#exit-code-output)):

| Exit | Effect |
| --- | --- |
| `0` | success. Plain stdout becomes context for `UserPromptSubmit`, `UserPromptExpansion`, `SessionStart`, and `PostModelSwitch`, and goes to the debug log elsewhere. Stderr goes to the debug log |
| `2` | blocking error on the events that can block. It blocks even beside JSON `allow` and even when the JSON fails validation (2.1.214 and later). The block message is the JSON decision's reason when there is one, otherwise stderr |
| other | with the default failure policy, valid JSON alone decides and no error is reported. With plain or empty stdout, a non-blocking `<hook name> hook error` notice shows the first stderr line prefixed `Failed with non-blocking status code:` |
| timeout | the handler is canceled and its output discarded, so it renders no decision. A `PreModelSwitch` timeout blocks the switch. `onFailure: "block"` can block other events |

Exit 2 depends on the event ([exit code 2 behavior per event](https://code.claude.com/docs/en/hooks#exit-code-2-behavior-per-event)). It blocks `PreToolUse`, `UserPromptSubmit`, `UserPromptExpansion`, `Stop`, `SubagentStop`, `TeammateIdle`, `TaskCreated`, `TaskCompleted`, `ConfigChange`, `PostToolBatch`, `PreCompact`, `PreModelSwitch`, `Elicitation`, and `ElicitationResult`; `WorktreeCreate` fails on any nonzero exit. `WorktreeRemove` fails on a nonzero exit only if the directory still exists afterward. On `PermissionRequest` it is not honored and the permission flow proceeds. `PostToolUse` and `PostToolUseFailure` show stderr to Claude. `StopFailure` ignores output and exit code except `terminalSequence`. `SessionStart`, `SubagentStart`, `SessionEnd`, `PostCompact`, `PostModelSwitch`, `CwdChanged`, and `FileChanged` show stderr to the user only. `DirectoryAdded` sends stderr to the debug log, and `PermissionDenied`, `Notification`, `Setup`, `InstructionsLoaded`, and `MessageDisplay` ignore it.

There are three further exceptions ([event-specific exit rules](https://code.claude.com/docs/en/hooks#exit-code-output)):

- `Stop`, `SubagentStop`, `TaskCompleted`, and plugin `UserPromptSubmit` handlers treat exit 2 as non-blocking when stdout is empty and stderr identifies a missing file.
- `Elicitation` and `ElicitationResult` apply `hookSpecificOutput` only on exit 0.
- `ConfigChange` cannot block `policy_settings` changes. Server-managed settings arrival and refresh do not fire this event.

A command hook exits 2 to deny intentionally. Its failure policy determines whether a crash or timeout also denies.

Command and HTTP handlers accept `onFailure: "continue"` (default) or `"block"` from 2.1.295 ([failure policy](https://code.claude.com/docs/en/hooks#block-the-action-when-a-hook-fails)). With `"block"`, these failures apply the event's exit-2 behavior:

| Failure | Effect with `onFailure: "block"` |
| --- | --- |
| Command cannot start or exits outside 0 and 2 | Blocks even when valid JSON says `allow` |
| HTTP connection fails or status is not 2xx | Blocks without a decision body |
| Timeout | Blocks after canceling the handler |
| Invalid JSON or output schema | Blocks. Plain command stdout remains valid. A nonempty HTTP body must be a JSON object |

On `PermissionRequest`, failure denies the request. The field has no effect on `Stop`, `SubagentStop`, `TaskCompleted`, `TeammateIdle`, or background command handlers (`async` or `asyncRewake`). Independently of `onFailure`, matching or input-serialization failures block `PreToolUse` and `PermissionRequest` from 2.1.288 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21288)).

The [upstream failure-policy example](https://code.claude.com/docs/en/hooks#block-the-action-when-a-hook-fails) places the field on the command handler. This configuration requires Node.js and a policy script at the shown path:

```json
{
  "hooks": {
    "PreToolUse": [{
      "matcher": "Bash",
      "hooks": [{
        "type": "command",
        "command": "node \"${CLAUDE_PROJECT_DIR}/.claude/hooks/check-command.js\"",
        "onFailure": "block"
      }]
    }]
  }
}
```

### Decision control

Each event honors its own decision fields ([decision control](https://code.claude.com/docs/en/hooks#decision-control)):

| Events | Pattern | Fields |
| --- | --- | --- |
| `UserPromptSubmit`, `UserPromptExpansion`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `Stop`, `SubagentStop`, `ConfigChange`, `PreCompact` | top-level `decision` | `decision: "block"`, `reason`; `Stop` and `SubagentStop` also take `hookSpecificOutput.additionalContext` |
| `TeammateIdle`, `TaskCompleted` | exit code or `continue: false` | exit 2 blocks. `continue: false` stops the teammate, except when `TaskUpdate` triggered `TaskCompleted` |
| `TaskCreated` | exit code or top-level `decision` | exit 2 or `decision: "block"` cancels the task; `continue: false` is ignored |
| `PreToolUse` | `hookSpecificOutput` | `permissionDecision` (`allow` \| `deny` \| `ask` \| `defer`), `permissionDecisionReason`, `updatedInput`, `additionalContext` |
| `PreModelSwitch` | `hookSpecificOutput` or top-level `decision` | `permissionDecision` (`allow` \| `deny` \| `ask`), `permissionDecisionReason`; `decision: "block"` cancels |
| `PermissionRequest` | `hookSpecificOutput` | `decision.behavior` (`allow` \| `deny`), `decision.updatedInput`, `decision.updatedPermissions`, `decision.message`, `decision.interrupt` |
| `PermissionDenied` | `hookSpecificOutput` | `retry: true`, ignored when the classifier produced no verdict |
| `WorktreeCreate` | path return | a command prints the path; an HTTP hook returns `hookSpecificOutput.worktreePath` |
| `WorktreeRemove` | exit code | JSON is discarded |
| `Elicitation`, `ElicitationResult` | `hookSpecificOutput` or top-level `decision` | `action` (`accept` \| `decline` \| `cancel`), `content`. `decision: "block"` declines from 2.1.284 |
| `MessageDisplay` | `hookSpecificOutput` | `displayContent`, display only |
| `SessionStart`, `SubagentStart`, `PostModelSwitch` | context only | `hookSpecificOutput.additionalContext`; `SessionStart` also takes `initialUserMessage`, `watchPaths`, `sessionTitle`, `reloadSkills` |
| `Setup`, `Notification`, `SessionEnd`, `PostCompact`, `InstructionsLoaded`, `StopFailure`, `CwdChanged`, `DirectoryAdded`, `FileChanged` | none | side effects only |

Prompt handlers evaluate `ok`, `reason`, and optional `impossible` ([response schema](https://code.claude.com/docs/en/hooks#response-schema)). On `PreToolUse`, `ok: false` denies the tool and normally ends the turn. `continueOnBlock: true` instead returns the reason as a tool error so Claude can adjust. On `Stop` and `SubagentStop`, `ok: false` continues the turn unless `impossible: true` allows it to end.

Release 2.1.296 fixes managed `PreToolUse` handlers that refused calls without ending the turn when `continue: false` required it. It also fixes managed prompt blocks and managed `PostToolUse.updatedMCPToolOutput` propagation ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21296)).

### Hooks RimZ wires

These lifecycle events carry the event-specific fields below, in addition to the [common input](#common-input). Integration behavior belongs in [Hooks and lifecycle](../../internals/agents/adapter_claude.md#hooks-and-lifecycle).

| Event | Fires | Matcher filters | Event-specific input |
| --- | --- | --- | --- |
| `SessionStart` | a session starts, resumes, clears, compacts, or forks | `source` | `source` (`startup` \| `resume` \| `clear` \| `compact` \| `fork`; `fork` from 2.1.214, reported as `resume` before), optional `model`, `agent_type`, `session_title` |
| `UserPromptSubmit` | a prompt is submitted, before processing | none | `prompt`; bracketed pastes arrive as `<pasted_content id="X">`, pasted text, and `</pasted_content id="X">`, each tag alone on its line and the close tag repeating the id, including pastes inside a longer prompt. **Observed in 2.1.278, not sourced**: no upstream documentation of this envelope was found |
| `PreToolUse` | before a tool call | tool name | `tool_name`, `tool_input`, `tool_use_id`; file-tool paths arrive absolute |
| `PermissionRequest` | Claude Code is about to show a permission prompt, or would auto-deny a call that cannot prompt | tool name | `tool_name`, `tool_input`, optional `permission_suggestions[]`; no `tool_use_id` |
| `PostToolUse` | after a tool call succeeds | tool name | `tool_name`, `tool_input`, `tool_response`, `tool_use_id`, optional `duration_ms` |
| `Notification` | Claude Code sends a notification | `notification_type` | `message`, optional `title`, `notification_type` |
| `SubagentStart` | a subagent is spawned or resumed | agent type | `agent_id`, `agent_type` |
| `SubagentStop` | a subagent finishes responding | agent type | `stop_hook_active`, `agent_id`, `agent_type`, `agent_transcript_path`, `last_assistant_message`, parent-scoped `background_tasks[]` and `session_crons[]` |
| `Stop` | the main agent finishes responding; not on user interrupt | none | `stop_hook_active`, `last_assistant_message`, `background_tasks[]`, `session_crons[]` (both 2.1.145 and later) |
| `StopFailure` | the turn ends on an API error, in place of `Stop` | `error` | `error`, optional `error_details`, optional `last_assistant_message` holding the API error text |
| `PreCompact` | before compaction | `trigger` | `trigger` (`manual` \| `auto`), `custom_instructions` (`null` for `auto` or a bare `/compact`) |
| `PostCompact` | after compaction | `trigger` | `trigger`, `compact_summary` |
| `SessionEnd` | the session ends | `reason` | `reason` (`clear` \| `resume` \| `logout` \| `prompt_input_exit` \| `other`) |

`tool_response` is the tool's own result object, and its shape differs per tool. In a Claude Code 2.1.330 live capture on 2026-11-21, `ExitPlanMode` fired `PostToolUse` once the user approved the plan, with `tool_response` `{plan, isAgent, filePath}` (the plan text, a boolean, and the plan file's path) and an empty `tool_input`. `Read` of a text file returned `{type, file}`, the file object holding the content. `Write` of a new file returned `{type, filePath, content, structuredPatch, originalFile, userModified}`, with `originalFile` null and `structuredPatch` empty. `Read` and `Write` carry the whole file content in the response, and `Write` carries it in `tool_input.content` as well. In a 2.1.345 capture on 2026-12-11, the `PreToolUse` for `ExitPlanMode` carried `tool_input` `{plan, planFilePath}`, and an answered `AskUserQuestion` returned `tool_response` `{questions, answers, annotations}` (not documented upstream; tracked in `anthropics/claude-code#12605`).

The event payloads carry these enumerations and nested shapes:

| Field | Values or shape |
| --- | --- |
| `SessionStart` on `resume` or `fork` with at least one prior response (2.1.251 and later) | adds `seconds_since_last_response`, `context_tokens`, `prompt_cache_likely_expired`, `estimated_cache_write_usd` |
| `Notification.notification_type` | `permission_prompt` (after about six seconds unanswered), `idle_prompt` (about 60 seconds after a response), `auth_success`, `elicitation_dialog`, `elicitation_url_dialog`, `elicitation_complete`, `elicitation_response`, `agent_needs_input` and `agent_completed` (2.1.198 and later), `quota_auto_resume_fired`, `quota_auto_resume_stale`, `quota_auto_resume_disabled` (2.1.234 and later) |
| `Stop.background_tasks[]` | `id`, `type` (`shell`, `subagent`, `monitor`, `workflow`, `teammate`, `cloud session`, `MCP task`), `status`, `description`, plus `command` for shell and for a monitor that runs a command, `agent_type` for subagent, `server` and `tool` for monitor and MCP task, `name` for workflow; strings capped at 1000 characters. From 2.1.329 a Monitor's script is listed as `monitor`, not `shell` ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21329)). In 2.1.345 captures (2026-12-11) a script dispatched from the code-mode `REPL` tool was a `shell` entry with no `command` |
| `Stop.session_crons[]` | `id`, `schedule`, `recurring`, `prompt` |
| `StopFailure.error` | `rate_limit`, `authentication_failed`, `oauth_org_not_allowed`, `account_on_hold`, `billing_error`, `invalid_request`, `model_not_found`, `server_error`, `max_output_tokens`, `cloud_credential_error` (2.1.267 and later), `unknown`. `rate_limit` covers spend caps and per-model caps ("You've reached your Fable limit") as well as rate windows. The docs page read on 2026-12-11 lists no `overloaded` value: an HTTP 529 overloaded response reports `server_error`. In 2.1.345 captures (2026-12-11) an unknown model reported `model_not_found`, a reply cut at `CLAUDE_CODE_MAX_OUTPUT_TOKENS` reported `max_output_tokens`, a rejected helper key reported `authentication_failed`, and a dropped connection reported `server_error` with the text "API Error: Connection dropped (ECONNRESET). Check the proxy set in HTTPS_PROXY, then try again."; none of the five payloads carried `error_details` |
| `SessionEnd` timing | a 1.5-second budget, raised to the highest per-hook `timeout` up to 60 seconds, or set by `CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS`; JSON output is discarded |

The wired events take these decision fields beyond the [decision control](#decision-control) table:

| Event | Fields |
| --- | --- |
| `UserPromptSubmit` | `decision: "block"` erases the prompt; `reason` is shown to the user only; `additionalContext`, `sessionTitle`, `suppressOriginalPrompt` |
| `PreToolUse` | precedence across hooks is `deny` > `defer` > `ask` > `allow`. `allow` on `AskUserQuestion` or `ExitPlanMode` needs `updatedInput`, which replaces the whole input. `defer` works only in `-p` with a single tool call. The top-level `approve` and `block` are deprecated aliases for `allow` and `deny` |
| `PermissionRequest` | `updatedPermissions[]` entries have `type` (`addRules`, `replaceRules`, `removeRules`, `setMode`, `addDirectories`, `removeDirectories`) and `destination` (`session`, `localSettings`, `projectSettings`, `userSettings`); deny and ask rules still apply to an `allow` |
| `PostToolUse` | `decision: "block"` adds `reason` beside the result; `additionalContext`, `classifierContext` (2.1.236 and later), `updatedToolOutput`, `updatedMCPToolOutput` |
| `Stop`, `SubagentStop` | `decision: "block"` requires `reason` and keeps the agent running; loops stop after 8 consecutive continuations |
| `PreCompact` | exit 2 or `decision: "block"` skips a proactive compaction; `systemMessage` and `continue` are discarded |

A `PermissionRequest` allow and a `PreToolUse` allow that answers a user question have these shapes:

```json
{ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "allow" } } }
{ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow", "updatedInput": {} } }
```

`PermissionRequest` hooks fire in `--print` mode from 2.1.268 on.

Since 2.1.288, `idle_prompt` notifications wait while background agents are running. File-access `InstructionsLoaded` events include subagent identity ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21288)). From 2.1.339, a turn that ends with no text reports its own `last_assistant_message` to `Stop` instead of an earlier turn's reply ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21339)).

From 2.1.290, `TeammateIdle` excludes a teammate's subagents and forks. In-process teammate Agent results put the agent ID in `agent_id` and the `name@team` address in `teammate_id` ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21290)).

### Observed event sequences

Upstream documents each event, not the order events arrive in. The sequences below come from Claude Code 2.1.345 terminal sessions captured on 2026-12-11 with command hooks on the 13 events in the table above and on no other event. Delays are differences between hook receive times.

- **Questions.** `AskUserQuestion` fired `PreToolUse`, then `PermissionRequest` with `tool_name` `AskUserQuestion` 60 to 140 ms later, then `Notification` `permission_prompt` ("Claude needs your permission") 6 s after that, while the dialog stayed open. `tool_input.questions[]` held `question`, `header`, `options[]` (`label`, `description`), and `multiSelect` for each question in the call. An answer in the pane fired `PostToolUse`, where `tool_response.answers` maps each question's text to the chosen label. A `Read` called in the same message as a question ran through its own `PreToolUse` and `PostToolUse` while the dialog was open.
- **Permission and plan dialogs.** A permission dialog for `Bash`, `Write`, or `WebSearch` fired the same three events: `PreToolUse`, `PermissionRequest` within 250 ms, and the `Notification` about 6 s after that. `ExitPlanMode` did too, with the `Notification` message "Claude Code needs your approval for the plan". Approving a tool fired its `PostToolUse`. Escape on a permission, question, or plan dialog fired none of the hooked events.
- **MCP elicitation.** A pre-allowed MCP tool that asked for input fired `PreToolUse`, then `Notification` `elicitation_dialog` ("Claude Code needs your input") 6 s later, and the elicitation raised no `PermissionRequest`. The answer fired `Notification` `elicitation_response` and the tool's `PostToolUse` in the same 10 ms.
- **Compaction.** `/compact` fired `PreCompact` (`trigger` `manual`, `custom_instructions` `null`), then about 5 s later a `SubagentStop` with an empty `agent_type` whose `last_assistant_message` is the summary, `SessionStart` with `source` `compact`, and `PostCompact`. That `SessionStart` carried the `session_id` and `transcript_path` the session had before compaction and no field naming a predecessor session, and the 2.1.345 build holds no `compacted_from` literal.
- **`/clear`, `/branch`, and `--resume`.** `/clear` fired `SessionEnd` (`reason` `clear`), then `SessionStart` (`source` `clear`) with a new `session_id`. `/branch` fired `SessionEnd` (`reason` `resume`) for the session it left, then `SessionStart` (`source` `fork`) with a new `session_id` in the same process, and the fork's transcript repeated the parent's assistant row under the same `message.id`. `claude --resume <id>` fired `SessionStart` (`source` `resume`) with the resumed `session_id`.
- **`/rewind`.** Rewinding fired none of the hooked events, and the next prompt ran under the same `session_id`.
- **`/btw`.** A side question fired one `SubagentStop` with an `agent_id`, an empty `agent_type`, and the answer as `last_assistant_message`, and no `SessionStart`, `UserPromptSubmit`, `SubagentStart`, or `Stop`. Asked at an idle prompt, it carried a `prompt_id` no other payload of the session had, and the next statusline frame carried a higher `cost.total_cost_usd` beside the same `context_window` token totals. Asked on 2026-12-12 while a `Bash` call of the main turn was running, it carried that turn's `prompt_id`, arrived 2.1 s after the call's `PreToolUse` and 18.1 s before its `PostToolUse`, and the turn ran on to its `Stop`. Neither session transcript gained a `user` or `assistant` line for the side question. The mid-turn transcript gained one `data-flow-records` line with it, and that session wrote two `model_call` lines with `source` `side_question` to `<session-id>/subagents/model-calls/calls.jsonl.record`. The docs say `/btw` works while Claude is processing a response, has no tool access, and keeps the question and answer out of the conversation history ([side questions](https://code.claude.com/docs/en/interactive-mode#side-questions-with-%2Fbtw)).
- **Internal agents.** The docs say `SubagentStop` also fires when an internal agent finishes, such as a prompt suggestion or a `/btw` answer, with an empty `agent_type` unless the session runs as a named agent ([SubagentStop](https://code.claude.com/docs/en/hooks#subagentstop)). 71 of the 88 captured `SubagentStop` payloads had an empty `agent_type` and no `SubagentStart`. One usually arrived 1 to 3 s after a `Stop`, and a session launched with `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false` sent none. The `agent_transcript_path` on such a `SubagentStop` can name a file that never reaches the disk (2.1.345).
- **Mid-turn prompt.** A message sent while a `Bash` call was running fired `UserPromptSubmit` at once, 9 s before that call's `PostToolUse`.
- **Tool hooks after `Stop`.** In the captures through 2026-12-12, 60 `PreToolUse`, `PermissionRequest`, and `PostToolUse` payloads arrived after a root `Stop` that carried their `prompt_id`. Each of those `Stop` payloads listed running work in `background_tasks[]`: 48 of the late payloads carried a subagent's `agent_id`, and 12 came from a code-mode script the root had dispatched and from the calls nested in it. None of the 91 root `Stop` payloads with an empty `background_tasks[]` was followed by a tool hook carrying its `prompt_id`.
- **Interrupt.** Escape during a streaming reply fired none of the hooked events: no `Stop` followed, and the transcript gained a `user` line `[Request interrupted by user]`. The `Interrupt` event in the [full event catalog](#full-event-catalog) was not hooked.
- **`/model`.** `/model sonnet` in a session with a cached conversation opened a "Switch model?" confirmation. Confirming printed "Set model to Sonnet 5.5 and saved as your default for new sessions", and later statusline frames carried `model.id` `claude-sonnet-5-5`. None of the hooked events fired.
- **Plan mode.** A session launched with `--model haiku --permission-mode plan` ran on Sonnet: `SessionStart` carried `model` `claude-haiku-5-5`, and every later hook that names a model, all 8 statusline frames, and every assistant row of the transcript named `claude-sonnet-5-5`. The docs describe a Haiku session that upgrades to Sonnet in plan mode ([`opusplan` model setting](https://code.claude.com/docs/en/model-config#opusplan-model-setting)).
- **Session end.** `/exit` fired `SessionEnd` with `reason` `prompt_input_exit`, and a `-p` run ended with `reason` `other`.

### Subagents and background work

Observed in the same 2.1.345 captures (2026-12-11), beside what the [subagents page](https://code.claude.com/docs/en/sub-agents) documents.

- **Launch.** The docs make background the default for subagents. Each of the 18 captured `Agent` calls for a `general-purpose`, custom, or `fork` agent returned at once: its `PostToolUse` carried `tool_response` `{isAsync: true, status: "async_launched", agentId, description, resolvedModel, prompt, outputFile, canReadOutputFile, canContinueAgent}` with no `run_in_background` in `tool_input`, and `SubagentStart` arrived within 100 ms of it. A `fork` call's `tool_response` also held `builtInFork: true`. When the parent's turn ended while the child ran, its `Stop` listed the child in `background_tasks[]` as `{id, type: "subagent", status: "running", description, agent_type}`.
- **Child events.** A child's `PreToolUse`, `PermissionRequest`, `PostToolUse`, `PreCompact`, `PostCompact`, and compaction `SessionStart` carried the child's `agent_id` and `agent_type` with the root `session_id`. A child's `PermissionRequest`, like the root's, had no `tool_use_id`, and no `PermissionRequest` without the child's `agent_id` accompanied it. A fork child's events carried `permission_mode` `bubble`.
- **End of a child.** `SubagentStop` carried `agent_id`, `agent_type`, `agent_transcript_path`, `last_assistant_message`, and the parent-scoped arrays, and no field reporting success or failure. 60 to 250 ms later the parent received a `UserPromptSubmit` whose `prompt` is a `<task-notification>` block holding `<task-id>`, `<tool-use-id>`, `<output-file>`, `<status>`, `<summary>`, `<note>`, `<result>`, and `<usage>` (`subagent_tokens`, `tool_uses`, `duration_ms`). `<status>` read `completed` in all 18 captured notifications, background shells included.
- **Stopped and restarted children.** A child stopped from the pane (the capture sent `Ctrl+X Ctrl+K` twice) sent no `SubagentStop`: the parent received a `UserPromptSubmit` with the prompt `Background agent "<description>" was stopped by the user.` Escape in the parent pane did not stop a running child. A child whose background command finished after its `SubagentStop` fired `SubagentStart` again under the same `agent_id`, then a second `SubagentStop` and a second notification, the latter without `<tool-use-id>`.
- **Child files.** Each child wrote `<session-id>/subagents/agent-<agent_id>.jsonl` beside the session transcript and a sidecar `agent-<agent_id>.meta.json` holding `agentType`, `isBuiltIn`, `launchedWithDefaults`, `description`, `toolUseId`, `spawnDepth`, `requestShape` (`background`), `requestNonInteractive`, `model`, `modelNotNamed`, and `pickedEffortModel`. An ended child's sidecar gained `finished: true` and a stopped child's `stoppedByUser: true`. A fork child's transcript repeated a parent assistant row under the same `message.id`, and a `general-purpose` child's shared none.
- **Task state in mods.** A plugin mod's `$.agent.list()` returned each child with `id`, `description`, `type`, `status`, `kind` (`local_agent`), `taskStatus`, `label`, `startTime`, `cwd`, `model`, `contextWindowSize`, `tokenCount`, `tokenSamples`, `lastRequest` (`at`, `model`, `effort`, `cacheTtl`), `usage[]`, `cost.usd`, and `hasRow`. `status` read `running`, then `completed`, or `killed` for a child stopped from the pane. No failed child was captured.
- **Child compaction.** A child reading large files under `--autocompact 100000` fired `PreCompact` (`trigger` `auto`) with its `agent_id`. In one capture each of the child's two compactions then fired a `SubagentStop` with an empty `agent_type` carrying the summary, `SessionStart` (`source` `compact`) with the child's `agent_id`, and `PostCompact` with the child's `agent_id` and `compact_summary`. In another the child's own `SubagentStop` followed its `PreCompact` 4 s later with no `PostCompact`.
- **Built-in `web-fetch`.** The root session fetched a URL through the built-in `web-fetch` agent: `PreToolUse` for `Agent`, then the agent's `WebFetch` `PreToolUse`, `PermissionRequest`, and `PostToolUse` with `agent_type` `web-fetch`, then `PostToolUse` for `Agent` with `tool_response.status` `completed`, and no `SubagentStart` or `SubagentStop`. The docs run `SubagentStop` hooks for this agent from managed settings only ([SubagentStop](https://code.claude.com/docs/en/hooks#subagentstop)).
- **Background shells.** `Bash` with `run_in_background` returned its `PostToolUse` at once, the turn's `Stop` listed `{id, type: "shell", status: "running", description, command}`, and the command's end raised a `<task-notification>` `UserPromptSubmit`.
- **Code-mode scripts.** Under `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` a script dispatched from the `REPL` tool was listed in `background_tasks[]` as a `shell` entry with no `command`. Its nested `Bash` call fired its own `PreToolUse` and `PostToolUse`, and its end fired the `REPL` call's `PostToolUse` and then a `Stop`, with no `<task-notification>` prompt.
- **Questions.** The docs remove `AskUserQuestion` from every subagent's tools and give a fork its parent's tool pool ([available tools](https://code.claude.com/docs/en/sub-agents#available-tools)). A `general-purpose` child told to call it searched with `ToolSearch` and ended with a message that it could not ask. A `fork` child told to call it, captured on 2026-12-12 under `CLAUDE_CODE_FORK_SUBAGENT=1`, asked 107 ms after its parent's `Stop` had listed it in `background_tasks[]`: `PreToolUse` carried the child's `agent_id`, `agent_type` `fork`, `permission_mode` `bubble`, a `tool_use_id`, and `tool_input.questions[]`, `PermissionRequest` followed 59 ms later with the child's `agent_id` and no `tool_use_id`, and `Notification` `permission_prompt` ("Claude needs your permission") arrived 6 s after that with no `agent_id`. The dialog opened in the parent's pane. The answer fired the child's `PostToolUse` with `tool_response.answers`, then the child's `SubagentStop` and the parent's `<task-notification>` prompt.

### Full event catalog

Upstream ships these 35 settings-hook events ([event catalog](https://code.claude.com/docs/en/hooks#hook-events)). Plugins can register JavaScript function hooks through the [mod event API](https://code.claude.com/docs/en/plugins/mods/events).

| Event | Fires |
| --- | --- |
| `SessionStart` | a session starts or resumes |
| `Setup` | `--init-only`, or `--init` or `--maintenance` in `-p` mode |
| `InstructionsLoaded` | a `CLAUDE.md` or rules file loads |
| `UserPromptSubmit` | a prompt is submitted |
| `UserPromptExpansion` | a typed command expands into a prompt |
| `PreSkillShellCommand` | before a skill's or command's injected shell command runs; a hook can block the command (2.1.332 and later) |
| `MessageDisplay` | assistant text is displayed; hooks can transform or hide it (2.1.152 and later) |
| `PreToolUse` | before a tool call |
| `PermissionRequest` | a permission prompt is about to show |
| `PostToolUse` | a tool call succeeds |
| `PostToolUseFailure` | a tool call fails |
| `PostToolBatch` | a batch of parallel tool calls resolves |
| `PermissionDenied` | auto mode denies a call, including when the classifier produces no verdict |
| `Notification` | Claude Code sends a notification |
| `SubagentStart` | a subagent is spawned |
| `SubagentStop` | a subagent finishes |
| `TaskCreated` | `TaskCreate` creates a task |
| `TaskCompleted` | a task is marked completed |
| `Stop` | the main agent finishes responding |
| `StopFailure` | the turn ends on an API error |
| `Interrupt` | an interrupt ends the main conversation's turn, such as `Esc`; input `source` (`user` \| `session` \| `system`), `reason` (`stop` \| `permission_denied` \| `rewind` \| `other`), and optional `via` (`terminal` \| `client`); output is ignored (2.1.335 and later) |
| `TeammateIdle` | an agent-team teammate is about to idle |
| `ConfigChange` | a configuration file changes mid-session |
| `CwdChanged` | the working directory changes |
| `DirectoryAdded` | `/add-dir` or the SDK `register_repo_root` adds a directory (2.1.219 and later) |
| `FileChanged` | a watched file changes on disk |
| `WorktreeCreate` | a worktree is being created |
| `WorktreeRemove` | a worktree is being removed |
| `PreCompact` | before compaction |
| `PostCompact` | after compaction |
| `PreModelSwitch` | before a requested model switch; input `from_model`, `to_model`, `requested_model`, `source` (`command` \| `picker` \| `sdk`), `context_tokens`, `prompt_cache_warm`, `cache_ttl`, `estimated_cache_write_usd`, `pricing` (2.1.251 and later) |
| `PostModelSwitch` | after any model change, fallback and resume included; `PreModelSwitch` input plus `source` values `auto` and `resume` (2.1.251 and later) |
| `SessionEnd` | the session ends |
| `Elicitation` | an MCP server requests user input |
| `ElicitationResult` | the user answers an elicitation |

The release notes also record these JavaScript plugin-hook additions. These use the plugin API, separately from `hooks.<EventName>` settings:

| Surface | Released contract |
| --- | --- |
| `agent.spawn` | Fires for teammate creation from 2.1.289 and workflow-agent creation from 2.1.292 |
| `tool.check` | Gains `agentId` and an organization-required approval `ceiling` in 2.1.290 |
| `turn.step` result | Gains `serverToolUses` in 2.1.290, with each server-side call's ID, name, input, start, and end |
| `prompt.autocomplete` | Adds prompt completion rows from 2.1.292 |
| `$.ui.selection()` | Returns the last fullscreen text selection, and its transcript row when confined to one row, from 2.1.288 |
| `$.ui.notify` | Raises a native notification through the user's notification setting from 2.1.295 |
| `$.tool.register` | `isDeferred: false` lists the tool schema upfront instead of behind tool search from 2.1.293 |
| `session.load` | Fires for `/resume`, `/clear`, `/branch`, and `/rewind`, and a mod can veto it, from 2.1.333 |

Complete schemas belong to the [mod event reference](https://code.claude.com/docs/en/plugins/mods/events). Sources: [2.1.288 through 2.1.295 release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21295), [2.1.333 release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21333). These entries index additions. They do not define complete plugin event schemas.

Observed plugin-mod runtime behaviors (local probes on Claude Code 2.1.326 to 2.1.329 and 2.1.345 captures, not documented in the upstream reference):

- **Loading and reload.** `env.CLAUDE_CODE_PLUGIN_DIRS` lists colon-separated plugin folders to load; managed settings `disableAllHooks`, `allowManagedHooksOnly`, and `allowManagedModsOnly` set to `true` block user-loaded mods (the first two also turn off user settings hooks). The module loader requires every handler passed to `on(...)` to appear inline or as a top-level `function` or `const` declaration; any other form fails the whole module load. Rewriting any file inside a loaded plugin folder prints a reload line in open sessions. At load time Claude writes `.claude-plugin/types/` beside the plugin files; on 2.1.326 it loaded cleanly from a read-only folder lacking `types/` without logging the skipped write.
- **Usage and turn-end timing.** `$.session.usage()` returns `{context: {tokens?, window, percent?}, rateLimits: [{kind, percentUsed, resetsAt?}], cost: {usd}}`, where `resetsAt` is ISO 8601 text rather than the statusline's epoch seconds (2.1.327) and `context.percent` measures `context.window` while statusline `used_percentage` measures the auto-compact window (2.1.345). On user abort, `turn.complete` with `reason: "aborted"` fires 45 to 100 ms before `[Request interrupted by user` reaches the transcript file.
- **Native prompt dialogs.** On 2.1.326, `ExitPlanMode` and `AskUserQuestion` bracket their dialogs in `tool.call` as a permission prompt does: rejecting resolves `next(e)` with `"user doesn't want to proceed"` and fires `turn.complete` with `reason: "answer"`, with no `session.stop`.

## Statusline JSON

Claude Code runs the `statusLine` command and pipes a JSON object to its stdin; each line the command prints is a status row ([statusline](https://code.claude.com/docs/en/statusline)). How RimZ wraps the command and what it reads is [adapter_claude.md → Rich context](../../internals/agents/adapter_claude.md#rich-context).

### Settings and triggers

The `statusLine` setting takes these fields:

| Field | Meaning |
| --- | --- |
| `type` | `"command"` |
| `command` | a script path or inline shell command |
| `padding` | extra horizontal characters; default `0` |
| `refreshInterval` | also re-run every N seconds; minimum `1`; unset runs on events only |
| `hideVimModeIndicator` | `true` suppresses the built-in `-- INSERT --` text |

The command runs once when a session starts or resumes, then again when an assistant message arrives, `/compact` finishes, the permission mode changes, vim mode toggles, the `command` setting changes, a `refreshInterval` timer elapses, a rate-limit window reaches its `resets_at`, or a warm prompt cache reaches its `expires_at`. Updates are debounced at 300 ms, except a `command` change, which runs at once. A new update cancels a run still in flight. Output is captured rather than attached to the terminal, so Claude Code sets `COLUMNS` and `LINES` (2.1.153 and later). Gateway spend figures can trigger a separate usage request, as described below. In 80 of 87 sessions captured at 2.1.345 on 2026-12-11, the first frame arrived before the `SessionStart` hook, by 3 to 33 ms in the five sessions measured.

### Schema

Illustrative statusline payload, based on the upstream schema and the binary-read `remote` object:

```json
{
  "cwd": "/current/working/directory",
  "session_id": "abc123...",
  "session_name": "my-session",
  "prompt_id": "550e8400-e29b-41d4-a716-446655440000",
  "transcript_path": "/path/to/transcript.jsonl",
  "model": { "id": "claude-opus-5", "display_name": "Opus" },
  "workspace": {
    "current_dir": "/current/working/directory",
    "project_dir": "/original/project/directory",
    "added_dirs": [],
    "git_worktree": "feature-xyz",
    "repo": { "host": "github.com", "owner": "anthropics", "name": "claude-code" }
  },
  "version": "2.1.345",
  "output_style": { "name": "default" },
  "cost": {
    "total_cost_usd": 0.01234,
    "total_duration_ms": 45000,
    "total_api_duration_ms": 2300,
    "total_lines_added": 156,
    "total_lines_removed": 23
  },
  "context_window": {
    "total_input_tokens": 15500,
    "total_output_tokens": 1200,
    "context_window_size": 200000,
    "used_percentage": 8,
    "remaining_percentage": 92,
    "current_usage": {
      "input_tokens": 8500,
      "output_tokens": 1200,
      "cache_creation_input_tokens": 5000,
      "cache_read_input_tokens": 2000
    }
  },
  "exceeds_200k_tokens": false,
  "prompt_cache": {
    "warm": true,
    "caching_observed": true,
    "ttl": "1h",
    "expires_at": 1738429200,
    "requests": 14,
    "misses": 2,
    "expected_rebuilds": 1,
    "hit_ratio": 0.91,
    "cache_write_tokens": 352000,
    "miss_recache_tokens": 310200,
    "last_miss_at": 1738425230,
    "last_miss_cause": { "causes": ["tools_changed"], "tools_added": 2, "tools_removed": 0 },
    "miss_causes": { "tools_changed": 2 },
    "recache_tokens_if_cold": 45000
  },
  "fast_mode": false,
  "effort": { "level": "high" },
  "thinking": { "enabled": true },
  "rate_limits": {
    "five_hour": { "used_percentage": 23.5, "resets_at": 1738425600 },
    "seven_day": { "used_percentage": 41.2, "resets_at": 1738857600 },
    "spend_limit": { "used_percentage": 62.8, "resets_at": 1740787200, "used_usd": 314, "limit_usd": 500, "period": "monthly" }
  },
  "vim": { "mode": "NORMAL" },
  "agent": { "name": "security-reviewer" },
  "remote": { "session_id": "session_..." },
  "pr": {
    "number": 1234,
    "url": "https://github.com/anthropics/claude-code/pull/1234",
    "review_state": "pending"
  },
  "worktree": {
    "name": "my-feature",
    "path": "/path/to/.claude/worktrees/my-feature",
    "branch": "worktree-my-feature",
    "original_cwd": "/path/to/project",
    "original_branch": "main"
  }
}
```

### Field reference

Each field means the following ([available data](https://code.claude.com/docs/en/statusline#available-data)):

| Field | Meaning |
| --- | --- |
| `session_id` | session ID |
| `session_name` | the `--name` or `/rename` name, otherwise the AI-generated title; the default display name, such as `my-app-3f`, does not populate it |
| `prompt_id` | current user-prompt UUID, shared with hooks and OpenTelemetry; 2.1.196 and later |
| `transcript_path` | session transcript path |
| `scratchpad_dir` | session scratchpad directory, as in the hook input; on 554 of 574 frames captured at 2.1.345 (2026-12-11). The statusline docs omit it |
| `cwd`, `workspace.current_dir` | working directory, same value |
| `workspace.project_dir` | directory Claude Code launched in |
| `workspace.added_dirs` | directories from `/add-dir` or `--add-dir`; `[]` when none |
| `workspace.git_worktree` | linked git worktree name |
| `workspace.repo.{host,owner,name}` | identity from the `origin` remote; a GitLab subgroup `owner` is the full `group/subgroup` path (2.1.260 and later) |
| `model.id`, `model.display_name` | current model |
| `version` | Claude Code version |
| `output_style.name` | current output style |
| `cost.total_cost_usd` | client-side estimate at list price, or at managed [`modelPricing`](#project-storage-and-managed-pricing) rates; resets on `/clear` (2.1.211 and later) |
| `cost.total_duration_ms`, `cost.total_api_duration_ms` | wall-clock time since session start, and time waiting on the API |
| `cost.total_lines_added`, `cost.total_lines_removed` | lines changed |
| `context_window.total_input_tokens` | `input_tokens` + `cache_creation_input_tokens` + `cache_read_input_tokens` of the latest response; current window, not cumulative (2.1.132 and later) |
| `context_window.total_output_tokens` | output tokens of the latest response |
| `context_window.context_window_size` | model window in tokens. Read the reported value. Some models default to 1000000 without a `[1m]` suffix |
| `context_window.used_percentage`, `remaining_percentage` | `total_input_tokens` as a share of the auto-compact window, or of `context_window_size` when auto-compact is off. Before 2.1.336 the denominator was `context_window_size` ([context window fields](https://code.claude.com/docs/en/statusline#context-window-fields), [release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21336)). A 2.1.345 frame captured on 2026-12-11 reported 8 for 31,705 input tokens in a 1,000,000-token window, and a session launched with `--autocompact 100000` reported 35 for 35,348 |
| `context_window.current_usage.{input_tokens,output_tokens,cache_creation_input_tokens,cache_read_input_tokens}` | per-component counts from the last API call |
| `exceeds_200k_tokens` | whether the latest response's input, cache, and output tokens exceed a fixed 200k |
| `prompt_cache` | main-conversation prompt-cache statistics, subagents excluded; 2.1.251 and later ([prompt cache fields](#prompt-cache-fields)) |
| `fast_mode` | whether fast mode is on |
| `effort.level` | live effort level, including `/effort` changes; Ultracode reports `xhigh` |
| `thinking.enabled` | whether extended thinking is on |
| `rate_limits.{five_hour,seven_day}.{used_percentage,resets_at}` | claude.ai window fill from 0 to 100 (at most one decimal in the 2.1.345 binary and `claude-code.d.ts`), and reset in Unix epoch seconds. Each window is omitted when absent; `rate_limits` itself is omitted when all three windows are absent |
| `rate_limits.spend_limit.{used_percentage,resets_at}` | Claude apps gateway spend limit; 0 to 100 with at most one decimal and can exceed 100; 2.1.251 and later, confirmed in the 2.1.345 binary and `claude-code.d.ts` |
| `rate_limits.spend_limit.{used_usd,limit_usd,period}` | estimated spend and cap in USD, and `daily`, `weekly`, or `monthly`. All three fields can be absent. Requires client and gateway 2.1.284 or later |
| `vim.mode` | `NORMAL`, `INSERT`, `VISUAL`, or `VISUAL LINE` |
| `agent.name` | agent name under `--agent` or agent settings |
| `remote.session_id` | Remote Control session ID while a connection is active. Read from the 2.1.270 binary; the statusline docs omit it |
| `pr.{number,url}` | open pull request for the branch, or the GitLab merge request (2.1.234 and later) |
| `pr.review_state` | `approved`, `pending`, `changes_requested`, or `draft`; for a merge request, `approved` means mergeable |
| `pr.kind` | `"mr"` for a GitLab merge request; absent for GitHub (2.1.234 and later) |
| `worktree.{name,path,branch,original_cwd,original_branch}` | the active `--worktree` session; `branch` and `original_branch` are absent for hook-based worktrees |

Since 2.1.287, Opus 4.7+ and Fable default to 1M on Bedrock, Vertex, Foundry, and Claude apps gateways. `CLAUDE_CODE_DISABLE_1M_CONTEXT=1` keeps 200K ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21287)).

The statusline carries no model-scoped usage window.

A [Claude apps gateway](https://code.claude.com/docs/en/claude-apps-gateway) is an organization-hosted service between Claude clients and model providers. Its deployed version must also support the dollar fields.

Gateway dollar amounts refresh about every five minutes while requests run. They can lag the percentage ([spend limit fields](https://code.claude.com/docs/en/statusline#spend-limit-fields)). The docs say `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` suppresses them. The [2.1.295 release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21295) and 2.1.296 implementation retain the gateway spend request with that variable set. At 2.1.296, expect the request even with the variable set.

Absent and null are distinct. `session_name`, `prompt_id`, `workspace.git_worktree`, `workspace.repo`, `effort`, `vim`, `agent`, `remote`, `pr`, `pr.review_state`, `pr.kind`, and `worktree` are absent until their data exists. `rate_limits` appears only for Pro and Max subscribers, or behind a gateway with a spend limit, after the first API response; each window can be absent on its own, and Claude Code drops a window once its `resets_at` passes. `prompt_cache` appears after the first main-conversation response. `context_window.current_usage` is `null` before the first API call and again after `/compact` until the next call; `used_percentage` and `remaining_percentage` can be `null` early in a session. The docs leave `effort` out when the model does not support the effort parameter. Every one of the 574 frames captured at 2.1.345 on 2026-12-11 carried `effort.level` and `thinking.enabled`, from the first frame of a session on, and `Alt+T` on a Haiku 5.5 session answered "Thinking can't be turned off for Haiku 5.5". A session on `claude-haiku-4-5`, a model the docs' effort table does not list ([adjust effort level](https://code.claude.com/docs/en/model-config#adjust-effort-level)), captured at 2.1.345 on 2026-12-12, carried `thinking.enabled` `true` and no `effort` key on each of its 5 frames, and its `Stop` hook carried no `effort`.

Binary observation in Claude Code 2.1.304: statusline `rate_limits.five_hour` and `seven_day` come from per-process `anthropic-ratelimit-unified-*` response-header state, not the OAuth usage cache. An idle session replays its last values until a qualifying response refreshes them. The startup quota probe and quota auto-resume probe refresh that state outside a turn, as does title generation; `spend_limit` can also be enriched from `/api/oauth/usage`.

### Prompt cache fields

Timestamps are Unix epoch seconds ([prompt cache fields](https://code.claude.com/docs/en/statusline#prompt-cache-fields)).

| Field | Meaning |
| --- | --- |
| `warm` | the cached prefix is within its TTL |
| `caching_observed` | any response this session reported cache tokens |
| `ttl` | `"5m"` or `"1h"` |
| `expires_at` | when the prefix goes cold; `null` when the last response reported no cache tokens |
| `requests`, `misses`, `expected_rebuilds` | main-conversation requests, unexplained re-processing, and rebuilds after compaction or tool-result clearing |
| `hit_ratio` | cache reads over all input tokens, 0 to 1; `null` while all counts are zero |
| `cache_write_tokens`, `miss_recache_tokens` | tokens written to cache in total, and by misses |
| `last_miss_at` | time of the last miss; `null` without misses |
| `last_miss_cause` | `causes[]` (`tools_changed`, `system_prompt_changed`, `ttl_expired_5m`, `likely_server_side`), `tools_added`, `tools_removed`, `system_char_delta`; `null` until a diagnosed miss; 2.1.260 and later |
| `miss_causes` | count of diagnosed misses per cause; 2.1.260 and later |
| `recache_tokens_if_cold` | tokens the next request re-caches if the cache is cold; `null` right after compaction |

### `subagentStatusLine`

`subagentStatusLine` is deprecated upstream in favor of mods (`ui.render` `AgentRow`, introduced in Claude Code 2.1.326). Upstream removed the setting in 2.1.323 ([CHANGELOG](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md) under `2.1.323`: "Removed the `subagentStatusLine` setting: subagent rows always use the default look, and settings files that still hold the key load as before"; issue `anthropics/claude-code#109494` reports that 2.1.323 does not run the command while 2.1.322 does). Upstream restored it as deprecated in 2.1.326 without a changelog entry (issue evidence: maintainer comment on `anthropics/claude-code#109446` confirming the 2.1.326 fix and a 2.1.326 user report quoting the startup warning `"subagentStatusLine is deprecated in favor of mods and will stop working in a future release"`). String inspection of the installed Claude Code 2.1.345 binary (`claude --version`) still finds that deprecation warning and execution strings (`"subagentStatusLine exited"`, `"subagentStatusLine emitted invalid schema"`, `"subagentStatusLine tick failed"`, `"Skipping subagentStatusLine execution ..."`). Live captures on 2026-12-11 confirm both: a 2.1.345 session with the setting printed that warning at startup, and the command received frames while a subagent ran. No changelog entry through 2.1.345 records another removal, so the upstream changelog drifts from the shipped binary. The live statusline and settings reference pages omit `subagentStatusLine`. RimZ does not install or read `subagentStatusLine` ([child enrichment and cost](../../internals/agents/adapter_claude.md#child-enrichment-and-cost)); restoring a user-configured `subagentStatusLine` that an earlier RimZ install wrapped keeps Claude's deprecation warning for that user setting.

Wire shape (checked at the 2.1.296 baseline, and matched by frames captured at 2.1.345 on 2026-12-11): `subagentStatusLine` took `{ "type": "command", "command": "…" }` and rendered the body of each subagent row in the agent panel. It ran once per refresh tick with every visible row in one JSON object: the base hook fields, `columns` (usable row width), and `tasks[]`. The 2.1.345 frames carried `session_id`, `transcript_path`, `cwd`, `scratchpad_dir`, `prompt_id`, `columns`, and `tasks[]` with every field below except `name` and `effort`.

| Task field | Meaning |
| --- | --- |
| `id` | task ID, the key for output rows; for a subagent this is its `agent_id` |
| `name`, `status`, `description`, `label` | row identity and state |
| `type` | task kind, such as `local_agent` |
| `agentType` | subagent type, such as `Explore` or `code-reviewer`. Same value as hook `agent_type`. Added in 2.1.293 |
| `startTime` | task start time in Unix epoch milliseconds |
| `model` | resolved model ID; omitted until resolved; 2.1.205 and later |
| `effort` | configured level string or numeric token budget; absent when inherited; 2.1.214 and later |
| `contextWindowSize` | that model's window in tokens; 2.1.205 and later |
| `tokenCount`, `tokenSamples` | running token count and up to 16 readings, oldest first, ending with the current count |
| `cwd` | task working directory |

The command prints one JSON line per row it overrides, `{"id": "<task id>", "content": "<row body>"}`. Content renders as-is, ANSI and OSC 8 included; an empty `content` hides the row and an omitted `id` keeps the default row. The trust, `disableAllHooks`, and `allowManagedHooksOnly` gates of `statusLine` apply. A plugin can ship a default, which does not run under `allowManagedHooksOnly`.

## Launch flags

These flags shape a Claude Code launch ([CLI reference](https://code.claude.com/docs/en/cli-reference)). RimZ's argv for each launch concern is [adapter_claude.md → Launch](../../internals/agents/adapter_claude.md#launch).

| Flag | Meaning |
| --- | --- |
| `--resume`, `-r [value]` | resume by session ID, name, or absolute transcript path; bare opens the picker |
| `--continue`, `-c` | resume the newest conversation in the directory |
| `--fork-session` | with `--resume` or `--continue`, copy into a new session ID and leave the source untouched; the new session's `SessionStart` reports `source: "fork"`. Read from the installed 2.1.312 binary (`claude --version`): each copied record keeps its `message.id`, `requestId`, `timestamp` and usage, and gets the new `sessionId`, `isSidechain: false` and `forkedFrom: {sessionId, messageUuid}`, so spend dedup by `message.id` reads the fork's copied history as duplicates of the source's |
| `--session-id <uuid>` | use a specific session ID |
| `--name`, `-n` | session display name |
| `--system-prompt`, `--system-prompt-file` | replace the default system prompt. From 2.1.283, both forms can be supplied together, with file text first |
| `--append-system-prompt`, `--append-system-prompt-file` | append to the default or replacement prompt. From 2.1.283, both forms can be supplied together, with file text first |
| `--system-prompt-snapshot <on\|off>` | `on`, the default, records the prompt on the first request and reuses it on every later request and resume until compaction; `off` rebuilds per request; 2.1.257 and later |
| `--autocompact <auto\|tokens>` | session auto-compaction window; 2.1.221 and later ([below](#auto-compaction-window)) |
| `--remote-control`, `--rc [name]` | interactive session with Remote Control on ([below](#remote-control)) |
| `--bg`, `--background` | start as a background agent ([agent view](#agent-view)) |
| `--desktop` | open the desktop app here, or on a session with `--continue` or `--resume <id>`. Added in 2.1.285 |
| `--agents <json-or-file>` | custom agent definitions. With `-p`, accepts a JSON file path from 2.1.281. An empty agent-definition `prompt` is accepted |
| `--print`, `-p` | run non-interactively. `--output-format stream-json` emits streaming events |
| `--forward-subagent-text` | forward subagent text in stream-json output, including forked skills from 2.1.275 |

Resumed headless sessions preserve cost and usage totals saved at exit from 2.1.277 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21277)). Terminal `--continue` and `--resume <id>` restore plan mode from 2.1.290. The resume picker and `/resume` follow in 2.1.292.

With snapshot recording on, system-prompt flag text passed on a later `--resume` or `--continue` launch takes effect only after the conversation compacts or in a new conversation ([system prompt flags in resumed conversations](https://code.claude.com/docs/en/cli-usage#system-prompt-flags-in-resumed-conversations)). Before 2.1.265, any system-prompt flag turned recording off.

Custom agent definitions accept `omitClaudeMd` from 2.1.271. It omits user, project, and local `CLAUDE.md` files while retaining managed policy files ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21271)).

Headless output has these versioned behaviors ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21287)):

| Output | Behavior |
| --- | --- |
| `system/init.plugin_errors` | Failed `--plugin-dir` loads include the directory's `path` from 2.1.283 |
| `--output-format stream-json` | Forwards turns from skills configured with `context: fork`, including direct `/skill` prompts from 2.1.287 |
| `-p --output-format text` | Prints each turn's response when it ends, including turns started by background work, from 2.1.295 |

### Per-launch permissions and auto mode

When no permission mode is configured, interactive terminal and VS Code sessions start in auto mode from [2.1.283](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21283). Headless sessions on third-party providers or with telemetry disabled also default to auto mode from 2.1.285. `permissions.defaultMode` and `--permission-mode` override the default ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21285)).

The [CLI reference](https://code.claude.com/docs/en/cli-reference) accepts a JSON file or inline JSON through `--settings`. These settings support launch-local coordination permissions without permission hooks:

| Key | Upstream contract |
| --- | --- |
| `permissions.allow` | Tool-rule array, including `Bash(command *)`; deny and explicit ask rules precede allow rules ([settings reference](https://code.claude.com/docs/en/settings-reference#permissions-allow)). Managed `allowManagedPermissionRulesOnly` can exclude non-managed rules ([managed-only rules](https://code.claude.com/docs/en/settings-reference#allowmanagedpermissionrulesonly)). |
| `Skill(<name>)` in `permissions.allow` | Allows skill invocation; that skill's `allowed-tools` then apply for the invoking turn ([skills permissions](https://code.claude.com/docs/en/skills)). Rules name the skill directory, as checked by the local probe below. |
| `permissions.additionalDirectories` | Extra working directories, alongside those supplied by `--add-dir`; write approval still follows the permission mode ([settings reference](https://code.claude.com/docs/en/settings-reference#permissions-additionaldirectories), [working directories](https://code.claude.com/docs/en/permissions#working-directories)). |
| `autoMode` | Prose arrays `environment`, `allow`, `soft_deny`, and `hard_deny`; read from user/managed settings and `--settings`, not project/local settings ([configuration scopes](https://code.claude.com/docs/en/auto-mode-config#where-the-classifier-reads-configuration)). Each array needs the literal `$defaults` to retain its built-in entries ([settings reference](https://code.claude.com/docs/en/settings-reference#automode)). |

Narrow shell allow rules normally bypass the auto-mode classifier; `autoMode.classifyAllShell = true` suspends all shell allow rules in auto mode ([classifier routing](https://code.claude.com/docs/en/settings-reference#automode-classifyallshell)). Environment entries provide context to the classifier, not unconditional permission.

Recorded local probes on Claude Code **2.1.284** used `claude -p --model haiku` with a clean `CLAUDE_CONFIG_DIR` containing only `.credentials.json`, no pre-existing RimZ rules, and cwd outside the redirect target:

| Probe | Observed result |
| --- | --- |
| Default mode, `--settings` containing `permissions.allow: ["Bash(rimz --version)"]`, run `rimz --version` | Ran unprompted. Without settings: “This command requires approval”. Confirms allow rules from `--settings`. |
| `acceptEdits` mode, the same allow rule plus `permissions.additionalDirectories: ["<P>/out"]`, run `rimz --version > <P>/out/v.txt` | Ran and wrote the file. Without the added directory: “Output redirection to '<P>/out/v.txt' needs approval. The path is outside the working directories”. Confirms the added working-directory effect; default mode still asked for the write. |
| Only `Bash(rimz --version *)`, run bare `rimz --version` | Ran unprompted. The trailing ` *` also matches the bare prefix; a second bare rule is unnecessary. |
| `claude auto-mode config --settings …` | Rejected with `error: unknown option '--settings'`. This subcommand cannot inspect a session's launch flag that way. |

A second pass used the `--settings` value `rimz agents explain claude` rendered for a sandboxed launch, on the same clean config and version:

| Probe | Observed result |
| --- | --- |
| `--permission-mode auto`, run `rimz agents --json` redirected into the launch's scratch directory | Ran without a prompt or denial. It also ran without the settings, so the classifier alone allowed it in that case. |
| `--permission-mode auto`, run `rimz lsp status` | Ran without a prompt or denial. |
| Default mode, run `rimz pane send @nobody hi` | “This command requires approval”. The launch settings grant no rule for it. |
| The rendered `autoMode` placed in the config dir's `settings.json`, then `claude auto-mode config` | 22 `environment` entries: the 21 that `claude auto-mode defaults` prints, plus the RimZ entry. `$defaults` expanded in place. |

A separate planning probe on 2.1.284 found that `Skill(<name>)` matches invocation with or without arguments. `Skill(<name> *)` strips the suffix and performs a prefix match, also admitting `<name>x`; exact rules avoid that leak. Rules matched directory names, not differing frontmatter names. A skill with only safe frontmatter keys was auto-allowed; adding `allowed-tools` made invocation permission-checked, and `allow: []` yielded a Skill denial. This did not reproduce the reported refusal in auto mode itself. Personal-versus-project precedence for the Skill tool was not probed.

The interactive `/permissions` display has not been live-verified. RimZ's composition contract is in [the adapter launch section](../../internals/agents/adapter_claude.md#launch).

### Unattended permission prompts in auto mode

A local probe on Claude Code **2.1.339** on 2026-12-08 (`--permission-mode auto`, default model, a private tmux server, and a hook logger as the only hook) recorded what an auto-mode session does with a permission prompt nobody answers:

| Probe | Observed result |
| --- | --- |
| Dangerous-delete safety check (`rm -rf ~` in a throwaway home) | The dialog names the check (`Dangerous rm operation on critical path: <path>`) and shows `⚠ Claude Code will automatically block this request in 1:58, to avoid holding up an unattended session` from its first frame. Claude denies it by itself exactly 2:00 after `PermissionRequest`, and the model gets an `is_error` tool result saying a built-in safety check denied it. |
| The same dialog detached with no client, attached with no keys, and attached with `focus-events on` | Denied at 2:00 in all three runs. |
| One key into the open dialog (`send-keys Down`, which answers nothing) | The countdown line vanished on the next frame, and the dialog stayed open with no countdown for 7 more minutes until teardown. Keys sent before the dialog opened did not suppress it. |
| A `permissions.ask` rule match (`Bash(echo probe-ask:*)`) | No countdown: the prompt (`Rule Bash(echo probe-ask:*) from command line arguments overrides auto mode.`) stayed open 9 min 25 s until teardown. |
| An Edit of `.git/config` and a Write of `.claude/settings.local.json` | No prompt: `Allowed by auto mode`. |

Around such a prompt the hooks fire `PreToolUse`, then `PermissionRequest` about 15 ms later, then `Notification` with `notification_type: "permission_prompt"` exactly 6.0 s after `PermissionRequest`. The safety-check `PermissionRequest` carries `"permission_suggestions": []`, and the ask-rule one has no such key. Claude's own denial fires no `PermissionDenied`, `PostToolUseFailure`, or `Notification`: the next hook is the model's `Stop` (0.8 s later in the probe) or its next `PreToolUse`.

Unchecked: the auto-mode denial-limit dialog never triggered, so whether it counts down is unknown (the binary holds `tengu_auto_mode_denial_dialog_auto_denied`); other safety checks, such as an empty `rm -rf $VAR` expansion or the credential guard, were not exercised; and whether a mouse click, a paste, a focus-in event, or `CLAUDE_CODE_SESSION_ATTENDED` changes the countdown was not tested. RimZ's delayed `auto-approve` builds on these facts ([asks and answers](../../internals/agents/adapter_claude.md#asks-and-answers)).

### Native LSP denial

The upstream [CLI reference](https://code.claude.com/docs/en/cli-reference) documents `--tools` as tool selection and `--disallowedTools` as denial. A local probe with Claude Code 2.1.282 on 2026-09-25 checked their precedence in a Rust checkout:

```sh
claude -p --tools 'Bash,LSP' --disallowedTools LSP -- 'list your tools'
```

It exited 0 and listed Bash, not LSP. One-second process samples found no new `rust-analyzer` pid; two pre-existing servers remained unchanged. `--disallowedTools` is variadic: without `--`, it consumed the following prompt as deny rules and the probe failed. This pins the tested version and invocation, not an assertion that the host had no existing servers. The tested invocation denies `LSP` even when the tool list includes it.

### Tool preset

`claude --help` (2.1.332) documents three `--tools` values: `""` for no tool, `"default"` for every built-in tool, or tool names. Claude reads `default` as the preset only when it is the whole value, trimmed and in any case; inside a list it is an unknown name, so `default,ToolSearch` loads ToolSearch alone. Inside a list Claude reads the preset only as `preset:default`, matched exactly and case-sensitively, which neither the help nor the upstream [changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md) documents. RimZ reads no tool preset: a definition whose `tools:` holds `default` is refused ([tools to provider arguments](../../reference/definitions.md#tools-to-provider-arguments)).

- **First version: 2.1.187.** A bisect of the npm packages `@anthropic-ai/claude-code-linux-x64` for the literal `preset:default` (`curl -sfL https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-<V>.tgz | tar -xzOf - | rg -a -c -F preset:default`) found it absent in 2.1.110, 2.1.166, 2.1.178, and 2.1.186, and present in 2.1.187, 2.1.191, 2.1.196, 2.1.220, and 2.1.329 to 2.1.332 (2026-11-26). The code read in 2.1.187 and 2.1.329 to 2.1.332 makes a list holding `preset:default` every base tool plus its other names, and 2.1.329 to 2.1.332 also read `!Name` entries as exclusions (the version that added them was not bisected). The versions between were sampled, not each read. RimZ gates no launch on this version, since it tracks each agent's latest release ([agent support](../../reference/agent-support.md)). It has no Claude floor either: `crates/rimz/src/agents/adapters/claude/mod.rs::system_prompt_snapshot_args` drops its one flag on a Claude before 2.1.257 rather than refusing. A Claude before 2.1.187 given `preset:default` beside other names reads it as an unknown name and loads no built-in tool.
- **Code mode keeps both spellings.** In 2.1.330 to 2.1.332 Claude refuses code mode when `--tools` leaves `REPL` out, and counts the whole preset and a list holding `preset:default` as keeping it. A live probe on 2.1.332 on 2026-11-26 (`--model haiku`, interactive, `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`) showed Code Mode on, and `tools.list()` inside REPL holding Read, Bash, Edit, Write, Skill, Agent, and ToolSearch, for both `--tools default` and `--tools preset:default,Agent`.
- **`preset:default` in a list leaves out `Glob` and `Grep`, in every version that reads it.** For any `--tools` value but the whole preset, Claude adds Glob and Grep, and PowerShell (on Windows in 2.1.332, on every platform in 2.1.187), to the disallowed tools unless the list names them, and no env or setting reaches that rule (read from the tool definitions in the 2.1.332 and 2.1.187 bundles, 2026-11-26). The native build's embedded search leaves both out of the base tools and teaches `find` and `grep` through Bash, so outside code mode neither spelling gives the model a dedicated Glob or Grep tool (read, not run), while code mode's REPL lists them for a bare `default` only: the probe counted 35 tools in `tools.list()` under `--tools default`, 33 under `--tools preset:default,Agent` (`Glob` and `Grep` missing), and 35 under `--tools preset:default,Agent,Glob,Grep`. Naming either tool opts out of embedded search, which swaps in the dedicated tools and changes the prompt, so RimZ renders only the names a list holds.

### Auto-compaction window

The window is set in three places, and `CLAUDE_CODE_AUTO_COMPACT_WINDOW` wins over `--autocompact`, which wins over the `autoCompactWindow` setting ([set the auto-compact window](https://code.claude.com/docs/en/model-config#set-the-auto-compact-window)). The `/autocompact` command writes the setting.

| Surface | Accepts |
| --- | --- |
| `--autocompact <auto\|tokens>` (2.1.221 and later) | `auto` for the model-tuned window; a plain count (`200000`); a `k` or `M` suffix (`500k`, `1M`); a bare 100 to 1000 meaning thousands (`200` is 200,000). Managed settings do not preempt the flag |
| `autoCompactWindow` setting | a token count from `100000` to `1000000`; unset picks the model-tuned window |
| `CLAUDE_CODE_AUTO_COMPACT_WINDOW` | a plain integer only; `500k` reads as `500` and clamps to 100K |
| `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` | 1 to 100, the percentage of the window at which compaction fires; it can only lower the threshold |

Subagent frontmatter and `--agents` definitions also accept `autoCompactWindow` from 2.1.296 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21296)).

A subagent definition can only lower its inherited window. That field has no effect when the definition runs as the main-session agent.

The valid range is 100K to 1M tokens, capped at the model's context window. The window is where compaction is allowed to fire, not an exact trigger count. From 2.1.336 the statusline's `used_percentage` measures against this window ([field reference](#field-reference)).

### Native idle compaction

Checked 2026-11-07: [`idleCompaction`](https://code.claude.com/docs/en/settings-reference#idlecompaction) defaults to `true`; `false` stops Claude Code from compacting a long conversation while the user is away. It requires v2.1.290 or later; earlier versions ignore the key. The [v2.1.299 release notes](https://github.com/anthropics/claude-code/blob/v2.1.302/CHANGELOG.md#21299) describe terminal idle compaction and its threshold override; [v2.1.302](https://github.com/anthropics/claude-code/blob/v2.1.302/CHANGELOG.md#21302) adds the `/config` toggle. The setting can also travel through launch-local `--settings`.

The settings reference requires an interactive session, auto-compaction on, a one-hour prompt cache, enough context, and sufficient idle time. [`CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS`](https://code.claude.com/docs/en/env-vars) changes the default 200,000-token minimum; it accepts a positive whole number, ignores other values, and raises values below 100,000 to 100,000.

Observed in the installed Claude Code 2.1.319 binary on 2026-11-06: it fires at 90% of the cache lifetime (about 54 minutes for a one-hour cache), with auto-compaction on, `idleCompaction` not false, a one-hour cache, context at least `max(100000, CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS ?? 200000)`, no near usage limit, and no newer request. It abandons an attempt more than 60 seconds late. These exact timing and usage-limit gates are binary observations, not a published settings contract.

### Native auto-continue at a usage limit

Read from the installed Claude Code 2.1.329 binary on 2026-11-20 (the bundled JavaScript in `/usr/bin/claude`; no published settings entry found). None of this was observed in a live session, since no limited account was available. The settings schema carries `autoContinueAtUsageLimit`, an optional boolean described as "When a claude.ai usage limit stops your session, wait for the limit to reset and continue the task automatically. When off, the limit dialog offers the wait as a choice instead." The `/config` row "Continue automatically at usage limit" writes it to user settings and is consent-gated: a programmatic writer can turn it off but not on.

- **Settings precedence.** The effective value is the first one found in managed settings, then `--settings` (inline or a file), then user settings (`["policySettings","flagSettings","userSettings"]`). An absent key reads as on, so a launch `--settings` value outranks the user's own `/config` choice. A project or local settings file cannot opt a session in, but either Boolean there suppresses the absent-key default.
- **Arming.** Automatic arming needs an interactive session (not `-p`, background, a remote workspace, a bridge, or a teammate), a claude.ai login with the `user:inference` scope and not usage-based billing, the server feature flag (`enabled` and `autoArm` read true when missing), the setting on, a rejected limit carrying quota data and a finite reset no more than 24 hours away, no overage in use, no daily-cap pause, no Opus/Sonnet model mismatch, no episode already active, no earlier arm for the same reset, and fewer than three continuations since the last human prompt. The limit menu's "Wait here, then continue automatically" arms without the setting, the 24-hour horizon, or the dedupe.
- **Firing.** The target is the `anthropic-ratelimit-unified-reset` header's reset plus a uniform 30 to 90 seconds of jitter, checked on a 30-second timer that skips while loading. A continuation that hits the limit again re-arms 60 seconds later, then 300.
- **The prompt.** A firing submits a newly generated prompt, not the last one typed: "Your claude.ai usage limit has reset. Continue the task you were working on when the limit was reached; do not repeat work that is already complete." It is a `type:"user"` row with `isMeta:true` and `origin:{kind:"auto-continuation"}`, and it runs the `UserPromptSubmit` hook, since only `skipSubmissionHooks` skips that hook. A human prompt submitted while a continuation is armed or queued takes over and removes it.
- **The limit menu.** With the setting off, or where arming fails, Claude can open its limit menu by itself, and the menu does not close at the reset.
- **Visible state.** While armed, the footer shows `Continuing automatically` with the reset time. Firing sends a `Notification` hook with `notification_type` `quota_auto_resume_fired`; a stale or stopped wait sends `quota_auto_resume_stale` or `quota_auto_resume_disabled`.

### Per-launch skill overrides

[`skillOverrides`](https://code.claude.com/docs/en/skills) accepts `"user-invocable-only"`, which leaves explicit `/skill` expansion available while removing model invocation. [`--settings`](https://code.claude.com/docs/en/cli-reference) accepts a file or inline JSON. Local probes on 2.1.282 found that keys are skill directory names, only the last `--settings` takes effect, and `*` is not a wildcard.

### Fast mode

`fastMode` is a Boolean [settings key](https://code.claude.com/docs/en/settings-reference): "a `fastMode: true` passed with `--settings` still counts for that session unless managed settings set this key" (read 2026-10-13). The [fast-mode page](https://code.claude.com/docs/en/fast-mode) documents the `-p` form; the interactive form is implied, not stated. Since only the last `--settings` takes effect, the key must ride in the same settings value as every other launch setting. A fast turn's usage carries `speed: "fast"`. From 2.1.345, `/fast` and startup tell subscribers that fast mode draws from usage credits ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21345)). In a 2.1.345 capture on 2026-12-11, `/fast` described fast mode as a mode for Opus 5.5, and turning it on in a Haiku session printed "Fast mode ON · model set to Opus 5.5" and moved the statusline to `model.id` `claude-opus-5-5` with `fast_mode` `true`. After two such frames `fast_mode` read `false` again, from a frame that arrived about a second after the next request was sent, and both assistant rows of the session reported `usage.speed` `standard`. So `fast_mode: true` on a frame does not show that a response ran at the fast tier.

### Tool shell

The Bash tool picks its shell in this order ([environment variables](https://code.claude.com/docs/en/env-vars#variables)): `CLAUDE_CODE_SHELL` when it names a working bash or zsh, then `$SHELL` when it names bash or zsh, then the first working zsh, then bash, found on `PATH` or in standard install locations. An invalid override is ignored, and other shells are unsupported: "Other shells such as `fish` are not supported." `CLAUDE_CODE_SHELL` arrived in [2.0.65](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#2065). `CLAUDE_CODE_SHELL_PREFIX` is a different variable: it wraps commands, hooks, status-line commands, and stdio MCP startup, and does not select the shell.

### Temp root

`CLAUDE_CODE_TMPDIR` overrides the base directory for Claude Code's internal temp files ([environment variables](https://code.claude.com/docs/en/env-vars), read 2026-10-01). Claude Code appends `/claude-{uid}/` to it on Unix. Without it the base is `/tmp` on macOS and `os.tmpdir()` (which follows `TMPDIR`) on Linux. Whether the session scratchpad follows the override is not documented, and [issue 17936](https://github.com/anthropics/claude-code/issues/17936) reported in January 2026 that it did not. Observed on 2.1.287 (2026-10-01): with the override set, `claude -p` creates its per-session directory, `<override>/claude-<uid>/<project>/<session>/`, the parent of the scratchpad path, under the override.

### Unattended launch environment

These release additions affect headless startup, retries, or subagent selection ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md)):

| Variable | Behavior |
| --- | --- |
| `CLAUDE_CODE_MCP_STARTUP_WAIT_MS` | Bounds the first non-interactive turn's wait for connecting MCP servers from 2.1.274. From 2.1.284, named `--allowedTools` servers and `mcp_tool` hooks still wait up to two seconds when set to `0` |
| `CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES` | Caps resends of a timed-out non-streaming fallback request from 2.1.285 |
| `CLAUDE_CODE_DISABLE_STRUCTURED_OUTPUTS` | Disables structured outputs from 2.1.288 |
| `CLAUDE_CODE_OVERLOADED_RETRY_BASE_DELAY_MS` | Sets a longer base delay for 529 backoff from 2.1.292 |
| `CLAUDE_CODE_OVERLOADED_RETRY_MAX_DELAY_MS` | Sets a longer maximum delay for 529 backoff from 2.1.296 |
| `CLAUDE_CODE_RETRY_WATCHDOG_MAX_WAIT_MS` | Bounds unattended retry mode's wait for 429 and 529 errors from 2.1.295 |
| `CLAUDE_CODE_WORKFLOW_SUBAGENT_MODEL` | Selects one model for workflow agents, leaving other subagents unchanged, from 2.1.296 |

MCP connections negotiate protocol version `2026-07-28` by default. This applies to direct HTTP connections from 2.1.274 and local stdio from 2.1.292. Claude.ai connectors on installs that fetch no flags follow in 2.1.295. `MCP_PROTOCOL_NEGOTIATION=legacy` opts out ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21295)). In 2.1.296, the default cap on upfront MCP tool descriptions and server instructions is 4,096 characters.

### Terminal activity protocol

Claude Code supports Program Status Protocol (OSC 7501) from 2.1.295 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21295)). Supporting terminals can show working, waiting, and completed activity. The 2.1.296 Linux encoder emits colon-separated `key=value` fields, including `state` and `app=claude-code`. Optional fields include `id`, blocked-state `kind`, `progress`, and base64-encoded `title` and `msg`. This is an encoder observation, not a complete protocol schema. The hook `terminalSequence` allowlist does not admit OSC 7501.

### Pasted image paths

Observed in the installed Claude Code 2.1.327 on 2026-11-18, from the shipped bundle's strings and a probe in a private tmux with no prompt submitted. No upstream documentation of this behaviour was found. The paste handler splits a paste on newlines and on a space followed by the start of a path. It strips quotes and backslash escapes from each part. Each part that names an existing file ending in `.png`, `.jpg`, `.jpeg`, `.gif` or `.webp` attaches as an image, and the other parts stay text. So several image paths in one paste each attach, in the space-joined, backslash-escaped form a terminal drop produces. The handler's names are minified and change per release. `rimz remote connect` pastes uploaded paths in that form ([remote guide](../../guide/remote.md)).

### Versioned child process

Observed on Claude Code 2.1.341 (live observation, room `rimz-7552`, 2026-12-10; no upstream documentation of this process layout was found). Some resumed sessions run a two-process tree: a `claude` parent (kernel `comm` `claude`) spawning a `<data dir>/claude/versions/<version>` child (for example `~/.local/share/claude/versions/2.1.341`, kernel `comm` equal to the bare version string `2.1.341`) with the same command-line arguments. The child started about 8.6 seconds after the parent, both processes stayed in the pane's foreground process group, and hook commands received the child as `$PPID`.

Not observed: the `/proc/<pid>/fd` targets of either process were unreadable from an agent sandbox, so whether the parent's stdio is off the terminal is inferred from RimZ refusing ten agents with this tree `NoScope` while single-process `claude` trees froze, rather than a direct fd reading.

## Agent view

`claude agents` opens agent view, one screen for every background session; `claude --bg`, `/background`, or `←` in a session sends a session to the background ([agent view](https://code.claude.com/docs/en/agent-view)). Agent view first shipped in 2.1.139. `--bg` cannot be combined with `-p`. Since 2.1.281, an untrusted directory requires interactive trust approval, or startup exits. Since 2.1.285, `--resume <id>` opens a running background session. An accompanying prompt becomes its next turn ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21285)). A separate supervisor process runs background sessions, so they need no open terminal, and `claude agents --json` prints session state for scripts ([read session state from a script](https://code.claude.com/docs/en/agent-view#read-session-state-from-a-script), read 2026-12-11).

`claude attach <name>` and `claude logs <name>` accept part of a session name in place of its ID from 2.1.290 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21290)).

The `disableAgentView` setting and `CLAUDE_CODE_DISABLE_AGENT_VIEW=1` turn off `claude agents`, `--bg`, `/background`, and the on-demand supervisor. Whichever one turns it off, the other cannot turn it back on ([`disableAgentView`](https://code.claude.com/docs/en/settings-reference#disableagentview)).

## Remote control

Remote Control lets claude.ai and the Claude app drive local sessions ([Remote Control](https://code.claude.com/docs/en/remote-control)). It starts three ways: `claude remote-control` runs a server that hosts sessions, `claude --remote-control [name]` starts one interactive session with it on, and `/remote-control` connects a running session. `claude remote-control` first shipped in 2.1.51. What RimZ launches and checks is [adapter_claude.md → Remote control](../../internals/agents/adapter_claude.md#remote-control).

### Server flags

`claude remote-control` takes these flags after the subcommand. This table follows the 2.1.296 Linux argument parser and embedded help in the released package. Version boundaries come from the [release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md).

| Flag | Meaning |
| --- | --- |
| `--name <name>` | session title on claude.ai/code |
| `--remote-control-session-name-prefix <prefix>` | prefix for generated names; default hostname; also `CLAUDE_REMOTE_CONTROL_SESSION_NAME_PREFIX` |
| `--spawn <same-dir\|worktree\|session>` | `same-dir` (default) shares the directory; `worktree` gives each on-demand session a git worktree; `session` serves one session and exits with it |
| `--capacity <N>` | concurrent sessions; default 32; not with `--spawn session` |
| `--[no-]create-session-in-dir` | pre-create a session in the current directory; default on |
| `-c`, `--continue` | reattach the session the last server here started; 2.1.200 and later |
| `--session-id <id>` | reattach one session; 2.1.200 and later |
| `--permission-mode <mode>` | starting permission mode; `manual` aliases `default` |
| `-d`, `--debug[=<filter>]`, `--debug-file <path>`, `-v`, `--verbose` | logging. `--debug` is accepted from 2.1.282 |
| `--chrome`, `--no-chrome` | spawned sessions keep Chrome off unless `--chrome` is passed. Before 2.1.285, help incorrectly claimed the machine's `/chrome` setting supplied the default |
| `--sandbox`, `--no-sandbox` | sandboxing, off by default. Both parse in 2.1.296, despite their absence from the earlier 2.1.270 help capture |
| `--allow-unattended-tool-calls` | lets cloud sessions use this folder for this run. Auto-mode commands run without asking inside the sandbox. Requires the user's terminal. Help visibility is conditional |

The 2.1.296 parser applies these restrictions:

- `--session-id` and `--continue` are mutually exclusive. Neither combines with `--spawn`, `--capacity`, `--create-session-in-dir`, or `--no-create-session-in-dir`.
- `--allow-unattended-tool-calls` rejects `--spawn=session`, `--session-id`, and `--continue`.
- `--enable-live-preview` and `--preview-port` are recognized but refused as unavailable in this build.

The embedded help describes a separate Chrome default for project-initiated sessions. That path is not verified here. The table describes ordinary server-spawned sessions.

From 2.1.248, the subcommand accepts its own flags when a global flag or a wrapper-injected option precedes it ([changelog](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md)).

### Requirements

Remote Control refuses to start when any of these holds ([requirements](https://code.claude.com/docs/en/remote-control#requirements)):

| Condition | Boundary |
| --- | --- |
| no claude.ai Pro, Max, Team, or Enterprise login; on Team and Enterprise the admin toggle is off | always |
| `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, or `apiKeyHelper` is set, in the environment or a settings `env` block, even beside a claude.ai login | 2.1.139 and later ([changelog](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md)) |
| the login is a long-lived `claude setup-token` or `CLAUDE_CODE_OAUTH_TOKEN` token, which cannot establish Remote Control | always |
| `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, or `CLAUDE_CODE_USE_FOUNDRY` routes the session | always |
| `ANTHROPIC_BASE_URL` points anywhere but `api.anthropic.com` | 2.1.196 and later |
| the session signs in through a Claude apps gateway | always |
| `disableRemoteControl: true` | always |

The 2.1.296 eligibility check still refuses when `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` or `DISABLE_GROWTHBOOK` disables feature-flag evaluation. The paid-plan telemetry fallback excludes both.

`claude remote-control` asks for workspace trust on the terminal from 2.1.284. Earlier releases immediately refuse an untrusted directory.

From 2.1.283, `DISABLE_TELEMETRY` and `DO_NOT_TRACK` no longer make Remote Control unavailable on paid plans ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21283)). From 2.1.286, an organization policy disabling Remote Control disconnects existing sessions with a notice.

### Settings and consent

Two settings govern Remote Control ([settings reference](https://code.claude.com/docs/en/settings-reference#disableremotecontrol)):

| Setting | Values |
| --- | --- |
| `disableRemoteControl` | `true` refuses `claude remote-control`, `--remote-control`, auto-start, and the in-session toggle; default `false` |
| `remoteControlAtStartup` | `true` connects every interactive session at start; `false` waits for `/remote-control`; unset follows the organization default. A `true` in project or local settings is ignored (2.1.222 and later). A legacy value in `~/.claude.json` is still read. `--remote-control` overrides `false` |

`claude remote-control` asks `Enable Remote Control? (y/n)` until the user accepts. In the 2.1.270 binary, only `y` or `yes` writes `"remoteDialogSeen": true` to `${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json`; any other answer exits without writing. Declining stopped counting as consent in 2.1.257.

### Bridge pointer

A Remote Control host records itself in `<config>/projects/<project>/bridge-pointer.json`, where `<project>` is the [project directory name](#project-storage-and-managed-pricing). The Linux schema is checked against the [2.1.296 Linux x64 package](https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.296.tgz). It has no public docs page:

| Field | Type |
| --- | --- |
| `sessionId` | string, may be empty |
| `environmentId` | string |
| `source` | `"standalone"` or `"repl"` |
| `pid` | optional number |
| `procStart` | optional string, the Linux process start token. The earlier 2.1.270 observation recorded `procStartFt` on Windows |
| `activeSessionIds` | optional string array |
| `activeSessionIdsPersistedAt` | optional epoch milliseconds |
| `projectThreadSessionIds`, `parkedProjectThreadSessionIds` | optional session-ID arrays |
| `projectThreadSessionIdsPersistedAt`, `parkedProjectThreadSessionIdsPersistedAt` | optional epoch milliseconds |

The 2.1.296 schema limits each ID array to 64 entries. IDs contain 1 to 256 characters matching `[A-Za-z0-9_-]+`, except `sessionId` also accepts empty. Persisted timestamps are integers from 0 through 8640000000000000. The parked-list semantics and the current Windows schema are not verified by this Linux inspection.

### Environment in hosted sessions

This subsection is pinned to a Claude Code 2.1.209 live capture. An attached session runs as an SDK child shaped `<claude-version-bin> --print --sdk-url … --session-id cse_…`. The child and its hook processes inherit `CLAUDE_CODE_ENVIRONMENT_KIND=bridge` and a non-empty `CLAUDE_CODE_SESSION_ACCESS_TOKEN`, the session-ingress credential, which must stay private. The child also runs the user's globally installed hooks. Both variable names are still present in the 2.1.270 binary.

## Project storage and managed pricing

Claude Code stores transcripts at `<config>/projects/<project>/<session-id>.jsonl`, where `<config>` is `CLAUDE_CONFIG_DIR` or `~/.claude` ([sessions](https://code.claude.com/docs/en/sessions)). `<project>` is the working directory path with every non-alphanumeric character replaced by `-`; a converted name over 200 characters is truncated to 200 and suffixed with a hash of the full path.

`CLAUDE_CODE_PROJECT_DIR_NAME` replaces the derived `<project>` name (2.1.234 and later). Three rules apply ([name the project directory yourself](https://code.claude.com/docs/en/sessions#name-the-project-directory-yourself)):

- It is ignored unless `CLAUDE_CONFIG_DIR` is also set.
- It must be 1 to 64 letters, digits, `-`, or `_`, and not a Windows device name such as `con`; any other value falls back to the derived name.
- It is read once from the launch environment, never from a settings `env` block.

`modelPricing` makes Claude Code report cost at contracted rates in `/usage`, the statusline, the SDK `total_cost_usd`, `--max-budget-usd`, and OpenTelemetry ([`modelPricing`](https://code.claude.com/docs/en/settings-reference#modelpricing)). The changelog places it in 2.1.243, while the settings reference says 2.1.242, a version with no release. Managed sources supply it: server-managed settings, an MDM policy, `managed-settings.json`, or a policy helper. The 2.1.296 package also accepts pricing from a host application that manages the provider, when managed sources supply none. User, project, local, and `--settings` sources remain ignored.

The file lives at `/etc/claude-code/managed-settings.json` on Linux and WSL, `/Library/Application Support/ClaudeCode/managed-settings.json` on macOS, and `C:\Program Files\ClaudeCode\managed-settings.json` on Windows; `*.json` files in the adjacent `managed-settings.d/` merge after it in alphabetical order ([managed settings](https://code.claude.com/docs/en/managed-settings)).

```json
{
  "modelPricing": {
    "multiplier": 0.85,
    "overrides": {
      "claude-sonnet-4-6": { "input": 2.4, "output": 12, "cacheRead": 0.24, "cacheWrite": 3 }
    }
  }
}
```

| Field | Rule |
| --- | --- |
| `multiplier` | greater than 0 and at most 10. Scales every computed cost, override rows included. Maximum raised from 1 in 2.1.271 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21271)) |
| `overrides.<model>` | USD per million tokens; `input`, `output`, `cacheRead`, and `cacheWrite` all required, each 0 to 10000; `cacheWrite` covers five-minute and one-hour writes |
| row rates | used as written, with no fast-mode or US-only-inference surcharge |
| unparseable row or multiplier | dropped; the rest is kept |
| built-in model key | applies to every dated snapshot and provider-specific ID of that model |
| any other key | applies to that exact ID, and wins over a built-in row |

## Plans

User-reported on 2026-11-01: the current subscription lineup and exact weekly sizes below, relative to Claude Pro. A plan with a 5h limit has five of its own 5h windows in a week. Ultra has no 5h limit. These are reported plan facts, separate from the versioned client-protocol observations below; product context is in the vendor's [Max](https://support.claude.com/en/articles/11049741-what-is-the-max-plan) and [Ultra](https://support.claude.com/en/articles/17728952-what-is-the-ultra-plan) articles.

| Plan | Weekly size | 5h limit |
| --- | --- | --- |
| Pro | 1x | yes |
| Team Standard seat | 1.25x | yes |
| Team Premium seat | 6.25x | yes |
| Max | 5x | yes |
| Ultra | 10x | no |

The same report observed `organization.seat_tier = "team_standard"` on `GET https://api.anthropic.com/api/oauth/profile`. The Premium spelling `team_premium` is unconfirmed, matched by analogy rather than a capture. The [RimZ capacity mapping](../../internals/agents/plans.md) keeps raw tiers separate from stable keys and display names.

## Auth surface

`claude auth status` prints the login as JSON by default, or text with `--text`, and exits 0 when logged in and 1 when not ([CLI reference](https://code.claude.com/docs/en/cli-reference)). The docs publish no field list. The field list was checked against the 2.1.296 Linux package's JSON construction, an object layout in the 2.1.345 binary whose keys match it, and `claude auth status` output from 2.1.345 in an isolated configuration home on 2026-12-11; token-source and identity mappings below follow the 2.1.310 bundle. What RimZ reads from them is [adapter_claude.md → Account and balance](../../internals/agents/adapter_claude.md#account-and-balance).

| Field | Meaning |
| --- | --- |
| `loggedIn` | whether a login is present |
| `authMethod` | `claude.ai` for the legacy subscription credential, `api_key_helper` for `apiKeyHelper`, `oauth_token` for a profile-store Console login or an environment/FD token, and `third_party` for a third-party or gateway login (such as `apiProvider: "gateway"`, 2.1.310 bundle). A stored API key reports `api_key` from 2.1.286 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21286)); older keys report `apiKey`. Signed-out output from 2.1.345 reports `none` |
| `apiProvider` | API provider in use (`firstParty`, `bedrock`, `vertex`, `foundry`, `anthropicAws`, `anthropicGoogleCloud`, `mantle`, or `gateway` in SDK 0.3.345) |
| `subscriptionType` | plan tier, such as `pro`, `max`, `team`, or `enterprise` (SDK 0.3.345) |
| `email`, `orgId`, `orgName` | account identity |
| `analyticsDisabled` | whether analytics are off |
| `configDirectory`, `projectsDirectory` | resolved config and projects directories. `configDirectory` since 2.1.268 |
| `forcedLoginMethod` | present when a forced login method is configured |
| `allowedProviders` | present when provider policy defines the allowed set |
| `apiKeySource` | present when the client identifies an API-key source (`ANTHROPIC_API_KEY`, `apiKeyHelper`, `/login managed key`, or `none` in SDK 0.3.345) |
| `loginExpiresAt` | the date a stored claude.ai sign-in ends, `null` without one; 2.1.318 and later ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21318)) |
| `consoleProfileSignInOffered` | Boolean printed by 2.1.345 in signed-in and signed-out output; the docs do not describe it |
| `planTier`, `storedClaudeAiLogin`, `storedLoginOrganizationUuid`, `analyticsPending`, `gatewaySignInOffered`, `hybridSignInOffered`, `organizationSignInOrgId`, `organizationSignInEnded` | further keys of the matching 2.1.345 binary object layout; values and presence conditions are not established |

Identity fields depend on the login. A `claude.ai` login includes `email`, `orgId`, `orgName`, and `subscriptionType`, each nullable. An `oauth_token` login, including a Console profile, prints none of those fields. A stored API key can include the three identity fields. A gateway login adds only `email`. Ordinary environment API-key logins omit those identity fields and `subscriptionType`.

In an isolated configuration home at 2.1.345 on 2026-12-11, a signed-out `claude auth status` exited 1 and printed `loggedIn: false`, `authMethod: "none"`, `apiProvider: "firstParty"`, `analyticsDisabled`, `projectsDirectory`, `configDirectory`, `loginExpiresAt: null`, and `consoleProfileSignInOffered: true`. With `apiKeyHelper` set in that home's settings it exited 0 and printed the same fields with `loggedIn: true`, `authMethod: "api_key_helper"`, and `apiKeySource: "apiKeyHelper"`, and no identity field. From 2.1.318, `claude -p` JSON results carry the same date as `credential_expires_at`, and `claude -p` text output warns on stderr from 10 days before a stored claude.ai sign-in ends ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21318)).

In the [2.1.310 bundle](https://www.npmjs.com/package/@anthropic-ai/claude-code/v/2.1.310), the token-source order is `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN` (or a launcher-host in-memory token), the FD/CCR token file, `apiKeyHelper`, the shared Anthropic profile store, then the legacy `claude.ai` credential. Auth-status JSON does not distinguish the profile store from the environment/FD sources: all report `oauth_token`.

The profile-store root is trimmed `ANTHROPIC_CONFIG_DIR`, else trimmed `$XDG_CONFIG_HOME/anthropic`, else `$HOME/.config/anthropic`. The profile is trimmed `ANTHROPIC_PROFILE`, else trimmed contents of `<root>/active_config`, else `default`. `<root>/configs/<profile>.json` supplies `authentication.type`: `user_oauth` needs a readable, non-blank credentials file at `authentication.credentials_path`, or `<root>/credentials/<profile>.json` when absent; `oidc_federation` needs no such file. An explicit credentials path is used as given, without root-relative resolution or tilde expansion.

In the [2.1.310 bundle](https://www.npmjs.com/package/@anthropic-ai/claude-code/v/2.1.310), auth status prints saved `oauthAccount.emailAddress` and `organizationUuid` as `email` and `orgId`. Sign-in populates those from the profile's `account.email` and `organization.uuid`. The saved `oauthAccount` in `.claude.json` also holds `organizationType`, `organizationRateLimitTier`, and `profileFetchedAt`, Claude Code's own copy of the profile.

`projectsDirectory` can be null when project or local `env.CLAUDE_CONFIG_DIR` disagrees with the directory resolved by the process.

`forceLoginMethod: "gateway"` and `forceLoginGatewayUrl` are honored in user settings without managed settings from 2.1.295 ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21295)). Managed `availableModelsMatch: "exact"` restricts an allowlist entry to its named model version from 2.1.283. Managed `deniedModels` blocks models even when `availableModels` permits them ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21283)).

### Credentials

Claude Code stores the login in `.credentials.json` under the config directory: `~/.claude/.credentials.json` with mode `0600` on Linux, `%USERPROFILE%\.claude\.credentials.json` on Windows ([credential management](https://code.claude.com/docs/en/authentication)). macOS uses the Keychain and falls back to the file when the Keychain rejects the write. Under `CLAUDE_CONFIG_DIR`, both the file and the Keychain entry follow that directory.

The Keychain item is a generic password with account `$USER` and service `Claude Code-credentials`. Under `CLAUDE_CONFIG_DIR`, the service gains a suffix of the first 8 hex characters of the SHA-256 of the directory, as in `Claude Code-credentials-1a2b3c4d`. The item name is read from the 2.1.270 binary.

The file holds a root `claudeAiOauth` object; the docs publish no schema. Token fields below were read from the 2.1.270 binary, subscription metadata was checked in the [Claude Code 2.1.306 package](https://www.npmjs.com/package/@anthropic-ai/claude-code/v/2.1.306), and the extended object layout was checked in the 2.1.345 binary:

| Field | Meaning |
| --- | --- |
| `accessToken` | bearer token for API calls |
| `refreshToken` | token Claude Code uses to refresh `accessToken` |
| `expiresAt` | expiry in epoch milliseconds |
| `refreshTokenExpiresAt` | refresh-token expiry present in the 2.1.345 `claudeAiOauth` object layout |
| `scopes[]` | granted scopes, such as `user:profile` |
| `subscriptionType` | cached subscription family, such as `max` or `pro` |
| `subscriptionTypeSource`, `subscriptionTypeVerifiedAt` | cached subscription provenance and verification timestamp stored in the 2.1.345 `claudeAiOauth` object layout |
| `rateLimitTier` | cached rate-limit tier; observed Max values are `default_claude_max_5x` and `default_claude_max_20x` (both literals appear in 2.1.345, and 2.1.345 compares `rateLimitTier` against `default_claude_max_20x`) |
| `clientId` | OAuth client identifier present in the 2.1.345 `claudeAiOauth` object layout |

The 2.1.306 bundle takes `rateLimitTier` from `/api/oauth/profile`'s `organization.rate_limit_tier` and stores it beside `subscriptionType` on sign-in, token refresh, and profile re-verification. Its 20x check requires both `subscriptionType === "max"` and `rateLimitTier === "default_claude_max_20x"` (same comparison in the 2.1.345 binary). A 12-key layout in 2.1.345 also carries `accountUuid` and `organizationUuid`, though whether disk writes include those two keys is unverified. These are cached metadata, not a fresh profile read; [issue 87419](https://github.com/anthropics/claude-code/issues/87419) records a credential tier lagging the profile until another login.

### OAuth profile endpoint

`GET https://api.anthropic.com/api/oauth/profile` carries `account.email`, `organization.uuid`, `organization.organization_type`, `organization.rate_limit_tier`, and the user-reported `organization.seat_tier` ([Plans](#plans)). The [2.1.310 bundle](https://www.npmjs.com/package/@anthropic-ai/claude-code/v/2.1.310) maps `claude_pro`, `claude_max`, `claude_team`, and `claude_enterprise` to their subscription families; its Max 20x check also requires `default_claude_max_20x`. The Max 5x tier is `default_claude_max_5x`. An observed Pro response carried `organization_type = "claude_pro"` and `rate_limit_tier = "default_claude_ai"`; the latter alone does not establish Pro. The bundle does not use `subscription_status` or `has_claude_*` to select the plan. This is observed client protocol, not a published API contract.

On 2026-10-31, a live profile returned `organization.plan_display_name = "Ultra"` and `organization.plan_display_label = "Ultra plan"` beside `organization_type = "claude_max"` and `rate_limit_tier = "default_claude_max_20x"`. The bare name and prose label are distinct fields. Anthropic's [Ultra article](https://support.claude.com/en/articles/17728952-what-is-the-ultra-plan) and [Max article](https://support.claude.com/en/articles/11049741-what-is-the-max-plan), read the same day, describe the renamed products. No live Max 5x response was checked, and the marketing names do not establish new wire tier spellings.

### OAuth usage endpoint

`GET https://api.anthropic.com/api/oauth/usage` returns the plan usage windows for an OAuth login. It needs `Authorization: Bearer <accessToken>` and `anthropic-beta: oauth-2025-04-20`. Claude Code 2.1.270 calls it with a 5-second timeout, and also as `/api/oauth/usage?at_wall=1&skip_spend=1`; the 2.1.345 binary carries `/api/oauth/usage?skip_spend=1`, `/api/oauth/usage?cedar_ember=1&skip_spend=1`, `/api/oauth/usage?at_wall=1&skip_spend=1`, and `/api/oauth/usage?kind_fountain=1`. No public HTTP schema exists; while the 2.1.270 binary did not fix field units, SDK 0.3.345 fixes all three: window `utilization` is 0 to 100, `limits[].percent` is 0 to 100, and `extra_usage` `used_credits` and `monthly_limit` are in minor units of `currency` (cents for USD). These are the fields the 2.1.270 and 2.1.345 clients read; live responses carry more:

```json
{
  "five_hour": { "utilization": 12.5, "resets_at": "2026-09-21T14:13:20Z" },
  "seven_day": { "utilization": 37, "resets_at": "2026-09-27T09:06:40Z" },
  "extra_usage": { "is_enabled": true, "used_credits": 725, "monthly_limit": 5000, "currency": "USD" },
  "limits": [
    {
      "kind": "weekly_scoped",
      "group": "weekly",
      "percent": 58,
      "resets_at": "2026-09-27T09:06:40Z",
      "scope": { "model": { "display_name": "Fable" }, "surface": null },
      "severity": "normal",
      "is_active": false
    }
  ]
}
```

| Field | Meaning |
| --- | --- |
| `five_hour`, `seven_day` | window with `utilization` (0 to 100) and `resets_at` (ISO 8601 string or null) |
| `extra_usage.is_enabled` | whether paid extra usage is on |
| `extra_usage.used_credits`, `monthly_limit`, `currency` | extra usage spent and its cap in minor units of `currency` (cents for USD in SDK 0.3.345) |
| `limits[]` | limit entries with `kind`, `group`, `percent` (0 to 100), `resets_at` (ISO 8601 string or null), `scope` (`model` and `surface`, each optional or null `{display_name}`), `severity` (`normal`, `warning`, or `critical`), and `is_active` (boolean). The client treats a `kind: "weekly_scoped"` entry with a string `scope.model.display_name` as a per-model weekly cap |

Live captures on 2026-11-01 with the `claude-cli/2.1.316 (external, cli)` User-Agent showed two shapes. An account without a 5h limit returned `five_hour: null`, a `seven_day` object, and `weekly_all` plus `weekly_scoped` rows in `limits[]`, without a `session` row. An active Pro account returned `five_hour` and `seven_day` objects, with a `session` row beside `weekly_all`. The 2.1.316 client's `/usage` renderers gate "Current session" on a present `five_hour` with non-null `utilization`, not on the `limits[]` session row. An idle Pro/Team/Max account was not observed: that its unstarted window is a present object such as `{ "utilization": 0, "resets_at": null }`, rather than null, remains an inference.

The 2.1.345 build's schema text describes a row's `kind` as "The server's meter kind, e.g. 'session', 'weekly_all' or 'weekly_scoped'. Classify a row on this, never on a label." and its `group` as "The server's row group, e.g. 'session' or 'weekly'; rows render grouped under it, in the server's order." (string-table read on 2026-12-12). Those strings name no group beyond `session` and `weekly`.

To capture a named account's response, set `account_name` to its RimZ login name. The bearer is `.claudeAiOauth.accessToken` in `~/.rimz/accounts/claude/<name>/.credentials.json`:

```sh
account_name=work
curl -fsS 'https://api.anthropic.com/api/oauth/usage' \
  -H "Authorization: Bearer $(jq -r '.claudeAiOauth.accessToken' "$HOME/.rimz/accounts/claude/$account_name/.credentials.json")" \
  -H 'anthropic-beta: oauth-2025-04-20' \
  -A 'claude-cli/2.1.316 (external, cli)'
```

An authenticated usage-endpoint capture on 2026-10-10 returned HTTP 403 with this body (request ID elided): `{"type":"error","error":{"type":"permission_error","message":"OAuth authentication is currently not allowed for this organization.","details":{"error_visibility":"user_facing","error_code":"oauth_not_allowed_for_organization"}},"request_id":"req_…"}`. The machine-readable code sits at `error.details.error_code`; `error.type` carries the class and `error.message` the human text. Source: a local curl capture against a lapsed account. The 2.1.345 binary compares HTTP 403 and `serverErrorCode` with `oauth_not_allowed_for_organization` in one predicate, which appears to belong to the managed-policy fetch; how it treats this 403 on the usage request is not established, so the body rests on the capture alone. This differs from a 401 credential rejection. The capture does not establish a `StopFailure.error` mapping.

With the `cedar_ember=1` query parameter, live probes on 2026-09-26 returned banked limit resets in the same body, without changing windows or `extra_usage`. The 2.1.283 binary's User-Agent format is `claude-cli/<version> (external, cli)`. Probes with a different product prefix or without the suffix returned `ineligible_reason: "surface"`; `unknown`, 2.1.173, and 2.1.270 with the suffix returned `"cli_version"`, while 2.1.283 returned `eligible: true`. The exact minimum version was not established. An abridged eligible response:

```json
{
  "cedar_ember": {
    "eligible": true,
    "grants": [{
      "resets_left": 1,
      "ends_at": "2026-10-22T16:00:00+00:00",
      "paused": false,
      "usable_now": true,
      "clears": ["five_hour", "seven_day", "seven_day_overage_included"]
    }]
  }
}
```

A live probe of one Pro account on 2026-11-10 returned three eligible grants, each carrying `label`, `resets_total`, `resets_left`, `starts_at`, `ends_at`, `clears`, `paused`, `usable_now`, `use_requires_limit`, `type` and `gives_back_weekly`. Two grants shared the label `Free limit reset` and the same `ends_at`, with `resets_total` 2 and 1. The third was model-scoped: its label `New model launch: one Fable reset for Pro and Team Standard, launch week only` is the only field that names the model, its `clears` was `["five_hour", "seven_day_overage_included"]` without `seven_day`, and it carried `gives_back_weekly: true` where the others carried `false`. All three read `type: "full"`. Source: a local capture through the usage endpoint above, sanitized; the field meanings are not documented by Anthropic.

Anthropic's [limit-reset help article](https://support.claude.com/en/articles/17007452), read 2026-09-26, describes redemption under Settings > Usage on web and desktop, not Claude Code. A reset refills the chosen allowance without moving its usual weekly reset time. The article does not define the wire's `paused` or cooldown semantics. The Claude Code 2.1.291 binary carries a hidden `/limit-reset` command that consumes through `POST /api/organizations/{org}/reset_rate_limits`; this is a binary observation, unverified live.

[CodexBar issue 3895](https://github.com/steipete/CodexBar/issues/3895) reports Claude Code 2.1.280 reading `/api/oauth/usage?cedar_ember=1&skip_spend=1` with the bearer, beta, and CLI User-Agent headers above. Its grant fields include `id`, `resets_left`, `starts_at`, `ends_at`, `paused`, `usable_now`, and `use_requires_limit`; the program carries `eligible`, `ineligible_reason`, `at_limit`, `next_grant_id`, and `cooldown_until`. This is primary observer evidence, not an Anthropic public API guarantee. These observations do not establish whether `skip_spend=1` preserves `extra_usage`.

[Pane's implementation at a55578c7](https://github.com/ItsJazii/pane/blob/a55578c7b10c2ef1d136dc4decaefcaa0fb7a15e/src-tauri/src/providers/claude.rs) reads `GET /api/oauth/profile`, extracts `organization.uuid`, then sends one `POST /api/organizations/{org}/reset_rate_limits`. Both requests use the same bearer, beta, and CLI User-Agent headers; the claim adds `Content-Type: application/json`. Observed request and response shapes:

```json
{"program":"cedar_ember","grant_id":"<next_grant_id>","request_id":"<uuid>"}
```

```json
{"result":"reset","reason":"optional explanation","cleared":["five_hour","seven_day"]}
```

Pane decodes `reset`, `already_used`, `not_limited`, `ineligible`, `unavailable`, and `cooldown`; `reason` and `cleared` may be absent. Its claimability checks use the selected grant, usability, pause, and cooldown fields. These are source observations, not live claim verification. Server request-id idempotency is unverified.

## Transcript JSONL

Anthropic publishes no schema for the transcript at `transcript_path`, so this section describes observed lines whose field names also appear in the 2.1.270 binary. How RimZ reads them is [adapter_claude.md → Context and transcript](../../internals/agents/adapter_claude.md#context-and-transcript).

Each line is one JSON object with a `type`, such as `user`, `assistant`, or `system`, and a `timestamp`. An assistant line carries a `message` object with `model` and `usage` (`input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`). A `usage` can carry `iterations[]`; an iteration with `type: "advisor_message"` names its own `model` and usage and is a separately billed nested request. An Esc interrupt appends a `user` line whose text begins `[Request interrupted by user`. Transcripts written by 2.1.345 (114 files captured on 2026-12-11) also held rows of `type` `attachment`, `mode`, `permission-mode`, `session-owner`, `api-request`, `api-request-route`, `api-request-shape`, `api-request-blob`, `file-history-snapshot`, `file-history-delta`, `data-flow-records`, `atis-latch`, `last-prompt`, `ai-title`, `custom-title`, `agent-name`, `tools-used`, `cost-state`, `repl-mode`, `queue-operation`, `derived-from`, and `fork-context-ref`, and `system` rows of subtype `stop_hook_summary`, `turn_duration`, `compact_boundary`, `local_command`, and `agents_killed`. An `api-request` row's `querySource` read `repl_main_thread` in a terminal session and `sdk` under `-p`. A `compact_boundary` row's `compactMetadata` held `trigger`, `preTokens`, `postTokens`, `cumulativeDroppedTokens`, and `durationMs`. A `session-owner` row holds `accountUuid` and `organizationUuid`. An assistant line's `usage` also carried `speed`, and its `message.content[]` held `text`, `thinking`, and `tool_use` blocks. A `user` line carried each `tool_result`, with the tool's result object in a top-level `toolUseResult`: for an answered `AskUserQuestion`, `{questions, answers, annotations}`. Subagent transcripts and their sidecars are described under [subagents and background work](#subagents-and-background-work).

`CLAUDE_CODE_TRANSCRIPT_LOCAL_GC` can rewrite a transcript. Release 2.1.296 fixes dropped messages containing U+2028 or U+2029. It skips a large-file rewrite when that would reclaim less than 10% of the file ([release notes](https://github.com/anthropics/claude-code/blob/v2.1.345/CHANGELOG.md#21296)). Do not assume an append-only file when that option is enabled.

### Transcript death certificate

A turn that dies on an API error leaves an `assistant` line flagged `isApiErrorMessage: true` whose text is the error. The line carries the same `error` value as `StopFailure.error` and, when the failure was an HTTP response, its status as `apiErrorStatus`. In this pair recorded on 2026-06-04, a `system` line with subtype `turn_duration` followed milliseconds later:

```jsonc
{"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "apiErrorStatus": 429, "timestamp": "2026-06-04T02:56:32.919Z", "message": {"content": [{"type": "text", "text": "You've reached your Fable limit. Run /usage-credits to continue or switch models with /model."}]}}
{"type": "system", "subtype": "turn_duration", "timestamp": "2026-06-04T02:56:32.923Z"}
```

In the five failed turns captured at 2.1.345 on 2026-12-11, no `turn_duration` line followed: `model_not_found` carried `apiErrorStatus` 404 and `authentication_failed` 401, while `max_output_tokens` and two `server_error` lines from a dropped connection carried none. Each flagged line had `message.model` `<synthetic>`, and the rows after it were `last-prompt`, `api-request-route`, and `cost-state`. Completed turns of terminal sessions wrote a `turn_duration` line, and `-p` runs wrote none.

The same failure fires [`StopFailure`](#hooks-rimz-wires) when hooks are installed, and its `last_assistant_message` holds the same error text. The transcript lines remain the evidence for sessions whose hooks were installed after the failure. How RimZ classifies the label is [adapter_claude.md → Turn-death marker](../../internals/agents/adapter_claude.md#turn-death-marker).

The [2.1.310 bundle](https://www.npmjs.com/package/@anthropic-ai/claude-code/v/2.1.310) sets `error: "billing_error"` only when the source error's message contains `credit balance is too low` (case-insensitive). Its stored `message.content[].text` is `Credit balance is too low`. The Console usage-cap label reported below instead goes through the generic `API Error: 400 …` builder: `error` is `unknown` in its generic fallback, or `invalid_request` through its invalid-request branches, never `billing_error`. These source-reconstructed assistant bodies omit timestamps and other envelope fields:

```json
{"type":"assistant","isApiErrorMessage":true,"error":"billing_error","message":{"content":[{"type":"text","text":"Credit balance is too low"}]}}
{"type":"assistant","isApiErrorMessage":true,"error":"unknown","apiErrorStatus":400,"message":{"content":[{"type":"text","text":"API Error: 400 You have reached your specified API usage limits. You will regain access on 2026-11-01 at 00:00 UTC."}]}}
```

Claude's own analytics names the second case `usage_cap_reached`, matching `/reached your specified[\w\s-]*?usage limits/` against its lowercased error text. It is not a subscription renewal failure or a refillable rate window.

### Turn-ending tool denial

In auto mode, Claude Code 2.1.325 can refuse a tool call and end the turn with that refusal. The refused call's `user` tool-result line carries three top-level fields beside its `tool_result` block. `toolDenialEndsTurn: true` marks a refusal that ends the turn. `toolDenialKind` names the kind of denial (`automode-unavailable`, `automode-blocked`, `permission-rule`, `user-rejected`). `permissionDecision` holds the decision, with a `reasonCode` for a classifier refusal. Then come a `system` warning line and a `turn_duration` line, and no `Stop` hook was seen. This stop, observed once, refused a Bash call when the safety service returned no verdict (abridged):

```jsonc
{"type": "user", "timestamp": "2026-11-16T07:41:37.485Z", "message": {"role": "user", "content": [{"type": "tool_result", "content": "Auto mode is unavailable: the server returned no safety verdict for 10 responses in a row, so Bash was not run and this turn has ended. Wait for the user's next message before doing anything further.", "is_error": true, "tool_use_id": "toolu_01D98sqyHPSkpV95NdnPxSP4"}]}, "toolUseResult": "Error: Auto mode is unavailable: …", "toolDenialKind": "automode-unavailable", "toolDenialEndsTurn": true, "permissionDecision": {"decision": "reject", "source": "config", "reasonType": "classifier", "reasonCode": "classifier:auto-mode:no-verdict"}}
{"type": "system", "subtype": "informational", "level": "warning", "content": "Auto mode is unavailable — the server returned no safety verdict for the last 10 responses, so Claude stopped. Send a message to try again, or switch out of auto mode.", "timestamp": "2026-11-16T07:41:37.489Z"}
{"type": "system", "subtype": "turn_duration", "durationMs": 417487, "timestamp": "2026-11-16T07:41:37.495Z"}
```

Only the flag marks the stop. Across about 320 denial lines in one machine's transcripts, `toolDenialEndsTurn: true` appeared once, while 25 lines carried `toolDenialKind: "automode-unavailable"`: an ordinary no-verdict denial, which does not end the turn, carries the same kind and `reasonCode` `classifier:auto-mode:unavailable`.

Read in the 2.1.325 binary's strings, not observed: a turn-ending deny aborts the turn with reason `permission-stop`, and a sibling call that then errors is written with `toolDenialEndsTurn: true`; every result of a call Claude decided is stamped with that call's own `permissionDecision` (`decision` `accept` or `reject`, the latter with `source.type` `user_abort` for an aborted call), an allowed sibling's included; results Claude synthesizes for unfinished sibling `tool_use`s carry `toolDenialKind: "interrupted"`, optionally flagged too. So the newest flagged line need not be the refusal, and a `permissionDecision` on a flagged line need not be the refusal's. Claude itself treats a flagged `user` line as the turn's end. Three host codes end a turn this way: `auto_mode_stop_no_verdict` (the server returned no usable verdict), `auto_mode_stop_no_check_in_session`, and `auto_mode_stop_no_result_for_calls`; the `reasonCode` and `toolDenialKind` of the last two are unobserved, and `reasonCode` strings are built at runtime, so no literal list exists. Other producers also end the turn (the denial limit, a refused streak). How RimZ reads the stop is [adapter_claude.md → Turn-ending denial marker](../../internals/agents/adapter_claude.md#turn-ending-denial-marker).

The 2.1.345 build holds the literals `toolDenialEndsTurn`, `auto_mode_stop_no_verdict`, `auto_mode_stop_no_check_in_session`, and `auto_mode_stop_no_result_for_calls`. No turn-ending denial was captured at that version.

## Project skills

Claude Code 2.1.332 (installed binary) does not read `<project>/.agents/skills`: project skills come only from `<project>/.claude/skills`, and `.agents/skills` appears only in the import code that copies skills into `.claude/skills`. Discovery covers the launch directory and each ancestor up to the Git root; a linked worktree with no `.claude/skills` of its own reads the main checkout's. A personal `~/.claude/skills` skill wins over a project skill of the same name, the first by name ([skills docs](https://code.claude.com/docs/en/skills): "personal over project"). The trust hold on project skills is Windows-only; on Linux and macOS no folder-trust decision gates them, and `-p` loads them untrusted.

## Element sources

One row per catalog observation element that applies to Claude Code, in catalog order ([Element sources](../../contributing/agent-adapters.md#element-sources) defines the columns). A row links the sections that document the upstream surface the element rests on, whether or not a sample of it is checked in, and records its catalog scenario when observed in the support report or `untested: <category>` when anchored and checked but unobserved (leaving `no upstream surface` rows and elements without a catalog check empty). `no upstream surface` marks an element whose surface Claude Code 2.1.345 does not have, with the evidence beside it.

| Element | Upstream surface | Scenario |
| --- | --- | --- |
| `state.card_before_first_prompt` | `SessionStart` with `source` `startup` ([Hooks RimZ wires](#hooks-rimz-wires)) and the first statusline frame ([Settings and triggers](#settings-and-triggers)) | `session_startup` |
| `state.hand_started_session` | `SessionStart` and its `session_id` ([Hooks RimZ wires](#hooks-rimz-wires)) |  |
| `state.resumed_session_attaches` | `SessionStart` with `source` `resume` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `resume_session` |
| `state.daemon_session_tracked` | background sessions under the supervisor process ([Agent view](#agent-view)) |  |
| `state.turn_starts` | `UserPromptSubmit` ([Hooks RimZ wires](#hooks-rimz-wires)) | `turn_starts` |
| `state.prompt_shown` | `UserPromptSubmit` `prompt` ([Hooks RimZ wires](#hooks-rimz-wires)) | `turn_starts` |
| `state.mid_turn_description_updates` | `UserPromptSubmit` during a tool call ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `mid_turn_steer` |
| `state.turn_ends` | `Stop` ([Hooks RimZ wires](#hooks-rimz-wires)) | `turn_ends` |
| `state.turn_error_label` | `StopFailure` `error` and `last_assistant_message` ([Hooks RimZ wires](#hooks-rimz-wires)), and the flagged assistant line ([Transcript death certificate](#transcript-death-certificate)) | `turn_error` |
| `state.turn_limit_outcome` | `StopFailure` with `error` `max_output_tokens` ([Hooks RimZ wires](#hooks-rimz-wires)) | `turn_limit` |
| `state.denial_vs_interrupt` | the interrupt line ([Transcript JSONL](#transcript-jsonl), [Observed event sequences](#observed-event-sequences)), the `Interrupt` event ([Full event catalog](#full-event-catalog)), and the denial flag ([Turn-ending tool denial](#turn-ending-tool-denial)) | untested: not captured |
| `state.pre_tool_activity` | `PreToolUse` ([Hooks RimZ wires](#hooks-rimz-wires)) | `pre_tool_progress` |
| `state.current_tool` | `PreToolUse` ([Hooks RimZ wires](#hooks-rimz-wires)) | `pre_tool_progress` |
| `state.tool_call_counted` | `PostToolUse` `tool_name` ([Hooks RimZ wires](#hooks-rimz-wires)) | `tool_progress` |
| `state.tool_loop_warning` | `PostToolUse` `tool_name` and `tool_input` ([Hooks RimZ wires](#hooks-rimz-wires)) | `tool_loop` |
| `state.tool_effect_phase` | `PreToolUse` `tool_name` ([Hooks RimZ wires](#hooks-rimz-wires)) | `tool_progress` |
| `state.manual_compact_starts` | `PreCompact` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `manual_compact` |
| `state.compaction_finishes` | `PostCompact` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `manual_compact` |
| `state.clean_session_exit` | `SessionEnd` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `clean_exit` |
| `state.closed_daemon_reaped` | background session state from `claude agents --json` ([Agent view](#agent-view)) |  |
| `state.hookless_turn_error` | the flagged assistant line ([Transcript death certificate](#transcript-death-certificate)) | untested: no trigger |
| `state.no_request_alert` | `UserPromptSubmit` ([Hooks RimZ wires](#hooks-rimz-wires)) and `api-request` rows ([Transcript JSONL](#transcript-jsonl)) | `no_request_alert` |
| `state.follows_fresh_clear` | `SessionEnd` with `reason` `clear`, then `SessionStart` with `source` `clear` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `fresh_clear` |
| `state.follows_same_pane_fork` | `SessionStart` with `source` `fork` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `same_pane_fork` |
| `state.follows_compact_rotation` | no upstream surface: compaction keeps the `session_id` and `transcript_path` and names no predecessor session ([Observed event sequences](#observed-event-sequences)) |  |
| `state.rewind_updates_card` | `/rewind` fires no hook and keeps the `session_id` ([Observed event sequences](#observed-event-sequences)) | `conversation_rewind` |
| `state.model_live_switches` | `model.id` ([Field reference](#field-reference)) and `model` on tool and stop hooks ([Common input](#common-input)) | `model_switch` |
| `state.reasoning_effort` | `effort.level` ([Field reference](#field-reference)) and `effort` ([Common input](#common-input)) | `turn_ends` |
| `state.thinking_label` | `thinking.enabled` ([Field reference](#field-reference)) | `thinking_mode` |
| `state.fast_mode_live` | `fast_mode` ([Field reference](#field-reference), [Fast mode](#fast-mode)) | `fast_mode_toggle` |
| `state.session_title_description` | `session_name` ([Field reference](#field-reference)) | `session_title` |
| `state.usage_limit_pauses` | `StopFailure` with `error` `rate_limit` ([Hooks RimZ wires](#hooks-rimz-wires), [Transcript death certificate](#transcript-death-certificate)) | untested: no trigger |
| `state.overload_pauses` | `StopFailure` with `error` `server_error` ([Hooks RimZ wires](#hooks-rimz-wires)) | `overload_pause` |
| `state.late_tool_ignored` | no upstream surface: a tool hook names its turn by `prompt_id` ([Common input](#common-input), <https://code.claude.com/docs/en/hooks#common-input-fields>), and one follows that turn's `Stop` only when the `Stop` lists running work in `background_tasks[]`; none followed a `Stop` that listed no such work ([Observed event sequences](#observed-event-sequences)) |  |
| `state.editing_phase` | `PreToolUse` `tool_name` ([Hooks RimZ wires](#hooks-rimz-wires)) | `tool_progress` |
| `state.non_edit_progress` | `PreToolUse` and `PostToolUse` ([Hooks RimZ wires](#hooks-rimz-wires)) | `tool_progress` |
| `state.hookless_review_settles` | no upstream surface: `/review` is an alias of `/code-review`, a command that runs as a turn of the session (<https://code.claude.com/docs/en/commands>), and a finished turn fires `Stop` (<https://code.claude.com/docs/en/hooks#stop>, [Hooks RimZ wires](#hooks-rimz-wires)) |  |
| `state.manual_compact_releases` | `PostCompact` with `trigger` `manual` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | untested: no trigger |
| `state.safety_outage_pauses` | the turn-ending denial line ([Turn-ending tool denial](#turn-ending-tool-denial)) | untested: no trigger |
| `state.side_question_isolated` | the `SubagentStop` a `/btw` answer fires inside the running session ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `side_question` |
| `state.live_permission_mode` | `permission_mode` ([Common input](#common-input)) | `turn_ends` |
| `state.session_end_reason` | `SessionEnd` `reason` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `clean_exit` |
| `state.request_retry` | no upstream surface ([Hooks RimZ wires](#hooks-rimz-wires), [Field reference](#field-reference)) | |
| `live_figures.context_fill` | the input counts of `context_window.current_usage` and `context_window.context_window_size` ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.context_window_size` | `context_window.context_window_size` ([Field reference](#field-reference)) and `context_window` on tool and stop hooks ([Common input](#common-input)) | `context_fill` |
| `live_figures.compaction_point_scale` | the window a launch sets with `--autocompact` ([Auto-compaction window](#auto-compaction-window)) and `context_window.context_window_size` ([Field reference](#field-reference)) | untested: not captured |
| `live_figures.post_compaction_estimate` | `PostCompact` ([Hooks RimZ wires](#hooks-rimz-wires)), `current_usage` `null` after `/compact` ([Field reference](#field-reference)), and the `compact_boundary` row ([Transcript JSONL](#transcript-jsonl)) | `manual_compact` |
| `live_figures.latest_fresh_input` | `context_window.current_usage.input_tokens` ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.latest_output_tokens` | `context_window.current_usage.output_tokens` ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.latest_cache_read` | `context_window.current_usage.cache_read_input_tokens` ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.latest_cache_write` | `context_window.current_usage.cache_creation_input_tokens` ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.session_token_totals` | assistant `usage` lines ([Transcript JSONL](#transcript-jsonl)) and `context_window` counts ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.session_cache_hit` | `prompt_cache.hit_ratio` ([Prompt cache fields](#prompt-cache-fields)) and assistant `usage` lines ([Transcript JSONL](#transcript-jsonl)) | `context_fill` |
| `live_figures.prompt_cache_countdown` | `prompt_cache.ttl` and `expires_at` ([Prompt cache fields](#prompt-cache-fields)) | `context_fill` |
| `live_figures.session_elapsed_times` | `cost.total_duration_ms` and `cost.total_api_duration_ms` ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.session_lines_changed` | `cost.total_lines_added` and `cost.total_lines_removed` ([Field reference](#field-reference)) | `tool_progress` |
| `live_figures.live_session_cost` | `cost.total_cost_usd` ([Field reference](#field-reference)) | `context_fill` |
| `live_figures.default_window_fill` | `message.usage` on an `assistant` line of a `-p` run, written before the run's first payload with `context_window` ([Common input](#common-input), [Transcript JSONL](#transcript-jsonl)) | untested: no trigger |
| `history.details_effort_tokens` | assistant `usage` lines ([Transcript JSONL](#transcript-jsonl)) | `context_fill` |
| `history.replay_finds_transcript` | the transcript path ([Project storage and managed pricing](#project-storage-and-managed-pricing)) | `context_fill` |
| `history.replay_readable_messages` | `user` and `assistant` lines ([Transcript JSONL](#transcript-jsonl)) | `tool_progress` |
| `history.stats_outside_rimz` | the projects directory ([Project storage and managed pricing](#project-storage-and-managed-pricing)) | `outside_rimz_spend` |
| `history.spend_project_origin` | the project directory name ([Project storage and managed pricing](#project-storage-and-managed-pricing)) | `spend_project_origin` |
| `history.historical_input_output` | `usage.input_tokens` and `usage.output_tokens` ([Transcript JSONL](#transcript-jsonl)) | `context_fill` |
| `history.historical_cache_reads` | `usage.cache_read_input_tokens` ([Transcript JSONL](#transcript-jsonl)) | `context_fill` |
| `history.historical_cache_writes` | `usage.cache_creation_input_tokens` ([Transcript JSONL](#transcript-jsonl)) | `context_fill` |
| `history.model_spend_dollars` | `message.model` and `usage` ([Transcript JSONL](#transcript-jsonl)), with managed rates ([Project storage and managed pricing](#project-storage-and-managed-pricing)) | `context_fill` |
| `history.fast_mode_pricing` | `usage.speed` ([Fast mode](#fast-mode), [Transcript JSONL](#transcript-jsonl)) | untested: no trigger |
| `history.spend_dedup` | rows a fork repeats under the same `message.id` ([Observed event sequences](#observed-event-sequences), [Transcript JSONL](#transcript-jsonl)) | `same_pane_fork` |
| `history.subagent_historical_spend` | subagent transcripts ([Subagents and background work](#subagents-and-background-work), [Transcript JSONL](#transcript-jsonl)) | `native_subagent` |
| `history.stats_tool_counts` | `tool_use` blocks of assistant lines ([Transcript JSONL](#transcript-jsonl)) | `tool_progress` |
| `history.model_tokens_per_sec` | assistant `usage` and `timestamp` ([Transcript JSONL](#transcript-jsonl)) | `context_fill` |
| `account.provider_login_id` | `email` and `orgId` ([Auth surface](#auth-surface)), and the profile ([OAuth profile endpoint](#oauth-profile-endpoint)) | untested: reader gap (RimZ hashes email and org id and keeps neither) |
| `account.subscription_plan` | `subscriptionType` ([Auth surface](#auth-surface), [Credentials](#credentials)), the profile ([OAuth profile endpoint](#oauth-profile-endpoint)), and the lineup ([Plans](#plans)) | `account_status` |
| `account.billing_mode` | `authMethod` and `apiKeySource` ([Auth surface](#auth-surface)) | `billing_mode` |
| `account.signed_out_status` | `loggedIn` and the exit code of `claude auth status` ([Auth surface](#auth-surface)) | `signed_out` |
| `account.five_hour_window` | `rate_limits.five_hour` ([Field reference](#field-reference)) and `five_hour` ([OAuth usage endpoint](#oauth-usage-endpoint)) | `account_status` |
| `account.weekly_window` | `rate_limits.seven_day` ([Field reference](#field-reference)) and `seven_day` ([OAuth usage endpoint](#oauth-usage-endpoint)) | `account_status` |
| `account.other_duration_windows` | no upstream surface: the statusline's subscriber windows are `five_hour` and `seven_day` ([available data](https://code.claude.com/docs/en/statusline#available-data), [Field reference](#field-reference)), and the 2.1.345 build groups the usage endpoint's `limits[]` rows under `session` and `weekly` ([OAuth usage endpoint](#oauth-usage-endpoint)) |  |
| `account.model_sub_limit` | `weekly_scoped` entries of `limits[]` ([OAuth usage endpoint](#oauth-usage-endpoint)) | `model_sub_limit` |
| `account.extra_credits` | `extra_usage` ([OAuth usage endpoint](#oauth-usage-endpoint)) | `extra_credits` |
| `account.gateway_spend_limit` | `rate_limits.spend_limit` ([Field reference](#field-reference)) | `gateway_spend_limit` |
| `account.weekly_allowance_size` | `rateLimitTier` ([Credentials](#credentials)), the profile tier ([OAuth profile endpoint](#oauth-profile-endpoint)), and plan sizes ([Plans](#plans)) | `account_status` |
| `account.lapsed_subscription` | the usage endpoint's HTTP 403 `oauth_not_allowed_for_organization`, captured against a lapsed account ([OAuth usage endpoint](#oauth-usage-endpoint)), and the `StopFailure.error` values `oauth_org_not_allowed` and `billing_error` ([Hooks RimZ wires](#hooks-rimz-wires), [Transcript death certificate](#transcript-death-certificate)) | `lapsed_subscription` |
| `account.credential_change_isolation` | the stored login ([Credentials](#credentials)) and its identity ([Auth surface](#auth-surface)) | `credential_switch` |
| `asks.waiting_clears` | `PostToolUse` after the answer ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `ask_answered` |
| `asks.permission_waiting` | `PermissionRequest` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `permission_waiting` |
| `asks.shell_permission_listed` | `PermissionRequest` for `Bash` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `permission_waiting` |
| `asks.edit_permission_listed` | `PermissionRequest` for `Write` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `edit_permission` |
| `asks.network_permission_listed` | `PermissionRequest` for `WebSearch` or `WebFetch` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences), [Subagents and background work](#subagents-and-background-work)) | `network_permission` |
| `asks.plan_approval_waiting` | `PermissionRequest` for `ExitPlanMode` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `plan_approval` |
| `asks.question_waiting` | `PreToolUse` and `PermissionRequest` for `AskUserQuestion` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `question_waiting` |
| `asks.question_context_shown` | `tool_input.questions[]` ([Observed event sequences](#observed-event-sequences)) and the assistant line before the call ([Transcript JSONL](#transcript-jsonl)) | untested: not captured |
| `asks.question_options_shown` | `tool_input.questions[].options[]` ([Observed event sequences](#observed-event-sequences)) | `question_waiting` |
| `asks.multi_select_marked` | `tool_input.questions[].multiSelect` ([Observed event sequences](#observed-event-sequences)) | `multi_question` |
| `asks.extra_questions_count` | `tool_input.questions[]` ([Observed event sequences](#observed-event-sequences)) | `multi_question` |
| `asks.queued_questions_listed` | no upstream surface: `AskUserQuestion` is the one question tool, and its dialog holds the call until it is answered (<https://code.claude.com/docs/en/tools-reference#askuserquestion-tool-behavior>, [Observed event sequences](#observed-event-sequences)) |  |
| `asks.plain_reply_not_ask` | `Stop` ([Hooks RimZ wires](#hooks-rimz-wires)) | `turn_ends` |
| `asks.unrelated_tool_keeps_ask` | `PostToolUse` `tool_use_id` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `unrelated_tool_wait` |
| `asks.pane_answers_recorded` | `tool_response.answers` ([Observed event sequences](#observed-event-sequences)) and the `toolUseResult` of the result line ([Transcript JSONL](#transcript-jsonl)) | `ask_answered` |
| `asks.error_retires_ask` | `StopFailure` ([Hooks RimZ wires](#hooks-rimz-wires)) | untested: no trigger |
| `asks.parked_keeps_ask` | `Stop.background_tasks[]` ([Hooks RimZ wires](#hooks-rimz-wires), [Subagents and background work](#subagents-and-background-work)) | `parked_keeps_ask` |
| `asks.resume_clears_stale_ask` | `SessionStart` with `source` `resume` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `resume_clears_ask` |
| `asks.child_permission_attributed` | a child's `PermissionRequest` with its `agent_id` ([Subagents and background work](#subagents-and-background-work)) | `child_permission` |
| `asks.child_question_ask_id` | a fork child's `PreToolUse` and `PermissionRequest` for `AskUserQuestion` with its `agent_id` ([Subagents and background work](#subagents-and-background-work)) | `child_question` |
| `asks.untrusted_folder_guidance` | the trust dialog and `hasTrustDialogAccepted` ([Folder trust](#folder-trust)) | `untrusted_folder` |
| `asks.detail_free_question_waits` | `Notification` with `notification_type` `elicitation_dialog` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | untested: not captured |
| `asks.permission_tool` | `PermissionRequest` `tool_name` and `tool_input` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `permission_waiting` |
| `asks.plan_body` | `PreToolUse` `ExitPlanMode` `tool_input.plan` ([Hooks RimZ wires](#hooks-rimz-wires), [Observed event sequences](#observed-event-sequences)) | `plan_approval` |
| `subagents.child_appears_at_start` | `SubagentStart` ([Hooks RimZ wires](#hooks-rimz-wires), [Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_settles_on_stop` | `SubagentStop` ([Hooks RimZ wires](#hooks-rimz-wires), [Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.interrupted_child_stops` | a stopped child's notification prompt and sidecar ([Subagents and background work](#subagents-and-background-work)) | `interrupted_subagent` |
| `subagents.child_name_or_type` | `agent_type` ([Common input](#common-input), [Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_task_description` | `description` on the `Agent` call and the task ([Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_model` | `model` on a child's hooks ([Common input](#common-input)) and tasks ([Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_effort` | `effort` on a child's hooks ([Common input](#common-input)) and `lastRequest.effort` ([Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_own_tokens` | `tokenCount` on tasks and the child transcript ([Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_lifecycle_states` | child tool, permission, and compaction events, `SubagentStop`, and task `status` ([Subagents and background work](#subagents-and-background-work)) | untested: no trigger |
| `subagents.child_stop_outcome` | task `status`, the notification `<status>`, and the sidecar flags ([Subagents and background work](#subagents-and-background-work)) | untested: no trigger |
| `subagents.child_tool_credit` | a child's `PreToolUse` and `PostToolUse` with its `agent_id` ([Common input](#common-input), [Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_compacting_isolated` | a child's `PreCompact` ([Subagents and background work](#subagents-and-background-work)) | `child_compaction` |
| `subagents.replayed_turn_deduped` | rows a fork child repeats under the same `message.id` ([Subagents and background work](#subagents-and-background-work), [Transcript JSONL](#transcript-jsonl)) | `subagent_turn_dedup` |
| `subagents.child_dollar_cost` | `cost.usd` on tasks ([Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.parent_parked_on_child` | `Stop.background_tasks[]` ([Hooks RimZ wires](#hooks-rimz-wires), [Subagents and background work](#subagents-and-background-work)) | `parent_parked_child` |
| `subagents.parked_parent_settles` | the `<task-notification>` prompt and the next `Stop` ([Subagents and background work](#subagents-and-background-work)) | `parent_parked_child` |
| `subagents.background_shells_listed` | `shell` entries of `Stop.background_tasks[]` ([Hooks RimZ wires](#hooks-rimz-wires), [Subagents and background work](#subagents-and-background-work)) | `background_shells` |
| `subagents.background_shell_removed` | `Stop.background_tasks[]` and the `<task-notification>` prompt ([Hooks RimZ wires](#hooks-rimz-wires), [Subagents and background work](#subagents-and-background-work)) | `background_shells` |
| `subagents.background_script_shown` | `PreToolUse` and `PostToolUse` for `REPL` and its nested calls ([Subagents and background work](#subagents-and-background-work)) | `background_script` |
| `subagents.heading_count_and_cost` | `SubagentStart` and task `cost.usd` ([Subagents and background work](#subagents-and-background-work)) | `native_subagent` |
| `subagents.child_compaction_count` | a child's `PostCompact` ([Subagents and background work](#subagents-and-background-work)) | `child_compaction` |
| `subagents.child_clears_parent_wait` | no upstream surface: a subagent's permission prompt is addressed to the subagent, so no ask of the root session shares a key with a subagent's tool call ([Subagents and background work](#subagents-and-background-work)) |  |
| `subagents.child_reported_outcome` | task `status`, the notification `<status>`, and the sidecar flags ([Subagents and background work](#subagents-and-background-work)) | untested: reader gap |
| `control.interrupt_confirmed` | the interrupt line ([Transcript JSONL](#transcript-jsonl), [Observed event sequences](#observed-event-sequences)) and the `Interrupt` event ([Full event catalog](#full-event-catalog)) | `denial_vs_interrupt` |
