// A shell loop task's fire: its one command, under the task's timeout.
export const meta = { name: 'loop-task-command', description: "A loop task's command" }
return await shell({ command: args.command, timeout: args.timeout })
