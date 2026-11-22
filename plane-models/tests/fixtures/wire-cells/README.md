# wire-cells: the 196 llm.wire cells

`cells.json` holds the 196 cells whose `family` is `llm.wire`, moved out of the shadow oracle into this
plane as its own test data. Each cell object is byte-identical to its text in the source (same keys, same
order, same two-space layout, non-ASCII escaped as the source escapes it); only the cells of other families,
the `_comment`, `derived_from`, `counts` and `outcomes` members of the source file are left out.

Provenance:

- Repository: GetBusbar/busbar, branch `card/PLANE-RENAME-NOUNS-S3` (head b04ecc14e2282074eba4cc74ebefa0b0b455b5c4).
- Source path: `testing/shadow-oracle/cells.json` (sha256 3c771e1ad383b0c31b8ab566f65b9ec38a87dea1b6a7830d64cefc8f795702af).
- Last commit that changed the source file: b04ecc14e2282074eba4cc74ebefa0b0b455b5c4 (2026-11-21: the `plane` field names the plane key, `models`, not `llm`).
- Cell ids are the oracle's: `llm|<ingress>|<egress>|request|<outcome>[@fixture]`; the recorded 1.5.5 answers
  for them are the source's `golden/1.5.5/cells/llm__*` files.

The test `src/tests/wire_cells.rs` (run with `-t wire_cells`) loads the file, counts the cells it checked and
asserts 196. Do not edit a cell to make it pass.
