Send a message to another agent in the room. Messaging an ended subagent you launched resumes its session.

Use `park` (default) for almost everything; reserve `steer` for when waiting costs a turn of wrong work or unblocks the running turn; on Codex, Pi, and Antigravity, `interrupt` returns any queued text to the composer joined to yours. With `reply_wanted`, the reply arrives as a new prompt, so end your turn instead of waiting.

Reply to an incoming `AGENT_MESSAGE` `From:` header with `message` to that address (without its `(label)`), because other agents do not read your turn text. `SUBAGENT_REPORT`, `AGENT_REPORT`, `TEAM_REPORT`, and `STAGE` need no reply; prompts with no header are answered in your turn text.
