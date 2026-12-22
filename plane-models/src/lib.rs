// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE LLM PLANE for busbar's `kind: plane` plugin family, on the MIN-3 plugin interface
//! (`busbar_plugin_sdk`, IF §8.6): what bytes mean for six dialects of one protocol (Anthropic
//! Messages, OpenAI Chat Completions and Responses, Gemini, Bedrock, Cohere), over the dialect codecs
//! ([`codec`]) and the sans-I/O exchange ([`exchange`]).
//!
//! A plane maps one protocol. It reports facts, wants and intents; it never routes, retries, prices,
//! authenticates, holds a credential, owns a socket or keeps state across replicas: core does. So this
//! crate holds no door, no pool walk and no lease: it reads one arrival and FORWARDs it with the wants
//! core chooses candidates by, writes one upstream request per attempt for the member core chose
//! (`Target`), classifies each answer for core's walk (ATTEMPT), relays it in the caller's dialect and
//! states the far end's usage (USAGE). The instance's own settings and their 1.5.5 conversion are
//! [`settings`] and [`migrate`]; the plugin is [`Llm`] ([`plane`]).

#![forbid(unsafe_code)]
#![doc(test(attr(forbid(unsafe_code))))]
#![deny(missing_docs)]

use codec::ir::calendar;
#[allow(
    missing_docs,
    reason = "the dialect codecs are crate-internal; their items document the wire, not an API"
)]
mod codec;
mod describe;
mod dialect;
mod discovery;
mod exchange;
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing;
mod host;
pub(crate) use sdk::log::{plane_debug, plane_warn};
mod ledger;
mod migrate;
mod narrate;
mod observations;
mod options;
mod plane;
mod pools;
mod refusal;
use codec::ir::route_record;
mod sdk;
mod settings;

pub use describe::ERRORS;
pub use plane::Llm;
pub use settings::SCHEMA as SETTINGS_SCHEMA;

// Alias first, then the 1.6-dev alias and identity this plane had before the noun rename: a
// plugins: row naming either still loads (the "sqlite,busbar-store-sqlite-plugin" pattern).
busbar_plugin_sdk::typed_plugin!(Plane, Llm, former_names: "models,llm,busbar-plane-llm");

#[cfg(test)]
#[path = "tests/codec_diagnostics.rs"]
mod codec_diagnostics;

#[cfg(test)]
#[path = "tests/common.rs"]
mod common;

#[cfg(test)]
#[path = "tests/settings_schema.rs"]
mod settings_schema_tests;

#[cfg(test)]
#[path = "tests/pools_block.rs"]
mod pools_block;

#[cfg(test)]
#[path = "tests/model_names_no_protocol.rs"]
mod model_names_no_protocol;

#[cfg(test)]
#[path = "tests/anthropic_error_marker.rs"]
mod regression_anthropic_error_marker;

#[cfg(test)]
#[path = "tests/anthropic_schema_text.rs"]
mod regression_anthropic_schema_text;

#[cfg(test)]
#[path = "tests/anthropic_stream_error_request_id.rs"]
mod regression_anthropic_stream_error_request_id;

#[cfg(test)]
#[path = "tests/anthropic_usage_recovery.rs"]
mod regression_anthropic_usage_recovery;

#[cfg(test)]
#[path = "tests/arrival_media_type.rs"]
mod regression_arrival_media_type;

#[cfg(test)]
#[path = "tests/bedrock_identity_regressions.rs"]
mod regression_bedrock_identity_regressions;

#[cfg(test)]
#[path = "tests/buffered_stream_regressions.rs"]
mod regression_buffered_stream_regressions;

#[cfg(test)]
#[path = "tests/cohere_embedding_identity.rs"]
mod regression_cohere_embedding_identity;

#[cfg(test)]
#[path = "tests/declared_protocols.rs"]
mod regression_declared_protocols;

#[cfg(test)]
#[path = "tests/exchange_arrive.rs"]
mod regression_exchange_arrive;

#[cfg(test)]
#[path = "tests/exchange_attempt.rs"]
mod regression_exchange_attempt;

#[cfg(test)]
#[path = "tests/exchange_catalog.rs"]
mod regression_exchange_catalog;

#[cfg(test)]
#[path = "tests/exchange_invoke.rs"]
mod regression_exchange_invoke;

#[cfg(test)]
#[path = "tests/exchange_multipart.rs"]
mod regression_exchange_multipart;

#[cfg(test)]
#[path = "tests/exchange_probe.rs"]
mod regression_exchange_probe;

#[cfg(test)]
#[path = "tests/exchange_refuse.rs"]
mod regression_exchange_refuse;

#[cfg(test)]
#[path = "tests/exchange_reply.rs"]
mod regression_exchange_reply;

#[cfg(test)]
#[path = "tests/exchange_shaping.rs"]
mod regression_exchange_shaping;

#[cfg(test)]
#[path = "tests/exchange_user_agent.rs"]
mod regression_exchange_user_agent;

#[cfg(test)]
#[path = "tests/exchange_webhook.rs"]
mod regression_exchange_webhook;

#[cfg(test)]
#[path = "tests/handler_contract.rs"]
mod regression_handler_contract;

#[cfg(test)]
#[path = "tests/hook_absent_projection.rs"]
mod regression_hook_absent_projection;

#[cfg(test)]
#[path = "tests/hook_max_tokens_saturation_1_5_5.rs"]
mod regression_hook_max_tokens_saturation_1_5_5;

#[cfg(test)]
#[path = "tests/hook_unknown_role_1_5_5.rs"]
mod regression_hook_unknown_role_1_5_5;

#[cfg(test)]
#[path = "tests/llm_provider_regressions.rs"]
mod regression_llm_provider_regressions;

#[cfg(test)]
#[path = "tests/passthrough_no_dom.rs"]
mod regression_passthrough_no_dom;

#[cfg(test)]
#[path = "tests/door_keeps_lent_body.rs"]
mod regression_door_keeps_lent_body;

#[cfg(test)]
#[path = "tests/provider_count_refusal.rs"]
mod regression_provider_count_refusal;

#[cfg(test)]
#[path = "tests/provider_options.rs"]
mod regression_provider_options;

#[cfg(test)]
#[path = "tests/refusal_envelopes.rs"]
mod regression_refusal_envelopes;

#[cfg(test)]
#[path = "tests/relay_decode_once.rs"]
mod regression_relay_decode_once;

#[cfg(test)]
#[path = "tests/relay_over_cap.rs"]
mod regression_relay_over_cap;

#[cfg(test)]
#[path = "tests/relay_over_cap_leaf_billing.rs"]
mod regression_relay_over_cap_leaf_billing;

#[cfg(test)]
#[path = "tests/relay_over_cap_titan.rs"]
mod regression_relay_over_cap_titan;

#[cfg(test)]
#[path = "tests/output_document.rs"]
mod regression_output_document;

#[cfg(test)]
#[path = "tests/reported_model.rs"]
mod regression_reported_model;

#[cfg(test)]
#[path = "tests/responses_regressions.rs"]
mod regression_responses_regressions;

#[cfg(test)]
#[path = "tests/transcription_format_regressions.rs"]
mod regression_transcription_format_regressions;

#[cfg(test)]
#[path = "tests/truncated_usage_regressions.rs"]
mod regression_truncated_usage_regressions;

#[cfg(test)]
#[path = "tests/whole_failure.rs"]
mod regression_whole_failure;

#[cfg(test)]
#[path = "tests/driver_private.rs"]
mod regression_driver_private;

#[cfg(test)]
#[path = "tests/refusal_statuses.rs"]
mod regression_refusal_statuses;

#[cfg(test)]
#[path = "tests/wire_cells.rs"]
mod wire_cells;

#[cfg(test)]
#[path = "tests/hotpath_request.rs"]
mod regression_hotpath_request;

#[cfg(test)]
#[path = "tests/perf_harness.rs"]
mod perf_harness;

#[cfg(test)]
#[path = "tests/dialect_matrix_36_pairs.rs"]
mod regression_dialect_matrix_36_pairs;

#[cfg(test)]
#[path = "tests/bulletproof_w1_dos.rs"]
mod regression_bulletproof_w1_dos;

#[cfg(test)]
#[path = "tests/bulletproof_w1_ingress.rs"]
mod regression_bulletproof_w1_ingress;

#[cfg(test)]
#[path = "tests/bulletproof_w1_billing_depth.rs"]
mod regression_bulletproof_w1_billing_depth;

#[cfg(test)]
#[path = "tests/bulletproof_w1_client_gone_wipe.rs"]
mod regression_bulletproof_w1_client_gone_wipe;

#[cfg(test)]
#[path = "tests/bulletproof_w2_codec_zero_dom.rs"]
mod regression_bulletproof_w2_codec_zero_dom;

#[cfg(test)]
#[path = "tests/bulletproof_w2_gemini_usage.rs"]
mod regression_bulletproof_w2_gemini_usage;

#[cfg(test)]
#[path = "tests/bulletproof_w2_path_model.rs"]
mod regression_bulletproof_w2_path_model;

#[cfg(test)]
#[path = "tests/bulletproof_w2_reply_rss_lane.rs"]
mod regression_bulletproof_w2_reply_rss_lane;

#[cfg(test)]
#[path = "tests/fix1_llm_l1_gem_bed_coh.rs"]
mod regression_fix1_llm_l1_gem_bed_coh;

#[cfg(test)]
#[path = "tests/fix1_llm_l2_openai_ui.rs"]
mod regression_fix1_llm_l2_openai_ui;

#[cfg(test)]
#[path = "tests/fix1_llm_l3_ir_registry.rs"]
mod regression_fix1_llm_l3_ir_registry;

#[cfg(test)]
#[path = "tests/fix1_llm_l4_exchange_plane_sdk.rs"]
mod regression_fix1_llm_l4_exchange_plane_sdk;

#[cfg(test)]
#[path = "tests/fix1_llm_l6_scripts_cfg.rs"]
mod regression_fix1_llm_l6_scripts_cfg;
