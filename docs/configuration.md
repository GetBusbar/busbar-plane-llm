# plane-models configuration: `models`, `rate_card`, `limits`, `default_models` and the model-specific pool settings

This page is the model plane's half of the configuration reference. The plane declares the root
term `pools:`; Busbar core hands the whole block to the plane and judges none of it. What core
owns is the generic part (the group settings `breaker`, `failover`, `on_exhausted`, `affinity`,
`gates` and `hooks`, the provider library, `groups`, `auth`), documented in the core
[configuration reference](https://github.com/GetBusbar/busbar/blob/main/docs/configuration.md).

## `rate_card` and `fees.per_request`

Host-owned rate cards are the cost source.
Every billable class a plane declares is the ledger (the four reserved LLM
token tiers, plus any OPEN class a plane counts: a rerank's `search_units`, an A2A hop's `bytes`).
Every count a provider reports is a ledger line under its class (owner ruling LEDGER-100): beside
its tokens the models plane ledgers `search_units` (rerank search units, Anthropic web searches),
`classifications` (Cohere `billed_units.classifications`), `web_fetch_requests` (Anthropic),
`unitemized_tokens` (the tokens a provider's stated total counts above its itemized buckets),
`images` (per-image answers: dall-e, Imagen, Titan, SDXL), `audio_ms` (a transcription's reported
duration, in whole milliseconds), one class per Bedrock guardrail policy-unit count
(`guardrail_*`) and `tool_use_prompt_tokens` (Gemini `usageMetadata.toolUsePromptTokenCount`, the
server-side tool-use prompt tokens Google reports beside the prompt). None of these counts toward a
`tokens:` cap. Every class is always recorded and can be limited and budgeted by count, but a class
that a lane of a present rate card leaves out bills NOTHING and does not refuse the configuration:
price every class you mean to charge. `tool_use_prompt_tokens` and `classifications` are new counts that
1.5.5 never billed, so they are the two you would normally leave out; write
`units: { tool_use_prompt_tokens: <rate> }` or `units: { classifications: <rate> }` on a lane to
charge them.
Every spend figure is DERIVED at read time from exact class counts and the applicable dated rates,
including fee units. A new card prices subsequent arrivals without repricing earlier usage.
An attributed backdated amendment corrects only its declared window; `as_of` selects a reproducible
history point. No derived money or rewritten booked row is stored. Card history and activation
confirmation belong to the configured Store: a new card activates only after the Store confirms it
was saved, and boot refuses if it cannot confirm its card.

Place the rate card and request fee under `pools`. Upgrading a 1.5.5 configuration migrates the
legacy root field `per_request_fee` to `pools.fees.per_request`.

```yaml
pools:
  rate_card:
    sonnet-anthropic:
      units: {
        # the four token classes; a fraction is a quoted string
        input: 3, output: 15, cache_read: "0.3", cache_write: "3.75",
        # every other class: 0 says it is free on purpose
        cache_write_30m: 0, cache_write_12h: 0,
        search_units: 0, web_fetch_requests: 0, code_execution_requests: 0,
        unitemized_tokens: 0, images: 0, audio_ms: 0, characters: 0,
        guardrail_automated_reasoning_policies: 0,
        guardrail_automated_reasoning_policy_units: 0,
        guardrail_content_policy_image_units: 0,
        guardrail_content_policy_units: 0,
        guardrail_contextual_grounding_policy_units: 0,
        guardrail_sensitive_information_policy_free_units: 0,
        guardrail_sensitive_information_policy_units: 0,
        guardrail_topic_policy_units: 0,
        guardrail_word_policy_units: 0,
        image_tool_uncached_text_input_tokens: 0,
        image_tool_cached_text_input_tokens: 0,
        image_tool_text_input_cache_unknown_tokens: 0,
        image_tool_uncached_image_input_tokens: 0,
        image_tool_cached_image_input_tokens: 0,
        image_tool_image_input_cache_unknown_tokens: 0,
        image_tool_uncached_input_tokens: 0,
        image_tool_cached_input_tokens: 0,
        image_tool_input_cache_unknown_tokens: 0,
        image_tool_text_output_tokens: 0,
        image_tool_image_output_tokens: 0,
        image_tool_output_tokens: 0,
        image_generation_completed_calls: 0,
        code_interpreter_completed_calls: 0,
        hosted_shell_completed_calls: 0
      }
    sonnet-bedrock:
      units: {
        input: "2.8", output: 14, cache_read: "0.28", cache_write: "3.5",
        cache_write_30m: 0, cache_write_12h: 0,
        search_units: 0, web_fetch_requests: 0, code_execution_requests: 0,
        unitemized_tokens: 0, images: 0, audio_ms: 0, characters: 0,
        guardrail_automated_reasoning_policies: 0,
        guardrail_automated_reasoning_policy_units: 0,
        guardrail_content_policy_image_units: 0,
        guardrail_content_policy_units: 0,
        guardrail_contextual_grounding_policy_units: 0,
        guardrail_sensitive_information_policy_free_units: 0,
        guardrail_sensitive_information_policy_units: 0,
        guardrail_topic_policy_units: 0,
        guardrail_word_policy_units: 0,
        image_tool_uncached_text_input_tokens: 0,
        image_tool_cached_text_input_tokens: 0,
        image_tool_text_input_cache_unknown_tokens: 0,
        image_tool_uncached_image_input_tokens: 0,
        image_tool_cached_image_input_tokens: 0,
        image_tool_image_input_cache_unknown_tokens: 0,
        image_tool_uncached_input_tokens: 0,
        image_tool_cached_input_tokens: 0,
        image_tool_input_cache_unknown_tokens: 0,
        image_tool_text_output_tokens: 0,
        image_tool_image_output_tokens: 0,
        image_tool_output_tokens: 0,
        image_generation_completed_calls: 0,
        code_interpreter_completed_calls: 0,
        hosted_shell_completed_calls: 0
      }
  fees:
    per_request: 0
```

The example leaves out `tool_use_prompt_tokens`, `classifications` and the six `interactions_flex_*`
and `interactions_priority_*` classes, which only a native Gemini Interactions model on those tiers
reports. Price those six before you enable the tiers.

| Field | Type | Default | Notes |
|---|---|---|---|
| `rate_card` | map | absent (usage-based pricing off) | One entry per configured model, each holding only `units`. A present card must name every configured model: otherwise startup, `--validate`, reload and `PUT /config/settings` refuse it with BUSBAR-3118 and a paste-ready zeroed stub of exactly the missing models. BUSBAR-3118 also refuses an unknown model name and a unit the plane does not declare. With no card, usage is still recorded, usage-based pricing is off, and BUSBAR-3026 warns once per model. The 1.5.5 `*_utok` fields are not read: any entry key other than `units` is refused as an unknown field. |
| `units` | map, per entry | `{}` | Every rate of the model, `{ <class>: <rate> }`: the four token classes (`input`, `output`, `cache_read`, `cache_write`) and every open class, in MICRO-units (1e-6 abstract cost unit) per unit. A rate is a non-negative integer or an exact decimal STRING (`"0.5"`); a bare YAML/JSON float is refused, because it is not exact. A negative rate, one finer than 0.001 or one past about 1.8e16 is refused at parse. A class the entry leaves out is recorded and bills nothing, exactly as an explicit `0` does, and the card is still accepted, so a forgotten class is unbilled usage. Write every class, with `0` for the ones that are free on purpose. |
| `fees.per_request` | integer | `0` | Flat charge per request in MINOR units (hundredths of the abstract cost unit, the same unit as a `budget` limit), charged at admission into every chain bucket's request count (refunded on a non-2xx outcome). |

Plugins report measurements, not prices. The host records each report under the current work's
identity and computes cost from the ledger and applicable rate card. Unit names are plugin data:
adding a new measured unit does not require a provider-specific pricing branch in core.
A missing measurement is unknown; it must not be replaced with zero or a different unit.

The rate numbers are **abstract cost units**: Busbar does pure integer math and never knows what
currency they represent. Currency, symbols, and FX are display concerns owned by your dashboard.
Routing's `cheapest` strategy derives its per-member scalar from the card as
`(input + output) / 2`; pool members carry no cost fields.

A rate the card cannot hold is refused when the configuration is parsed, and is never rounded. A
rate is `0`, or from `0.001` to about 1.8e16 micro-units per unit, in steps of one nano-unit: more
than three decimal places is too fine. For example `"0.0005"` is refused with:

```text
`0.0005` micro-units per unit is finer than one nano-unit, the finest rate the rate_card holds; round it to three decimal places
```

### Counts that differ from 1.5.5 (upgrade notes)

A rate conversion cannot make these equal: the plane counts the same traffic differently from
1.5.5. Each is listed, exactly, in the plane's `COUNT_EXCEPTIONS` test.

- **Gemini tool-use prompt tokens.** 1.5.5 counted input as `promptTokenCount -
  cachedContentTokenCount` and never read `toolUsePromptTokenCount`. 1.6.0 counts input the same
  way and meters the tool-use prompt tokens as their own price-optional unit
  `tool_use_prompt_tokens`. It costs nothing until you price it, so a Gemini lane bills what 1.5.5
  billed. UNPROVEN: whether Google bills these tokens. Its API reference says only "Number of tokens
  present in tool-use prompt(s)", and its pricing page says grounding's retrieved context "is not
  charged as input tokens". A Cloud Billing export line for a grounded request, compared with that
  request's `usageMetadata`, would settle it. If your invoice bills them, price the unit at your
  input rate.
- **Cohere chat input and output.** 1.5.5 counted the raw `tokens` input and output. 1.6.0 counts
  `billed_units`, which is what Cohere invoices (docs.cohere.com/reference/chat: "The number of
  billed input tokens"). Responses without `billed_units` are counted as before. A Cohere lane's
  metered tokens can differ from 1.5.5 by the gap between Cohere's raw and billed counts. UNPROVEN:
  the size and sign of that gap. The docs do not state which count is larger on which traffic. A
  recorded response that carries both objects would settle it.
- **Cohere chat `search_units`.** 1.5.5 read `billed_units.search_units` on embed and rerank only.
  1.6.0 also ledgers it on chat when Cohere reports it. The upgrade writes the unit at 0, so the
  bill is unchanged until you price it.
- **Cohere chat `classifications`.** 1.5.5 never read `billed_units.classifications`. 1.6.0 counts
  it on chat as its own price-optional unit `classifications`. It costs nothing until you price it,
  and a rate card needs no line for it.

---

## `models`

A model is a **lane**: one model at one provider, with its own concurrency semaphore, lifetime budget, and breaker cell. Models must be defined here before they can be used as pool members or targeted directly.

| Field | Type | Required | Default | Notes |
|---|---|---|---|---|
| `provider` | string | **yes**, unless the connection is inline | n/a | Must name a key in this file's `providers` map. The model's dialect is that entry's `protocol`: a model naming `provider:` states no `protocol`. |
| `protocol` | string | only on an inline model | n/a | The dialect of a model that writes its connection inline (no `provider:`; see below): one of `anthropic`, `openai`, `gemini`, `bedrock`, `responses`, `cohere`, `bedrock-invoke`. Not allowed beside `provider:`. |
| `max_concurrent` | integer | no | unset (unbounded) | Optional per-lane concurrency limiter: the max simultaneous in-flight requests for this lane (semaphore size). **Omit it for no cap** (unbounded): a limiter you opt into, mirroring `max_requests`. Set a positive integer to cap. Must be ≥ 1 when set (`0` = a lane that never admits a request = startup error). |
| `max_requests` | integer | no | `-1` | Lifetime request budget. `-1` (default) = unlimited. When the counter reaches `0` the lane is unusable. Must not be `0` (zero budget = permanently unusable = startup error). |
| `default_max_tokens` | integer | no | `4096` | Injected **only** on a cross-protocol hop to a backend that requires `max_tokens` (Anthropic protocol) when the caller omitted it. Has no effect on same-protocol passthrough. Must be > 0 when set. |
| `upstream_model` | string | no | the config key | The model id sent to the provider on the wire (request body for body-model protocols; URL path for path-model protocols like Bedrock/Gemini; and health probes). Defaults to the config key. Set it when the key can't be the wire id: most commonly to run the **same model behind two providers** (the keys must differ, but each needs its own provider-specific model string). Must be non-empty when set. Metrics, breaker cells, and logs still key off the config key, not this. |
| `attempt_timeout_ms` | integer | no | unset (no cap) | Per-attempt cap, in milliseconds, on time to **response headers** (the hang detector). If the provider has not started answering within the cap, the attempt is treated exactly like a transport timeout: the breaker records a transient failure and the request fails over to the next pool member within the same request. Because the cap covers only connect + headers, a healthy long **stream body** is never cut off by it. A pool member's own `attempt_timeout_ms` overrides this per pool. Must be ≥ 1 when set (0 is a startup error); always floored by the request's remaining `failover.timeout_secs` budget. |
| `reasoning` | bool | no | `false` | Operator declaration that this model accepts reasoning/thinking request parameters (Anthropic `thinking`, Gemini `thinkingConfig`, OpenAI `reasoning_effort`). Gates the [cross-protocol reasoning carry](#cross-protocol-reasoning-reasoning): without the flag, a translated reasoning ask is dropped at the seam (warned) and never sent, so a non-reasoning model can never 400 from translation. Capability is per-model, not per-provider (Sonnet takes `thinking`; Haiku rejects it). You declare what you deployed, like `context_max`. A pool member's `reasoning` overrides this per pool. Same-protocol passthrough ignores it. |
| `prompt_caching` | bool | no | `false` | Operator declaration that this model accepts prompt-cache markers on dialects where the marker is **model-gated**: Bedrock Converse's `cachePoint`, which Claude accepts but Amazon Nova hard-rejects with a 400 ("extraneous key"). The cache twin of `reasoning`: without the flag, cross-protocol `cache_control` breakpoints headed to such a dialect are dropped at the seam (warned) and the request proceeds uncached, fail-safe, never a translation-induced 400. Set it on Claude-on-Bedrock models to keep their prompt caching across the Anthropic→Bedrock translation. Dialects whose cache form is universally accepted (the Anthropic API's `cache_control`) ignore the flag, as does same-protocol passthrough (byte-exact). |

```yaml
models:
  claude-sonnet-4-5:
    provider: anthropic
    max_concurrent: 20
    max_requests: -1
    default_max_tokens: 8192

  gpt-4o:
    provider: openai
    max_concurrent: 20

  gemini-1.5-pro:
    provider: gemini
    max_concurrent: 15

  nova-pro:
    provider: bedrock-us-east-1
    max_concurrent: 10
```

**One entry, one dialect.** The dialect is a fact about the endpoint, so it lives in the `providers:`
entry, not in the model: the entry's credential is presented the way its dialect expects, and its own
keys (`error_map`, `model_capabilities`, `path`, `path_base`, the dialect options) are judged against that
dialect. To serve one host in two dialects, write two entries, as the shipped `openai` and `responses`
entries do: for example `bedrock-invoke: { protocol: bedrock-invoke, base_url: <the bedrock entry's>,
api_key: <the same> }` beside `bedrock`, and name the one each model speaks. A model can instead write its
connection inline (an unnamed entry: `protocol`, `base_url`, `api_key` and the entry keys in the model,
no `provider:`). `path` (a full static request path) and `path_base` (a replacement for the dialect's
version prefix that keeps the model in the path) are this plane's entry keys; each must begin with `/`,
and the plane appends the request path to `base_url` verbatim, exactly as 1.5.5 did. 1.5.5 had no
`models.<m>.protocol`, so no 1.5.5 config changes. A pre-release (1.6-dev) config that states one beside
`provider:` equal to the entry's has it removed at load, with one report line; a different word is
refused, naming the model, both words and the fix (a second entry).

**Direct routing:** a model named `my-model` is reachable at `POST /my-model/v1/messages` (Anthropic ingress). The ad-hoc route `POST /{name}/{model}/v1/messages` bypasses the model map entirely: it routes to the named provider with the named model string, using no pool.

Busbar core reserves `/admin` and `/api` for management routes. A pool or model name with `admin` or
`api` as its first path segment, such as `admin` or `api/team`, causes a startup error.

### Same model, two providers (`upstream_model`)

To run one real model: say Claude 3.5 Sonnet, behind **both** Anthropic and Bedrock in a single failover pool, the two model keys must differ (keys are unique), but each provider expects its own model string. `upstream_model` carries the provider-specific wire id while the key stays a stable operator alias:

```yaml
models:
  sonnet-anthropic:
    provider: anthropic
    max_concurrent: 20
    upstream_model: claude-3-5-sonnet-20241022             # what Anthropic expects on the wire
  sonnet-bedrock:
    provider: bedrock-us-east-1
    max_concurrent: 10
    upstream_model: anthropic.claude-3-5-sonnet-20241022-v2:0   # Bedrock's modelId

pools:
  sonnet:                                  # clients call ONE name: POST /sonnet/v1/messages
    members:
      - model: sonnet-anthropic
        weight: 3                          # primary
      - model: sonnet-bedrock
        weight: 1                          # cross-provider failover lane
```

Clients always address `sonnet`; when Anthropic rate-limits or trips its breaker, Busbar fails over in-flight to the **same model** on Bedrock. Health probes use `upstream_model` too, so a lane can't report healthy on the alias while real traffic fails on the wrong upstream id. Models without a collision (e.g. `gpt-4o`) need no `upstream_model`: the key already is the wire id.


---

### Per-attempt timeouts (`attempt_timeout_ms`)

Some providers fail by **hanging**: the connection opens, then nothing comes back for minutes. The ordinary transport timeout is sized for a full response and is far too long to catch this. `attempt_timeout_ms` caps how long a single attempt may wait for **response headers**; when it expires, the attempt is recorded as a transient failure on that member's breaker cell and the request fails over to the next member, all within the same request.

Two layers, member wins over model:

```yaml
models:
  gemini-pro:
    provider: gemini
    max_concurrent: 20
    attempt_timeout_ms: 10000     # model-level default: give it 10s anywhere

pools:
  batch:
    members:
      - model: gemini-pro         # inherits the model's 10000ms
      - model: gpt-4o
  realtime:
    members:
      - model: gemini-pro
        attempt_timeout_ms: 50    # THIS pool can't wait: hop after 50ms
      - model: gpt-4o
```

Details:

- The cap covers **connect + time to response headers only**. A healthy stream that has started answering is never cut off mid-body by it.
- Expiry is classified like a network timeout: it counts toward the breaker's transient streak (repeated hangs trip the lane) and shows up in metrics as `disposition="attempt_timeout"` on `busbar_upstream_failures_total` and `reason="attempt_timeout"` on `busbar_failovers_total`.
- The cap is always floored by the request's remaining [`failover.timeout_secs`](#failover) budget; it can never extend a request past that.
- Unset means no per-attempt cap (the transport timeout still applies). `0` is a startup error; disable by omitting the field.

---

### Cross-protocol reasoning (`reasoning`)

OpenAI Chat uses `reasoning_effort` and Responses uses `reasoning.effort`. Anthropic
`thinking.budget_tokens` and Gemini `thinkingConfig.thinkingBudget` use token budgets. The
[effort table](#limits) converts between words and numbers. Numeric budgets carry across within the
destination's limits.

Busbar drops reasoning and thinking content when translating a response to OpenAI Chat Completions.
This applies to buffered and streaming responses regardless of the `reasoning` setting.

The ask is **gated per lane** because thinking support is per-model, not per-protocol, and Busbar keeps no model database. `reasoning: true` on a model (or a pool member, which wins) declares "this backend accepts thinking params":

```yaml
models:
  claude-sonnet:
    provider: anthropic
    max_concurrent: 20
    reasoning: true       # this model accepts thinking params
  claude-haiku:
    provider: anthropic
    max_concurrent: 40    # no flag: a translated reasoning ask is dropped (warned), never sent
```

On a reasoning-enabled Anthropic lane that uses numeric budgets, the default table maps OpenAI
Chat's `reasoning_effort: "high"` to `budget_tokens: 16384` when the effective `max_tokens` is at
least `17408`. Gemini's `thinkingBudget: 6000` reaches that lane as `budget_tokens: 6000` when
the effective `max_tokens` is at least `7024`. A caller's output cap takes precedence over a
per-model `default_max_tokens` and the plane default. With the shown lane and no caller cap or
overrides, `max_tokens` defaults to `4096` and both budgets are clamped to `3072`. Without
`reasoning: true`, Busbar drops the translated ask and leaves thinking to the backend's defaults.

Anthropic's numeric thinking budget leaves at least 1024 answer tokens under `max_tokens`. If
the remaining space is below the 1024-token thinking minimum, Busbar drops the ask and emits a
diagnostic. Anthropic rejects `temperature` and `top_k` alongside thinking, so Busbar omits them
with a diagnostic when it emits thinking.

Gemini's dynamic `thinkingBudget: -1` stays `-1` on Gemini egress. With reasoning enabled, Busbar
emits `thinking: {type: adaptive}` on Anthropic lanes that declare `anthropic_adaptive_thinking`.
Other Anthropic lanes, OpenAI Chat and Responses omit the dynamic ask and emit a diagnostic.


---

### Context-length failover

Declare each member's `context_max` so an oversized request fails over to a larger-context member instead of returning an error: and without penalizing the smaller lane, since a context-length overflow is not an upstream fault.

```yaml
pools:
  long-context:
    members:
      - model: claude-sonnet-4-5
        context_max: 200000
      - model: gemini-1.5-pro
        context_max: 1000000
```

When a member returns a context-length error, Busbar:
1. Excludes from the **current request** any candidate whose known `context_max` is ≤ the failed lane's.
2. Fails over to a member with a larger (or unknown) `context_max`.
3. Records no breaker penalty against the smaller lane.

Members without `context_max` set are always eligible for context-length failover (their capacity is unknown; Busbar treats unknown as potentially unlimited).


---

## `default_models`

Optional. The OpenAI API makes the request body's `model` optional on three operations and lets the
server choose: `POST /v1/moderations`, `POST /v1/images/generations` and `POST /v1/responses`. Busbar
never chooses a model you did not name. With no entry for an operation, a request whose body has no
`model` is refused, as before: `400` `invalid_request_error`, `Missing required parameter: 'model'.`,
nothing is forwarded and nothing is billed. An entry under `default_models` (a key of the `pools:`
block, beside `models` and `limits`) names the model or pool that such a request is routed to:

```yaml
pools:
  models:
    omni-moderation-latest: { provider: openai }
    gpt-image-1:            { provider: openai }
    gpt-4o:                 { provider: openai }
  general:
    members:
      - model: gpt-4o
  default_models:
    moderations: omni-moderation-latest   # POST /v1/moderations
    images_generations: gpt-image-1       # POST /v1/images/generations
    responses: general                    # POST /v1/responses (a pool is allowed)
```

A model-less request is then served **exactly as if its body had named that model or pool**:

- **Grants still apply.** The key's `allowed_pools` is judged against the default's name. A key
  that is not granted it gets the same `403` as a body naming it would. A default never widens access.
- **Same routing, pricing and usage.** The pool walk, failover, budgets, `max_requests`, the rate
  card entry and the usage recorded are those of the named model. The far end gets the member's wire
  model (`upstream_model`) in the body, as for any request.
- **Exactly these three operations.** No other operation takes a default: a model-less chat
  completion, embedding, transcription or Anthropic/Gemini/Bedrock request is still refused.
- **Only when `model` is absent.** A body that names a model keeps it. A `model` written as `""`,
  `null` or a non-string is malformed, not absent, so it is still refused.

| Field | Type | Default | Notes |
|---|---|---|---|
| `moderations` | string | unset (model-less request refused) | The model or pool for `POST /v1/moderations`. |
| `images_generations` | string | unset (model-less request refused) | The model or pool for `POST /v1/images/generations`. |
| `responses` | string | unset (model-less request refused) | The model or pool for `POST /v1/responses`. |

Each name must be a model of `models` or a pool of the block. Startup, `--validate` and
`PUT /config/settings` refuse a name that is neither, an empty name, or any other key under
`default_models`, so a wrong default shows up when the config is loaded, not on the first
model-less request. A 1.5.5 pool named `default_models` (written with `members`) is renamed
`default_models_pool` on upgrade, with a report line, and is never read as this setting.

---

## `limits`

The model plane reads these optional settings from `pools.limits`. The example shows the defaults.

```yaml
pools:
  limits:
    default_max_tokens: 4096
    reasoning_effort_budgets:
      minimal: 1024
      low: 4096
      medium: 8192
      high: 16384
    request_body_max_bytes: 33554432  # 32 MiB
```

| Field | Type | Default | Notes |
|---|---|---|---|
| `default_max_tokens` | integer | `4096` | Default output cap for cross-protocol hops to Anthropic when the caller omits a cap. A per-model `default_max_tokens` takes precedence. |
| `reasoning_effort_budgets` | map | as shown above | Converts between effort words and token budgets. Values must be positive and ordered `minimal <= low <= medium <= high`. See [Cross-protocol reasoning](#cross-protocol-reasoning-reasoning). |
| `request_body_max_bytes` | integer | `33554432` | Plane translation byte cap, including whole-response buffering on cross-protocol hops. |

### Core root `limits`

Set these host fields in the top-level `limits` block. The root `limits.request_body_max_bytes`
controls the host's inbound request body size. The plane reads its translation cap independently
from `pools.limits.request_body_max_bytes`. A 1.5.5 upgrade copies the legacy root body cap to the
plane setting. See also the [core configuration reference](https://github.com/GetBusbar/busbar/blob/main/docs/configuration.md).

```yaml
limits:
  max_inbound_concurrent: 8192
  request_body_max_bytes: 33554432  # 32 MiB
  upstream_request_timeout_secs: 300
  tls_handshake_timeout_secs: 10
  request_body_read_timeout_secs: 30
  pool_max_idle_per_host: 8192
  pool_idle_timeout_secs: 300
  hard_down_cooldown_secs: 1800
  upstream_error_body_max_bytes: 262144  # 256 KiB
  max_honored_retry_after_secs: 86400
  max_keys_per_principal: 0
  max_auto_provisioned_groups: 0
```

| Field | Type | Default | Notes |
|---|---|---|---|
| `max_inbound_concurrent` | integer | `8192` | Caps the number of in-flight inbound requests. At capacity, newly arriving requests are shed with a `503`. `0` removes the request count cap. Requires a restart. `reload_to_apply` flags `limits.max_inbound_concurrent` when set. |
| `request_body_max_bytes` | integer | `33554432` | Maximum inbound request body size in bytes. Oversized request bodies receive a `413`. |
| `upstream_request_timeout_secs` | integer | `300` | Wall-clock limit on each upstream request, including connection and response. Requires a restart because configuration applies reuse the upstream clients. `reload_to_apply` flags `limits.upstream_request_timeout_secs` when set. |
| `tls_handshake_timeout_secs` | integer | `10` | Wall-clock limit on each inbound TLS handshake. Applies when TLS is configured. |
| `request_body_read_timeout_secs` | integer | `30` | Maximum time between inbound request body frames before the connection is dropped. |
| `pool_max_idle_per_host` | integer | `8192` | Maximum idle connections per upstream host. Its default matches the default inbound concurrency cap. Requires a restart. `reload_to_apply` flags `limits.pool_max_idle_per_host` when set. |
| `pool_idle_timeout_secs` | integer | `300` | Maximum idle lifetime of an upstream keep-alive connection. Requires a restart. `reload_to_apply` flags `limits.pool_idle_timeout_secs` when set. |
| `hard_down_cooldown_secs` | integer | `1800` | Cooldown for hard-down lanes with `auth` or `billing` breaker dispositions. Recovery requires a successful health probe. |
| `upstream_error_body_max_bytes` | integer | `262144` | Maximum bytes buffered from a non-2xx upstream response for error classification. |
| `max_honored_retry_after_secs` | integer | `86400` | Maximum upstream `Retry-After` interval honored, in seconds. |
| `max_keys_per_principal` | integer | `0` | Maximum live keys bound to one group, including the unbound bucket. `0` means unlimited. Minting or rebinding a key beyond the cap returns `409`. |
| `max_auto_provisioned_groups` | integer | `0` | Maximum size of the runtime group set when a `POST /keys` mint would auto-provision a group with `parent`. `0` means unlimited. A mint that would exceed the cap returns `409`. |
