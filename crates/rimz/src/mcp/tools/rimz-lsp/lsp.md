Query the checkout's language server for semantic code navigation (resolves imports, re-exports, macros, and inferred types); keep grep for literal text, strings, and config keys. If no server is available, fall back to grep.

Verbs: `def` (definition), `hover` (type/docs), `refs` (all uses), `callers`, `callees`, `impl` (trait/interface impls), `symbols` (file outline), `find` (workspace fuzzy search), `show` (numbered source; outlines items over 200 lines unless `full`), `check` (validate Markdown code anchors in note files; pass `fix: true` to rewrite drifted paths and line hints in place).

Batch all targets of a question into one call so startup or indexing wait is paid once. Targets take four forms (paths relative to checkout or absolute): `Store::open` (code name, non-final segments droppable), `path::Symbol` (anchor), `path:line:name` (grep hit plus identifier), or `path:line:col` (1-based position; last two reach locals and dependencies). `show` also accepts `path:line` (enclosing item) and `path:N-N`; `check` takes Markdown file paths.

Listing verbs (`refs`, `callers`, `callees`, `impl`, `find`) search the checkout up to 50 results, with tests last under `tests:`; `def` and `hover` follow positions into dependencies without `external`. Run `refs` on the trait method before changing a signature: trait `refs` includes all impls, while impl `refs` does not.
