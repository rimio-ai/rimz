# MCP server

Local contract for `crates/rimz/src/mcp/`: the protocol loop, the tool catalog and schemas, and the wording files under `tools/` ([tools/AGENTS.md](./tools/AGENTS.md)). Extends [crates/rimz/AGENTS.md](../../AGENTS.md); [mcp.md](../../../../docs/internals/mcp.md) owns the architecture, provider limits, and rationale.

## Writing tools

- **Field doc comments.** Put what a field is, its format, its default, and any field or trigger it needs in its doc comment; leave cross-field guidance and answer specifics to the tool's description under `tools/`.
- **Flat choices.** Model a choice of one among several as a required enum plus a required value, never an object of optional keys with a refusal that counts them.
- **One spelling.** Use the same field name and format for the same value across every tool.
- **No always-refused field.** List no field in a schema that every call is refused for.
- **Object answers.** Make every data answer a JSON object; wrap a list under a key.
- **Measure listing changes.** When changing anything a tool lists (wording or schema types), compare `rimz mcp tools` before and after, diff `rimz mcp tools --json` so no dropped field `description` loses a fact, and recapture the `$ rimz mcp tools` console block in [the `rimz mcp` reference](../../../../docs/reference/cli/mcp.md#list-the-tools).
