# MCP tool wording

Local contract for `crates/rimz/src/mcp/tools/`. Extends [crates/rimz/src/mcp/AGENTS.md](../AGENTS.md); [mcp.md](../../../../../docs/internals/mcp.md) owns provider limits and guide placement ([The wording](../../../../../docs/internals/mcp.md#the-wording), [Where long material goes](../../../../../docs/internals/mcp.md#where-long-material-goes)).

- **Descriptions span fields.** Put only when to pick the tool, how to choose among its options, what is particular to its answer, and search terms in a tool's description; never restate another tool's description or condense a linked guide.
- **Safety rules stay in the description.** Keep any sentence telling the caller when to do or not do something in the tool's description even when a guide covers the topic; when trimming, verify every such sentence survives.
