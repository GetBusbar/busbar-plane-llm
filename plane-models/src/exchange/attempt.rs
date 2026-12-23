//! One attempt's far-end request, sans I/O: the verb, target, head fields and body the plane answers
//! an ATTEMPT piece with.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::fmt::Write as _;

use crate::codec::cells::{EgressCtx, EgressWire, IngressReject, OperationHandler};
use crate::codec::egress_prep::EgressPrep;
use crate::codec::proto_codec::Doc;
use crate::codec::protocol::{
    HeadFields, ProtocolDecl, APPLICATION_JSON, KIND_API_ERROR, KIND_INVALID_REQUEST,
    KIND_NOT_FOUND, KIND_REQUEST_TOO_LARGE,
};
use crate::codec::registry::{
    BATCH_EMBED_CONTENTS_ACTION, EMBED_CONTENT_ACTION, PROTO_ANTHROPIC, PROTO_BEDROCK,
    PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI, PROTO_RESPONSES, TRANSCRIPT_PATH, TRANSLATION_PATH,
};
use crate::codec::wire::Raw;
use crate::sdk::operation::OpVerb;

use super::arrive::Arrived;
use super::decl;
use super::invoke::HeadField;
#[cfg(test)]
use super::shaping::Shaping;
use super::shaping::{FarShape, Lane};
use crate::codec::translate::{TranslateCodec as _, TranslateReqInput, TranslateReqReject};
use crate::codec::DECLS;
#[cfg(test)]
use crate::dialect::DIALECTS;
use crate::options::{Place, Precedence, SetOption};
use busbar_plugin_sdk::spans::{self, Edit};

/// A refusal the attempt answers the caller with instead of reaching the far end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// The status.
    pub status: u16,
    /// The dialect whose error writer renders it (the caller's).
    pub envelope: &'static str,
    /// The error kind token.
    pub kind: &'static str,
    /// The message.
    pub message: Cow<'static, str>,
    /// The reason of an egress refusal (the far end's dialect cannot carry the request), which the
    /// door records as a `rejected` `egress.unrepresentable` audit row naming the member; `None`
    /// for every other answer.
    pub audit: Option<Cow<'static, str>>,
}

/// The request bound for the far end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FarRequest {
    /// The method.
    pub verb: &'static str,
    /// The path and query the kernel joins onto the member's base URL; it starts with `/`.
    pub target: String,
    /// The head fields, in order; the kernel's credential fields follow them.
    pub fields: Vec<(String, Vec<u8>)>,
    /// The body: the arrival's own bytes, shared, when it went out as the caller sent it.
    pub body: bytes::Bytes,
    /// The body went out as the caller sent it.
    pub pristine: bool,
    /// What did not cross to the far end's dialect: the controls it cannot represent, then every
    /// other dropped member by its wire path (`codec::drops`). The kernel records each:
    /// `egress.control_unrepresentable`, `<control or path> on <dialect>`, degraded.
    pub dropped_controls: Vec<String>,
}

/// The caller's stream intent, read off the caller's body before any rewrite.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamIntent {
    /// The caller asked for a stream.
    pub wants_stream: bool,
    /// The caller asked for usage in the stream itself.
    pub client_include_usage: bool,
}

/// The caller's stream intent under `handler` (an operation that never streams asks for none).
#[must_use]
pub fn stream_intent(handler: &dyn OperationHandler, body: Option<Raw<'_>>) -> StreamIntent {
    let wants_stream = body.is_some_and(|v| handler.wants_stream(v));
    let client_include_usage = wants_stream
        && body
            .and_then(|v| v.at(&["stream_options", "include_usage"]))
            .and_then(Raw::as_bool)
            .unwrap_or(false);
    StreamIntent {
        wants_stream,
        client_include_usage,
    }
}

/// The caller's stream intent under `handler`, using `arrived`'s recorded top-level member index
/// when available instead of rescanning the full request body.
#[must_use]
pub(crate) fn stream_intent_arrived(
    handler: &dyn OperationHandler,
    arrived: &Arrived,
) -> StreamIntent {
    let wants_stream = match handler.stream_member() {
        Some(member) => arrived
            .top_member(member)
            .and_then(Raw::as_bool)
            .unwrap_or(false),
        None => arrived
            .intent_view()
            .is_some_and(|v| handler.wants_stream(v)),
    };
    let client_include_usage = wants_stream
        && arrived
            .top_member(STREAM_OPTIONS)
            .and_then(|v| v.member(INCLUDE_USAGE))
            .and_then(Raw::as_bool)
            .unwrap_or(false);
    StreamIntent {
        wants_stream,
        client_include_usage,
    }
}

/// The stream intent of one arrival, read by its operation's handler (none: no stream). Builds no
/// tree of a scanned body ([`Arrived::intent_view`]).
#[must_use]
#[cfg(any(test, feature = "fuzzing"))]
pub fn intent_of(arrived: &Arrived) -> StreamIntent {
    super::handler_of(arrived)
        .map(|h| stream_intent_arrived(h, arrived))
        .unwrap_or_default()
}

/// The message a request the plane cannot write is answered with.
pub const DETAIL_INTERNAL_ERROR: &str =
    "We received an unexpected internal error. Please try again.";
/// The message an operation the far end's model does not serve is answered with.
pub const DETAIL_MODEL_UNSUPPORTED_OPERATION: &str = "This model does not support that operation.";
/// The message an operation the caller's dialect does not serve is answered with.
pub const DETAIL_ENDPOINT_UNSUPPORTED_OPERATION: &str =
    "This endpoint does not support that operation.";
/// The message a body whose content type leaves its model unwritable is answered with.
const DETAIL_BODY_NOT_REWRITABLE: &str =
    "The request's Content-Type is not supported for this operation.";

fn answer(
    envelope: &'static str,
    status: u16,
    kind: &'static str,
    message: impl Into<Cow<'static, str>>,
) -> Answer {
    Answer {
        status,
        envelope,
        kind,
        message: message.into(),
        audit: None,
    }
}

fn internal(envelope: &'static str) -> Answer {
    answer(envelope, 500, KIND_API_ERROR, DETAIL_INTERNAL_ERROR)
}

/// The caller's refusal for a request its own dialect's reader turned away.
#[must_use]
pub fn ingress_reject(envelope: &'static str, reject: &IngressReject) -> Answer {
    match reject {
        IngressReject::BadRequest(_) => answer(
            envelope,
            400,
            KIND_INVALID_REQUEST,
            "We could not process the content of your request.",
        ),
        // TODO(cold): failure text naming the operation and model; build it in the central cold module.
        IngressReject::UnsupportedSubOp { op, model } => answer(
            envelope,
            404,
            KIND_NOT_FOUND,
            format!("{} is not supported for model \"{model}\".", op.name()),
        ),
    }
}

/// The caller's refusal for a translation the far end's dialect turned away.
#[must_use]
pub(crate) fn translate_reject(envelope: &'static str, reject: TranslateReqReject) -> Answer {
    match reject {
        TranslateReqReject::Ingress(reject) => ingress_reject(envelope, &reject),
        TranslateReqReject::EgressUnsupported => answer(
            envelope,
            404,
            KIND_NOT_FOUND,
            DETAIL_MODEL_UNSUPPORTED_OPERATION,
        ),
        TranslateReqReject::Unrepresentable(reason) => Answer {
            audit: Some(Cow::Owned(reason.clone())),
            ..answer(envelope, 400, KIND_INVALID_REQUEST, reason)
        },
    }
}

/// Whether a caller's body is JSON, by the arrival's own rule: a path-model arrival always is (the
/// door refuses one that is not a JSON object), a body-model one when its content type says so or
/// names none.
fn relays_json(ingress: &str, content_type: &str) -> bool {
    decl(ingress).is_some_and(|d| d.has_model_in_url)
        || super::arrive::json_or_unspecified(crate::codec::ir::media_type_essence(content_type))
}

/// A far end's reshape members, built once: they are fixed by its dialect, so a request reads them.
///
/// A dialect is told apart by name, in the order of [`DECLS`].
fn path_base_members(far: &ProtocolDecl) -> &'static [(String, Option<Vec<u8>>)] {
    type ReshapeMembers = Vec<(String, Option<Vec<u8>>)>;
    type ReshapeSlots = Vec<std::sync::OnceLock<ReshapeMembers>>;
    static RESHAPES: std::sync::OnceLock<ReshapeSlots> = std::sync::OnceLock::new();
    let slots = RESHAPES.get_or_init(|| DECLS.iter().map(|_| std::sync::OnceLock::new()).collect());
    DECLS
        .iter()
        .position(|d| d.name == far.name)
        .and_then(|i| slots.get(i))
        .map_or(&[][..], |slot| {
            slot.get_or_init(|| build_path_base_members(far)).as_slice()
        })
}

/// The members a far end at a `path_base` needs reshaped, read off its own writer: each member the
/// reshape removes and each it sets (Claude-on-Vertex: no `model`, an `anthropic_version`).
fn build_path_base_members(far: &ProtocolDecl) -> Vec<(String, Option<Vec<u8>>)> {
    #[cfg(test)]
    super::work::bump(&super::work::RESHAPE_BUILDS);
    let mut probe = serde_json::json!({ "model": "" });
    let reshaped = far
        .dialect()
        .is_some_and(|dc| dc.reshape_for_path_base(&mut probe));
    let Some(obj) = probe.as_object().filter(|_| reshaped) else {
        return Vec::new();
    };
    let mut members: Vec<(String, Option<Vec<u8>>)> = obj
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), Some(serde_json::to_vec(v).ok()?))))
        .filter(|(k, v)| k.as_str() != "model" || v.as_deref() != Some(b"\"\"".as_slice()))
        .collect();
    if !obj.contains_key("model") {
        members.push(("model".to_string(), None));
    }
    members
}

/// The top-level members busbar decides on, over every dialect a relay carries (F-RELAY-MODEL, owner
/// ruling Q10). busbar reads a repeated member last-wins; a far end that reads the first would
/// serve, bill and screen another request than the one decided on. They are: the route (`model`)
/// and chat's affinity key (`system`); stream framing and metering (`stream`, `stream_options`);
/// the output cap (`max_tokens`, openai's `max_completion_tokens`, responses' `max_output_tokens`,
/// gemini's `generationConfig`, bedrock's `inferenceConfig`); the end user (`user`, `metadata`);
/// the prompt and tool flag the hooks screen and estimate (`messages`, `input`, `instructions`,
/// gemini's `contents` and `systemInstruction`, `tools`); and the lane-pinned cache controls
/// (`prompt_cache_options`, `prompt_cache_retention`).
const DECIDED: [&str; 23] = [
    "model",
    "stream",
    "stream_options",
    "max_tokens",
    "max_completion_tokens",
    "max_output_tokens",
    "generationConfig",
    "generation_config",
    "inferenceConfig",
    "user",
    "metadata",
    "system",
    "messages",
    "input",
    "instructions",
    "contents",
    "systemInstruction",
    "system_instruction",
    "tools",
    "toolConfig",
    "functions",
    "prompt_cache_options",
    "prompt_cache_retention",
];

/// The decided members inside a decided object: `(object, member, path)`. The usage opt-in a
/// streamed request is metered by, gemini's and bedrock's output caps, prompt cache tariff
/// controls, and the end user.
const DECIDED_NESTED: [(&str, &str, &str); 14] = [
    (
        "stream_options",
        "include_usage",
        "stream_options.include_usage",
    ),
    (
        "generationConfig",
        "maxOutputTokens",
        "generationConfig.maxOutputTokens",
    ),
    (
        "generationConfig",
        "max_output_tokens",
        "generationConfig.max_output_tokens",
    ),
    (
        "generationConfig",
        "responseModalities",
        "generationConfig.responseModalities",
    ),
    (
        "generationConfig",
        "response_modalities",
        "generationConfig.response_modalities",
    ),
    (
        "generation_config",
        "maxOutputTokens",
        "generation_config.maxOutputTokens",
    ),
    (
        "generation_config",
        "max_output_tokens",
        "generation_config.max_output_tokens",
    ),
    (
        "generation_config",
        "responseModalities",
        "generation_config.responseModalities",
    ),
    (
        "generation_config",
        "response_modalities",
        "generation_config.response_modalities",
    ),
    ("inferenceConfig", "maxTokens", "inferenceConfig.maxTokens"),
    ("metadata", "user_id", "metadata.user_id"),
    ("prompt_cache_options", "ttl", "prompt_cache_options.ttl"),
    ("prompt_cache_options", "mode", "prompt_cache_options.mode"),
    (
        "prompt_cache_options",
        "prewarm",
        "prompt_cache_options.prewarm",
    ),
];

/// Fast O(1) lookup of an unescaped raw key byte slice against [`DECIDED`].
#[inline]
fn decided_index_plain(inner: &[u8]) -> Option<usize> {
    match inner {
        b"model" => Some(0),
        b"stream" => Some(1),
        b"stream_options" => Some(2),
        b"max_tokens" => Some(3),
        b"max_completion_tokens" => Some(4),
        b"max_output_tokens" => Some(5),
        b"generationConfig" => Some(6),
        b"generation_config" => Some(7),
        b"inferenceConfig" => Some(8),
        b"user" => Some(9),
        b"metadata" => Some(10),
        b"system" => Some(11),
        b"messages" => Some(12),
        b"input" => Some(13),
        b"instructions" => Some(14),
        b"contents" => Some(15),
        b"systemInstruction" => Some(16),
        b"system_instruction" => Some(17),
        b"tools" => Some(18),
        b"toolConfig" => Some(19),
        b"functions" => Some(20),
        b"prompt_cache_options" => Some(21),
        b"prompt_cache_retention" => Some(22),
        _ => None,
    }
}

/// Whether `DECIDED[i]` can host any nested decided member in [`DECIDED_NESTED`].
#[inline]
const fn has_nested_decided(index: usize) -> bool {
    matches!(index, 2 | 6 | 7 | 8 | 10 | 21)
}

/// The position in [`DECIDED`] of a raw JSON key's decoded name: direct byte match when it holds
/// no escape (no allocation), else decoded once.
fn decided_index_raw(raw_key: &[u8]) -> Option<usize> {
    let inner = raw_key
        .get(1..raw_key.len().saturating_sub(1))
        .unwrap_or_default();
    if inner.contains(&b'\\') {
        let key: String = serde_json::from_slice(raw_key).ok()?;
        decided_index_plain(key.as_bytes())
    } else {
        decided_index_plain(inner)
    }
}

/// Whether `raw_key` matches any dialect's `array_stream_shim_key` (fast-rejected when unescaped
/// and not starting with `__busbar_`).
#[inline]
fn is_router_shim_key(raw_key: &[u8]) -> bool {
    let inner = raw_key
        .get(1..raw_key.len().saturating_sub(1))
        .unwrap_or_default();
    if !inner.contains(&b'\\') {
        if !inner.starts_with(b"__busbar_") {
            return false;
        }
        return DECLS
            .iter()
            .filter_map(|d| d.array_stream_shim_key)
            .any(|k| inner == k.as_bytes());
    }
    DECLS
        .iter()
        .filter_map(|d| d.array_stream_shim_key)
        .any(|k| {
            crate::codec::wire::Raw::new(raw_key)
                .str()
                .is_some_and(|s| s.is(k))
        })
}

/// The path of the decided member the decided object `object` (its value at `at`) names twice.
fn nested_shadow(b: &[u8], object: &str, at: usize) -> Option<&'static str> {
    if b.get(at) != Some(&b'{') {
        return None;
    }
    for (_, member, path) in DECIDED_NESTED.iter().filter(|(o, _, _)| *o == object) {
        let mut seen = 0u32;
        spans::scan(b, at, |m| {
            if m.is(member) {
                seen = seen.saturating_add(1);
            }
        });
        if seen > 1 {
            return Some(*path);
        }
    }
    None
}

/// What the relay's one scan of a body's top-level members shows.
struct RelayScan {
    /// The body is an object the scan read to its close.
    object: bool,
    /// It carries one of busbar's router keys.
    router_key: bool,
    /// Its last `model` (as a last-wins reader sees it) already names the lane's wire model.
    model_is_wire: bool,
    /// The first decided member it names twice, by path ([`DECIDED`], [`DECIDED_NESTED`]).
    shadowed: Option<&'static str>,
}

impl RelayScan {
    /// One pass over the top-level members, without allocating for a key written without escapes;
    /// a decided object of [`DECIDED_NESTED`] has its own members passed over once more.
    fn of(wire_model: &str, hop_bytes: &[u8]) -> Self {
        let wire = wire_model.as_bytes();
        let plain = !wire.iter().any(|c| *c == b'"' || *c == b'\\' || *c < 0x20);
        let mut router_key = false;
        let mut model_is_wire = false;
        let mut seen = 0u32;
        let mut shadowed = None;
        let scanned = spans::scan(hop_bytes, 0, |m| {
            if is_router_shim_key(m.raw_key) {
                router_key = true;
            }
            let Some(i) = decided_index_raw(m.raw_key) else {
                return;
            };
            let bit = 1u32 << i;
            if seen & bit != 0 && shadowed.is_none() {
                shadowed = Some(DECIDED[i]);
            }
            seen |= bit;
            if i == 0 {
                let v = &hop_bytes[m.value_start..m.value_end];
                model_is_wire = plain
                    && v.len() == wire.len() + 2
                    && v.first() == Some(&b'"')
                    && v.last() == Some(&b'"')
                    && &v[1..v.len() - 1] == wire;
            }
            if shadowed.is_none() && has_nested_decided(i) {
                shadowed = nested_shadow(hop_bytes, DECIDED[i], m.value_start);
            }
        });
        RelayScan {
            object: scanned.is_some(),
            router_key,
            model_is_wire,
            shadowed,
        }
    }

    /// Read the same facts directly off the top-level member spans recorded during the arrival's
    /// validating scan, without re-scanning the body bytes.
    fn of_index(
        wire_model: &str,
        hop_bytes: &[u8],
        index: &crate::codec::wire::scan::ScanIndex,
    ) -> Self {
        let wire = wire_model.as_bytes();
        let plain = !wire.iter().any(|c| *c == b'"' || *c == b'\\' || *c < 0x20);
        let mut router_key = false;
        let mut model_is_wire = false;
        let mut seen = 0u32;
        let mut shadowed = None;
        if index.object {
            for m in &index.members {
                let raw_key = m.raw_key(hop_bytes);
                if is_router_shim_key(raw_key) {
                    router_key = true;
                }
                let Some(i) = decided_index_raw(raw_key) else {
                    continue;
                };
                let bit = 1u32 << i;
                if seen & bit != 0 && shadowed.is_none() {
                    shadowed = Some(DECIDED[i]);
                }
                seen |= bit;
                if i == 0 {
                    let v = &hop_bytes[m.value_start..m.value_end];
                    model_is_wire = plain
                        && v.len() == wire.len() + 2
                        && v.first() == Some(&b'"')
                        && v.last() == Some(&b'"')
                        && &v[1..v.len() - 1] == wire;
                }
                if shadowed.is_none() && has_nested_decided(i) {
                    shadowed = nested_shadow(hop_bytes, DECIDED[i], m.value_start);
                }
            }
        }
        RelayScan {
            object: index.object,
            router_key,
            model_is_wire,
            shadowed,
        }
    }

    /// The common relay, proved by the scan: a body-model object that carries none of busbar's
    /// router keys and already names the lane's wire model.
    fn needs_no_splice(&self) -> bool {
        !self.object || (!self.router_key && self.model_is_wire)
    }
}

/// The refusal of a relayed body that names a decided member twice: busbar decided on the last,
/// and the far end may read the first. Answered 400 and audited as an egress refusal (a `rejected`
/// `egress.unrepresentable` row naming the member), so nothing is spent.
fn shadowed_decision(envelope: &'static str, path: &'static str) -> Answer {
    // TODO(cold): failure text naming the member; build it in the central cold module.
    let reason = format!("ambiguous request JSON: the member `{path}` is repeated");
    Answer {
        audit: Some(Cow::Owned(reason.clone())),
        ..answer(envelope, 400, KIND_INVALID_REQUEST, reason)
    }
}

fn relays_gemini_batch(arrived: &Arrived, lane: &Lane) -> bool {
    arrived.dialect == PROTO_GEMINI
        && lane.dialect == PROTO_GEMINI
        && arrived.operation == OpVerb::EMBEDDINGS
        && arrived
            .path
            .rsplit_once(':')
            .is_some_and(|(_, action)| action == BATCH_EMBED_CONTENTS_ACTION)
}

/// The JSON value of one governed member of a native Gemini batch. Reject repeated names under
/// the same rule as other members the relay decides on, including equivalent escaped names.
fn batch_member<'a>(
    bytes: &'a [u8],
    key: &str,
    path: &'static str,
) -> Result<Option<&'a [u8]>, Answer> {
    let mut value = None;
    let mut shadowed = false;
    let object = spans::scan(bytes, 0, |m| {
        if m.is(key) {
            shadowed |= value.replace(&bytes[m.value_start..m.value_end]).is_some();
        }
    });
    if shadowed {
        return Err(shadowed_decision(PROTO_GEMINI, path));
    }
    Ok(object.and(value))
}

fn gemini_batch_over_cap(ingress: &'static str) -> Answer {
    Answer {
        audit: Some(Cow::Borrowed(if ingress == PROTO_GEMINI {
            "Gemini batch model rewrite exceeds the request body limit"
        } else {
            "Gemini batch translation exceeds the request body limit"
        })),
        ..answer(
            ingress,
            413,
            KIND_REQUEST_TOO_LARGE,
            "request body exceeds the maximum allowed size",
        )
    }
}

/// `BatchEmbedContentsRequest.requests[]` names the URL model as a resource in every item.
/// Check the caller's resource before substituting the lane's, and splice only those value spans.
fn relay_gemini_batch_models(
    translated: &mut Translated<'_>,
    public_model: &str,
    wire_model: &str,
    cap: usize,
) -> Result<(), Answer> {
    use crate::codec::{keys, wire::Raw};

    let bytes = translated.bytes.as_ref();
    let requests = batch_member(bytes, keys::REQUESTS, keys::REQUESTS)?
        .map(Raw::new)
        .filter(|requests| requests.is_array())
        .ok_or_else(|| {
            answer(
                PROTO_GEMINI,
                400,
                KIND_INVALID_REQUEST,
                "batchEmbedContents requires a `requests` array",
            )
        })?;
    let resource = format!("models/{public_model}");
    let alias = public_model != wire_model;
    let mut cuts = Vec::new();
    let mut removed = 0usize;
    for request in requests.elems() {
        let model = batch_member(request.bytes(), keys::MODEL, "requests[].model")?;
        let model = model
            .filter(|model| Raw::new(model).str().is_some_and(|s| s.is(&resource)))
            .ok_or_else(|| {
                answer(
                    PROTO_GEMINI,
                    400,
                    KIND_INVALID_REQUEST,
                    "Each `requests[].model` must be the resource named by the batch URL.",
                )
            })?;
        if alias {
            // `model` is a span borrowed from `bytes` by the two member scans and array walk.
            let start = model.as_ptr() as usize - bytes.as_ptr() as usize;
            cuts.push(start..start + model.len());
            removed = removed
                .checked_add(model.len())
                .ok_or_else(|| gemini_batch_over_cap(PROTO_GEMINI))?;
        }
    }
    if cuts.is_empty() {
        return Ok(());
    }
    #[cfg(test)]
    super::work::bump(&super::work::MODEL_ENCODES);
    let replacement =
        serde_json::to_vec(&format!("models/{wire_model}")).map_err(|_| internal(PROTO_GEMINI))?;
    // All bytes outside the cuts, including the trailing bytes, stay on the wire.
    let size = bytes
        .len()
        .checked_sub(removed)
        .zip(replacement.len().checked_mul(cuts.len()))
        .and_then(|(kept, inserted)| kept.checked_add(inserted))
        .filter(|size| *size <= cap)
        .ok_or_else(|| gemini_batch_over_cap(PROTO_GEMINI))?;
    let mut out = Vec::new();
    out.try_reserve_exact(size)
        .map_err(|_| internal(PROTO_GEMINI))?;
    let mut at = 0;
    for cut in cuts {
        out.extend_from_slice(&bytes[at..cut.start]);
        out.extend_from_slice(&replacement);
        at = cut.end;
    }
    out.extend_from_slice(&bytes[at..]);
    translated.bytes = Cow::Owned(out);
    translated.pristine = false;
    Ok(())
}

/// The room for a wire model's JSON spelling on the stack.
const INLINE_MODEL: usize = 96;

/// The JSON spelling of `model` (as serde_json writes the string) in `buf`, for a model of plain
/// printable ASCII that needs no escape and fits; `None` for any other, which is encoded.
fn spell_inline<'b>(model: &str, buf: &'b mut [u8; INLINE_MODEL]) -> Option<&'b [u8]> {
    let bytes = model.as_bytes();
    let plain = bytes
        .iter()
        .all(|b| (0x20..0x7f).contains(b) && *b != b'"' && *b != b'\\');
    if !plain || bytes.len() + 2 > buf.len() {
        return None;
    }
    buf[0] = b'"';
    buf[1..=bytes.len()].copy_from_slice(bytes);
    buf[bytes.len() + 1] = b'"';
    Some(&buf[..bytes.len() + 2])
}

/// The relay of one same-dialect body: the caller's bytes with the governed splices only, each a
/// byte-level member edit (`busbar_plugin_sdk::spans`), never a re-serialization (dialect fidelity).
/// A JSON body that names a member busbar decides on twice ([`DECIDED`]) is refused, whichever
/// path it would take: its bytes say one thing to busbar and may say another to the far end.
///
/// # Errors
/// The caller's 400, audited, for a body that repeats a decided member.
#[cfg(test)]
pub fn relay_request<'a>(
    lane: FarShape<'_>,
    content_type: &str,
    hop_bytes: &'a [u8],
) -> Result<Translated<'a>, Answer> {
    relay_request_indexed(lane, content_type, hop_bytes, None, false, || {
        crate::codec::json::validate_unique_json(hop_bytes).is_ok()
    })
    .map(|(translated, _)| translated)
}

/// What a same-dialect relay settled of the body it hands back, so a later step does not settle it
/// again.
#[derive(Clone, Copy, Debug, Default)]
struct RelayFacts {
    /// Every object of the body has unique member names.
    unique_verified: bool,
    /// The body asks for the stream's usage: the opt-in was spliced in beside the model.
    usage_asked: bool,
}

/// The refusal of a body the lane's model cannot be written into.
fn not_rewritable(envelope: &'static str) -> Answer {
    Answer {
        audit: Some(Cow::Borrowed(DETAIL_BODY_NOT_REWRITABLE)),
        ..answer(
            envelope,
            400,
            KIND_INVALID_REQUEST,
            DETAIL_BODY_NOT_REWRITABLE,
        )
    }
}

/// The relay of one same-dialect body, read by the arrival's recorded members when it has them. With
/// `ask_usage`, a body that takes the lane's model is asked for its usage in the same splice
/// ([`splice_model`]).
fn relay_request_indexed<'a>(
    lane: FarShape<'_>,
    content_type: &str,
    hop_bytes: &'a [u8],
    scan_index: Option<&crate::codec::wire::scan::ScanIndex>,
    ask_usage: bool,
    unique_check: impl FnOnce() -> bool,
) -> Result<(Translated<'a>, RelayFacts), Answer> {
    let unchanged = Translated {
        bytes: Cow::Borrowed(hop_bytes),
        pristine: true,
    };
    let Some(far) = decl(lane.dialect) else {
        return Ok((unchanged, RelayFacts::default()));
    };
    if !relays_json(lane.dialect, content_type) {
        if crate::codec::registry::multipart_transcription(lane.dialect)
            && super::arrive::is_form_data(crate::codec::ir::media_type_essence(content_type))
        {
            // The rewritten body is the hop's own: written once, straight into the bytes it sends.
            let mut bytes = Vec::new();
            let rewritten = super::multipart::rewrite_model(
                content_type,
                hop_bytes,
                lane.wire_model,
                &mut bytes,
            );
            // A form the lane's model cannot be written into (no boundary, an unclosed body, a
            // repeated model field) may name another model than the one routed, billed and screened.
            if rewritten.is_none() {
                return Err(not_rewritable(far.name));
            }
            let relayed = if bytes == hop_bytes {
                unchanged
            } else {
                Translated {
                    bytes: Cow::Owned(bytes),
                    pristine: false,
                }
            };
            return Ok((relayed, RelayFacts::default()));
        }
        if hop_bytes.is_empty() {
            return Ok((unchanged, RelayFacts::default()));
        }
        // The lane's model cannot be written into a body that is neither JSON nor a form, and the
        // caller's own may be in it. The arrival refuses such a body; it is never relayed either.
        return Err(not_rewritable(far.name));
    }
    let scan = match scan_index {
        Some(idx) => RelayScan::of_index(lane.wire_model, hop_bytes, idx),
        None => RelayScan::of(lane.wire_model, hop_bytes),
    };
    if let Some(path) = scan.shadowed {
        return Err(shadowed_decision(far.name, path));
    }
    if scan.object && !unique_check() {
        return Err(Answer {
            audit: Some(Cow::Borrowed("ambiguous or malformed request JSON")),
            ..answer(
                far.name,
                400,
                KIND_INVALID_REQUEST,
                "ambiguous or malformed request JSON",
            )
        });
    }
    let facts = RelayFacts {
        unique_verified: scan.object && lane.path_base.is_none(),
        usage_asked: false,
    };
    if !far.has_model_in_url && lane.path_base.is_none() && scan.needs_no_splice() {
        return Ok((unchanged, facts));
    }
    let mut inline = [0u8; INLINE_MODEL];
    let model: Cow<'_, [u8]> = match spell_inline(lane.wire_model, &mut inline) {
        Some(spelled) => Cow::Borrowed(spelled),
        None => {
            #[cfg(test)]
            super::work::bump(&super::work::MODEL_ENCODES);
            Cow::Owned(serde_json::to_vec(lane.wire_model).unwrap_or_default())
        }
    };
    if !far.has_model_in_url && lane.path_base.is_none() {
        if let Some(spliced) = splice_model(hop_bytes, &model, scan_index, ask_usage) {
            return Ok(match spliced {
                Some((bytes, usage_asked)) => (
                    Translated {
                        bytes: Cow::Owned(bytes),
                        pristine: false,
                    },
                    RelayFacts {
                        usage_asked,
                        ..facts
                    },
                ),
                None => (unchanged, facts),
            });
        }
    }
    let reshape: &[(String, Option<Vec<u8>>)] = if lane.path_base.is_some() {
        path_base_members(far)
    } else {
        &[]
    };
    let mut edits: Vec<Edit<'_>> = DECLS
        .iter()
        .filter_map(|d| d.array_stream_shim_key)
        .map(Edit::Remove)
        .collect();
    if far.has_model_in_url {
        edits.push(Edit::Remove("stream"));
        edits.push(Edit::Remove("model"));
    } else {
        edits.push(Edit::Set("model", Cow::Borrowed(&*model)));
    }
    for (k, v) in reshape {
        edits.push(match v {
            Some(v) => Edit::Set(k, Cow::Borrowed(v)),
            None => Edit::Remove(k),
        });
    }
    Ok((
        match spans::apply_top(hop_bytes, &edits) {
            Some(bytes) => Translated {
                bytes: Cow::Owned(bytes),
                pristine: false,
            },
            None => unchanged,
        },
        facts,
    ))
}

/// The governed edits of a body-model relay with no path base (each router key removed, `model`
/// set) for the common body: an object every member name of which is plain printable ASCII, naming
/// no router key and one or more `model` members. Each `model` member whose value does not already
/// read as `model` takes it, exactly as [`spans::apply_top`] would cut it, in one pass and one
/// allocation. `None`: not such a body (the general edit decides); `Some(None)`: nothing to cut.
///
/// With `ask_usage` and a recorded index, the cut that asks a streamed request for its usage
/// ([`usage_edit`]) is written in the same pass; the flag beside the bytes says it was. A body whose
/// options cannot be cut so is only renamed, and is asked, or refused, afterwards.
fn splice_model(
    hop_bytes: &[u8],
    model: &[u8],
    scan_index: Option<&crate::codec::wire::scan::ScanIndex>,
    ask_usage: bool,
) -> Option<Option<(Vec<u8>, bool)>> {
    let mut plain = true;
    let mut router_key = false;
    let mut cuts: [(usize, usize); 4] = [(0, 0); 4];
    let mut models = 0usize;
    let mut visit = |raw_key: &[u8], value_start: usize, value_end: usize| {
        let inner = raw_key
            .get(1..raw_key.len().saturating_sub(1))
            .unwrap_or_default();
        if !inner
            .iter()
            .all(|b| (0x20..0x7f).contains(b) && *b != b'\\')
        {
            plain = false;
            return;
        }
        if DECLS
            .iter()
            .filter_map(|d| d.array_stream_shim_key)
            .any(|k| inner == k.as_bytes())
        {
            router_key = true;
        }
        if inner == b"model" {
            if let Some(cut) = cuts.get_mut(models) {
                *cut = (value_start, value_end);
            }
            models += 1;
        }
    };
    match scan_index {
        Some(idx) => {
            if !idx.object {
                return None;
            }
            for m in &idx.members {
                visit(m.raw_key(hop_bytes), m.value_start, m.value_end);
            }
        }
        None => {
            spans::scan(hop_bytes, 0, |m| {
                visit(m.raw_key, m.value_start, m.value_end);
            })?;
        }
    }
    if !plain || router_key || models == 0 || models > cuts.len() {
        return None;
    }
    // `model` is serde's own spelling of the wire model, one JSON string; a member value is
    // checked where it lies before it is compared, so a value that is no JSON is never the model.
    let wire_model = crate::codec::wire::Raw::new(model);
    let same = |value: &[u8]| {
        value == model || crate::codec::wire::document(value).is_ok_and(|v| v.same(wire_model))
    };
    let mut changed = [false; 4];
    let (mut taken, mut cut) = (0usize, 0usize);
    for (i, (start, end)) in cuts[..models].iter().enumerate() {
        if !same(&hop_bytes[*start..*end]) {
            changed[i] = true;
            taken += end - start;
            cut += 1;
        }
    }
    if cut == 0 {
        return Some(None);
    }
    let usage =
        scan_index
            .filter(|_| ask_usage)
            .and_then(|index| match usage_edit(hop_bytes, index) {
                UsageEdit::Cut(cut) => Some(cut),
                UsageEdit::Asked | UsageEdit::NotAnObject | UsageEdit::Repeated => None,
            });
    let added = usage.as_ref().map_or(0, |cut| cut.with.len());
    let mut out = Vec::with_capacity(hop_bytes.len() - taken + model.len() * cut + added);
    let mut at = 0;
    // The usage cut lies before, between or after the model cuts, never within one.
    let mut pending = usage.as_ref();
    for (start, end) in (0..models).filter(|i| changed[*i]).map(|i| cuts[i]) {
        if let Some(cut) = pending.take_if(|cut| cut.start < start) {
            at = cut.put(&mut out, hop_bytes, at);
        }
        out.extend_from_slice(&hop_bytes[at..start]);
        out.extend_from_slice(model);
        at = end;
    }
    if let Some(cut) = pending {
        at = cut.put(&mut out, hop_bytes, at);
    }
    out.extend_from_slice(&hop_bytes[at..]);
    Some(Some((out, usage.is_some())))
}

/// [`splice_model`] without the usage cut.
#[cfg(test)]
fn splice_model_only(
    hop_bytes: &[u8],
    model: &[u8],
    scan_index: Option<&crate::codec::wire::scan::ScanIndex>,
) -> Option<Option<Vec<u8>>> {
    splice_model(hop_bytes, model, scan_index, false).map(|spliced| spliced.map(|(bytes, _)| bytes))
}

/// What the far end is sent for one hop's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Translated<'a> {
    /// The bytes: the caller's own, borrowed, when the hop is pristine.
    pub bytes: Cow<'a, [u8]>,
    /// The caller's bytes went out unchanged.
    pub pristine: bool,
}

/// One hop's translation: its outcome, and the two facts the kernel records whatever the outcome
/// (the translation counter's event when the request is read for a far end of another dialect, and
/// each control that far end cannot represent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Translation<'a> {
    /// The body, or the caller's refusal.
    pub outcome: Result<Translated<'a>, Answer>,
    /// A JSON request was read for a far end of another dialect.
    pub crossed: bool,
    /// What did not cross to the far end's dialect (see [`FarRequest::dropped_controls`]).
    pub dropped_controls: Vec<String>,
    /// The operation asks for audio translation into English, which selects a distinct OpenAI path.
    pub audio_translation: bool,
    /// The Gemini writer produced a batch whose model is named in each item.
    pub gemini_batch: bool,
}

fn static_name(name: &str) -> &'static str {
    decl(name).map_or("", |d| d.name)
}

/// THE TRANSLATION OF ONE HOP'S BODY for the far end `lane`: `body` is the caller's JSON (`None`
#[allow(clippy::too_many_arguments)]
#[must_use]
#[cfg(test)]
pub fn translate_request<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    ingress_path: &str,
    operation: OpVerb,
    lane: FarShape<'_>,
    default_max_tokens: u32,
    reasoning_budgets: [u32; 4],
    reasoning_allowed: bool,
    body: Option<Doc<'_>>,
    content_type: &str,
    hop_bytes: &'a [u8],
) -> Translation<'a> {
    translate_request_indexed(
        host,
        ingress,
        ingress_path,
        operation,
        lane,
        default_max_tokens,
        reasoning_budgets,
        reasoning_allowed,
        body,
        content_type,
        hop_bytes,
        None,
        false,
        || crate::codec::json::validate_unique_json(hop_bytes).is_ok(),
    )
    .0
}

#[allow(clippy::too_many_arguments)]
fn translate_request_indexed<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    ingress_path: &str,
    operation: OpVerb,
    lane: FarShape<'_>,
    default_max_tokens: u32,
    reasoning_budgets: [u32; 4],
    reasoning_allowed: bool,
    body: Option<Doc<'_>>,
    content_type: &str,
    hop_bytes: &'a [u8],
    scan_index: Option<&crate::codec::wire::scan::ScanIndex>,
    ask_usage: bool,
    unique_check: impl FnOnce() -> bool,
) -> (Translation<'a>, RelayFacts) {
    let envelope = static_name(ingress);
    let audio_translation = ingress == PROTO_OPENAI
        && operation == OpVerb::TRANSCRIPTION
        && ingress_path.ends_with(TRANSLATION_PATH);
    let mut t = Translation {
        outcome: Err(internal(envelope)),
        crossed: false,
        dropped_controls: Vec::new(),
        audio_translation,
        gemini_batch: false,
    };
    let mut relay = RelayFacts::default();
    t.outcome = translate_into(
        host,
        &mut t,
        ingress,
        envelope,
        operation,
        lane,
        default_max_tokens,
        reasoning_budgets,
        reasoning_allowed,
        body,
        content_type,
        hop_bytes,
        scan_index,
        ask_usage,
        unique_check,
        &mut relay,
    );
    (t, relay)
}

#[allow(clippy::too_many_arguments)]
fn translate_into<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    t: &mut Translation<'a>,
    ingress: &str,
    envelope: &'static str,
    operation: OpVerb,
    lane: FarShape<'_>,
    default_max_tokens: u32,
    reasoning_budgets: [u32; 4],
    reasoning_allowed: bool,
    body: Option<Doc<'_>>,
    content_type: &str,
    hop_bytes: &'a [u8],
    scan_index: Option<&crate::codec::wire::scan::ScanIndex>,
    ask_usage: bool,
    unique_check: impl FnOnce() -> bool,
    relay: &mut RelayFacts,
) -> Result<Translated<'a>, Answer> {
    let egress = lane.dialect;
    if ingress == egress {
        if operation == OpVerb::CHAT && scan_index.is_none_or(|idx| idx.may_carry_cache_controls) {
            super::cache::validate_request_bytes(
                ingress,
                egress,
                lane.caps,
                body.map(Doc::raw),
                hop_bytes,
            )
            .map_err(|message| Answer {
                audit: Some(Cow::Borrowed(message)),
                ..answer(envelope, 400, KIND_INVALID_REQUEST, message)
            })?;
        }
        let (relayed, facts) = relay_request_indexed(
            lane,
            content_type,
            hop_bytes,
            scan_index,
            ask_usage,
            unique_check,
        )?;
        if relayed.bytes.is_empty() && !hop_bytes.is_empty() {
            return Err(translate_reject(
                envelope,
                TranslateReqReject::Unrepresentable(
                    "We could not rewrite the routed multipart model.".to_owned(),
                ),
            ));
        }
        *relay = facts;
        return Ok(relayed);
    }
    let far = decl(egress);
    let handler_of = |p: &str| {
        decl(p)
            .and_then(|d| d.handler)
            .and_then(|rh| rh.operation_handler(operation))
    };
    // The router's shaping of a translated JSON body, which the far end's writer writes in place:
    // its model where its body names one, its `path_base` reshape behind a `path_base`.
    let far_has_dialect = far.and_then(|d| d.dialect()).is_some();
    let egress_shape = crate::codec::cells::EgressShape {
        names_model: far_has_dialect
            && handler_of(egress).is_none_or(|h| h.egress_body_names_model()),
        path_base: far_has_dialect && lane.path_base.is_some(),
    };
    let prep = EgressPrep {
        ingress_protocol: envelope,
        ingress_audio_translation: t.audio_translation,
        egress_requires_max_tokens: far.is_some_and(|d| d.requires_max_tokens),
        lane_default_max_tokens: lane.default_max_tokens,
        global_default_max_tokens: default_max_tokens,
        reasoning_allowed,
        reasoning_budgets,
        prompt_caching_allowed: lane.prompt_caching
            || !far.is_some_and(|d| d.cache_markers_model_gated),
        cache_control_cap: far.and_then(|d| d.max_cache_control_breakpoints),
        lane_caps: lane.caps,
        thought_signature_fill: far.is_some_and(|d| d.fills_thought_signature)
            && lane.path_base.is_none(),
        egress_shape,
    };
    let Some(body) = body else {
        let (Some(ih), Some(_eh)) = (handler_of(ingress), handler_of(egress)) else {
            return Err(answer(
                envelope,
                404,
                KIND_NOT_FOUND,
                DETAIL_MODEL_UNSUPPORTED_OPERATION,
            ));
        };
        let translated = ih
            .translate_request(
                host,
                TranslateReqInput::Opaque {
                    bytes: hop_bytes,
                    content_type,
                },
                Some(egress),
                &prep,
                lane.wire_model,
            )
            .map_err(|e| translate_reject(envelope, e))?;
        t.audio_translation = translated.audio_translation;
        let bytes = match translated.wire {
            EgressWire::Bytes(b) => Cow::Owned(b.as_slice().to_vec()),
            EgressWire::Body(b) => Cow::Owned(b),
            EgressWire::Json(v) => {
                Cow::Owned(busbar_plugin_sdk::json::to_vec(&v).map_err(|_| internal(envelope))?)
            }
            EgressWire::Unrepresentable { reason } => {
                return Err(translate_reject(
                    envelope,
                    TranslateReqReject::Unrepresentable(reason),
                ))
            }
        };
        return Ok(Translated {
            bytes,
            pristine: false,
        });
    };
    t.crossed = true;
    if decl(ingress).and_then(|d| d.dialect()).is_none() {
        return Err(answer(
            envelope,
            400,
            KIND_INVALID_REQUEST,
            DETAIL_INTERNAL_ERROR,
        ));
    }
    let Some(ingress_handler) = handler_of(ingress) else {
        return Err(answer(
            envelope,
            404,
            KIND_NOT_FOUND,
            DETAIL_ENDPOINT_UNSUPPORTED_OPERATION,
        ));
    };
    let translated = ingress_handler
        .translate_request(
            host,
            TranslateReqInput::Json(body),
            handler_of(egress).map(|_| egress),
            &prep,
            lane.wire_model,
        )
        .map_err(|e| translate_reject(envelope, e))?;
    t.audio_translation = translated.audio_translation;
    t.dropped_controls = translated.dropped_controls;
    let mut body = match translated.wire {
        EgressWire::Json(written) => {
            crate::codec::json::to_contract(written).ok_or_else(|| internal(envelope))?
        }
        EgressWire::Bytes(b) => {
            return Ok(Translated {
                bytes: Cow::Owned(b.as_slice().to_vec()),
                pristine: false,
            })
        }
        // The far end's writer wrote the final body, the shaping below already applied.
        EgressWire::Body(b) => {
            return Ok(Translated {
                bytes: Cow::Owned(b),
                pristine: false,
            })
        }
        EgressWire::Unrepresentable { reason } => {
            return Err(translate_reject(
                envelope,
                TranslateReqReject::Unrepresentable(reason),
            ))
        }
    };
    crate::codec::json::legacy::strip_router_shim_keys(&mut body, egress);
    t.gemini_batch = egress == PROTO_GEMINI
        && operation == OpVerb::EMBEDDINGS
        && body.get(crate::codec::keys::REQUESTS).is_some();
    let far_dialect = far.and_then(|d| d.dialect());
    if let Some(dc) = far_dialect.as_ref() {
        if egress_shape.names_model && !t.gemini_batch {
            dc.rewrite_model_if_needed(&mut body, lane.wire_model);
        }
        if egress_shape.path_base {
            dc.reshape_for_path_base(&mut body);
        }
    }
    let bytes = crate::codec::json::to_vec(&body).map_err(|_| internal(envelope))?;
    Ok(Translated {
        bytes: Cow::Owned(bytes),
        pristine: false,
    })
}

/// The far end's path before encoding: the entry's fixed `path`, else the far end's dialect's own
/// path for the wire model and the stream intent under the entry's `path_base`.
#[must_use]
pub fn upstream_path(lane: &Lane, operation: OpVerb, stream: bool) -> Option<String> {
    upstream_path_for(lane, operation, stream, lane.wire_model())
}

fn upstream_path_for(lane: &Lane, operation: OpVerb, stream: bool, model: &str) -> Option<String> {
    let rh = decl(lane.dialect).and_then(|d| d.handler)?;
    Some(match &lane.path {
        Some(p) => p.clone(),
        None if lane.invoke => {
            let mut path = String::new();
            super::invoke::write_path(model, stream, &mut path);
            path
        }
        None => {
            let mut path = String::new();
            rh.write_upstream_path(
                &EgressCtx {
                    operation,
                    model,
                    stream,
                    path_base: lane.path_base.as_deref(),
                },
                &mut path,
            );
            path
        }
    })
}

/// A generated Bedrock path ready to send. Its `modelId` is one URI segment, even for ARNs.
pub(super) fn bedrock_wire_path(lane: &Lane, operation: OpVerb, stream: bool) -> Option<String> {
    if lane.path.is_some() || !(lane.invoke || lane.dialect == PROTO_BEDROCK) {
        return None;
    }
    let model = lane.wire_model();
    if model.is_empty()
        || model == "."
        || model == ".."
        || model.bytes().any(|b| b <= 0x1f || b == 0x7f)
    {
        return None;
    }
    upstream_path_for(lane, operation, stream, &encode_uri_component(model))
}

/// Reject model identifiers that could perform path traversal or query/fragment injection when
/// interpolated into a URL-path dialect (Gemini or Bedrock).
fn validate_path_model(lane: &Lane) -> Result<(), &'static str> {
    if lane.path.is_some() {
        return Ok(());
    }
    let model = lane.wire_model();
    if lane.invoke || lane.dialect == PROTO_BEDROCK {
        if model.is_empty()
            || model == "."
            || model == ".."
            || model.bytes().any(|b| b <= 0x1f || b == 0x7f)
        {
            return Err("invalid model identifier for upstream URL path");
        }
    } else if lane.dialect == PROTO_GEMINI
        && (model.is_empty()
            || model
                .bytes()
                .any(|b| b <= 0x1f || b == 0x7f || matches!(b, b'?' | b'#' | b'\\' | b':'))
            || model
                .split('/')
                .any(|seg| seg.is_empty() || seg == "." || seg == "..")
            || (lane.upstream_model.is_none() && model.contains('/')))
    {
        return Err("invalid model identifier for upstream URL path");
    }
    Ok(())
}

/// The message a wire model that cannot be written as one path segment is answered with.
pub const DETAIL_MODEL_NOT_A_PATH_SEGMENT: &str =
    "The model name cannot be written into the provider's request path.";

/// Whether the generated `path` writes the wire model where it could leave its own segment: a `/`
/// opens another (`..` climbs one), a `?` or `#` ends the path, and `.` or `..` is a segment itself.
fn model_leaves_its_segment(lane: &Lane, operation: OpVerb, stream: bool, path: &str) -> bool {
    let model = lane.wire_model();
    let hostile =
        matches!(model, "." | "..") || model.bytes().any(|b| matches!(b, b'/' | b'?' | b'#'));
    hostile && upstream_path_for(lane, operation, stream, "").as_deref() != Some(path)
}

/// Select the generated endpoint for Gemini batch embeddings or OpenAI English audio translation.
/// A fixed provider path takes precedence over either operation variant.
pub(crate) fn caller_operation_path(
    arrived: &Arrived,
    lane: &Lane,
    path: String,
    audio_translation: bool,
    translated_gemini_batch: bool,
) -> String {
    if lane.path.is_some() {
        return path;
    }
    if translated_gemini_batch || relays_gemini_batch(arrived, lane) {
        return match path.rsplit_once(':') {
            Some((base, EMBED_CONTENT_ACTION)) => {
                format!("{base}:{BATCH_EMBED_CONTENTS_ACTION}")
            }
            _ => path,
        };
    }
    let translates = audio_translation
        && arrived.operation == OpVerb::TRANSCRIPTION
        && lane.dialect == PROTO_OPENAI
        && !lane.invoke;
    match path.strip_suffix(TRANSCRIPT_PATH) {
        Some(base) if translates => format!("{base}{TRANSLATION_PATH}"),
        _ => path,
    }
}

#[cfg(test)]
fn path_is_uri_unreserved(path: &str) -> bool {
    path.bytes().all(|b| {
        matches!(b,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/')
    })
}

/// RFC 3986 percent-encoding of a path, `/` kept: every byte outside the unreserved set is `%XX`.
#[cfg(test)]
#[must_use]
pub fn uri_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char);
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// The path as it goes on the wire and as a request signature canonicalises it: an unreserved path
/// is both; any other is percent-encoded on the wire and encoded twice for the signature.
#[cfg(test)]
#[must_use]
pub fn wire_and_canonical_path(url_path: &str) -> (String, String) {
    let (path, query) = match url_path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (url_path, None),
    };
    if path_is_uri_unreserved(path) {
        let wire = match query {
            Some(q) => format!("{path}?{q}"),
            None => path.to_string(),
        };
        return (wire, path.to_string());
    }
    let wire_path = uri_encode_path(path);
    let canonical = uri_encode_path(&wire_path);
    let wire = match query {
        Some(q) => format!("{wire_path}?{q}"),
        None => wire_path,
    };
    (wire, canonical)
}

/// Upper-case hex digits, as percent-encoding writes them.
const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Whether `b` is a path byte RFC 3986 leaves unencoded (`/` kept).
fn path_byte_unreserved(b: u8) -> bool {
    b == b'/' || uri_byte_unreserved(b)
}

fn uri_byte_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

/// The path and query as they go on the wire ([`wire_and_canonical_path`]'s wire half), encoded in
/// `url_path`'s own buffer: an unreserved path is returned as it came, any other has each byte
/// outside the unreserved set widened to `%XX` in place, the query kept as it came.
#[must_use]
pub fn wire_path(url_path: String) -> String {
    let path_len = url_path.find('?').unwrap_or(url_path.len());
    let encoded = url_path.as_bytes()[..path_len]
        .iter()
        .filter(|b| !path_byte_unreserved(**b))
        .count();
    if encoded == 0 {
        return url_path;
    }
    let mut bytes = url_path.into_bytes();
    let (old, extra) = (bytes.len(), 2 * encoded);
    bytes.resize(old + extra, 0);
    bytes.copy_within(path_len..old, path_len + extra);
    let mut w = path_len + extra;
    for r in (0..path_len).rev() {
        let b = bytes[r];
        if path_byte_unreserved(b) {
            w -= 1;
            bytes[w] = b;
        } else {
            w -= 3;
            bytes[w] = b'%';
            bytes[w + 1] = HEX[usize::from(b >> 4)];
            bytes[w + 2] = HEX[usize::from(b & 0x0f)];
        }
    }
    // Every byte of the path is ASCII now and the query is the caller's own UTF-8.
    String::from_utf8(bytes).unwrap_or_default()
}

/// Whether busbar governs the request header `name` (case-insensitive) for any dialect. The union,
/// not the arrival dialect's row: busbar reads its caller's credential from any of these carriers
/// whatever the dialect, so a name another dialect declares a credential is never handed a far end.
#[must_use]
pub fn governed(name: &str) -> bool {
    match name.len() {
        2 => name.eq_ignore_ascii_case("te"),
        6 => name.eq_ignore_ascii_case("cookie"),
        7 => {
            name.eq_ignore_ascii_case("trailer")
                || name.eq_ignore_ascii_case("upgrade")
                || name.eq_ignore_ascii_case("api-key")
        }
        9 => name.eq_ignore_ascii_case("x-api-key"),
        10 => {
            name.eq_ignore_ascii_case("connection")
                || name.eq_ignore_ascii_case("keep-alive")
                || name.eq_ignore_ascii_case("set-cookie")
                || name.eq_ignore_ascii_case("x-amz-date")
        }
        13 => name.eq_ignore_ascii_case("authorization"),
        14 => {
            name.eq_ignore_ascii_case("x-goog-api-key")
                || name.eq_ignore_ascii_case("openai-project")
        }
        16 => {
            name.eq_ignore_ascii_case("proxy-connection")
                || name.eq_ignore_ascii_case("x-goog-fieldmask")
        }
        17 => {
            name.eq_ignore_ascii_case("transfer-encoding")
                || name.eq_ignore_ascii_case("x-goog-quota-user")
        }
        18 => name.eq_ignore_ascii_case("proxy-authenticate"),
        19 => {
            name.eq_ignore_ascii_case("proxy-authorization")
                || name.eq_ignore_ascii_case("openai-organization")
                || name.eq_ignore_ascii_case("x-goog-user-project")
        }
        20 => {
            name.eq_ignore_ascii_case("x-amz-security-token")
                || name.eq_ignore_ascii_case("x-amz-content-sha256")
        }
        21 => name.eq_ignore_ascii_case("x-goog-request-params"),
        25 => name.eq_ignore_ascii_case("x-goog-api-format-version"),
        _ => false,
    }
}

/// Reference table-driven check kept for differential parity tests against [`governed`].
#[cfg(test)]
pub(crate) fn governed_table_ref(name: &str) -> bool {
    DIALECTS
        .iter()
        .flat_map(|d| d.governed_headers.iter())
        .chain(crate::dialect::NEVER_FORWARDED)
        .any(|g| name.eq_ignore_ascii_case(g))
}

/// Whether busbar governs the request query parameter `name` for a caller of `dialect` (its
/// credential and system parameters, declared as data in the dialect table). Leading `$` prefixes
/// (Google API system parameter aliases such as `$fields` / `$alt`) are stripped and compared
/// ASCII case-insensitively.
#[must_use]
pub fn governed_query(dialect: &str, name: &str) -> bool {
    let normalized = name.trim_start_matches('$');
    crate::dialect::dialect(dialect).is_some_and(|d| {
        d.governed_query
            .iter()
            .any(|g| normalized.eq_ignore_ascii_case(g))
    })
}

/// Decode query names for policy comparisons; the forwarded pair retains its original bytes.
fn decode_query_name(name: &str) -> String {
    let mut bytes = name.bytes();
    let mut decoded = Vec::with_capacity(name.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut lookahead = bytes.clone();
            let pair = lookahead.next().zip(lookahead.next());
            if let Some((hi, lo)) = pair
                .and_then(|(hi, lo)| char::from(hi).to_digit(16).zip(char::from(lo).to_digit(16)))
            {
                decoded.push((hi * 16 + lo) as u8);
                bytes = lookahead;
                continue;
            }
        }
        decoded.push(if byte == b'+' { b' ' } else { byte });
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The far end's target with the caller's own query on a same-dialect attempt (busbar is invisible to
/// upstreams): each caller parameter in the caller's order and spelling, except those the dialect
/// governs ([`governed_query`]) and those the target already sets (busbar's stream framing).
#[must_use]
pub fn with_caller_query(dialect: &str, target: &str, caller_query: &str) -> Option<String> {
    if crate::dialect::dialect(dialect).is_some_and(|d| d.fixed_target) {
        return None;
    }
    let key = |pair: &str| {
        let name = pair.split_once('=').map_or(pair, |(k, _)| k);
        decode_query_name(name)
    };
    let own: Vec<String> = target
        .split_once('?')
        .map(|(_, q)| q.split('&').map(key).collect())
        .unwrap_or_default();
    let added: Vec<&str> = caller_query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let k = key(p);
            let k_norm = k.trim_start_matches('$');
            !governed_query(dialect, &k)
                && !own
                    .iter()
                    .any(|o| o.trim_start_matches('$').eq_ignore_ascii_case(k_norm))
        })
        .collect();
    if added.is_empty() {
        return None;
    }
    let sep = if target.contains('?') { '&' } else { '?' };
    Some(format!("{target}{sep}{}", added.join("&")))
}

/// The provider's static head-field options for `lane` ([`crate::options`]) as `(name, value)`, split
/// by precedence: the operator's defaults (a same-dialect caller's own value of the name replaces
/// them) and the forced ones (sent whatever the caller sent; the dialect governs them).
#[must_use]
pub(crate) fn option_fields(lane: &Lane) -> (Vec<HeadField>, Vec<HeadField>) {
    let (forced, defaults): (Vec<_>, Vec<_>) = lane
        .options
        .iter()
        .filter(|o| o.place == Place::Header)
        .partition(|o| o.precedence == Precedence::Forced);
    let pairs = |v: Vec<&SetOption>| -> Vec<HeadField> {
        v.into_iter()
            .map(|o| (o.wire.clone(), o.value.as_bytes().to_vec()))
            .collect()
    };
    (pairs(defaults), pairs(forced))
}

/// Native static fields and option defaults, followed by the separately returned forced options.
pub(crate) fn default_head_fields(
    lane: &Lane,
    standard: [(&str, &[u8]); 3],
) -> (Vec<HeadField>, Vec<HeadField>) {
    head_fields_where(lane, standard, |_| true)
}

/// [`default_head_fields`] holding only the fields `keep` names (the forced options are returned whole:
/// the caller filters them as it appends them).
pub(crate) fn head_fields_where(
    lane: &Lane,
    standard: [(&str, &[u8]); 3],
    keep: impl Fn(&str) -> bool,
) -> (Vec<HeadField>, Vec<HeadField>) {
    let (defaults, forced) = option_fields(lane);
    let mut fields: Vec<HeadField> = lane
        .statics
        .iter()
        .filter(|(n, _)| keep(n))
        .map(|(n, v)| {
            let value = defaults
                .iter()
                .find(|(d, _)| n.eq_ignore_ascii_case(d))
                .map_or_else(|| v.as_bytes().to_vec(), |(_, d)| d.clone());
            ((*n).to_string(), value)
        })
        .collect();
    // The far request owns its head: each standard field is copied once, here, from the caller's borrow.
    fields.extend(
        standard
            .into_iter()
            .filter(|(name, _)| keep(name))
            .map(|(name, value)| (name.to_string(), value.to_vec())),
    );
    fields.extend(
        defaults.into_iter().filter(|(d, _)| {
            keep(d) && !lane.statics.iter().any(|(n, _)| n.eq_ignore_ascii_case(d))
        }),
    );
    (fields, forced)
}

/// The target with the provider's static query options for `lane` ([`crate::options`]): a default is
/// added unless the target already has the name (a same-dialect caller's value, or busbar's stream
/// framing); a forced one replaces any value the target carries. Names compare as [`governed_query`]
/// compares them.
#[must_use]
pub fn with_option_query(lane: &Lane, target: String) -> String {
    let mut opts = lane
        .options
        .iter()
        .filter(|o| o.place == Place::Query)
        .peekable();
    if opts.peek().is_none()
        || crate::dialect::dialect(lane.dialect).is_some_and(|d| d.fixed_target)
    {
        return target;
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let key = |pair: &str| {
        let name = pair.split_once('=').map_or(pair, |(k, _)| k);
        decode_query_name(name)
    };
    let mut pairs: Vec<String> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    let same = |pair: &str, wire: &str| {
        key(pair)
            .trim_start_matches('$')
            .eq_ignore_ascii_case(wire.trim_start_matches('$'))
    };
    for o in opts {
        let present = pairs.iter().any(|p| same(p, &o.wire));
        match o.precedence {
            Precedence::CallerWins if present => continue,
            Precedence::CallerWins => {}
            Precedence::Forced => pairs.retain(|p| !same(p, &o.wire)),
        }
        pairs.push(format!("{}={}", o.wire, encode_uri_component(&o.value)));
    }
    if pairs.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", pairs.join("&"))
    }
}

/// RFC 3986 percent-encoding of a path segment or query value.
fn encode_uri_component(value: &str) -> Cow<'_, str> {
    if value.bytes().all(uri_byte_unreserved) {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if uri_byte_unreserved(b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    Cow::Owned(out)
}

/// A value a head field can carry as text: visible ASCII and the tab.
fn legal_field_value(v: &[u8]) -> bool {
    v.iter().all(|b| *b == b'\t' || (0x20..0x7f).contains(b))
}

/// The `accept` field: busbar's own answer framing (the operation's single answer or its dialect's
/// stream framing), written on every far request and never replaced by a same-dialect caller's value
/// (the oracle's same-dialect cells carry busbar's `application/json`, not the caller's `*/*`).
const ACCEPT: &str = "accept";

/// The field naming the body's framing.
const CONTENT_TYPE: &str = "content-type";

/// Maximum total fields handled on the stack without a hash map in [`HeadPlan::emit`] and
/// [`forward_over`]: room for the fields an SDK and its proxies send.
const SMALL_HEAD_LIMIT: usize = 32;

/// Emit `(name, value)` with `name` ASCII-lowercased, borrowing `name` directly when it already
/// holds no uppercase ASCII byte and using a small stack buffer otherwise.
#[inline]
pub(crate) fn emit_lower_name<'v, E>(
    name: &str,
    value: &'v [u8],
    emit: &mut impl FnMut(&str, &'v [u8]) -> Result<(), E>,
) -> Result<(), E> {
    if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        return emit(name, value);
    }
    let bytes = name.as_bytes();
    if bytes.len() <= 128 {
        let mut buf = [0u8; 128];
        buf[..bytes.len()].copy_from_slice(bytes);
        buf[..bytes.len()].make_ascii_lowercase();
        let lower = std::str::from_utf8(&buf[..bytes.len()])
            .expect("ASCII lowercasing preserves valid UTF-8");
        emit(lower, value)
    } else {
        let lower = name.to_ascii_lowercase();
        emit(&lower, value)
    }
}

#[inline]
fn lower_cow(name: &str) -> Cow<'_, str> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

#[inline]
fn is_forced_header(lane: &Lane, name: &str) -> bool {
    lane.options.iter().any(|o| {
        o.place == Place::Header
            && o.precedence == Precedence::Forced
            && o.wire.eq_ignore_ascii_case(name)
    })
}

/// Borrowed plan for an attempt's upstream head fields, validated before any wire bytes are
/// emitted and streamed directly to a sink without rebuilding owned `String`/`Vec<u8>` pairs.
pub(crate) struct HeadPlan<'a> {
    content_type: &'a str,
    user_agent: &'static str,
    accept: &'a str,
    same_dialect: bool,
}

impl<'a> HeadPlan<'a> {
    fn build(
        lane: &Lane,
        handler: &dyn OperationHandler,
        arrived: &'a Arrived,
        body_is_json: bool,
        wants_stream: bool,
    ) -> Result<Self, Answer> {
        let egress = lane.dialect;
        let far = decl(egress);
        // The head names the body that is written: a same-dialect relay keeps the caller's framing;
        // a translated body is the far operation's own wire (JSON, or the multipart form an OpenAI
        // transcription is), whatever the caller's body was.
        let content_type: &'a str = if arrived.dialect == egress {
            if body_is_json {
                APPLICATION_JSON
            } else {
                &arrived.content_type
            }
        } else {
            far.and_then(|d| d.handler)
                .and_then(|rh| rh.operation_handler(arrived.operation))
                .map_or(APPLICATION_JSON, |h| h.egress_request_content_type())
        };
        if !legal_field_value(content_type.as_bytes()) {
            return Err(internal(arrived.dialect));
        }
        let user_agent = far.map_or(crate::codec::protocol::EGRESS_UA_DEFAULT, |d| {
            d.egress_user_agent
        });
        let stream_accept = far.map_or(crate::codec::protocol::TEXT_EVENT_STREAM, |d| {
            d.egress_stream_accept
        });
        let accept = handler.egress_accept(stream_accept, wants_stream);
        Ok(Self {
            content_type,
            user_agent,
            accept,
            same_dialect: arrived.dialect == egress,
        })
    }

    fn for_each_own<'b>(&self, lane: &'b Lane, mut f: impl FnMut(&'b str, &'b [u8]))
    where
        'a: 'b,
    {
        for (n, v) in lane.statics {
            let value = lane
                .options
                .iter()
                .find(|o| {
                    o.place == Place::Header
                        && o.precedence == Precedence::CallerWins
                        && n.eq_ignore_ascii_case(&o.wire)
                })
                .map_or(v.as_bytes(), |o| o.value.as_bytes());
            f(n, value);
        }
        f(CONTENT_TYPE, self.content_type.as_bytes());
        f("user-agent", self.user_agent.as_bytes());
        f(ACCEPT, self.accept.as_bytes());
        for o in &lane.options {
            if o.place == Place::Header
                && o.precedence == Precedence::CallerWins
                && !lane
                    .statics
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case(&o.wire))
            {
                f(o.wire.as_str(), o.value.as_bytes());
            }
        }
    }

    fn emit_forced<E>(
        lane: &Lane,
        emit: &mut impl FnMut(&str, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        for o in &lane.options {
            if o.place == Place::Header && o.precedence == Precedence::Forced {
                emit(o.wire.as_str(), o.value.as_bytes())?;
            }
        }
        Ok(())
    }

    /// Emit every upstream head field in order directly to `emit` without allocating owned
    /// field names or values on the common path ([`SMALL_HEAD_LIMIT`] fields at most). A body has one
    /// framing, so a caller's repeated `content-type` goes out as its first value alone.
    pub(crate) fn emit<E>(
        &self,
        lane: &Lane,
        caller: HeadFields<'_>,
        mut emit: impl FnMut(&str, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if !self.same_dialect {
            let mut err: Option<E> = None;
            self.for_each_own(lane, |n, v| {
                if err.is_none() {
                    err = emit(n, v).err();
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
            return Self::emit_forced(lane, &mut emit);
        }

        let upper_bound = lane.statics.len() + 3 + lane.options.len() + caller.len();
        if upper_bound <= SMALL_HEAD_LIMIT {
            let mut names: [&str; SMALL_HEAD_LIMIT] = [""; SMALL_HEAD_LIMIT];
            let mut firsts: [&[u8]; SMALL_HEAD_LIMIT] = [b""; SMALL_HEAD_LIMIT];
            let mut extras: [Option<Vec<&[u8]>>; SMALL_HEAD_LIMIT] =
                [const { None }; SMALL_HEAD_LIMIT];
            let mut from_caller: [bool; SMALL_HEAD_LIMIT] = [false; SMALL_HEAD_LIMIT];
            let mut len = 0usize;

            self.for_each_own(lane, |name, value| {
                if let Some(pos) = names[..len]
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(name))
                {
                    extras[pos].get_or_insert_with(Vec::new).push(value);
                } else {
                    names[len] = name;
                    firsts[len] = value;
                    from_caller[len] = false;
                    len += 1;
                }
            });

            for &(name_bytes, value) in caller {
                let Ok(name) = std::str::from_utf8(name_bytes) else {
                    continue;
                };
                if governed(name)
                    || name.eq_ignore_ascii_case(ACCEPT)
                    || is_forced_header(lane, name)
                {
                    continue;
                }
                if let Some(pos) = names[..len]
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(name))
                {
                    if !from_caller[pos] {
                        firsts[pos] = value;
                        if let Some(rest) = &mut extras[pos] {
                            rest.clear();
                        }
                        from_caller[pos] = true;
                    } else if !name.eq_ignore_ascii_case(CONTENT_TYPE) {
                        extras[pos].get_or_insert_with(Vec::new).push(value);
                    }
                } else {
                    names[len] = name;
                    firsts[len] = value;
                    from_caller[len] = true;
                    len += 1;
                }
            }

            for i in 0..len {
                if from_caller[i] {
                    emit_lower_name(names[i], firsts[i], &mut emit)?;
                    if let Some(rest) = &extras[i] {
                        for &value in rest {
                            emit_lower_name(names[i], value, &mut emit)?;
                        }
                    }
                } else {
                    emit(names[i], firsts[i])?;
                    if let Some(rest) = &extras[i] {
                        for &value in rest {
                            emit(names[i], value)?;
                        }
                    }
                }
            }
            return Self::emit_forced(lane, &mut emit);
        }

        // Large head (more than `SMALL_HEAD_LIMIT` fields): keep O(n) via HashMap while still
        // borrowing values and already-lowercase names.
        let mut positions: foldhash::HashMap<Cow<'_, str>, (usize, bool)> =
            foldhash::HashMap::default();
        type BorrowedHeadSlot<'h> = (Cow<'h, str>, &'h [u8], Vec<&'h [u8]>);
        let mut named: Vec<BorrowedHeadSlot<'_>> = Vec::new();
        self.for_each_own(lane, |name, value| {
            let key = lower_cow(name);
            match positions.entry(key) {
                Entry::Vacant(entry) => {
                    let key_for_slot = entry.key().clone();
                    entry.insert((named.len(), false));
                    named.push((key_for_slot, value, Vec::new()));
                }
                Entry::Occupied(entry) => {
                    named[entry.get().0].2.push(value);
                }
            }
        });
        for &(name_bytes, value) in caller {
            let Ok(name) = std::str::from_utf8(name_bytes) else {
                continue;
            };
            if governed(name) || name.eq_ignore_ascii_case(ACCEPT) || is_forced_header(lane, name) {
                continue;
            }
            let key = lower_cow(name);
            match positions.entry(key) {
                Entry::Vacant(entry) => {
                    let key_for_slot = entry.key().clone();
                    entry.insert((named.len(), true));
                    named.push((key_for_slot, value, Vec::new()));
                }
                Entry::Occupied(mut entry) => {
                    let (position, has_forwarded) = entry.get_mut();
                    let (_, first, rest) = &mut named[*position];
                    if !*has_forwarded {
                        *first = value;
                        rest.clear();
                        *has_forwarded = true;
                    } else if !name.eq_ignore_ascii_case(CONTENT_TYPE) {
                        rest.push(value);
                    }
                }
            }
        }
        for (name, first, rest) in named {
            emit(name.as_ref(), first)?;
            for value in rest {
                emit(name.as_ref(), value)?;
            }
        }
        Self::emit_forced(lane, &mut emit)
    }

    fn collect_owned(&self, lane: &Lane, caller: HeadFields<'_>) -> Vec<HeadField> {
        let mut out = Vec::new();
        let _ = self.emit::<std::convert::Infallible>(lane, caller, |name, value| {
            out.push((name.to_owned(), value.to_vec()));
            Ok(())
        });
        out
    }
}

/// Stream upstream head fields for a fast same-dialect OpenAI Chat non-streaming request (empty
/// `lane.statics` and empty `lane.options`) directly from `caller_headers`, matching
/// [`HeadPlan::emit`] byte-for-byte without intermediate `Caller` round-tripping.
pub(crate) fn emit_fast_openai_headers<'a, E>(
    caller_headers: impl ExactSizeIterator<Item = (&'a str, &'a [u8])>,
    mut emit: impl FnMut(&str, &'a [u8]) -> Result<(), E>,
) -> Result<(), E> {
    let openai_ua = crate::codec::registry::OPENAI_EGRESS_USER_AGENT.as_bytes();
    let upper_bound = 3 + caller_headers.len();
    if upper_bound <= SMALL_HEAD_LIMIT {
        let mut names: [&str; SMALL_HEAD_LIMIT] = [""; SMALL_HEAD_LIMIT];
        let mut firsts: [&[u8]; SMALL_HEAD_LIMIT] = [b""; SMALL_HEAD_LIMIT];
        let mut extras: [Option<Vec<&[u8]>>; SMALL_HEAD_LIMIT] = [const { None }; SMALL_HEAD_LIMIT];
        let mut from_caller: [bool; SMALL_HEAD_LIMIT] = [false; SMALL_HEAD_LIMIT];

        names[0] = CONTENT_TYPE;
        firsts[0] = APPLICATION_JSON.as_bytes();
        names[1] = "user-agent";
        firsts[1] = openai_ua;
        names[2] = ACCEPT;
        firsts[2] = APPLICATION_JSON.as_bytes();
        let mut len = 3usize;

        for (name, value) in caller_headers {
            if governed(name) || name.eq_ignore_ascii_case(ACCEPT) {
                continue;
            }
            if let Some(pos) = names[..len]
                .iter()
                .position(|n| n.eq_ignore_ascii_case(name))
            {
                if !from_caller[pos] {
                    firsts[pos] = value;
                    if let Some(rest) = &mut extras[pos] {
                        rest.clear();
                    }
                    from_caller[pos] = true;
                } else if !name.eq_ignore_ascii_case(CONTENT_TYPE) {
                    extras[pos].get_or_insert_with(Vec::new).push(value);
                }
            } else {
                names[len] = name;
                firsts[len] = value;
                from_caller[len] = true;
                len += 1;
            }
        }

        for i in 0..len {
            if from_caller[i] {
                emit_lower_name(names[i], firsts[i], &mut emit)?;
                if let Some(rest) = &extras[i] {
                    for &value in rest {
                        emit_lower_name(names[i], value, &mut emit)?;
                    }
                }
            } else {
                emit(names[i], firsts[i])?;
            }
        }
        return Ok(());
    }

    let mut positions: foldhash::HashMap<Cow<'_, str>, (usize, bool)> =
        foldhash::HashMap::default();
    type BorrowedHeadSlot<'h> = (Cow<'h, str>, &'h [u8], Vec<&'h [u8]>);
    let mut named: Vec<BorrowedHeadSlot<'_>> = Vec::with_capacity(upper_bound);
    for (name, value) in [
        (CONTENT_TYPE, APPLICATION_JSON.as_bytes()),
        ("user-agent", openai_ua),
        (ACCEPT, APPLICATION_JSON.as_bytes()),
    ] {
        positions.insert(Cow::Borrowed(name), (named.len(), false));
        named.push((Cow::Borrowed(name), value, Vec::new()));
    }
    for (name, value) in caller_headers {
        if governed(name) || name.eq_ignore_ascii_case(ACCEPT) {
            continue;
        }
        let key = lower_cow(name);
        match positions.entry(key) {
            Entry::Vacant(entry) => {
                let key_for_slot = entry.key().clone();
                entry.insert((named.len(), true));
                named.push((key_for_slot, value, Vec::new()));
            }
            Entry::Occupied(mut entry) => {
                let (position, has_forwarded) = entry.get_mut();
                let (_, first, rest) = &mut named[*position];
                if !*has_forwarded {
                    *first = value;
                    rest.clear();
                    *has_forwarded = true;
                } else if !name.eq_ignore_ascii_case(CONTENT_TYPE) {
                    rest.push(value);
                }
            }
        }
    }
    for (name, first, rest) in named {
        emit(name.as_ref(), first)?;
        for value in rest {
            emit(name.as_ref(), value)?;
        }
    }
    Ok(())
}

/// The caller's forwarded fields laid over busbar's own as an `http::HeaderMap` lays them (one
/// position per name, where first inserted): a name busbar already writes keeps its position and takes
/// the caller's values; a new name is appended in the caller's order; all values of a repeated name
/// stay together at its position.
fn forward_over(mut own: Vec<HeadField>, mut forwarded: Vec<HeadField>) -> Vec<HeadField> {
    if own.len() + forwarded.len() <= SMALL_HEAD_LIMIT {
        type OwnedHeadSlot<'h> = (&'h str, Vec<u8>, Vec<Vec<u8>>, bool);
        let mut named: Vec<OwnedHeadSlot<'_>> = Vec::with_capacity(own.len() + forwarded.len());
        for (from_caller, fields) in [(false, &mut own), (true, &mut forwarded)] {
            for (name, value) in fields {
                let name = name.as_str();
                let value = std::mem::take(value);
                if let Some((_, first, rest, has_forwarded)) =
                    named.iter_mut().find(|(n, _, _, _)| *n == name)
                {
                    if from_caller && !*has_forwarded {
                        *first = value;
                        rest.clear();
                        *has_forwarded = true;
                    } else {
                        rest.push(value);
                    }
                } else {
                    named.push((name, value, Vec::new(), from_caller));
                }
            }
        }
        return named
            .into_iter()
            .flat_map(|(name, first, rest, _)| {
                std::iter::once(first)
                    .chain(rest)
                    .map(move |value| (name.to_owned(), value))
            })
            .collect();
    }
    let mut positions: foldhash::HashMap<&str, (usize, bool)> = foldhash::HashMap::default();
    // A group keeps its first value inline, so single-valued names need no separate allocation.
    let mut named = Vec::new();
    for (from_caller, fields) in [(false, &mut own), (true, &mut forwarded)] {
        for (name, value) in fields {
            let name = name.as_str();
            let value = std::mem::take(value);
            match positions.entry(name) {
                Entry::Vacant(entry) => {
                    entry.insert((named.len(), from_caller));
                    named.push((name, value, Vec::new()));
                }
                Entry::Occupied(mut entry) => {
                    let (position, has_forwarded) = entry.get_mut();
                    let (_, first, rest) = &mut named[*position];
                    if from_caller && !*has_forwarded {
                        *first = value;
                        rest.clear();
                        *has_forwarded = true;
                    } else {
                        rest.push(value);
                    }
                }
            }
        }
    }
    named
        .into_iter()
        .flat_map(|(name, first, rest)| {
            std::iter::once(first)
                .chain(rest)
                .map(move |value| (name.to_owned(), value))
        })
        .collect()
}

/// Apply the same native caller forwarding rules to the dedicated JSON Interactions adapter.
/// Preserve JSON framing, the configured billing-project header and operator-forced fields;
/// the kernel supplies governed credentials.
pub(crate) fn native_forward_fields<'a>(
    lane: &Lane,
    own: Vec<(String, Vec<u8>)>,
    caller: impl IntoIterator<Item = (&'a [u8], &'a [u8])>,
) -> Vec<(String, Vec<u8>)> {
    let forwarded = caller
        .into_iter()
        .filter_map(|(name, value)| {
            let name = std::str::from_utf8(name).ok()?.to_ascii_lowercase();
            let forced = lane.options.iter().any(|o| {
                o.place == Place::Header
                    && o.precedence == Precedence::Forced
                    && o.wire.eq_ignore_ascii_case(&name)
            });
            (!governed(&name)
                && name != ACCEPT
                && name != CONTENT_TYPE
                && name != "x-goog-user-project"
                && !forced)
                .then(|| (name, value.to_vec()))
        })
        .collect();
    forward_over(own, forwarded)
}

/// One attempt's upstream request before its head fields are materialized: callers that stream
/// fields directly to an output sink avoid allocating owned `Vec<(String, Vec<u8>)>` headers.
pub(crate) struct BuiltRequest<'a> {
    pub verb: &'static str,
    pub target: Cow<'static, str>,
    pub body: Cow<'a, [u8]>,
    pub pristine: bool,
    /// True when `body` came from a same-dialect JSON object relay whose unique-key check already
    /// succeeded and every subsequent splice preserved uniqueness.
    pub unique_verified: bool,
    pub dropped_controls: Vec<String>,
    head: HeadPlan<'a>,
    wants_stream: bool,
    ingress: &'static str,
}

impl<'a> BuiltRequest<'a> {
    /// Stream non-invoke head fields directly to `emit` without allocating owned header strings/values.
    pub(crate) fn emit_fields<E>(
        &self,
        lane: &Lane,
        caller: HeadFields<'_>,
        emit: impl FnMut(&str, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.head.emit(lane, caller, emit)
    }

    /// Materialize into an owned [`FarRequest`] (used by [`build`] and by `lane.invoke` requests).
    pub(crate) fn into_far_request(
        self,
        lane: &Lane,
        caller: HeadFields<'_>,
    ) -> Result<FarRequest, Answer> {
        let fields = self.head.collect_owned(lane, caller);
        let (fields, body, pristine) = if lane.invoke {
            let body = super::invoke::body_from_fields(&self.body, &fields)
                .ok_or_else(|| internal(self.ingress))?;
            let fields = super::invoke::fields(fields, self.wants_stream);
            (fields, body.into(), false)
        } else {
            let body = match self.body {
                Cow::Borrowed(slice) => bytes::Bytes::copy_from_slice(slice),
                Cow::Owned(vec) => bytes::Bytes::from(vec),
            };
            (fields, body, self.pristine)
        };
        Ok(FarRequest {
            verb: self.verb,
            target: self.target.into_owned(),
            fields,
            body,
            pristine,
            dropped_controls: self.dropped_controls,
        })
    }
}

/// Zero-allocation static upstream path for fixed-path chat dialects when no custom path,
/// `path_base`, caller query, or query-placed provider option applies.
#[inline]
fn static_chat_upstream_path(lane: &Lane, arrived: &Arrived) -> Option<&'static str> {
    if arrived.operation != OpVerb::CHAT
        || lane.path.is_some()
        || lane.invoke
        || lane.path_base.is_some()
        || arrived.query.is_some()
        || lane.options.iter().any(|o| o.place == Place::Query)
    {
        return None;
    }
    if lane.dialect == PROTO_OPENAI {
        Some("/v1/chat/completions")
    } else if lane.dialect == PROTO_ANTHROPIC {
        Some("/v1/messages")
    } else if lane.dialect == PROTO_RESPONSES {
        Some("/v1/responses")
    } else if lane.dialect == PROTO_COHERE {
        Some("/v2/chat")
    } else {
        None
    }
}

/// Build one attempt's far-end request for a resolved [`Lane`] directly, without constructing a
/// temporary one-lane [`Shaping`] table or copying upstream header names/values.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_for_lane<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    arrived: &'a mut Arrived,
    intent: StreamIntent,
    lane: &Lane,
    reasoning: bool,
    default_max_tokens: u32,
    reasoning_budgets: [u32; 4],
    translate_cap: usize,
) -> Result<BuiltRequest<'a>, Answer> {
    let ingress = arrived.dialect;
    if let Some((message, audit)) = crate::codec::registry::native_operation_refusal(
        arrived.operation,
        lane.dialect,
        lane.invoke || lane.path.is_some() || lane.path_base.is_some(),
    ) {
        arrived.release_tree();
        // A count goes only where the far end counts it; no member's dialect stands in for it.
        return Err(Answer {
            audit: Some(audit.into()),
            ..answer(ingress, 400, KIND_INVALID_REQUEST, message)
        });
    }
    let handler = decl(ingress)
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(arrived.operation))
        .ok_or_else(|| internal(ingress))?;
    let body_is_json = arrived.is_json();
    let ask_usage = usage_unasked(ingress, lane, &intent, body_is_json);
    // The caller's checked document: a crossing reads it, a same-dialect relay reads only its prompt
    // cache controls off it in place (SR5: its body goes out as byte-level splices, no tree).
    // Convert the translated bytes to owned `bytes::Bytes` inside the block so every borrow of
    // `arrived` ends before we drop and wipe the bridge tree right after translation finishes.
    let (translated_body, dropped_controls, audio_translation, gemini_batch, relay) = {
        let hop_v = arrived.doc();
        let (t, relay) = translate_request_indexed(
            host,
            ingress,
            &arrived.path,
            arrived.operation,
            lane.shape(),
            default_max_tokens,
            reasoning_budgets,
            reasoning,
            hop_v,
            &arrived.content_type,
            &arrived.body,
            arrived.scan_index(),
            ask_usage,
            || arrived.unique_json(),
        );
        let gemini_batch = t.gemini_batch;
        let audio_translation = t.audio_translation;
        let dropped_controls = t.dropped_controls;
        let translated_body = t.outcome.and_then(|mut translated| {
            if gemini_batch && translated.bytes.len() > translate_cap {
                return Err(gemini_batch_over_cap(ingress));
            }
            if relays_gemini_batch(arrived, lane) {
                relay_gemini_batch_models(
                    &mut translated,
                    &arrived.model,
                    lane.wire_model(),
                    translate_cap,
                )?;
            }
            let pristine = translated.pristine;
            let owned_body = match translated.bytes {
                // Unchanged relay borrows directly from `arrived.body` after the tree is released.
                Cow::Borrowed(_) => None,
                Cow::Owned(bytes) => Some(bytes),
            };
            Ok((owned_body, pristine))
        });
        (
            translated_body,
            dropped_controls,
            audio_translation,
            gemini_batch,
            relay,
        )
    };
    let stream_is_ambiguous = stream_is_ambiguous(arrived, lane, handler, body_is_json);
    arrived.release_tree();
    let (owned_body, pristine) = translated_body?;
    if stream_is_ambiguous {
        return Err(answer(
            ingress,
            400,
            KIND_INVALID_REQUEST,
            DETAIL_STREAM_NOT_BOOLEAN,
        ));
    }
    let body: Cow<'a, [u8]> = match owned_body {
        None => Cow::Borrowed(arrived.body.as_ref()),
        Some(bytes) => Cow::Owned(bytes),
    };
    let (body, edited) = if ask_usage && !relay.usage_asked {
        // The arrival's members are the body's own only while nothing was spliced into it.
        let scan_index = pristine.then(|| arrived.scan_index()).flatten();
        inject_stream_usage(ingress, body, scan_index)?
    } else {
        (body, false)
    };
    let target: Cow<'static, str> = if let Some(static_path) =
        static_chat_upstream_path(lane, arrived)
    {
        Cow::Borrowed(static_path)
    } else {
        if let Err(detail) = validate_path_model(lane) {
            return Err(answer(ingress, 400, KIND_INVALID_REQUEST, detail));
        }
        let mut target =
            if let Some(path) = bedrock_wire_path(lane, arrived.operation, intent.wants_stream) {
                path
            } else {
                let path = upstream_path(lane, arrived.operation, intent.wants_stream)
                    .ok_or_else(|| internal(ingress))?;
                if model_leaves_its_segment(lane, arrived.operation, intent.wants_stream, &path) {
                    return Err(answer(
                        ingress,
                        400,
                        KIND_INVALID_REQUEST,
                        DETAIL_MODEL_NOT_A_PATH_SEGMENT,
                    ));
                }
                wire_path(caller_operation_path(
                    arrived,
                    lane,
                    path,
                    audio_translation,
                    gemini_batch,
                ))
            };
        if ingress == lane.dialect {
            if let Some(t) = arrived
                .query
                .as_deref()
                .and_then(|q| with_caller_query(ingress, &target, q))
            {
                target = t;
            }
        }
        Cow::Owned(with_option_query(lane, target))
    };
    let head = HeadPlan::build(lane, handler, arrived, body_is_json, intent.wants_stream)?;
    Ok(BuiltRequest {
        verb: "POST",
        target,
        body,
        pristine: pristine && !edited,
        unique_verified: relay.unique_verified,
        dropped_controls,
        head,
        wants_stream: intent.wants_stream,
        ingress,
    })
}

/// Build one attempt's far-end request for `member` of `pool`.
#[cfg(test)]
pub fn build(
    host: &dyn crate::codec::cells::CodecHost,
    arrived: &Arrived,
    caller: HeadFields<'_>,
    shaping: &Shaping,
    pool: &str,
    member: &str,
) -> Result<FarRequest, Answer> {
    let ingress = arrived.dialect;
    let lane = shaping.lane(member).ok_or_else(|| internal(ingress))?;
    let reasoning = shaping.reasoning(pool, member).unwrap_or(lane.reasoning);
    let mut arrived = arrived.clone();
    let intent = super::handler_of(&arrived)
        .map(|h| stream_intent_arrived(h, &arrived))
        .unwrap_or_default();
    let built = build_for_lane(
        host,
        &mut arrived,
        intent,
        lane,
        reasoning,
        shaping.default_max_tokens,
        shaping.reasoning_budgets,
        shaping.translate_cap(),
    )?;
    built.into_far_request(lane, caller)
}

/// The caller's `stream_options` is not an object, so usage cannot be asked for.
pub const DETAIL_STREAM_OPTIONS_NOT_OBJECT: &str =
    "Invalid type for 'stream_options': expected an object.";

/// The caller's `stream` is neither a boolean nor null, so what the far end makes of it is unknown.
const DETAIL_STREAM_NOT_BOOLEAN: &str = "Invalid type for 'stream': expected a boolean.";

/// Whether a relayed body names a `stream` that is no boolean to a far end that reports usage only when
/// asked: busbar reads no stream in it, and a far end that does would stream an answer unmetered. A
/// null is no stream to either.
fn stream_is_ambiguous(
    arrived: &Arrived,
    lane: &Lane,
    handler: &dyn OperationHandler,
    body_is_json: bool,
) -> bool {
    arrived.dialect == lane.dialect
        && body_is_json
        && decl(lane.dialect).is_some_and(|d| d.stream_usage_requires_opt_in)
        && handler
            .stream_member()
            .and_then(|member| arrived.top_member(member))
            .is_some_and(|stream| !stream.is_null() && stream.as_bool().is_none())
}

/// Whether a request is to be asked for its usage: it streams from a far end that reports usage only
/// when asked, and the caller did not ask already.
fn usage_unasked(ingress: &str, lane: &Lane, intent: &StreamIntent, body_is_json: bool) -> bool {
    let already_opted_in = ingress == lane.dialect && intent.client_include_usage;
    intent.wants_stream
        && body_is_json
        && decl(lane.dialect).is_some_and(|d| d.stream_usage_requires_opt_in)
        && !already_opted_in
}

/// A streamed request asked for its usage: the governed METERING edit
/// (`stream_options.include_usage`), a byte splice. The body, and whether it was edited.
fn inject_stream_usage<'a>(
    ingress: &'static str,
    payload: Cow<'a, [u8]>,
    scan_index: Option<&crate::codec::wire::scan::ScanIndex>,
) -> Result<(Cow<'a, [u8]>, bool), Answer> {
    match try_inject_stream_include_usage_indexed(&payload, scan_index) {
        Ok(Some(edited)) => Ok((Cow::Owned(edited), true)),
        Ok(None) => Ok((payload, false)),
        Err(()) => Err(answer(
            ingress,
            400,
            KIND_INVALID_REQUEST,
            DETAIL_STREAM_OPTIONS_NOT_OBJECT,
        )),
    }
}

/// The member a streamed request is asked for its usage with, and the object it lives in.
const STREAM_OPTIONS: &str = "stream_options";
/// The opt-in member itself.
const INCLUDE_USAGE: &str = "include_usage";

/// The value [`STREAM_OPTIONS`] is made with.
const STREAM_OPTIONS_OBJ: &[u8] = br#"{"include_usage":true}"#;

/// One byte-level cut of a body: `start..end` gives way to `with`.
struct Cut<'a> {
    start: usize,
    end: usize,
    with: Cow<'a, [u8]>,
}

impl Cut<'_> {
    /// Write `body` from `at` through this cut onto `out`; where `body` goes on.
    fn put(&self, out: &mut Vec<u8>, body: &[u8], at: usize) -> usize {
        out.extend_from_slice(&body[at..self.start]);
        out.extend_from_slice(&self.with);
        self.end
    }
}

/// How a body is asked for its usage, read off its recorded top-level members.
enum UsageEdit {
    /// This one cut asks.
    Cut(Cut<'static>),
    /// It asks already.
    Asked,
    /// The body, or its `stream_options`, is no object.
    NotAnObject,
    /// It names `stream_options` more than once: the general edit decides.
    Repeated,
}

/// The edit that asks `payload`, whose members `index` recorded, for its usage.
fn usage_edit(payload: &[u8], index: &crate::codec::wire::scan::ScanIndex) -> UsageEdit {
    if !index.object {
        return UsageEdit::NotAnObject;
    }
    let mut named = index
        .members
        .iter()
        .filter(|m| m.is(payload, STREAM_OPTIONS));
    let Some(m) = named.next() else {
        let insert: &'static [u8] = if index.members.is_empty() {
            br#""stream_options":{"include_usage":true}"#
        } else {
            br#""stream_options":{"include_usage":true},"#
        };
        let at = index.span.0 + 1;
        return UsageEdit::Cut(Cut {
            start: at,
            end: at,
            with: Cow::Borrowed(insert),
        });
    };
    if named.next().is_some() {
        return UsageEdit::Repeated;
    }
    let value = &payload[m.value_start..m.value_end];
    let with = if value == b"null" {
        Cow::Borrowed(STREAM_OPTIONS_OBJ)
    } else {
        let Some(inner) = spans::members(value, 0) else {
            return UsageEdit::NotAnObject;
        };
        if inner
            .last(INCLUDE_USAGE)
            .is_some_and(|inc| value[inc.value_start..inc.value_end].trim_ascii() == b"true")
        {
            return UsageEdit::Asked;
        }
        let set = [Edit::Set(INCLUDE_USAGE, Cow::Borrowed(b"true"))];
        match spans::apply(value, &inner, &set) {
            Some(edited) => Cow::Owned(edited),
            None => return UsageEdit::NotAnObject,
        }
    };
    UsageEdit::Cut(Cut {
        start: m.value_start,
        end: m.value_end,
        with,
    })
}

/// Ask a streamed request for its usage without taking ownership of `payload`: returns `Ok(None)`
/// when already opted in, `Ok(Some(edited))` with a single output allocation when modified, and
/// `Err(())` when `payload` is not a JSON object or `stream_options` is not an object/null.
/// Uses `scan_index` when available on a pristine body to avoid rescanning the full request body.
fn try_inject_stream_include_usage_indexed(
    payload: &[u8],
    scan_index: Option<&crate::codec::wire::scan::ScanIndex>,
) -> Result<Option<Vec<u8>>, ()> {
    match scan_index.map(|index| usage_edit(payload, index)) {
        Some(UsageEdit::Cut(cut)) => {
            let kept = payload.len() - (cut.end - cut.start);
            let mut out = Vec::with_capacity(kept + cut.with.len());
            let at = cut.put(&mut out, payload, 0);
            out.extend_from_slice(&payload[at..]);
            return Ok(Some(out));
        }
        Some(UsageEdit::Asked) => return Ok(None),
        Some(UsageEdit::NotAnObject) => return Err(()),
        Some(UsageEdit::Repeated) | None => {}
    }
    let top = spans::members(payload, 0).ok_or(())?;
    let value: Cow<'_, [u8]> = match top.last(STREAM_OPTIONS) {
        None => Cow::Borrowed(STREAM_OPTIONS_OBJ),
        Some(m) if &payload[m.value_start..m.value_end] == b"null" => {
            Cow::Borrowed(STREAM_OPTIONS_OBJ)
        }
        Some(m) => {
            let inner = spans::members(&payload[..m.value_end], m.value_start).ok_or(())?;
            if inner
                .last(INCLUDE_USAGE)
                .is_some_and(|inc| payload[inc.value_start..inc.value_end].trim_ascii() == b"true")
            {
                return Ok(None);
            }
            let set = [Edit::Set(INCLUDE_USAGE, Cow::Borrowed(b"true"))];
            let edited = spans::apply(&payload[..m.value_end], &inner, &set).ok_or(())?;
            Cow::Owned(edited[m.value_start..].to_vec())
        }
    };
    let set = [Edit::Set(STREAM_OPTIONS, value)];
    spans::apply(payload, &top, &set).map(Some).ok_or(())
}

/// Ask a streamed request for its usage: `stream_options.include_usage = true`, the object made when
/// absent or null.
#[cfg(test)]
pub fn try_inject_stream_include_usage(payload: Vec<u8>) -> Result<Vec<u8>, Vec<u8>> {
    match try_inject_stream_include_usage_indexed(&payload, None) {
        Ok(Some(edited)) => Ok(edited),
        Ok(None) => Ok(payload),
        Err(()) => Err(payload),
    }
}

#[cfg(test)]
#[path = "attempt/tests/model_splice.rs"]
mod model_splice_tests;
