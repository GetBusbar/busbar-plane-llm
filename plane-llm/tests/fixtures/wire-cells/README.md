# wire-cells: the 196 llm.wire cells

`cells.json` holds the 196 cells whose `family` is `llm.wire`, moved out of the shadow oracle into this
plane as its own test data. Each cell object is byte-identical to its text in the source (same keys, same
order, same two-space layout, non-ASCII escaped as the source escapes it); only the cells of other families,
the `_comment`, `derived_from`, `counts` and `outcomes` members of the source file are left out.

Provenance:

- Repository: GetBusbar/busbar, branch `line/engine` (head 21e0005b46be0afa6651d2910c9c896914bac1e9).
- Source path: `testing/shadow-oracle/cells.json` (sha256 6c40919dd1e1e33e345cff8bdb96d2747363fa96e82bf4db63e6db5ccc106dcc).
- Last commit that changed the source file: 3d30ff076c99b291c7eb0aa89f0ecec1e6f5ccf1 (2026-11-17).
- Cell ids are the oracle's: `llm|<ingress>|<egress>|request|<outcome>[@fixture]`; the recorded 1.5.5 answers
  for them are the source's `golden/1.5.5/cells/llm__*` files.

The test `src/tests/wire_cells.rs` (run with `-t wire_cells`) loads the file, counts the cells it checked and
asserts 196. Do not edit a cell to make it pass.
