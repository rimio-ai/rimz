# Spending

Local contract for `crates/rimz/src/agents/spending/`. Extends [agents/AGENTS.md](../AGENTS.md).

[spending.md](../../../../../docs/internals/agents/spending.md) owns the spending walk, the incremental cache and its read-error rule, closed-day recording, and the shared ledgers: read the matching section before changing one.

Before a change of one of these kinds, read the section named beside it and do what it asks. No gate catches a skipped one.

- A session key split or a rule identifying a transcript by file name: [Spend and pricing](../../../../../docs/contributing/agent-adapters.md#spend-and-pricing).
- The walk, its memo, the room spend slice, or anything they call: [Timing comparisons](../../../../../docs/contributing/running-gates.md#timing-comparisons).
- A new write to a spending publication, each of which has one writer: [What reads the totals](../../../../../docs/internals/agents/spending.md#what-reads-the-totals).
