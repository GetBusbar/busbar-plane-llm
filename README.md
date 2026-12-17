# busbar-plane-llm

`busbar-plane-llm` is the LLM plane for Busbar 1.6.0. It accepts requests in eight caller protocols, translates them through one model IR and sends them to six provider protocols. The default Busbar 1.6.0 distribution links it in. Core-only builds can load it as a signed drop-in plugin.

| Kind | Module / Alias | Crate | Busbar | License |
|---|---|---|---|---|
| `plane` | `llm` (former names `models`, `busbar-plane-llm`) | `busbar-plane-models` (logic), `busbar-plane-models-plugin` (signed cdylib) | 1.6.0 | Apache-2.0 |

[Busbar](https://github.com/GetBusbar/busbar) · [Plugin Guide](https://github.com/GetBusbar/busbar/blob/main/docs/plugins.md)

## Overview

The plane maps one protocol family and reports facts, wants and intents to core. It never routes, retries, prices, authenticates, holds a credential, owns a socket or keeps state across replicas. Core does all of that. For each request the plane does the following:

- reads the arrival and forwards it with the wants core uses to choose candidates
- writes one upstream request per attempt, for the member core chose
- classifies each answer for core's retry walk
- relays the answer in the caller's dialect
- reports the far end's usage

**Caller protocols.** There are eight: six provider protocols and two caller-only protocols. See [docs/protocols.md](docs/protocols.md).

| Protocol | Caller | Pool backend |
|---|---|---|
| Anthropic Messages | yes | yes |
| OpenAI Chat Completions | yes | yes |
| OpenAI Responses | yes | yes |
| Google Gemini | yes | yes |
| Amazon Bedrock Converse | yes | yes |
| Cohere v2 | yes | yes |
| AG-UI | yes | no |
| Vercel AI SDK UI Message Stream | yes | no |

**Pools and models.** The plane owns the root config term `pools:`. It reads and checks that block, including its models, limits, pools and default models. Providers and credentials live in core's connection library. The plane reads each member's dialect, wire model, base path and plane-owned provider keys from the target core picks for each attempt. See [docs/pools.md](docs/pools.md).

**Streaming.** Translation covers SSE and Bedrock eventstream. Malformed JSON in a translated upstream frame ends the stream with a stream error in the caller's native format, instead of silently dropping the frame. When the caller and upstream speak the same protocol, the bytes pass through unchanged.

**Usage metering.** The plane reports usage in stable token and unit classes. It declares and measures units, and the host applies rate cards. The refusal guarantees cover these cases only:
- **Cache-write splits:** a malformed or inconsistent split refuses the affected input-side counts. The plane does not fall back to a cheaper aggregate tariff.
- **Tool and call counts:** malformed or contradictory quantity evidence refuses only the affected component. Token counts reported independently by the parent model are kept.
- **Native Interactions:** missing usage or unsupported final steps stay unresolved. They are never recorded as zero.

**Wire compatibility.** Synthesized tool-call ids are byte-for-byte the same as in Busbar 1.5.5.

**Discovery.** Codex discovery profiles are projected over the model names a caller is authorized to use. See [docs/codex-catalog.md](docs/codex-catalog.md).

**Diagnostics.** The plane's error and refusal catalog is in [docs/diagnostics.json](docs/diagnostics.json).

## Configuration (Busbar 1.6.0)

### Loading

The default Busbar 1.6.0 binary links the plane in, and the plane registers under the `llm` alias. A plugin reference that uses a former name (`models` or `busbar-plane-llm`) still loads.

In a core-only build, put the signed `busbar-plane-models-plugin` tarball in the plugin directory and enable plugins:

```yaml
plugins:
  enabled: true
  dir: plugins
```

That is the minimal form. Core also reads `plugins.trust` and `plugins.fetch` for signature trust and plugin fetching. Both are described in the [Plugin Guide](https://github.com/GetBusbar/busbar/blob/main/docs/plugins.md).

### The `pools:` block

The plane's settings are the `pools:` block exactly as you write it, minus the words core strips from every plane block. Every key is optional.

```yaml
pools:
  format: 5
  models:
    claude:
      provider: anthropic
  limits:
    default_max_tokens: 4096
    reasoning_effort_budgets:
      minimal: 1024
      low: 4096
      medium: 8192
      high: 16384
    request_body_max_bytes: 33554432
  smart:
    members: [claude]
  webhooks:
    openai_responses: false
  default_models:
    moderations: claude
    images_generations: claude
    responses: smart
```

| Key | Default | Meaning |
|---|---|---|
| `format` | `5` | The settings format marker. If it is absent, the block is treated as an older shape and converted (see [Upgrading](#upgrading-from-155)). |
| `models.<name>.provider` | — | A model entry and the provider that serves it. |
| `<pool>.members` | — | A pool of model names. |
| `limits.default_max_tokens` | `4096` | Output-token limit used when a request names none. |
| `limits.reasoning_effort_budgets.{minimal,low,medium,high}` | `1024`, `4096`, `8192`, `16384` | Maps reasoning effort levels to thinking budgets. |
| `limits.request_body_max_bytes` | 32 MiB (`33554432`) if absent | The largest request body a translation writes. Also caps whole-response buffering on cross-protocol hops. |
| `webhooks.openai_responses` | — | Turns on the OpenAI Responses webhook receiver. |
| `interactions.models.<model>.account_namespace` | — | Turns on native Gemini Interactions for that model entry (see below). |
| `interactions.models.<model>.pricing_modes` | — | The tiers enabled for that model: any of `standard`, `flex`, `priority`. |
| `discovery.codex` | — | Codex discovery profiles (`version`, `profiles`). |
| `default_models.{moderations,images_generations,responses}` | none | The default model or pool for operations where the model is optional. It must name a model or pool in this block. Otherwise loading fails. |

`limits` rejects unknown keys. The full schema is in `plane-models/src/settings.schema.json`, and the full reference is in [docs/configuration.md](docs/configuration.md).

## Upgrading from 1.5.5

Busbar's own migration is in the [core migration runbook](https://github.com/GetBusbar/busbar/blob/main/docs/migration-1.6.md). It covers first-boot migration, the recovery files it writes, and restoring the pre-upgrade deployment. Follow it for the configuration as a whole. These notes cover only this plane's settings.

- **Plane settings in 1.5.5 shape are accepted.** A block that comes from a 1.5.5 config has no `format`. The plane converts it when it opens, and it also converts its earlier settings formats 4, 3 and 2. This applies only to the plane's settings. The rest of the config follows the core runbook.
- **`format: 5` still gets normalized.** Some provider-backed models restate protocol fields the plane already knows. The migrator removes those fields, reports the change, and writes back the normalized settings.
- **The request-body cap is copied, not moved.** The 1.5.5 inbound request-body cap is copied to the plane's translation cap (`limits.request_body_max_bytes`). It also stays at the root, where it still applies to inbound requests.
- **Rollback.** Restore the 1.5.5 deployment and its pre-upgrade configuration from the recovery state described in the core runbook. Settings the plane wrote back in `format: 5` are for 1.6.0 only.

<details>
<summary>Differences from Busbar 1.5.5</summary>

The source references below are file paths and line numbers at busbar tag `v1.5.5` (`a71b21e9fa0e8a35bd0c86f53f8a79eac2974d05`). Each item is an intentional correction to inherited behavior.

Gemini `thinkingBudget: 0` now keeps an explicit request to disable reasoning across dialects. The destination's capability checks still apply. Destinations that accept disabling reasoning receive their native disable field. v1.5.5 treated zero as an absent request (`crates/busbar/src/proto/gemini/reader.rs:549–557`), which could leave a destination that reasons by default still thinking.

Malformed Titan and OpenAI embedding responses now fail when a vector component is nonnumeric or outside the finite `f32` range. Before, components could be silently deleted or become infinite values. OpenAI also rejects missing or malformed embedding containers and items instead of producing an empty successful output (`crates/busbar/src/handlers/openai.rs:554–584`). Valid empty data arrays are still accepted. Valid vectors keep their dimensions and values (`crates/busbar/src/handlers/bedrock.rs:229–250`, `crates/busbar/src/handlers/openai.rs:567–575`).

Gemini transcription selects audio attachments, so an image can no longer replace the audio. Malformed Gemini speech JSON is refused instead of being returned as MPEG audio (`crates/busbar/src/handlers/gemini.rs:147–170,363–370`). Multiple transcription prompt text parts are kept in order, and the prompt is sent upstream. v1.5.5 kept only the last text part and left the prompt out of its generated request (`:171–172,201–212`). Gemini remote `fileData` attachments also keep their explicit MIME type, which v1.5.5 discarded when building a URL-only source (`crates/busbar/src/proto/gemini/reader.rs:410–422`).

OpenAI transcription now preserves CR/LF in prompt form fields. It also preserves plain transcripts that happen to parse as JSON scalars or as non-transcript objects. v1.5.5 stripped line breaks from fields (`crates/busbar/src/handlers/openai.rs:283–289`) and treated all JSON-looking transcript bytes as structured responses (`:321–334`). If a text field collides with the multipart delimiter, the request is refused rather than the prompt text being modified.

Gemini schema references now resolve their full local JSON Pointer, including escaped names. Sibling validation constraints are intersected with the referenced constraints instead of overwriting them. The v1.5.5 inliner used bare definition names and overwrote sibling keys (`crates/busbar/src/proto/gemini/mod.rs:952–1084`). Unresolvable, cyclic or over-budget schemas now produce an explicit rejecting schema, and expansion also limits the number of copied string and key bytes. Intersections that cannot be safely flattened keep `allOf`. A provider may refuse that, but it never silently gets a weaker constraint.

Cohere rejects tool stream indices that are present but malformed or out of range, instead of mapping them to index zero or 4096. Truly absent indices still default to zero for compatibility (`crates/busbar/src/proto/cohere/mod.rs:93–98`). A Cohere stream can now start a new explicit text block after an earlier block ends. This fixes the permanently closed text state inherited from v1.5.5 (`crates/busbar/src/proto/cohere/reader.rs:540–562`), and stray deltas without a new block start are still ignored. Safety stops still return v1.5.5's v2-compatible `ERROR` response (`crates/busbar/src/proto/cohere/mod.rs:218`). Cohere responses now reject missing or wrong-shaped embedding containers and non-object chat messages instead of returning an empty success (`crates/busbar/src/handlers/cohere.rs:225–234`, `crates/busbar/src/proto/cohere/reader.rs:882–889`). Reported usage that can be read on its own is still recovered. Cohere `usage.cached_tokens` now counts as cache-read usage and is subtracted from ordinary input instead of being ignored (`crates/busbar/src/proto/cohere/reader.rs:964–979`).

Responses tool-call streams now emit `response.function_call_arguments.done` before `response.output_item.done`. `insufficient_quota` failures from exhausted credit are now classified as billing failures. Both fix inherited v1.5.5 behavior (`crates/busbar/src/proto/openai_responses/writer.rs:727–759` and `mod.rs:398`). Multipart text streams now track both `output_index` and `content_index`, so separate parts stay distinct. Malformed or out-of-range indices are refused instead of being mapped onto another block (`crates/busbar/src/proto/openai_responses/reader.rs:703–718`).

Buffered cross-dialect Responses failures now return an upstream-generation 502 and keep valid reported usage. In v1.5.5 the reader rejected `status=failed`, which fell through to a generic translation 500 (`crates/busbar/src/proto/openai_responses/reader.rs:1128`, `crates/busbar/src/proxy/engine/mod.rs:427–437`).

Malformed JSON in a translated upstream SSE or Bedrock eventstream payload now ends translation with a stream error in the caller's native format. Before, the frame was silently dropped and the stream completed successfully (`crates/busbar/src/proto/stream.rs:676–677,776–777`). Same-protocol pass-through behaves as before.

Bedrock responses whose message content is missing or wrong-shaped now fail decoding instead of becoming successful empty answers (`crates/busbar/src/proto/bedrock/reader.rs:1114–1128`). Explicit invalid `inferenceConfig.maxTokens` values are refused instead of being replaced by the backend default (`:544–557`).

Hook output-cap projections now recognize OpenAI `max_completion_tokens` and Gemini `generationConfig.maxOutputTokens`. v1.5.5 checked only `max_output_tokens` for Responses and `max_tokens` for everything else (`crates/busbar/src/proxy/hooks.rs:292–300`).

Request arrival now matches JSON and multipart media types case-insensitively and matches the JSON media-type token exactly. Valid mixed-case content types now route correctly, and lookalikes that merely start with `application/json` are not treated as JSON (`crates/busbar/src/ingress/dispatch.rs:98–100,126–127`).

Malformed OpenAI and Gemini image containers or entries now fail decoding instead of becoming empty successful images (`crates/busbar/src/handlers/openai.rs:734–758`, `crates/busbar/src/handlers/gemini.rs:449–471`). Image usage reported separately is still recovered. Documented Imagen storage outputs keep their URI through the existing URL carrier, and filtered entries do not count as delivered images. Large same-dialect replies keep Titan input token counts, transcription usage and validated image counts without keeping image payloads. These reported fields already existed in v1.5.5 (`crates/busbar/src/handlers/bedrock.rs:244–252`, `crates/busbar/src/handlers/openai.rs:336–339`).

Hook request projections now attest that text is complete only after checking the concrete normalized chat request. Media, tools, unsupported structured content, remote history and raw fallback never receive that attestation.

</details>

## Usage accounting

### Responses and Chat cache-write attribution

Suppose `usage.input_tokens_details.cache_write_tokens_details` reports both `ttl_30m_tokens` and `ttl_12h_tokens`. The plane checks that their sum equals `cache_write_tokens` and that it fits the complete input partition. It then emits `input`, `cache_read`, `cache_write_30m`, `cache_write_12h` and `output` as non-overlapping counts. The aggregate cache-write count still appears in response totals but is not priced a second time. Configure dated operator rates for the two TTL classes, because the plane does not derive a rate from the TTL name.

Explicit zeros and exact fractional values are kept in buffered, streamed and recovered usage. A malformed or inconsistent split produces an explicit count refusal and does not fall back to a cheaper aggregate tariff. Responses without a split keep the legacy aggregate semantics, unless the configured model requires the new usage contract. Declare exact model versions in the provider table:

```yaml
model_capabilities:
  - models: [cache-model-version]
    responses_cache_ttl: true
```

The first matching rule applies to the resolved upstream model name. Setting this flag on a lane that is not Responses is refused. A declared model must report both write counts, including explicit zeros, even when the caller sends no cache controls. A missing split stays unresolved, and the model name in a response cannot weaken the requirement. This applies to buffered, streamed, translated and cut replies.

Declared native Responses lanes preserve `prompt_cache_options` (`ttl: 30m|12h`, `mode: implicit|explicit`, `prewarm: boolean`). They also preserve explicit content and tool-output breakpoints with optional TTL overrides. The following are refused before dispatch:
- invalid values
- models not declared as supporting these controls
- cache controls sent across protocols

These controls never silently turn into another provider's cache settings. Legacy native `prompt_cache_retention` remains separate and cannot be combined with the new model contract. Prices always follow reported usage, not the requested TTL.

OpenAI Chat reads `usage.prompt_tokens_details.cache_write_tokens` the same way. It is recorded as `cache_write` and split out of `prompt_tokens` alongside `cached_tokens`. A `prompt_tokens_details.cache_write_tokens_details` partition follows the rule above. On both dialects, if cached plus cache-write tokens exceed the prompt total, the input-side counts are refused with an explained `refused_counts` entry. Input is not over-billed, and output stays billable.

The split classes belong to the existing token family and declare `cache_write` as their parent through neutral host metadata. Host cap and reporting projections count both children inside that parent total. Raw metering and pricing keep only the non-overlapping components. Historical class indices, including fee index 19, are unchanged. Settlement of supplemental hosted intervals is a separate evidence integration. Ordinary Responses tool measurements are reported as described below.

### Anthropic code execution

Anthropic `usage.server_tool_use.code_execution_requests` is reported as the unit count `code_execution_requests` (stable class index 28, family `count`). Buffered replies and SSE usage frames keep the provider's nonnegative integer quantity, alongside token, search and fetch counts reported separately. An absent or null execution counter stays unknown and is not treated as zero seconds. Malformed counts are refused without discarding valid token observations.

### Responses tool usage

Responses buffered replies and final SSE snapshots report available `tool_usage.image_gen` measurements separately from the base model's `usage`. These are aggregates over the image-call records the response includes, and not every call is guaranteed to have supplied usage. The measurements stay on the selected serving lane. The plane does not infer a leaf model identity or a per-call price.

| Stable class indices | Raw quantity |
| --- | --- |
| 29–31 | Image-tool text input: uncached, cached, or cache unknown |
| 32–34 | Image-tool image input: uncached, cached, or cache unknown |
| 35–37 | Image-tool aggregate input when modality/cache attribution is incomplete: uncached, cached, or cache unknown |
| 38–39 | Image-tool text and image output when both components are reported |
| 40 | Image-tool aggregate output when the component partition is unavailable |
| 41 | Distinct observed completed image-generation calls |
| 42 | Distinct observed completed code-interpreter calls with a reported container ID |
| 43 | Distinct observed completed shell calls with a reported `container_reference` environment and container ID |

An aggregate input or output row and its modality components are never both emitted. Reported cache quantities partition the inclusive input. When cache quantities are absent, an explicit cache-unknown class is used, never an assumed zero. `total_tokens` validates the partition and does not add a row of its own. Partial modality observations without a total keep only the parts supplied.

Call counts are deduplicated by call ID across completed SSE events and the final response snapshot. A complete `response.output_item.done` or `response.image_generation_call.completed` event can establish a completed call even if the stream ends before its final snapshot. A code-interpreter completion also needs actual container metadata from an item event. A shell completion needs the reported hosted environment.

At most 4096 call IDs and output-index bindings are kept. Identity strings are size-limited, and generated payloads are not kept. Contradictory IDs, statuses, indices or container metadata cause the call counts to be refused. Repeated final snapshots cannot add calls or reclassify them. A buffered reply without output, or a stream without complete call evidence, yields no call counts. Missing shell environment evidence leaves that count unknown. These counts measure observed completed calls. They do not measure new containers, sessions, elapsed seconds or billable intervals.

Malformed, negative, inconsistent or duplicated quantity evidence refuses only the affected component. Parent-model tokens that are known independently are kept. For large same-protocol JSON replies, the plane extracts a bounded projection of aggregate usage and call identity, status and environment, and drops image payloads from the metering buffer. SSE keeps the existing frame size limit. Partial JSON or SSE frames do not produce tool quantities, but facts from earlier complete call events are kept. SVG authoring `svg_usage` is not counted separately, because how it overlaps with the image aggregate is not specified.

The plugin declares and measures units. The host applies the selected rate card, including an explicit zero rate, and handles missing rates. The plugin does not read prices or decide request exemptions, minimum durations or organization allowances. There is no execution-policy setting and no admission check for invoice completeness. Execution, image-generation and container requests follow the ordinary protocol path. Reported quantities do not claim to fully cover the provider's invoice.

### Native Interactions

Native create, get, cancel and delete, plus create and get streaming, are opt-in through the plane's own `interactions` section. For each concrete Gemini model entry, configure the following:
- `interactions.models.<entry>.account_namespace`
- `interactions.models.<entry>.pricing_modes: [standard, flex, priority]`, enabling only the tiers that model and account support

Ordinary routes do not need a conditional-record backend just because this feature exists.

The served plane also needs the host-owned `usage_observations.<entry>` policy, with:
- a matching stable `accounting_namespace`
- `classes: [input, output, cache_read]`
- a positive `reserve_nanos`
- explicit dated rates for those classes on the serving subject

Before sending any upstream request head, native create requires three things: host proof of all three priced classes, a durable create-intent receipt, and a durable recovery-work receipt. Provider token counts are not also emitted through ordinary request metering.

Stored IDs resolve only after authentication, in this order:
1. Lookup through the original protected principal/account index.
2. Ordinary destination authorization.
3. Reattachment of the original host scope.

Unknown, ambiguous or changed-account IDs are refused. Continuations require the same protected lookup of the predecessor and the same original route, model and account. Each continuation creates a new paid run and a new scope. The host keeps authenticated caller-reference continuity across signing-key rotation. The plugin never scans other principals or migrates ownership itself. Indices created before the host established continuity still need a migration the host can prove.

The native profile supports buffered and streamed ordinary text model requests. That includes background creation followed by request-driven polling, and stream replay with an opaque `last_event_id` cursor. Agents, hosted tools, multimodal controls and unsupported request fields are refused before paid dispatch. A provider response with missing usage or unsupported final steps stays unresolved. The plane never invents zero usage or closes the reservation in that case. Buffered responses and each retained stream buffer are limited to 1 MiB.

On successful native delivery, the original response and event bytes are passed through unchanged. Stream IDs are durably bound before forwarding. Final events wait for a clean EOF and for accounting settlement. A replay needs a complete final snapshot to establish usage, and partial history stays unresolved. A live stream can establish the text profile from a complete observed sequence of steps. Neither cursors nor local event counts become billing revisions.

A lost create with no recorded provider ID is kept as an uncertain intent and is never resubmitted automatically. If final totals change, the new protected evidence is kept and the same economic keys are submitted to the host for quarantine. No provider revision is invented, and quarantined components cannot close a scope.

Flex and Priority use dedicated token classes, added after the existing classes without renumbering them. Configure the three relevant names in both `usage_observations.<entry>.classes` and the serving model's `rate_card.<model>.units`. The operator supplies the rates:

| Tier | Input | Output and thinking | Cached input |
| --- | --- | --- | --- |
| Flex | `interactions_flex_input_tokens` (22) | `interactions_flex_output_tokens` (23) | `interactions_flex_cache_read_tokens` (24) |
| Priority | `interactions_priority_input_tokens` (25) | `interactions_priority_output_tokens` (26) | `interactions_priority_cache_read_tokens` (27) |

Each class rolls up to its ordinary token parent for reporting. Reattaching the original scope proves the frozen tier classes again, so configuration changes never swap in standard prices. Final usage for a nonstandard tier must explicitly confirm the original `service_tier`. There is no automatic create retry or tier upgrade, including on Flex capacity errors. These semantics follow the provider's [Flex](https://ai.google.dev/gemini-api/docs/flex-inference) and [Priority](https://ai.google.dev/gemini-api/docs/priority-inference) specifications.

For new runs, the host owns autonomous recovery:
1. Before paid dispatch, the plugin atomically stores an intent index for the original principal and registers durable work for `GET /_busbar/llm/interactions/<host-random-intent>`.
2. When recovering, the host restores the original principal and rechecks its current standing before polling.
3. The plugin reads its protected intent, reattaches the original scope, and retrieves only the recorded provider ID.

The host work reference must resolve under that principal and name the exact recovery target, and it is stripped from upstream headers. Work is settled only after the final observations, their receipts, scope closure and the closed checkpoint are all durable. A lost create with no recorded provider ID stays unresolved and cannot trigger a replacement create. Historical runs from before work registration keep request-driven recovery. This version does not create background jobs for them.

### Observation modules and hosted-tool evidence limits

`observations::interactions` provides a native operation table and validates stored model creates. Its adapter for final responses and SSE keeps these separate:
- input
- cache reads
- output
- thoughts
- explicitly priced tool-use prompts

Missing usage, changed models, and unsupported modalities or tariffs stay unresolved. Event-stream cursors are not accounting revisions, and unknown provider IDs are left unattributed.

`observations::lifecycle` uses the host SDK to publish exact conditional records:
- an absent-only intent before paid dispatch
- an atomic provider-ID index and a frozen run binding
- persistent final observations and receipt progress

The host's original scope carries ownership and prices. A restored intent with no provider ID never authorizes another create. Deleting content keeps the accounting record. Closing a scope requires every declared final component to have a host receipt that is not quarantined. Native serving keeps these records and their protected usage facts, and does not delete them when upstream content is deleted.

<details>
<summary>Supplemental hosted-tool reference adapter and provider evidence limits</summary>

The `observations::hosted` reference tests do not ship. They normalize typed supplemental evidence for OpenAI container intervals, Anthropic execution duration and image-tool leaf models. Configuration binds physical quantity classes and a measurement schema. Measured seconds are kept exactly. The adapter applies no minimum, no quantum rounding, no exemption zeroing, no allowance subtraction and no rate-availability decision. Prices and invoice treatment belong to the host, and these reference cases do not claim to match a provider invoice. A container ID alone is not enough for an interval observation. Automatic supplemental hosted settlement is not enabled, and ordinary Responses aggregate and completed-call quantities do not use this adapter.

The [Responses reference](https://developers.openai.com/api/reference/resources/responses/methods/create) exposes image usage as `tool_usage.image_gen`. That field can skip incomplete call records and leave out cache or output detail. Raster-image result items provide no per-call image usage. So that aggregate alone cannot establish the complete per-call manifest required here, even when some totals are present. The [image guide](https://developers.openai.com/api/docs/guides/image-generation) also describes billed cache hits that do not appear in response usage. No missing cache count is converted to zero, and no aggregate is assigned to an invented leaf-call record.

Container and execution settlement would also need authoritative dated evidence of the interval, its eligibility and its duration. It would also need custody of that interval as something separate from the parent response. The current live path supplies neither that complete evidence nor multiple independent economic scopes within one unit. Typed supplemental fixtures do not establish a way to acquire live evidence. Native Interactions requests that use hosted tools are refused before scope creation or paid dispatch. Existing ordinary routes do not use this reference model for supplemental settlement.

The hosted reference module is compiled only for tests, and no production code calls it for Anthropic interval settlement. Its fifteen reference cases are not a delivered provider capability. The public crate exports are still only the plugin entry and its declaration metadata, and the observation implementation modules are private. Acquiring complete authenticated interval and per-call image evidence remains unresolved. The live ordinary path described above acquires available aggregate image quantities and completed call counts. It does not supply the extra interval facts or the complete per-call manifest the supplemental adapter needs.

The public-provider evidence limits, as checked on 2026-11-10:

| Provider path checked | What it supplies | Missing for attributed supplemental measurements |
| --- | --- | --- |
| [OpenAI Responses retrieve](https://developers.openai.com/api/reference/resources/responses/methods/retrieve) | Aggregate `tool_usage.image_gen`, output call IDs/status and hosted container references; acquired by the ordinary live path | Calls with incomplete usage may be skipped, cache/output detail may be omitted, and no complete per-call leaf manifest is guaranteed. |
| [OpenAI container retrieve](https://developers.openai.com/api/reference/resources/containers/methods/retrieve) | Container identity, creation/last-active time, expiration policy, memory tier | Observed interval identity, measured execution duration, and interval ownership across requests. Expiration policy is not measured execution time. |
| [OpenAI code-interpreter usage](https://developers.openai.com/api/reference/resources/admin/subresources/organization/subresources/usage/methods/code_interpreter_sessions) and [costs](https://developers.openai.com/api/reference/resources/admin/subresources/organization/subresources/usage/methods/costs) | Bucketed project session counts; daily cost/quantity groups | No container/session/request identity joining those aggregates to an original caller scope. Account totals cannot be allocated speculatively. |
| [Anthropic code execution](https://platform.claude.com/docs/en/agents-and-tools/tool-use/code-execution-tool) | Request count | Measured duration for each observed interval; preloading can accrue time without a call. |
| [Anthropic analytics costs](https://platform.claude.com/docs/en/api/beta/organization/analytics/cost/list) | Aggregated cost dimensions, including Managed Agents session IDs | The documented session IDs refer to Managed Agents, not Messages code-execution containers, and do not provide their execution interval or measured duration. |

Live acquisition of supplemental interval observations and complete per-call raster-image observations is not implemented. The schemas above do not supply all the attributed physical measurements the reference adapter needs. This limits measurement coverage. It does not block ordinary requests, and reporting raw units never depends on reconstructing a provider invoice, discounts or free allowances.

Anthropic also documents [provider-emitted OpenTelemetry tool spans](https://platform.claude.com/docs/en/api/opentelemetry/spans) that are joined to request and tool-call IDs. An authenticated OTLP ingestion path could measure each received tool span's elapsed time from its timestamps, but that integration is not implemented. [Delivery is best-effort and can repeat spans](https://platform.claude.com/docs/en/manage-claude/opentelemetry/api), so such an integration would need deduplication and custody of the original request. Tool-span elapsed time is not complete container execution time, preload time or an invoice interval. No paid probe was made, and no account aggregate was assigned to an invented caller.

</details>

## Building & Testing

The workspace has two crates: `busbar-plane-models` (the logic, an rlib) and `busbar-plane-models-plugin` (the cdylib that packages it as a drop-in plugin). The minimum Rust version is 1.98.

Build the drop-in plugin image. Only the `dropped-in` build exports the plugin entry symbol:

```bash
cargo build --release -p busbar-plane-models-plugin --features dropped-in
```

The test suites open the freshly built plugin image through `BUSBAR_PLUGIN_CDYLIB`:

```bash
cargo build --locked -p busbar-plane-models-plugin --features dropped-in
case "$(uname -s)" in
  Darwin) plugin_image=libbusbar_plane_models_plugin.dylib ;;
  Linux) plugin_image=libbusbar_plane_models_plugin.so ;;
  *) echo "Set BUSBAR_PLUGIN_CDYLIB to this platform's fresh plugin image" >&2; exit 1 ;;
esac
export BUSBAR_PLUGIN_CDYLIB="$(cd "${CARGO_TARGET_DIR:-target}/debug" && pwd)/$plugin_image"
cargo test --workspace --locked
```

Coverage-guided fuzz harnesses live in a self-contained `fuzz/` workspace that a normal build ignores. With [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz), run them from `fuzz/`:

```bash
cargo fuzz run request_arrival
```

The other targets are `arrival_scan_vs_dom`, `json_valid_scan_vs_dom`, `usage_scan_vs_dom` and `whole_scan_vs_dom`.

Further documentation:

- [docs/protocols.md](docs/protocols.md): caller and provider protocols
- [docs/configuration.md](docs/configuration.md): the full settings reference
- [docs/pools.md](docs/pools.md): models, pools and limits in the `pools:` block
- [docs/codex-catalog.md](docs/codex-catalog.md): Codex discovery
- [testing/external-compatibility/README.md](testing/external-compatibility/README.md), [testing/perf/README.md](testing/perf/README.md), [testing/codex-client/README.md](testing/codex-client/README.md)
- [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md)

## License

Apache-2.0. See [LICENSE](LICENSE).
