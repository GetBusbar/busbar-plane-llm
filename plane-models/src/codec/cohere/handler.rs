// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cohere `RequestHandler` + cells. Embeddings via `/v2/embed`.

use super::{
    BINARY, EMBEDDINGS, EMBEDDING_TYPES, FLOAT, INPUT_TYPE, INT8, MAX_TOKENS_PER_DOC,
    OUTPUT_DIMENSION, TEXTS, TRUNCATE, UBINARY, UINT8, VENDOR_NAME,
};
use crate::codec::cells::{CodecError, IngressReject, RequestHandler};
use crate::codec::cells::{EgressCtx, WireBody};
use crate::codec::ir::embeddings::{
    EmbInput, EmbeddingItem, EmbeddingsOrigin, EmbeddingsReq, EmbeddingsResp, EncFmt, VectorData,
};
use crate::codec::keys;
use crate::codec::leaf_codec::LeafCodec;
use crate::codec::protocol::IrError;
use crate::codec::wire::{self, Obj};
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::bounded::SlabBytes;
use bytes::Bytes;

/// Endpoint paths, on both the egress side (`upstream_path`) and the ingress match
/// (`resolve_operation`), single-sourced so they cannot drift.
const PATH_CHAT: &str = "/v2/chat";
const PATH_EMBED: &str = "/v2/embed";
const PATH_RERANK: &str = "/v2/rerank";

pub struct CohereRequestHandler;
/// This protocol's own chat instance; remove it and the registry arm and chat 404s via the
/// standard no-handler path.
static CHAT: super::super::chat_handle::ChatOperation =
    super::super::chat_handle::ChatOperation(VENDOR_NAME);
static EMB: CohereEmbeddings = CohereEmbeddings;
static RERANK: CohereRerank = CohereRerank;

/// Cohere's row of the support matrix, as data. A verb absent from it is the standard no-handler
/// 404: Cohere has no moderation/image/audio surface, and no other verb is one this dialect speaks.
static CELLS: &[crate::codec::cells::Cell] = &[
    (OpVerb::CHAT, &CHAT),
    (OpVerb::EMBEDDINGS, &EMB),
    (OpVerb::RERANK, &RERANK),
];

/// The egress half of the path constants above; `resolve_operation` reads the same ones inbound.
static PATHS: &[(OpVerb, &str)] = &[
    (OpVerb::CHAT, PATH_CHAT),
    (OpVerb::RERANK, PATH_RERANK),
    (OpVerb::EMBEDDINGS, PATH_EMBED),
];

impl RequestHandler for CohereRequestHandler {
    dialect_identity!(VENDOR_NAME);
    fn write_upstream_path(&self, ctx: &EgressCtx, out: &mut String) {
        out.push_str(crate::codec::framework::path_of(PATHS, ctx.operation).unwrap_or(PATH_EMBED));
    }
    fn resolve_operation(&self, path: &str, _body: &[u8]) -> Option<OpVerb> {
        if path.ends_with(PATH_CHAT) {
            Some(OpVerb::CHAT)
        } else if path.ends_with(PATH_EMBED) {
            Some(OpVerb::EMBEDDINGS)
        } else if path.ends_with(PATH_RERANK) {
            Some(OpVerb::RERANK)
        } else {
            None
        }
    }
}

/// Cohere `embedding_types` name for an IR encoding, 1:1 with Cohere v2's six, so a requested
/// encoding is served natively, not downgraded to float.
fn cohere_embedding_type(f: &EncFmt) -> &'static str {
    match f {
        EncFmt::Float => FLOAT,
        EncFmt::Base64 => keys::BASE64,
        EncFmt::Int8 => INT8,
        EncFmt::Uint8 => UINT8,
        EncFmt::Binary => BINARY,
        EncFmt::Ubinary => UBINARY,
    }
}

/// Every IR encoding Cohere's `/v2/embed` supports, for iterating the response keys.
const ALL_ENCODINGS: [EncFmt; 6] = [
    EncFmt::Float,
    EncFmt::Base64,
    EncFmt::Int8,
    EncFmt::Uint8,
    EncFmt::Binary,
    EncFmt::Ubinary,
];

/// Inverse of [`cohere_embedding_type`]: the full 1:1 map (not only base64), so an `int8`/`uint8`/
/// `binary`/`ubinary` ask is not collapsed to float on read.
fn cohere_encoding_format(s: &str) -> Option<EncFmt> {
    ALL_ENCODINGS
        .into_iter()
        .find(|format| cohere_embedding_type(format) == s)
}

/// Cohere v2 embeddings (`/v2/embed`). Models v3 and newer require `input_type`. The writer uses
/// a document role when none was provided.
struct CohereEmbeddings;

leaf_op! {
    CohereEmbeddings: super::VENDOR_NAME,
    EmbeddingsReqHandle = read_embeddings_request,
    EmbeddingsRespHandle = read_embeddings_response;
    // Token-metered: buffer the same-protocol non-stream 2xx body so the default `extract_usage`
    // reads `usage` and bills the key's TPM/spend.
    fn taps_usage(&self) -> bool {
        true
    }
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault>
    {
        let value =
            wire::document(body).map_err(|_| crate::codec::cells::UsageTapFault::Decode)?;
        Ok(read_embeddings_usage(value))
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value = wire::document(body).ok()?;
        read_embeddings_usage(value).map(busbar_plugin_sdk::billing::Billing::Tokens)
    }

}

/// IR to Cohere v2 embed request wire ([`CohereEmbeddings::write_request`]).
pub fn write_embeddings_request(r: &EmbeddingsReq) -> Bytes {
    let EmbInput::Text(texts) = &r.input;
    let input_type = r.cohere_input_type().unwrap_or("search_document");
    wire::stage::request_bytes(|out| {
        let mut body = Obj::open(out);
        if let Some(mut types) = body.arr(EMBEDDING_TYPES) {
            if r.encoding_formats.is_empty() {
                types.str(FLOAT);
            } else {
                for enc in &r.encoding_formats {
                    types.str(cohere_embedding_type(enc));
                }
            }
            types.close();
        }
        body.str(INPUT_TYPE, input_type);
        body.str(keys::MODEL, &r.model);
        if let Some(d) = r.dimensions {
            body.u64(OUTPUT_DIMENSION, u64::from(d));
        }
        if let Some(mut arr) = body.arr(TEXTS) {
            for text in texts {
                arr.str(text);
            }
            arr.close();
        }
        if let Some(t) = &r.truncate {
            body.str(TRUNCATE, t);
        }
        body.close();
    })
}

/// A Cohere caller's embed answer always names its `id` (`EmbedByTypeResponse` requires it): where
/// the far end named none (another dialect's answer), one is minted as Cohere's own ids are, a
/// UUIDv4 from the host's entropy. Returns `Ok(None)` when the far end supplied an id and an
/// error when the host cannot supply entropy for a required id.
pub(crate) fn embeddings_response_with_id(
    host: &dyn crate::codec::cells::CodecHost,
    r: &EmbeddingsResp,
) -> Result<Option<EmbeddingsResp>, IrError> {
    if r.id.is_some() {
        return Ok(None);
    }
    let id = super::synthesize_cohere_id(host)?;
    let mut filled = r.clone();
    filled.id = Some(id);
    Ok(Some(filled))
}

/// IR to Cohere v2 embed response wire ([`CohereEmbeddings::write_response`]).
pub fn write_embeddings_response(r: &EmbeddingsResp) -> WireBody {
    let mut by_enc: std::collections::BTreeMap<&'static str, Vec<(usize, &VectorData)>> =
        std::collections::BTreeMap::new();
    for item in &r.embeddings {
        if item.vectors.is_empty() {
            return WireBody::json(SlabBytes::default());
        }
        for (enc, vd) in &item.vectors {
            by_enc
                .entry(cohere_embedding_type(enc))
                .or_default()
                .push((item.index, vd));
        }
    }
    let count = by_enc.values().next().map_or(0, Vec::len);
    for vals in by_enc.values_mut() {
        vals.sort_by_key(|(index, _)| *index);
        if vals.len() != count
            || vals
                .iter()
                .enumerate()
                .any(|(position, (index, _))| *index != position)
        {
            return WireBody::json(SlabBytes::default());
        }
    }

    WireBody::json(wire::stage::answer_slab(|out| {
        let mut body = Obj::open(out);
        if let Some(mut emb) = body.obj(EMBEDDINGS) {
            if by_enc.is_empty() {
                if let Some(arr) = emb.arr(FLOAT) {
                    arr.close();
                }
            } else {
                for (name, vals) in &by_enc {
                    if let Some(mut vectors) = emb.arr(name) {
                        for (_, vd) in vals {
                            match vd {
                                VectorData::Float(v) => {
                                    crate::codec::json::legacy::write_into(vectors.item(), v);
                                }
                                VectorData::Base64(s) => vectors.str(s),
                                VectorData::Int(v) => {
                                    let mut ints = vectors.arr();
                                    for &n in v {
                                        wire::put_i64(ints.item(), i64::from(n));
                                    }
                                    ints.close();
                                }
                            }
                        }
                        vectors.close();
                    }
                }
            }
            emb.close();
        }
        if let Some(id) = &r.id {
            body.str(keys::ID, id);
        }
        if let Some(u) = &r.usage {
            if let Some(mut meta) = body.obj(keys::META) {
                if let Some(mut billed) = meta.obj(keys::BILLED_UNITS) {
                    billed.num(
                        keys::INPUT_TOKENS,
                        crate::codec::usage_count::wire_token_count_out(u, "input", u.input),
                    );
                    billed.close();
                }
                meta.close();
            }
        }
        body.str("response_type", "embeddings_by_type");
        if let Some(texts) = &r.input_echo {
            if let Some(mut arr) = body.arr(TEXTS) {
                for text in texts {
                    arr.str(text);
                }
                arr.close();
            }
        }
        body.close();
        true
    }))
}

/// Cohere v2 rerank (`/v2/rerank`): `{model, query, documents[], top_n?}` to `{results: [{index,
/// relevance_score}], meta.billed_units.search_units}`.
struct CohereRerank;

leaf_op! {
    CohereRerank: super::VENDOR_NAME,
    RerankReqHandle = read_rerank_request,
    RerankRespHandle = read_rerank_response;
    // Search-unit metered: buffer the same-protocol non-stream 2xx body so the tap reads
    // `meta.billed_units.search_units` onto both books, as the cross-protocol path does;
    // a verbatim relay kept no copy, so the units reached neither.
    fn taps_usage(&self) -> bool {
        true
    }
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault>
    {
        crate::codec::rerank_wire::extract_usage(body, super::VENDOR_NAME)
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value = wire::document(body).ok()?;
        crate::codec::ir::rerank::RerankResp {
            search_units: crate::codec::rerank_wire::read_search_units(value, super::VENDOR_NAME),
            exact_usage: crate::codec::rerank_wire::exact_usage(value, super::VENDOR_NAME),
            ..Default::default()
        }.billing()
    }

}

/// IR to Cohere v2 rerank request wire ([`CohereRerank::write_request`]).
pub fn write_rerank_request(r: &crate::codec::ir::rerank::RerankReq) -> Bytes {
    wire::stage::request_bytes(|out| {
        let mut body = Obj::open(out);
        if let Some(mut docs) = body.arr(keys::DOCUMENTS) {
            for doc in &r.documents {
                docs.str(doc);
            }
            docs.close();
        }
        if let Some(m) = r.max_tokens_per_doc {
            body.u64(MAX_TOKENS_PER_DOC, u64::from(m));
        }
        body.str(keys::MODEL, &r.model);
        body.str(keys::QUERY, &r.query);
        if let Some(rd) = r.return_documents {
            body.bool(keys::RETURN_DOCUMENTS, rd);
        }
        if let Some(n) = r.top_n {
            body.u64(keys::TOP_N, u64::from(n));
        }
        body.close();
    })
}

/// IR to Cohere v2 rerank response wire ([`CohereRerank::write_response`]).
pub fn write_rerank_response(r: &crate::codec::ir::rerank::RerankResp) -> WireBody {
    WireBody::json(wire::stage::answer_slab(|out| {
        let mut body = Obj::open(out);
        if let Some(id) = &r.id {
            body.str(keys::ID, id);
        }
        let exact = r
            .exact_usage
            .as_ref()
            .and_then(|u| u.exact_counts.as_ref())
            .and_then(|e| e.get(crate::codec::ir::rerank::SEARCH_UNITS_CLASS));
        if exact.is_some() || r.search_units.is_some() {
            if let Some(mut meta) = body.obj(keys::META) {
                if let Some(mut billed) = meta.obj(keys::BILLED_UNITS) {
                    if let Some(&count) = exact {
                        billed.num(keys::SEARCH_UNITS, wire::NumOut::Count(count));
                    } else if let Some(su) = r.search_units {
                        billed.u64(keys::SEARCH_UNITS, su);
                    }
                    billed.close();
                }
                meta.close();
            }
        }
        if let Some(mut results) = body.arr(keys::RESULTS) {
            for x in &r.results {
                let mut row = results.obj();
                if let Some(doc) = &x.document {
                    if let Some(mut d) = row.obj(keys::DOCUMENT) {
                        d.str(keys::TEXT, doc);
                        d.close();
                    }
                }
                row.u64(keys::INDEX, u64::try_from(x.index).unwrap_or(u64::MAX));
                row.f64(keys::RELEVANCE_SCORE, x.relevance_score);
                row.close();
            }
            results.close();
        }
        body.close();
        true
    }))
}

#[cfg(test)]
#[path = "tests/rerank_tests.rs"]
mod rerank_tests;

/// Wire to concrete `EmbeddingsReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::embeddings::EmbeddingsReq, IngressReject> {
    let wire: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let texts = wire
        .get(TEXTS)
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| IngressReject::BadRequest("embed request requires `texts`".into()))?
        .iter()
        .map(|text| {
            text.as_str().map(str::to_string).ok_or_else(|| {
                IngressReject::BadRequest("embed texts entries must be strings".into())
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if texts.is_empty() {
        return Err(IngressReject::BadRequest(
            "embed request requires `texts`".into(),
        ));
    }
    let types = wire.get(EMBEDDING_TYPES);
    // Retain the existing reader defaults and remember invalid explicit encodings for the egress
    // representability check.
    let mut invalid_encoding = types.is_some_and(|value| !value.is_array());
    let encoding_formats = types
        .and_then(serde_json::Value::as_array)
        .map(|types| {
            types
                .iter()
                .filter_map(|value| {
                    let Some(name) = value.as_str() else {
                        invalid_encoding = true;
                        return None;
                    };
                    Some(cohere_encoding_format(name).unwrap_or_else(|| {
                        invalid_encoding = true;
                        EncFmt::Float
                    }))
                })
                .collect()
        })
        .unwrap_or_else(|| vec![EncFmt::Float]);
    Ok(crate::codec::ir::embeddings::EmbeddingsReq {
        model: wire
            .get(keys::MODEL)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        input: EmbInput::Text(texts),
        input_type: wire
            .get(INPUT_TYPE)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        dimensions: wire
            .get(OUTPUT_DIMENSION)
            .and_then(serde_json::Value::as_u64)
            .and_then(|d| u32::try_from(d).ok()),
        truncate: wire
            .get(TRUNCATE)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        encoding_formats,
        origin: EmbeddingsOrigin::Cohere { invalid_encoding },
        ..Default::default()
    })
}

fn read_embeddings_usage<'a, J: wire::Json<'a>>(
    value: J,
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    crate::codec::usage_count::token_usage(
        super::VENDOR_NAME,
        value
            .member(keys::META)
            .and_then(|m| m.member(keys::BILLED_UNITS)),
        &[(
            keys::INPUT_TOKENS,
            crate::codec::ir::open_class::INPUT_CLASS,
        )],
    )
}

/// Wire to concrete `EmbeddingsResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_response(
    wire: &[u8],
) -> Result<crate::codec::ir::embeddings::EmbeddingsResp, CodecError> {
    let v: serde_json::Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;

    let malformed = || CodecError::Malformed("invalid Cohere embedding vector".into());
    let emb = v
        .get(EMBEDDINGS)
        .and_then(serde_json::Value::as_object)
        .ok_or_else(malformed)?;
    let arrays: Vec<(EncFmt, &Vec<serde_json::Value>)> = ALL_ENCODINGS
        .iter()
        .filter_map(|&e| emb.get(cohere_embedding_type(&e)).map(|value| (e, value)))
        .map(|(encoding, value)| {
            value
                .as_array()
                .map(|array| (encoding, array))
                .ok_or_else(malformed)
        })
        .collect::<Result<_, _>>()?;
    if arrays.is_empty() {
        return Err(malformed());
    }
    let count = arrays.iter().map(|(_, a)| a.len()).max().unwrap_or(0);
    let embeddings: Vec<EmbeddingItem> = (0..count)
        .map(|idx| {
            let mut item = EmbeddingItem {
                index: idx,
                ..Default::default()
            };
            for (enc, arr) in &arrays {
                let cell = arr.get(idx).ok_or_else(malformed)?;
                let vd = match enc {
                    EncFmt::Float => VectorData::Float(
                        cell.as_array()
                            .ok_or_else(malformed)?
                            .iter()
                            .map(|value| {
                                let number = value.as_f64().ok_or_else(malformed)? as f32;
                                number.is_finite().then_some(number).ok_or_else(malformed)
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                    EncFmt::Base64 => {
                        VectorData::Base64(cell.as_str().ok_or_else(malformed)?.to_string())
                    }

                    EncFmt::Uint8 | EncFmt::Ubinary => VectorData::Int(
                        cell.as_array()
                            .ok_or_else(malformed)?
                            .iter()
                            .map(|value| {
                                value
                                    .as_i64()
                                    .and_then(|number| u8::try_from(number).ok())
                                    .map(i32::from)
                                    .ok_or_else(malformed)
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                    EncFmt::Int8 | EncFmt::Binary => VectorData::Int(
                        cell.as_array()
                            .ok_or_else(malformed)?
                            .iter()
                            .map(|value| {
                                value
                                    .as_i64()
                                    .and_then(|number| i8::try_from(number).ok())
                                    .map(i32::from)
                                    .ok_or_else(malformed)
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                };
                item.vectors.insert(*enc, vd);
            }
            Ok(item)
        })
        .collect::<Result<_, CodecError>>()?;

    let usage = read_embeddings_usage(&v);
    Ok(EmbeddingsResp {
        id: v
            .get(keys::ID)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        embeddings,
        usage,
        ..Default::default()
    })
}

/// Wire to concrete `RerankReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_rerank_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::rerank::RerankReq, IngressReject> {
    let wire: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let query = wire
        .get(keys::QUERY)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut documents = Vec::new();
    crate::codec::rerank_wire::read_documents(wire.get(keys::DOCUMENTS), &mut documents)
        .map_err(|message| IngressReject::BadRequest(message.into()))?;
    if query.is_empty() || documents.is_empty() {
        return Err(IngressReject::BadRequest(
            "rerank request requires `query` and `documents`".into(),
        ));
    }
    Ok(crate::codec::ir::rerank::RerankReq {
        model: wire
            .get(keys::MODEL)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        query,
        documents,
        top_n: wire
            .get(keys::TOP_N)
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        max_tokens_per_doc: wire
            .get(MAX_TOKENS_PER_DOC)
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        return_documents: wire
            .get(keys::RETURN_DOCUMENTS)
            .and_then(serde_json::Value::as_bool),
        ..Default::default()
    })
}

/// Wire to concrete `RerankResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_rerank_response(
    wire: &[u8],
) -> Result<crate::codec::ir::rerank::RerankResp, CodecError> {
    let v: serde_json::Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;
    let mut results = Vec::new();
    crate::codec::rerank_wire::read_results(v.get(keys::RESULTS), &mut results)
        .map_err(|message| CodecError::Malformed(message.into()))?;
    Ok(crate::codec::ir::rerank::RerankResp {
        id: v
            .get(keys::ID)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        results,

        search_units: crate::codec::rerank_wire::read_search_units(&v, super::VENDOR_NAME),
        exact_usage: crate::codec::rerank_wire::exact_usage(&v, super::VENDOR_NAME),
        ..Default::default()
    })
}

/// This dialect's row of the leaf-op `(operation, protocol)` dispatch, carried on `super::ENTRY`.
pub(crate) const LEAF: crate::codec::leaf_codec::LeafCodecs =
    crate::codec::leaf_codec::LeafCodecs {
        embeddings: Some(LeafCodec {
            write_request: write_embeddings_request,
            write_response: write_embeddings_response,
            #[cfg(test)]
            read_request: read_embeddings_request,
            #[cfg(test)]
            read_response: read_embeddings_response,
        }),
        rerank: Some(LeafCodec {
            write_request: write_rerank_request,
            write_response: write_rerank_response,
            #[cfg(test)]
            read_request: read_rerank_request,
            #[cfg(test)]
            read_response: read_rerank_response,
        }),
        ..crate::codec::leaf_codec::LeafCodecs::NONE
    };

#[cfg(test)]
#[path = "tests/embedding_shape_billing_tests.rs"]
mod embedding_shape_billing_tests;
