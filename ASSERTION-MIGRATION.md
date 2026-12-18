# LLM ordinary-test migration

## Current state (8dcc6eb3)

The sections below are a historical record. Commit `8dcc6eb3` removed the busbar dev-dependency and
archived the plugin-crate suites that admitted the dropped-in cdylib (`source_proofs.rs`,
`conformance.rs`, `both_ways.rs`, `migrate.rs` and others); none of them exists at this pin. The
plugin crate's own tests (`caller_owned.rs`, `conformance_launchers.rs`, `conformance_report.rs`,
`wire_golden.rs`) drive the statically linked `PLUGIN` and read no `BUSBAR_PLUGIN_CDYLIB`. The
built dropped-in image is exercised only by `busbar-plugin-conformance` in CI, from
`testing/conformance/cases.toml`.

## Native source proof recovery (2026-11-17)

`plane-models-plugin/tests/source_proofs.rs` executes the plane-owned sources under
`plane-models/tests/on_driver`: 31 historical projection test identities and 12
held/rewrite identities, plus 48 native refusal-render cases in one test. These
use the admitted MIN-3 image through Harness and PlanePort. Projection checks
read `PJ_*` facts and `CONVERSATION`; rewrite checks read the subsequent actual
upstream body. The declared-dialect census also names the native `bedrock-invoke`
envelope, which carries the Anthropic reasoning shape. No kernel policy is
simulated in these helpers. This change adds no dependency or SDK pin.

This is partial recovery of the sources removed by `60e8881`, not restoration
of the kernel/root proof gate. The whole-content projection test now runs here
(`hook_content_is_uncapped_and_its_size_signal_is_the_real_total`; the opt-in
cap has no 1.6.0 surface). Six access-amendment tests,
hook ordering/privacy/failure-policy tests, and root
serving/accounting/secret-source/inbound-generation proofs still require their
native core fixtures and production paths. The old refusal metadata table is
gone; native rendering does not establish its invariant or the 65 historical
recording comparisons. The remaining work is tracked by plane-models issue #11.
No build or execution result is claimed by this source change; CI must execute
the restored tests.

## Native inbound source candidate (2026-11-17)

`tests/root_context/inbound.rs` again declares the actual inbound source context.
It consumes the root's retained `ServingFixture`, opens the native LLM over the
same admitted Store, and publishes its actual listener plan. The source retains
the generation's native admission and starts workers after publication. It does
not reopen the Store, construct a substitute plane, or restore an old door ABI.

`tests/root_context/refusals.rs` restores the complete 65-row census:64 declared
cases use the real listener's sealed refusal callback; the captured unknown
OpenAI-prefix request crosses the actual router. The adopted HTTP disposition
changes only Anthropic monetary spend exhaustion to400/invalid_request_error,
Cohere monetary spend exhaustion to402, and an unconfigured prefix to404.
Historical recordings remain immutable. NoRate400 remains asserted on a declared
inference endpoint. Actual named/ad-hoc Anthropic patterns remain positive route
cases; arbitrary suffixes, bare unknown paths and misleading Anthropic headers
cannot create a claimant. These tests do not replay upstream exchanges.

This source candidate requires the coordinated core inbound ownership change
and native `PlaneFixture::served`/listener-refusal producers. SQLite staging now
uses its real native stamp, and admitted image declarations supply the grammar,
dialects and usage classes. Native physical-listener and provider/model resolver
producers remain integration prerequisites. Audit/no-dial and a genuinely
configured prefix require the complete serving cohort. The source has only been formatted;
no red, green, restored-runtime, or root-gate completion is claimed. Legacy
`links` and root-source metadata remain absent because the remaining root suites
have not yet been ported. Issue #11 remains open.

## Earlier migration record

Baseline d19e29ac319e7f9dc23e7da4a56ac25cde1bc203 (accepted b5b2129 lineage).
SDK a35493a5e74cc935ff7dcc15c1af869290da91cb, peer pins, lockfile and public/policy pins
remain unchanged. No test execution or runtime-equivalence claim accompanies this source change.

## Diagnostic assertions

The former warning subscriber is replaced by a codec-domain event layer under tests/support.
It returns explicit CodecDiagnostic values (message, path, diag, media_kind and ordered fields)
and a scoped tracing Dispatch. No generic capture class, process-global subscriber, gate,
framework registry, forwarding fake or replacement package exists. WARN and DEBUG windows
remain distinct. Rendering of each individual event preserves the original message + ordered
key=value field spelling, including the trailing separating space when fields are absent.
All existing contains/count/empty and per-event equality assertions retain their predicates.
No diagnostic golden is widened, and no warning assertion is retired.

The following source-marker counts are conserved in each consumer file (all assertions in each
file, not a claim that all of them are diagnostics). The diff records each original predicate
converted to an explicit event snapshot/iterator.

| Consumer | Before | After |
|---|---:|---:|
| `plane-models/src/codec/anthropic/tests/anthropic_hardening_tests.rs` | 377 | 377 |
| `plane-models/src/codec/anthropic/tests/field_carry_tests.rs` | 109 | 109 |
| `plane-models/src/codec/anthropic/tests/reasoning_carry_tests.rs` | 50 | 50 |
| `plane-models/src/codec/bedrock/tests/handler_tests.rs` | 16 | 16 |
| `plane-models/src/codec/bedrock/tests/identity_projection_regressions.rs` | 9 | 9 |
| `plane-models/src/codec/bedrock/tests/tests.rs` | 481 | 481 |
| `plane-models/src/codec/bedrock/tests/titan_roundtrip_regression_tests.rs` | 17 | 17 |
| `plane-models/src/codec/bedrock/tests/usage_census_tests.rs` | 29 | 29 |
| `plane-models/src/codec/cohere/tests/egress_media_regression_tests.rs` | 3 | 3 |
| `plane-models/src/codec/cohere/tests/rerank_tests.rs` | 45 | 45 |
| `plane-models/src/codec/gemini/tests/handler_tests.rs` | 86 | 86 |
| `plane-models/src/codec/openai_chat/tests/audio_format_regression_tests.rs` | 4 | 4 |
| `plane-models/src/codec/openai_chat/tests/handler_tests.rs` | 123 | 123 |
| `plane-models/src/codec/openai_chat/tests/tests.rs` | 497 | 497 |
| `plane-models/src/codec/openai_chat/tests/usage_census_tests.rs` | 12 | 12 |
| `plane-models/src/codec/openai_responses/tests/field_carry_tests.rs` | 129 | 129 |
| `plane-models/src/codec/openai_responses/tests/tests.rs` | 835 | 835 |
| `plane-models/src/codec/openai_responses/tests/usage_census_tests.rs` | 11 | 11 |
| `plane-models/src/codec/tests/drop_index_tests.rs` | 34 | 34 |
| `plane-models/src/codec/tests/drop_names_tests.rs` | 7 | 7 |
| `plane-models/src/codec/tests/drop_writer_tests.rs` | 60 | 60 |
| `plane-models/src/codec/tests/drops_tests.rs` | 55 | 55 |
| `plane-models/src/codec/tests/eventstream_tests.rs` | 124 | 124 |
| `plane-models/src/codec/tests/image_detail_warn_tests.rs` | 6 | 6 |
| `plane-models/src/codec/tests/ir_seam_tests.rs` | 200 | 200 |
| `plane-models/src/codec/tests/proto/gemini_tests.rs` | 76 | 76 |
| `plane-models/src/codec/tests/proto/max_tokens_precedence_tests.rs` | 9 | 9 |
| `plane-models/src/codec/tests/proto/response_format_matrix_tests.rs` | 38 | 38 |
| `plane-models/tests/bedrock_identity_regressions.rs` | 43 | 43 |
| `plane-models/tests/exchange_attempt.rs` | 188 | 188 |

## Actual-door conformance

`plane-models-plugin/tests/conformance.rs` called the actual LLM linked door and actual freshly
built dropped cdylib directly, requiring BUSBAR_PLUGIN_CDYLIB as an absolute existing artifact,
beside both_ways.rs and migrate.rs. All three were archived by `8dcc6eb3` (see Current state).

The pinned macro's actual LLM operations become inline first-crossing assertions, including
facts, invalid/valid validation, unopened arrival, open, READY, double-open refusal, hydrate/start,
claimed/unclaimed arrivals, kernel attempt/caller body/far-end reply, narrow answer and each more
recall, short-buffer + one replay, refusal, serve, project, driver wake, release, tick, cancel,
refresh/retire/close and post-close fault. Snapshot claims, request/response bytes, short capacity,
status, refusal, route and class census assertions remain. Resumes are observed by subtracting
them from the exact first-invocation counter; as in the original suite they are not pinned.

The eight concrete sessions are 32 explicit real-product operations with literal expected-field
assertions: Anthropic server tools, OpenAI stated total, Cohere billed units, three Bedrock
guardrail variants, OpenAI images and transcription. The generic Subject/Recorder/Fold/Act/Session
engine and runtime expectation interpreter are absent. The retained helpers only construct,
lend and inspect the plane ABI frames and buffers exercised by these tests.

Direct malformed metadata tests retain ABI +1/-1, layout xor1/zero, three Statement-mismatch
branches, all six wrong-kind loads linked/dropped, plane answer-layout refusal, and actual six-need no-table/Probe behavior. Failed READY
retains its exact plugin text and one invocation. Declared-needs/profile checks remain.

The allocation measurements use a binary-local System allocator counter for alloc/alloc_zeroed/realloc.
The host-resolution comparison remains exact. Two numeric ceilings are retired by the later root
policy recorded below; all forwarding and failed-entropy behavior remains asserted.
No payload inspection, allocator framework or new fake product is introduced.

## Framework selfchecks retired, and unresolved core mapping

- Moved-count comparator RED and injected unreported billing-class RED exercise removed framework
  bookkeeping. Positive exact crossing pins and the actual declared/reported billing-class census
  remain. Existing real-door altered-unit-count RED in both_ways.rs remains.
- Canary with no configured credentials did no work for these LLM inputs.
- Transport frame-piece, outbound wrong-field/no-field/second-token and newer-store-schema checks
  were no-ops for this kind/input. No product behavior is retired with them.
- The undeclared-need and foreign-connection generic arms formerly replaced the LLM's real
  needs with a synthetic singleton. Their source transfer is ACKed once on the real GitHub
  product: candidate abd7663be59b670c8cceabaf30475334e771c566, tree
  86a49682b4f52fbe99edd6247e73b207e4398285. `support/remaining.rs::custody::github_connections_refuse_undeclared_needs_and_other_instances`
  preserves actual-need open/close, next+u32::MAX exact UndeclaredNeed refusal, foreign READ/WRITE/CLOSE
  exact NotOwner refusal, and owner-write/close after refusals, through linked/dropped origins.
  The shared ACK also names GitHub's NoConnectionTable/Probe test, but that does not replace
  this product's declaration check: `llm_serving_requires_all_six_actual_http_needs_in_both_deliveries`
  separately retains exact linked/dropped named NoConnectionTable{needs:6}, all-six actual HTTP
  declarations and allowed Probe behavior over the actual LLM door.
  Authority: A/diet-loader-d306/transfer-packets/generic-connection-negative-transfer-ack.json,
  status SOURCE_EQUIVALENCE_ACK_FOR_THREE_ARMS_NATIVE_PENDING (doc_macro_bindings).
  This source ACK is limited to these three shared loader arms; GitHub native execution is pending,
  and it waives no per-product behavior, declaration, callback, TLS or guard assertion.

## Root composition source transfer

The request-id counter test is relocated, with all five original assertions and messages,
to the actual private production component:
`crates/busbar-kernel/src/state/request_id.rs::tests::request_id_counter_is_unique_and_monotonic_across_sequential_requests`.
Kernel owner SOURCE_PEER_ACK authorizes this relocation at
2720cb75d6fb66dcc3981373f2fac902bf101e57 (follow-up 2674c54e5c).
The production App delegates to the extracted actual seed/fetch_add(Relaxed) helper; reviewer
confirmed seed-body and assertions byte-identical. Component native proof remains pending;
this is not an all-kernel-green claim. Only the duplicated TestApp-based source test is removed.

`tests/on_driver/projection.rs::hook_content_uncapped_by_default_and_omits_whole_when_opted_in`
now isolates its actual global-limit mutations in a child of the same root test executable,
selected by the full current harness name with --exact and a function-specific environment marker.
The parent requires successful exit plus exactly one passed, zero failed and zero ignored in the
child's test summary; diagnostic failures include both stdout and stderr. The child executes
ALL original actual-composition hook/projection/default-limit/64KiB/reset assertions unchanged.
No private lock, shared test framework, fake composition or coverage skip replaces the old kit lock.
This root-only source follow-up does not change native own-crate tests; exact new-head root
qualification remains separate from the immutable c69 native evidence.

Validation: cargo fmt --all -- --check and git diff --check pass. No build ran without the
resource coordinator's lane approval. Native compilation/live execution, final SDK compatibility,
root composition transfer, GitHub host-safety native execution and reusable CI artifact production remain explicit
qualification work.

## Native qualification follow-up

The native c5dfa854 candidate built its actual library. Logic compilation found one mechanical
snapshot typo: baseline_cap.messages() had become baseline_diagnostic_texts(&cap). It now reads
`diagnostic_texts(&baseline_cap)`, preserving the original baseline-empty assertion. Two captures
with no original diagnostic assertions keep their scoped Dispatch but name the unobserved handles
`_cap`; no assertion is removed.

The existing both_ways translation-cap test used Dispatcher::new with no HostServices. The actual
DoorHost refuses entropy in that setup; cross-dialect OpenAI response synthesis uses CheckedEntropy
and answers an internal 500 while still reporting the far end's 7/3 usage. That fixture now supplies
only a direct host entropy/clock implementation for this test's dispatcher, obtaining bytes from
OS getrandom. Other host services refuse. Both actual deliveries retain the original default-cap
200/chat.completion and refreshed-64-byte-cap refusal assertions; an additional per-door counter
asserts the actual translation draws host entropy. No product logic, expected answer or cap changes.
Source causality and the corrected candidate's native result require the lane executor's rerun.

## Explicit root-policy retirement of numeric ceilings

Authority: root instruction relayed by diet_planes under KICKOFF STRICT 2/3. This change retires
ONLY the committed 107 warmed-forward maximum and 92000 large-body allocation-delta maximum,
their constants, their pass/fail comparisons and bound narration. It does not raise either bound,
add an ignore/skip, change a payload, hide an allocator observation or optimize production blindly.
Both counts remain printed as diagnostic performance observations without a numeric acceptance gate.

Old → new retained tests in tests/alloc_gate.rs:

- alloc_gate_openai_passthrough_forward → openai_same_dialect_forward_completes_successfully:
  the warm call and all four observed calls still assert status 200. Every actual forward still
  asserts a nonempty far-end body and a completed whole answer. The exact request bytes remain.
- alloc_gate_request_echo_body_materialized_once →
  small_and_4000_message_stream_requests_complete_successfully: exact one/4000-message payloads,
  both initial status-200 assertions and the measured (200,200) assertion remain. Every forward
  retains the nonempty far body and whole-answer assertion. Allocation delta remains diagnostic.
- resolving_every_dialect_by_name_allocates_nothing →
  resolving_every_dialect_by_name_adds_no_allocation_overhead: all six dialects retain exact
  resolved == direct allocation comparison. This is a relative behavioral property, not an
  arbitrary numeric ceiling.
- buffered_stream_synthesis_still_refuses_failed_entropy remains unchanged and asserts 500.

Preserved RED evidence: exact pre-diet d19e29a with the old Counting allocator measured 120,
exceeding the old 107 maximum, under the same SDK/compiler/profile and actual image hash prefix
0ff0482c. The no-kit c69 candidate also measured 120. Thus the failing ceiling predates this
migration; retirement follows the explicit policy above and is not a claimed performance fix.
The read-only proposal to avoid header/path copying remains external analysis, unimplemented.
Fresh native qualification of this exact source head is still required by the lane executor.
