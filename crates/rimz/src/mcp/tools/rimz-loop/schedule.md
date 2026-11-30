Your scheduler: book a launch or a command for later, on a cron schedule, or when a condition comes to hold, and go on at once. Each fire launches a fresh `agent`, `team`, or `workflow` run in your room, or runs a `shell` command. To wake yourself instead, use `watch`. A project-wide task stays with `rimz loop add`.

Booking starts work that runs and spends while no one watches, and a booked command runs outside your sandbox, so book what the user asked for, and name its trigger and target back to them.

Pick `trigger`; `value` is its argument:
- `when`: a condition, firing when it reads true, already true when set included.
- `at`: a delay, one number and unit (`90s`, `20m`, `2h`, `1d`), rounded up to the next whole minute; or a clock time in the configured time zone (the `timezone` setting), the next one ahead: `HH:MM`, `<weekday> HH:MM`, or `YYYY-MM-DD HH:MM`.
- `cron`: five fields or a macro (`*/30 * * * *`, `0 9 * * mon-fri`, `@daily`).

`at` fires once and removes the booking; a repeating clock never replays a missed fire, while a time that passed with no room open fires late. Before writing a `when` beyond `ci=passed,failed` or `pr=merged`, call `guide` with `conditions`.

Required `arguments` keys by `tool`: `agent` (`profile`, `prompt`; no `report`), `team` (`team`, `prompt`, plus top-level `worktree`; no `report`; in a folder whose trust is undecided it waits at the trust prompt), `workflow` (`source` and `value`; no `detach`; without a `timeout` the run has no time limit of its own, and only each step's own bound applies), or `shell` (`command`; `timeout` defaults to the `loop.default-timeout` setting, else `2h`; no `input` or `check_in`).

A booking reads `when` in your checkout (a `shell` booking in its `cwd`) and fires there unless `worktree` or `cwd` places it, and a fire whose checkout is gone fails: give one that writes files a `worktree`. Each file a prompt names must exist at the fire. A fire stays live until what it launched ends, an idle agent included; on a repeating booking, say in `arguments.prompt` when the session ends or set `overlap`.

A message follows each fire while you live: a command's outcome, a workflow run's end, a failed launch, or the `AGENT_REPORT` or `TEAM_REPORT` of the agent or team it launched (every fired launch reports to its booker); `on` narrows it, and a task you add with `rimz loop add` reports to you too. Write `arguments.prompt` as a handoff naming the goal and where the result goes. To check, pause, test-fire, or debug one, call `guide` with `rimz-loop/managing`.
