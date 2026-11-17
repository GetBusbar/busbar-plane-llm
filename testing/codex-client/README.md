# Real Codex client driver (qualification in progress)

This driver executes official Codex 0.159.0 and 0.169.0 Linux x86_64 releases.
`clients.tsv` pins archive SHA256s from the official release assets. `run.sh`
verifies every archive before extracting its single executable, records the
executable digest/version, and runs the Rust driver. It refuses non-Linux/non-CI
execution and missing fixture inputs. It does not fetch anything at production
runtime or introduce a new CI job.

The fixture owner must first boot the **published core binary plus this signed
plane package**, configure authorized aliases and discovery profiles, and provide:

```json
{
  "gateway": "http://127.0.0.1:PORT",
  "credential_file": "/explicit/job/scratch/throwaway-key.txt",
  "models": [
    {"slug": "first-configured-alias", "display_name": "First model"},
    {"slug": "second-configured-alias", "display_name": "Second model"}
  ],
  "coding_task": true
}
```

`models` is the expected ordered result, not a catalog supplied to the client.
The real Codex app-server obtains its catalog from the actual gateway URL. Every
client receives a fresh home, configuration, workspace and cache. Environment
inheritance is restricted to PATH; credentials come from the supplied throwaway
fixture file and are redacted from captured client logs. No local model catalog
or cache injection is used.

Set `BUSBAR_CODEX_FIXTURE` to this JSON and `BUSBAR_CODEX_OUTPUT` to a fresh absolute
job evidence path, then run `bash testing/codex-client/run.sh` in the existing LLM
conformance job. The script compiles the example only on that CI runner. Do not
run it on the Mac.

The driver performs the real initialize/model-list exchange, asserts names,
labels, ordering/defaults, visibility and absence of reasoning-effort options.
With `coding_task: true`, actual `codex exec --json` must execute a successful
shell tool, complete a turn and create the independently checked `answer.txt`.
The controlled upstream must cause the tool call and then consume its returned
result; the fixture recorder must separately prove that continuation and inspect
instructions, requested tools and absent unsupported controls.

The driver result alone does **not** prove core authorization, cache behavior,
provider compatibility, the website picker screenshot, or a live coding task.
The assembled fixture must retain actual gateway selector/version/auth and
upstream requests, exercise namespace/grant separation, denied/revoked access,
and run the cache/failure matrix. Those cases and integration into the existing
LLM job remain in progress. The source-owned S9 fixture now publishes the actual
AppHandle and data router, but native provider/model routing remains a separate
producer dependency. Qualification requires the integrated, published runtime
and its configured routing path. Do not replace it with a fake catalog server or
weaken the test to report success.

Live acceptance still requires exact actual Gemini and exact actual Claude via
Amazon Bedrock, real refreshed picker screenshots and real coding edits with
checked results and routed evidence. This deterministic CI driver cannot supply
that evidence.

Primary contracts: official release assets
[0.159.0](https://github.com/openai/codex/releases/tag/rust-v0.159.0) and
[0.169.0](https://github.com/openai/codex/releases/tag/rust-v0.169.0), the pinned
[app-server model-list tests](https://github.com/openai/codex/blob/d32063f96c2dff1dc96af839b3952abb6acfeda4/codex-rs/app-server/tests/suite/v2/model_list.rs)
and [exec event schema](https://github.com/openai/codex/blob/d32063f96c2dff1dc96af839b3952abb6acfeda4/codex-rs/exec/src/exec_events.rs).

## Actual-root source consumer contract

The same implementation is available at `testing/codex-client/driver.rs` as:

```rust
pub fn run_client(binary: &Path, fixture_path: &Path, output: &Path) -> Result<()>;
```

The result error is `Send + Sync`, so an async actual-root fixture can call it
through `spawn_blocking` after publishing its real AppHandle and HTTP routes.
The fixture keeps its actual Store/Secret/Registry owners and serving workers
alive until the client returns. It must not supply dummy kernel services or
serve a hand-built replacement catalog.

`prepare.sh <fresh-tool-directory>` prepares the official binaries without
building the CLI example. Its `clients.json` lists each version, absolute binary
path and archive/executable SHA256. Recheck the executable hash immediately
before use. This supports the existing root fixture without a second driver
implementation or a core dependency in the plugin.

The real plane bag is in `plane-settings.json`; `expected-models.json` is only an
assertion input. Configure all three actual aliases, allow the test principal to
see `catalog-ci-a` and `catalog-ci-b`, and deny `catalog-ci-hidden`. The fixture
must use core's real alias order/namespace and report any mismatch rather than
normalizing client output to hide it. Both files are CI fixtures and make no
claim about actual Gemini or Bedrock models.

The adopted upstream design keeps provider/model/pool policy in core. The LLM
plane declares its provider-key schema and consumes the selected target; it does
not declare an upstream registration path or own a second provider catalog.
Adding URLs to the plane settings cannot establish correct member selection,
wire-model mapping or credential custody. Actual coding qualification must wait
for those admitted core targets, while catalog-only source proofs may run through
the real published router. Neither is published-binary qualification until the
assembled binary and package have executed it in CI.
