# plane-models configuration: `models`, `rate_card`, `limits`, `default_models` and the model-specific pool settings

This page is the model plane's half of the configuration reference. The plane declares the root
term `pools:`; Busbar core hands the whole block to the plane and judges none of it. What core
owns is the generic part (the group settings `breaker`, `failover`, `on_exhausted`, `affinity`,
`gates` and `hooks`, the provider library, `groups`, `auth`), documented in the core
[configuration reference](https://github.com/GetBusbar/busbar/blob/main/docs/configuration.md).

## `rate_card` and `per_request_fee`


Host-owned rate cards are the cost source.
Every billable class a plane declares is the ledger (the four reserved LLM
token tiers, plus any OPEN class a plane counts — a rerank's `search_units`, an A2A hop's `bytes`).
Every count a provider reports is a ledger line under its class (owner ruling LEDGER-100): beside
its tokens the LLM plane ledgers `search_units` (rerank search units, Anthropic web searches),
`classifications` (Cohere `billed_units.classifications`), `web_fetch_requests` (Anthropic),
`unitemized_tokens` (the tokens a provider's stated total counts above its itemized buckets),
`images` (per-image answers: dall-e, Imagen, Titan, SDXL), `audio_ms` (a transcription's reported
duration, in whole milliseconds) and one class per Bedrock guardrail policy-unit count
(`guardrail_*`). None of these counts toward a `tokens:` cap;
every spend figure is DERIVED at read time from exact class counts and the applicable dated rates,
including fee units. A new card prices subsequent arrivals without repricing earlier usage.
An attributed backdated amendment corrects only its declared window; `as_of` selects a reproducible
history point. No derived money or rewritten booked row is stored. Card history and activation
confirmation belong to the configured Store: a new card activates only after the Store confirms it
was saved, and boot refuses if it cannot confirm its card.

```yaml
rate_card:
  sonnet-anthropic: { input_utok: 3.0, output_utok: 15.0, cache_read_utok: 0.3, cache_write_utok: 3.75,
                       units: { search_units: 0, classifications: 0, web_fetch_requests: 0,
                               unitemized_tokens: 0, images: 0, audio_ms: 0,
                               guardrail_automated_reasoning_policies: 0,
                               guardrail_automated_reasoning_policy_units: 0,
                               guardrail_content_policy_image_units: 0, guardrail_content_policy_units: 0,
                               guardrail_contextual_grounding_policy_units: 0,
                               guardrail_sensitive_information_policy_free_units: 0,
                               guardrail_sensitive_information_policy_units: 0,
                               guardrail_topic_policy_units: 0, guardrail_word_policy_units: 0 } }   # open classes: free, but explicitly configured
  sonnet-bedrock:   { input_utok: 2.8, output_utok: 14.0, cache_write_utok: 3.5 }
per_request_fee: 0
```

| Field | Type | Default | Notes |
|---|---|---|---|
| `rate_card` | map | absent (usage-based pricing off) | Rates keyed by configured model and plugin-declared unit. A present card must name every configured model: otherwise startup, `--validate` and `PUT /config/settings` refuse with a paste-ready zeroed stub of exactly the missing models (the card is AUTHORITATIVE and COMPLETE). A named model missing an open-unit rate only warns; quantities are still recorded and that unit is unpriced, not free. Configure an explicit `0` for a free unit. An omitted `input_utok`, `output_utok` or `cache_read_utok` prices at 0; an omitted `cache_write_utok` prices at `input_utok` (no separate write tariff, never 0). Invalid rates, unknown model names and undeclared unit names remain errors. Rates use MICRO-units (1e-6 abstract cost unit); `*_utok` values must be exactly representable in whole nano-units, with at most three decimal places. |
| `units` | map, per entry | `{}` | Rates for OPEN (non-reserved) billable classes, alongside a model's four `*_utok` tiers: `{ <class>: <rate> }`, same MICRO-units-per-unit scale. The wire form is a non-negative integer, or an exact decimal STRING (`"0.5"`); a bare YAML/JSON float is refused — it has already lost precision through a binary double by the time serde sees it. A rate finer than 0.001 micro-units per unit, negative, or past ~1.8e16 is refused at parse ("finer than one nano-unit, the finest rate the card holds; round it to three decimal places"). A reserved class name (`input`, `output`, `cache_read`, `cache_write`) under `units:` is refused — it already has its own `*_utok` field. An unpriced class under a card that IS configured for the model REFUSES at the point it is hit, rather than silently billing `0` (see [Virtual keys and enforcement](#virtual-keys-and-enforcement)). |
| `per_request_fee` | integer | `0` | Flat charge per request in MINOR units (hundredths of the abstract cost unit, the same unit as a `budget` limit), charged at admission into every chain bucket's request count (refunded on a non-2xx outcome). |

Plugins report measurements, not prices. The host records each report under the current work's
identity and computes cost from the ledger and applicable rate card. Unit names are plugin data:
adding a new measured unit does not require a provider-specific pricing branch in core.
A missing measurement is unknown; it must not be replaced with zero or a different unit.

The rate numbers are **abstract cost units**: Busbar does pure integer math and never knows what
currency they represent. Currency, symbols, and FX are display concerns owned by your dashboard.
Routing's `cheapest` strategy derives its per-member scalar from the card as
`(input_utok + output_utok) / 2`; pool members carry no cost fields.

A configured rate the card cannot hold is a BOOT refusal, not a silent unpriced cell: a `*_utok`
tier below half a nano-unit (e.g. `0.0004`) or past ~1.8e16 fails validation naming the model, the
tier and the rate —

```text
rate_card['<model>'].<tier> = <rate> micro-units per token is a rate the card cannot hold
(non-zero rates run from 0.0005 to about 1.8e16), so the class would bill as unpriced;
configure 0 to make it free, or a rate in range
```

— rather than booting and refusing on the first hit. Configure an explicit `0`, or a rate inside
the representable range.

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

The reasoning/thinking ask translates between the three protocols that model it: OpenAI `reasoning_effort` and Responses `reasoning.effort` (words), Anthropic `thinking.budget_tokens` and Gemini `thinkingConfig.thinkingBudget` (token budgets). Number to number is a straight copy; words and numbers convert through the effort table below.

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

With the flag set, an OpenAI client's `reasoning_effort: "high"` reaches this Claude lane as `thinking: {type: enabled, budget_tokens: 16384}`; a Gemini client's `thinkingBudget: 6000` reaches it as `budget_tokens: 6000`. Without the flag the request still succeeds, thinking at the backend's default level.

The effort table (word ↔ number conversion, both directions) is operator-tunable:

```yaml
limits:
  reasoning_effort_budgets:   # defaults shown; must be ascending, all > 0
    minimal: 1024
    low: 4096
    medium: 8192
    high: 16384
```

Guard rails, applied automatically: the budget is clamped to leave at least 1024 answer tokens under `max_tokens` (Anthropic requires `budget_tokens < max_tokens`), and when `max_tokens` is too small to fit any thinking the ask is dropped with a warn. Anthropic rejects `temperature`/`top_k` alongside thinking, so those knobs are omitted (warned) when a thinking ask is emitted to an Anthropic backend. Gemini's dynamic `-1` round-trips to Gemini verbatim and projects elsewhere as `medium`.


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

Optional. Exposes the operational limits below (plus `reasoning_effort_budgets`, see [Cross-protocol reasoning](#cross-protocol-reasoning-reasoning)) so operators can tune them without rebuilding. All fields default to their historical values, so omitting this block is a no-op.

```yaml
limits:
  max_inbound_concurrent: 8192    # 0 = unlimited; > 0 caps in-flight inbound and sheds excess (503)
  request_body_max_bytes: 33554432  # 32 MiB
  upstream_request_timeout_secs: 300
  tls_handshake_timeout_secs: 10
  request_body_read_timeout_secs: 30  # max gap between inbound body frames (slow-loris body defense)
  pool_max_idle_per_host: 8192   # = max_inbound_concurrent's default, by design
  pool_idle_timeout_secs: 300     # 5 min
  hard_down_cooldown_secs: 1800   # 30 min
  upstream_error_body_max_bytes: 262144  # 256 KiB
  max_honored_retry_after_secs: 86400 # 24 h
  default_max_tokens: 4096
  max_keys_per_principal: 0       # 0 = unlimited; >0 caps LIVE keys bound to one group (per-user anti-sprawl)
  max_auto_provisioned_groups: 0  # 0 = unlimited; >0 caps how many groups a mint may auto-provision
```

| Field | Type | Default | Notes |
|---|---|---|---|
| `max_inbound_concurrent` | integer | `8192` | Global inbound concurrency cap, applied outermost (before request bodies are buffered), so it is the global bound on peak request memory: worst case is this limit times `request_body_max_bytes`. A request that arrives while the cap is full is **shed**, returned a `503` with `Retry-After` immediately, rather than queued behind the cap (the layer is a `tower::limit::GlobalConcurrencyLimitLayer` wrapped in `tower::load_shed`). `0` = unlimited (no cap layer installed). **Restart-to-apply**: it is captured once in `main()` and baked into the router at process start; a config apply swaps only the `App`, never the router, so the semaphore's permit count cannot change live. `reload_to_apply` flags `limits.max_inbound_concurrent` when set. |
| `request_body_max_bytes` | integer | `33554432` | Maximum inbound request body size (bytes). Exceeding this returns a protocol-native 413. **Partially restart-to-apply, not flagged by `reload_to_apply` (a known limitation):** the inbound 413 threshold (`axum::extract::DefaultBodyLimit`) is boot-frozen the same way as `max_inbound_concurrent` above, but the coupled egress translate/buffer cap (`limits::translate_body_max_bytes()`) reads a live snapshot re-installed on every apply. A live `PUT` therefore only half-applies: **lowering** this value moves the egress cap down immediately while the inbound 413 threshold stays at the boot value, so a request body can land in the gap between the two: accepted inbound, but no longer buffer-translatable on a cross-protocol hop, breaking the "accepted implies translatable" invariant. `reload_to_apply` does not flag this field: flagging it dotted would mis-state that the whole field is stored-not-live when three of its four consumers are in fact live. The fix (make the inbound limit read the live snapshot, or otherwise pin the coupling) is not made because it touches the request path and the router layer stack. |
| `upstream_request_timeout_secs` | integer | `300` | Per-upstream-request wall-clock timeout. Applies to both the connect and the full response. **Restart-to-apply**: the upstream `reqwest::Client` is built once at boot and reused across config applies (warm connection pools are kept deliberately), so a live `PUT` changes the stored value but not the running client. `reload_to_apply` flags `limits.upstream_request_timeout_secs` when set. |
| `tls_handshake_timeout_secs` | integer | `10` | Wall-clock cap on each inbound TLS handshake; prevents slowloris / handshake-flood. Ignored when `tls:` is absent. |
| `request_body_read_timeout_secs` | integer | `30` | Maximum time allowed between inbound request-body frames before the connection is dropped. Closes the slow-loris body gap the header-read timeout does not cover. |
| `pool_max_idle_per_host` | integer | `8192` | HTTP connection pool idle connection limit per upstream host. The default equals `max_inbound_concurrent`'s default by design (each in-flight request holds at most one upstream connection); lower it if you front many distinct upstream hosts. **Restart-to-apply** (same boot-scoped `UpstreamClients` reuse as above; `reload_to_apply` flags `limits.pool_max_idle_per_host`). |
| `pool_idle_timeout_secs` | integer | `300` | How long an idle keep-alive connection stays in the upstream pool before being closed. The 300s default keeps the warm working set alive across inter-burst gaps (TCP keepalive validates idle sockets in the meantime); lower it to shed idle sockets sooner. **Restart-to-apply** (same boot-scoped `UpstreamClients` reuse; `reload_to_apply` flags `limits.pool_idle_timeout_secs`). The connect timeout (10s) and TCP keepalive (60s) baked into the same client builder are not configurable at all. |
| `hard_down_cooldown_secs` | integer | `1800` | Sticky cooldown for `auth`/`billing` breaker dispositions (hard-down). Recovering these lanes requires a successful health probe. |
| `upstream_error_body_max_bytes` | integer | `262144` | Maximum bytes buffered from a non-2xx upstream response body for error classification. |
| `max_honored_retry_after_secs` | integer | `86400` | Maximum value honored from an upstream `Retry-After` header (to prevent overflow). |
| `default_max_tokens` | integer | `4096` | Gateway-wide default injected on cross-protocol hops to Anthropic when the caller omitted `max_tokens`. Overridden by a per-model `default_max_tokens` when set. |
| `max_keys_per_principal` | integer | `0` | Anti-sprawl cap: the maximum number of **live** keys (enabled and not revoked) that may be bound to one group, the unbound bucket included. `0` = unlimited. Enforced on `POST /keys` **and** on a `PATCH /keys/{id}` rebind; over cap is a terminal `409 conflict`. |
| `max_auto_provisioned_groups` | integer | `0` | Anti-sprawl cap on the SHAPE of the limit tree: the maximum size of the runtime group set that `POST /keys` may grow by auto-provisioning (`parent:`). `0` = unlimited. Over ceiling is a terminal `409 conflict`; binding to an existing group is unaffected. |

<!-- docs-truth: `limits.datagram_line_memory_bytes` is deleted by !2658 (unmerged; the limit becomes unlimited, its former default); its row and the datagram LINE memory-credit paragraphs are removed. Dev still accepts the key until that MR lands. -->
