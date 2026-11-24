# Codex catalog projection

The models plane supports an explicit Codex representation at
`GET /v1/models?catalog=codex&client_version=0.169.0`. This is a projection of
core's authorized inventory, using operator-declared profiles. It does not create
models, grant access, change routing, or establish Responses/tool compatibility.
The normal OpenAI/Anthropic/Gemini model lists remain unchanged. A generic
`client_version` without `catalog` does not select Codex.

## Plane settings

```json
{
  "format": 5,
  "discovery": {
    "codex": {
      "version": 1,
      "profiles": [
        {"alias": "coding-alias", "display_name": "Coding model", "context_window": 32768}
      ]
    }
  }
}
```

Declare only aliases whose every routing outcome supports the baseline: text
input, Responses streaming and JSON function tools including unified shell calls
and tool-result continuation. Context is the smallest supported total context
across all routes and callers sharing this instance and alias. Remove or lower a
profile **before** weakening routing; advertise it again after qualification.
The catalog cannot infer this guarantee from the name-only inventory interface.

Aliases match exactly. Only authorized, configured names appear, in core's order;
duplicate inventory names appear once. Unprofiled names remain in ordinary lists
but are absent from the Codex catalog. An empty eligible set returns `{"models":[]}`.
Display names are public to everyone authorized for their alias.

Profiles must have unique aliases. Alias/display labels require 1–256 UTF-8 bytes,
no Unicode controls and no surrounding whitespace. Context is an unsigned integer
from 1 through 2147483647. Admission allows at most 1024 profiles and rejects any
whole catalog whose worst-case serialization exceeds 1 MiB; the byte bound can be
reached before the count bound. Unknown fields and unsupported versions refuse.
Failed reloads retain the previous admitted instance through core's existing
lifecycle. These settings introduce no core, SDK or ABI changes.

The plane migrates unversioned settings and formats 2, 3 and 4 to format 5.
Format 2 predates discovery and gains an empty Codex catalog on migration while
preserving limits, webhooks and interactions. Formats 3 and 4 preserve configured
discovery. Format 4 also moves the members of `pools` to the top level.
Canonical settings include an empty Codex profile list when no profiles exist.
Raw duplicate JSON object members may already have been collapsed by the settings
boundary; duplicate alias *records* are explicitly rejected.

## Client configuration under qualification

```toml
model_provider = "busbar"
model = "coding-alias"
web_search = "disabled"

[features]
api_key_model_discovery = true

[model_providers.busbar]
name = "Busbar"
base_url = "https://gateway.example/v1"
model_catalog_url = "https://gateway.example/v1/models?catalog=codex"
env_key = "BUSBAR_API_KEY"
wire_api = "responses"
```

Use the gateway's intended credential. Codex appends its client version; do not
repeat either selector in provider `query_params`. On `/v1/models`, the native
catalog uses `anthropic-version`, `anthropic-beta` or `x-api-key` to recognize
Anthropic and `x-goog-api-key` to recognize Gemini. A native Anthropic or Gemini
match combined with explicit Codex selection returns HTTP 400. Codex selection
comes from the query, independently of any bearer credentials. Selected queries
require strict percent/UTF-8 decoding, one `catalog=codex`, and one three-component
unsigned client version of at least 0.159.0. Unmarked queries and other model-list
paths keep existing behavior.

One compiled descriptor is returned for all accepted versions. It claims no
reasoning controls, verbosity, images, service tiers or hosted search. The required
`web_search_tool_type` field does not itself disable search; keep `web_search`
disabled in the client. The exact emitted baseline is pinned in
[the descriptor fixture](../plane-models-plugin/tests/fixtures/codex-catalog-v1.json).
There is no runtime catalog download or GitHub dependency. Responses are marked
`Cache-Control: private, no-store`; client-owned caching can still retain stale
entries, and inference authorization remains core's responsibility.

Source inspection covers official Codex
[0.159.0](https://github.com/openai/codex/tree/687a119f0fcaace47e1f1abcc77cec6c813fd6da)
and [0.169.0](https://github.com/openai/codex/tree/d32063f96c2dff1dc96af839b3952abb6acfeda4).
The older client can merge bundled models after an empty catalog; the newer
explicit-provider path suppresses that fallback. Unknown future versions receive
the same baseline, without an implied compatibility claim.

## Qualification status

Plugin tests exercise negotiation, native-list preservation, authorized-inventory
projection, exact capabilities, independent instances, profile validation and
migration. They supply already-filtered names; they do not prove core authorization
or actual client-manager behavior. Source inspection and a descriptor fixture are
not picker or coding-task evidence.

The next qualification task must run pinned official Codex 0.159.0 and 0.169.0
artifacts with verified SHA256 manifests against the published core and this plugin
in CI. It must cover actual app-server `model/list`, URL/auth behavior, isolation,
refresh/cache failures, revoked access and a real client function-tool continuation.
No local builds are permitted. Real-client qualification has not yet completed.

Live acceptance additionally requires a refreshed real Codex picker showing one
exact actual Gemini model and one exact actual Claude model routed through Amazon
Bedrock. Select each and complete a bounded coding task with real file edits,
tool-result continuation and independently checked output. Preserve sanitized
routed-request evidence, exact model/provider identities and compact real UI
screenshots. Fixture/manual catalogs, injected cache entries and mock UI cannot
satisfy that acceptance. An approved live-provider environment is still required.

Other client formats share existing renderers: Claude Code's opted-in discovery
and Cline's OpenAI-compatible refresh use `data[].id`; Gemini CLI and generic
OpenCode providers use client configuration/local definitions; Cursor's documented
custom-provider setup is manual and dynamic discovery remains unverified. Those
clients receive no guessed version handlers or fabricated menus.
