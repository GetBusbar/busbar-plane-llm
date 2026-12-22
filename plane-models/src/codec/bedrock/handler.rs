// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Bedrock `RequestHandler` + cells. Embeddings first (Titan, via InvokeModel).

// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

use crate::codec::cells::{CodecError, IngressReject, RequestHandler};
use crate::codec::cells::{EgressCtx, WireBody};
use crate::codec::ir::embeddings::{
    EmbInput, EmbeddingItem, EmbeddingsReq, EmbeddingsResp, EncFmt, VectorData,
};
use crate::codec::keys;
use crate::codec::leaf_codec::LeafCodec;
use crate::codec::wire::{Json, Kind, Obj, Raw};
use crate::sdk::operation::OpVerb;
use bytes::Bytes;

pub struct BedrockRequestHandler;
/// This protocol's own chat instance; remove it and the registry arm and chat 404s via the
/// standard no-handler path.
static CHAT: super::super::chat_handle::ChatOperation =
    super::super::chat_handle::ChatOperation(super::VENDOR_NAME);
static EMB: BedrockEmbeddings = BedrockEmbeddings;
static IMG: BedrockImage = BedrockImage;
static RERANK: BedrockRerank = BedrockRerank;

/// Bedrock's row of the support matrix, as data. A verb absent from it is a genuine gap (the
/// standard no-handler 404).
static CELLS: &[crate::codec::cells::Cell] = &[
    (OpVerb::CHAT, &CHAT),
    (OpVerb::EMBEDDINGS, &EMB),
    (OpVerb::IMAGE, &IMG),
    (OpVerb::RERANK, &RERANK),
];

pub(crate) const INVOKE_MEMBERS: [&str; 4] = [
    keys::QUERY,
    keys::DOCUMENTS,
    super::TEXT_TO_IMAGE_PARAMS,
    super::INPUT_TEXT,
];

/// Classify by root member presence. The selected leaf reader validates the member values.
pub(crate) fn invoke_operation([query, documents, image, input]: [bool; 4]) -> Option<OpVerb> {
    if query && documents {
        Some(OpVerb::RERANK)
    } else if image {
        Some(OpVerb::IMAGE)
    } else if input {
        Some(OpVerb::EMBEDDINGS)
    } else {
        None
    }
}

impl RequestHandler for BedrockRequestHandler {
    dialect_identity!(super::VENDOR_NAME);
    fn write_upstream_path(&self, ctx: &EgressCtx, out: &mut String) {
        out.push_str("/model/");
        out.push_str(ctx.model);
        out.push_str(if ctx.operation != OpVerb::CHAT {
            "/invoke"
        } else if ctx.stream {
            "/converse-stream"
        } else {
            "/converse"
        });
    }
    fn resolve_operation(&self, path: &str, body: &[u8]) -> Option<OpVerb> {
        if path.ends_with("/converse") || path.ends_with("/converse-stream") {
            return Some(OpVerb::CHAT);
        }
        if path.ends_with("/invoke") && self.path_model(path).is_some() {
            let document = crate::codec::wire::document(body).ok()?;
            return invoke_operation(document.pick(INVOKE_MEMBERS).map(|value| value.is_some()));
        }
        None
    }
    /// The model where it lies, so arrival percent-decodes directly into its owned model.
    fn path_model<'p>(&self, path: &'p str) -> Option<&'p str> {
        let rest = path.strip_prefix("/model/")?;
        let (model, _verb) = rest.rsplit_once('/')?;
        (!model.is_empty()).then_some(model)
    }
}

/// Validate with the original serde reader (including its error text and recursion refusal),
/// without retaining a tree. Raw then reads only the members the operation owns.
struct InvokeValue;

impl<'de> serde::Deserialize<'de> for InvokeValue {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = InvokeValue;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("any valid JSON value")
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<InvokeValue, E> {
                Ok(InvokeValue)
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<InvokeValue, E> {
                Ok(InvokeValue)
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<InvokeValue, E> {
                Ok(InvokeValue)
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<InvokeValue, E> {
                Ok(InvokeValue)
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<InvokeValue, E> {
                Ok(InvokeValue)
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<InvokeValue, E> {
                Ok(InvokeValue)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<InvokeValue, A::Error> {
                while seq.next_element::<InvokeValue>()?.is_some() {}
                Ok(InvokeValue)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<InvokeValue, A::Error> {
                while map.next_key::<InvokeValue>()?.is_some() {
                    map.next_value::<InvokeValue>()?;
                }
                Ok(InvokeValue)
            }
        }
        de.deserialize_any(Visitor)
    }
}

fn invoke_document(body: &[u8]) -> Result<Raw<'_>, serde_json::Error> {
    serde_json::from_slice::<InvokeValue>(body)?;
    Ok(Raw::new(body.trim_ascii()))
}

/// Billing previously used the bounded legacy parser, which lifts serde's recursion limit inside
/// the plane's depth bound. Keep that acceptance and its empty-input refusal past the bound.
fn billing_document(body: &[u8]) -> Result<Raw<'_>, serde_json::Error> {
    if busbar_plugin_sdk::json::exceeds_max_depth(body, crate::codec::json::MAX_JSON_DEPTH) {
        return invoke_document(b"");
    }
    let mut de = serde_json::Deserializer::from_slice(body);
    de.disable_recursion_limit();
    <InvokeValue as serde::Deserialize>::deserialize(&mut de)?;
    de.end()?;
    Ok(Raw::new(body.trim_ascii()))
}

/// Amazon Titan Image Generator via `/model/{id}/invoke`: prompt in, `images[]` (b64) out. The model
/// rides the path; routing fills the IR's `model` (`IrReq::set_model`).
struct BedrockImage;

leaf_op! {
    BedrockImage: super::VENDOR_NAME,
    ImageReqHandle = read_image_request,
    ImageRespHandle = read_image_response;
    // Buffer the same-protocol non-stream 2xx body so the default `extract_usage` runs the op's
    // reader and bills once. Titan/SDXL are per-image with no token usage, so the tap bills 0 tokens
    // and the per-image cost basis on the cross-protocol seam carries the charge.
    fn taps_usage(&self) -> bool {
        true
    }
}

/// A request or answer member the InvokeModel writers do not send, dropped with a warn (the one
/// drop path, `codec::drops`).
fn invoke_drop(name: &'static str) {
    crate::codec::drops::writer_drop!(
        crate::codec::drops::member(name),
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        [member = name,],
        "Bedrock InvokeModel: dropping `{name}`, a member v1.5.5 never sent on this operation \
         (it is not carried)"
    );
}

/// IR to Titan image request wire ([`BedrockImage::write_request`]): `taskType`, prompt `text` and
/// `numberOfImages` only.
pub fn write_image_request(r: &crate::codec::ir::image::ImageReq) -> Bytes {
    for (name, present) in [
        ("negative_prompt", r.negative_prompt.is_some()),
        (keys::SEED, r.seed.is_some()),
        ("guidance_scale", r.guidance_scale.is_some()),
        ("size", r.size.is_some()),
        (keys::QUALITY, r.quality.is_some()),
    ] {
        if present {
            invoke_drop(name);
        }
    }
    crate::codec::wire::stage::request_bytes(|out| {
        let mut body = Obj::open(out);
        if let Some(mut cfg) = body.obj("imageGenerationConfig") {
            cfg.u64("numberOfImages", u64::from(r.n.unwrap_or(1)));
            cfg.close();
        }
        body.str("taskType", "TEXT_IMAGE");
        if let Some(mut params) = body.obj("textToImageParams") {
            params.str(keys::TEXT, r.prompt.as_deref().unwrap_or(""));
            params.close();
        }
        body.close();
    })
}

/// IR to Titan image response wire ([`BedrockImage::write_response`]).
pub fn write_image_response(r: &crate::codec::ir::image::ImageResp) -> WireBody {
    for image in &r.images {
        if image.b64.is_none() && image.url.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::member("ir.images[].url"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [path = "ir.images[].url",],
                "Bedrock image response: dropping ir.images[].url because Titan requires base64; \
                 native image source metadata is unavailable"
            );
        }
    }
    WireBody::json(crate::codec::wire::stage::answer_slab(|out| {
        let mut body = Obj::open(out);
        if let Some(mut images) = body.arr(super::IMAGES) {
            for image in &r.images {
                if let Some(b64) = image.b64.as_deref() {
                    images.str(b64);
                }
            }
            images.close();
        }
        body.close();
        true
    }))
}

/// Amazon Titan Embeddings via `/model/{id}/invoke`: `inputText` (+ v2 dims/normalize). The model
/// rides the path; routing fills it via `IrReq::set_model`.
struct BedrockEmbeddings;

leaf_op! {
    BedrockEmbeddings: super::VENDOR_NAME,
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
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault> {
        let value = billing_document(body)
            .map_err(|_| crate::codec::cells::UsageTapFault::Decode)?;
        Ok(read_embeddings_usage(value))
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value = billing_document(body).ok()?;
        read_embeddings_usage(value).map(busbar_plugin_sdk::billing::Billing::Tokens)
    }

}

/// IR to Titan embeddings request wire ([`BedrockEmbeddings::write_request`]).
pub fn write_embeddings_request(r: &EmbeddingsReq) -> Bytes {
    let EmbInput::Text(v) = &r.input;
    let [text] = v.as_slice() else {
        return Bytes::new();
    };
    if r.normalize.is_some() {
        invoke_drop(super::NORMALIZE);
    }
    crate::codec::wire::stage::request_bytes(|out| {
        let mut body = Obj::open(out);
        if let Some(d) = r.dimensions {
            body.u64(keys::DIMENSIONS, u64::from(d));
        }
        body.str(super::INPUT_TEXT, text);
        body.close();
    })
}

/// IR to Titan embeddings response wire ([`BedrockEmbeddings::write_response`]).
pub fn write_embeddings_response(r: &EmbeddingsResp) -> WireBody {
    let floats: &[f32] = r
        .embeddings
        .first()
        .and_then(|item| match item.vectors.get(&EncFmt::Float) {
            Some(VectorData::Float(v)) => Some(v.as_slice()),
            _ => None,
        })
        .unwrap_or_default();
    WireBody::json(crate::codec::wire::stage::answer_slab(|out| {
        let mut body = Obj::open(out);
        if let Some(slot) = body.key(keys::EMBEDDING) {
            crate::codec::json::legacy::write_into(slot, floats);
        }
        if let Some(u) = &r.usage {
            body.num(
                super::INPUT_TEXT_TOKEN_COUNT,
                crate::codec::usage_count::wire_token_count_out(u, "input", u.input),
            );
        }
        body.close();
        true
    }))
}
/// Bedrock rerank models (`cohere.rerank-*`, `amazon.rerank-*`) via `/model/{id}/invoke`:
struct BedrockRerank;

leaf_op! {
    BedrockRerank: super::VENDOR_NAME,
    RerankReqHandle = read_rerank_request,
    RerankRespHandle = read_rerank_response;
    // Search-unit metered like the Cohere cell: buffer the same-protocol non-stream 2xx body so the
    // tap reads the `meta.billed_units.search_units` it billed.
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
        let value = billing_document(body).map_err(|_| crate::codec::cells::UsageTapFault::Decode)?;
        Ok(crate::codec::rerank_wire::read_usage(value, super::VENDOR_NAME))
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value = billing_document(body).ok()?;
        let search_units = crate::codec::rerank_wire::read_search_units(value, super::VENDOR_NAME);
        if let Some(usage) = crate::codec::rerank_wire::exact_usage(value, super::VENDOR_NAME) {
            return Some(busbar_plugin_sdk::billing::Billing::Tokens(usage));
        }
        Some(match search_units {
            Some(count) => busbar_plugin_sdk::billing::Billing::Counted {
                class: String::from(crate::codec::ir::rerank::SEARCH_UNITS_CLASS),
                count,
            },
            None => busbar_plugin_sdk::billing::Billing::Flat,
        })
    }

}

/// IR to rerank request wire ([`BedrockRerank::write_request`]).
pub fn write_rerank_request(r: &crate::codec::ir::rerank::RerankReq) -> Bytes {
    if r.return_documents.is_some() {
        invoke_drop(keys::RETURN_DOCUMENTS);
    }
    crate::codec::wire::stage::request_bytes(|out| {
        let mut body = Obj::open(out);
        body.u64("api_version", 2);
        if let Some(mut docs) = body.arr(keys::DOCUMENTS) {
            for doc in &r.documents {
                docs.str(doc);
            }
            docs.close();
        }
        body.str(keys::QUERY, &r.query);
        if let Some(n) = r.top_n {
            body.u64(keys::TOP_N, u64::from(n));
        }
        body.close();
    })
}

/// IR to rerank response wire ([`BedrockRerank::write_response`]).
pub fn write_rerank_response(r: &crate::codec::ir::rerank::RerankResp) -> WireBody {
    if r.results.iter().any(|x| x.document.is_some()) {
        invoke_drop(keys::DOCUMENT);
    }
    WireBody::json(crate::codec::wire::stage::answer_slab(|out| {
        let mut body = Obj::open(out);
        if let Some(id) = r.id.as_deref() {
            body.str(keys::ID, id);
        }
        if let Some(mut results) = body.arr(keys::RESULTS) {
            for x in &r.results {
                let mut row = results.obj();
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
#[path = "tests/handler_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/titan_roundtrip_regression_tests.rs"]
mod titan_roundtrip_regression_tests;

/// Wire to concrete `ImageReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch so
/// neither needs a downcast.
pub fn read_image_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::image::ImageReq, IngressReject> {
    let wire = invoke_document(body)
        .map_err(|e| IngressReject::BadRequest(crate::codec::cold::refusal(&e)))?;
    let [params, config] = wire.pick([super::TEXT_TO_IMAGE_PARAMS, super::IMAGE_GENERATION_CONFIG]);
    let [prompt, negative_prompt] =
        params.map_or([None; 2], |p| p.pick([keys::TEXT, super::NEGATIVE_TEXT]));
    let [n, seed, guidance_scale, width, height, quality] = config.map_or([None; 6], |c| {
        c.pick([
            super::NUMBER_OF_IMAGES,
            keys::SEED,
            super::CFG_SCALE,
            super::WIDTH,
            super::HEIGHT,
            keys::QUALITY,
        ])
    });
    Ok(crate::codec::ir::image::ImageReq {
        prompt: prompt.and_then(Json::string),
        negative_prompt: negative_prompt.and_then(Json::string),
        n: n.and_then(Raw::as_u64).and_then(|n| u32::try_from(n).ok()),
        seed: seed.and_then(Raw::as_u64),
        guidance_scale: guidance_scale
            .and_then(Raw::as_f64)
            .map(|f| {
                let value = f as f32;
                value.is_finite().then_some(value).ok_or_else(|| {
                    IngressReject::BadRequest("guidance scale exceeds the finite f32 range".into())
                })
            })
            .transpose()?,

        size: match (width.and_then(Raw::as_u64), height.and_then(Raw::as_u64)) {
            (Some(w), Some(h)) => match (u32::try_from(w).ok(), u32::try_from(h).ok()) {
                (Some(width), Some(height)) => {
                    Some(crate::codec::ir::image::ImageSize::Wh { width, height })
                }
                _ => None,
            },
            _ => None,
        },
        quality: quality.and_then(Json::string),
        ..Default::default()
    })
}

/// Wire to concrete `ImageResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_image_response(wire: &[u8]) -> Result<crate::codec::ir::image::ImageResp, CodecError> {
    let v = invoke_document(wire)
        .map_err(|e| CodecError::Malformed(crate::codec::cold::refusal(&e)))?;
    // The images are read straight into the answer's own list.
    let mut resp = crate::codec::ir::image::ImageResp::default();
    for value in v
        .member(super::IMAGES)
        .filter(|v| v.kind() == Kind::Array)
        .ok_or_else(|| CodecError::Malformed("image response requires an images array".into()))?
        .elems()
    {
        let b64 = value.string().ok_or_else(|| {
            CodecError::Malformed("image response contains a non-string image".into())
        })?;
        resp.images.push(crate::codec::framework::ImageOutput {
            b64: Some(b64),
            ..Default::default()
        });
    }

    resp.cost_basis = Some(crate::codec::ir::image::CostBasis {
        count: u32::try_from(resp.images.len()).unwrap_or(u32::MAX),
        ..Default::default()
    });
    Ok(resp)
}

/// Wire to concrete `EmbeddingsReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::embeddings::EmbeddingsReq, IngressReject> {
    let wire = invoke_document(body)
        .map_err(|e| IngressReject::BadRequest(crate::codec::cold::refusal(&e)))?;
    let [text, dimensions, normalize] =
        wire.pick([super::INPUT_TEXT, keys::DIMENSIONS, super::NORMALIZE]);
    let Some(text) = text.and_then(Json::string) else {
        return Err(IngressReject::BadRequest(
            "invoke embeddings requires `inputText`".into(),
        ));
    };
    let mut req = crate::codec::ir::embeddings::EmbeddingsReq {
        dimensions: dimensions
            .and_then(Raw::as_u64)
            .and_then(|d| u32::try_from(d).ok()),
        normalize: normalize.and_then(Raw::as_bool),
        ..Default::default()
    };
    // The one input and its float encoding go straight into the request's own lists.
    let EmbInput::Text(input) = &mut req.input;
    input.push(text);
    req.encoding_formats.push(EncFmt::Float);
    Ok(req)
}

/// Wire to concrete `EmbeddingsResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_response(
    wire: &[u8],
) -> Result<crate::codec::ir::embeddings::EmbeddingsResp, CodecError> {
    let v = invoke_document(wire)
        .map_err(|e| CodecError::Malformed(crate::codec::cold::refusal(&e)))?;
    let mut item = EmbeddingItem::default();
    {
        let f = v
            .member(keys::EMBEDDING)
            .filter(|v| v.kind() == Kind::Array)
            .ok_or_else(|| {
                CodecError::Malformed("embedding response requires an embedding array".into())
            })?;
        // The components are read straight into the item's own float vector.
        item.vectors
            .insert(EncFmt::Float, VectorData::Float(Vec::new()));
        if let Some(VectorData::Float(values)) = item.vectors.get_mut(&EncFmt::Float) {
            for value in f.elems() {
                let number = value.as_f64().ok_or_else(|| {
                    CodecError::Malformed("embedding contains a nonnumeric component".into())
                })?;
                let number = number as f32;
                if !number.is_finite() {
                    return Err(CodecError::Malformed(
                        "embedding component exceeds the finite f32 range".into(),
                    ));
                }
                values.push(number);
            }
        }
    }

    let mut resp = EmbeddingsResp {
        usage: read_embeddings_usage(v),
        ..Default::default()
    };
    resp.embeddings.push(item);
    Ok(resp)
}

fn read_embeddings_usage(v: Raw<'_>) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    crate::codec::usage_count::token_usage(
        super::VENDOR_NAME,
        Some(v),
        &[(
            super::INPUT_TEXT_TOKEN_COUNT,
            crate::codec::ir::open_class::INPUT_CLASS,
        )],
    )
}

/// Wire to concrete `RerankReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_rerank_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::rerank::RerankReq, IngressReject> {
    let wire = invoke_document(body)
        .map_err(|e| IngressReject::BadRequest(crate::codec::cold::refusal(&e)))?;
    let [query, documents, top_n, return_documents] = wire.pick([
        keys::QUERY,
        keys::DOCUMENTS,
        keys::TOP_N,
        keys::RETURN_DOCUMENTS,
    ]);
    let mut req = crate::codec::ir::rerank::RerankReq {
        model: String::new(),
        query: query.and_then(Json::string).unwrap_or_default(),
        top_n: top_n
            .and_then(Raw::as_u64)
            .and_then(|n| u32::try_from(n).ok()),

        return_documents: return_documents.and_then(Raw::as_bool),
        ..Default::default()
    };
    // The documents are read straight into the request's own list.
    crate::codec::rerank_wire::read_documents(documents, &mut req.documents)
        .map_err(|message| IngressReject::BadRequest(message.into()))?;
    if req.query.is_empty() || req.documents.is_empty() {
        return Err(IngressReject::BadRequest(
            "rerank request requires `query` and `documents`".into(),
        ));
    }
    Ok(req)
}

/// Wire to concrete `RerankResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_rerank_response(
    wire: &[u8],
) -> Result<crate::codec::ir::rerank::RerankResp, CodecError> {
    let v = invoke_document(wire)
        .map_err(|e| CodecError::Malformed(crate::codec::cold::refusal(&e)))?;
    let [id, results] = v.pick([keys::ID, keys::RESULTS]);
    let mut resp = crate::codec::ir::rerank::RerankResp {
        id: id.and_then(Json::string),
        ..Default::default()
    };
    // The ranking is read straight into the answer's own list.
    crate::codec::rerank_wire::read_results(results, &mut resp.results)
        .map_err(|message| CodecError::Malformed(message.into()))?;
    resp.search_units = crate::codec::rerank_wire::read_search_units(v, super::VENDOR_NAME);
    resp.exact_usage = crate::codec::rerank_wire::exact_usage(v, super::VENDOR_NAME);
    Ok(resp)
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
        image: Some(LeafCodec {
            write_request: write_image_request,
            write_response: write_image_response,
            #[cfg(test)]
            read_request: read_image_request,
            #[cfg(test)]
            read_response: read_image_response,
        }),
        ..crate::codec::leaf_codec::LeafCodecs::NONE
    };

#[cfg(test)]
#[path = "tests/audit_embedding_billing_tests.rs"]
mod audit_embedding_billing_tests;
