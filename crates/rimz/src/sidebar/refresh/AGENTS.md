# Sidebar refresh lanes

Local contract for `crates/rimz/src/sidebar/refresh/`, the heavy-lane cache producers. Extends [sidebar/AGENTS.md](../AGENTS.md).

- While holding a read-modify-write lock (a `single_flight::coalesce` `Produce` guard or a `*.lock`), read with uncached `disk::atomic::read_json_cache`, never a parse cache ([store.md → Truth and cache](../../../../../docs/internals/store.md#truth-and-cache)).
