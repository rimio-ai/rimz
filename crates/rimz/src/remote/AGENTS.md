# Remote attach

Local contract for `crates/rimz/src/remote/`, the SSH attach library. Extends [crates/rimz/AGENTS.md](../../AGENTS.md). [remote.md](../../../../docs/internals/remote.md) owns subsystem behaviour, the [file map](../../../../docs/internals/remote.md#where-the-code-lives), [test seams](../../../../docs/internals/remote.md#test-seams), and the [invariants to preserve](../../../../docs/internals/remote.md#invariants-worth-preserving).

- Keep this module pure: spawn no process or thread, read no clock, write no terminal, and add no I/O outside [the admitted sites](../../../../docs/internals/remote.md#invariants-worth-preserving). Take instants and durations from the caller, and land new behaviour as a pure transition tested in-module without sleep, with its driver in the CLI layer (mostly `cli/remote/`).
- Keep the local side (SSH child and link) separate from remote `rimz` (the room): do not reach across, assume no shared environment beyond `TERM` and the launch-snippet variables, and place any new signal on the side that can observe it.
