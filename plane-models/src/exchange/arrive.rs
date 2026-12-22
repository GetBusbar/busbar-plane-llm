//! `arrive`, sans I/O: which dialect an arrival speaks, which operation it asks for, which model it
//! names, and the bytes a unit forwards; or the refusal answered instead.

use std::borrow::Cow;

use crate::codec::proto_codec::Doc;
use crate::codec::protocol::{HeadFields, KIND_INVALID_REQUEST, KIND_NOT_FOUND};
use crate::codec::wire::Raw;
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::secure::SecureVec;
use serde_json::Value;

use super::decl;
pub use crate::codec::ir::arrival::{percent_decode, PathModel};
use crate::codec::ir::arrival::{ModelSource, PathError};
use crate::codec::DECLS;

pub use crate::codec::wire::scan;

/// Why an arrival was refused. The values are stable and never zero; none is renumbered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Decline {
    /// No dialect claims the path.
    NoResource = 1,
    /// The dialect resolves the operation but serves no handler for it.
    UnsupportedOperation = 2,
    /// The body is not JSON.
    BodyParse = 3,
    /// A path-model body is JSON but not an object.
    NotAnObject = 4,
    /// A path-model body could not be written back after the model was spliced in.
    Reserialize = 5,
    /// No model could be read.
    MissingModel = 6,
    /// A path-model dialect's URL names no model and action, or an action it does not serve.
    PathNotFound = 7,
    /// An InvokeModel body names no supported operation.
    InvokeBody = 8,
    /// A dialect path hit with a method other than POST.
    MethodNotAllowed = 10,
    /// A webhook delivery whose body does not read ([`super::webhook::read_event`]).
    WebhookBody = 11,
}

/// A refused arrival: what is answered, in the dialect envelope it is answered in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declined {
    /// Why.
    pub why: Decline,
    /// The status, 400 to 499.
    pub status: u16,
    /// The dialect whose error writer renders it; empty for the agnostic envelope.
    pub envelope: &'static str,
    /// The error kind token.
    pub kind: &'static str,
    /// The message.
    pub message: Cow<'static, str>,
    /// The entry this refusal concerns, when about one (abi/plane "A refused arrival", rule 6): the
    /// ad-hoc route's model whose provider the path misnames. The door names it on the refused
    /// `arrive`, so the kernel judges the caller's identity and grant over it first and renders this
    /// refusal before admission (the ad-hoc route's governance guard runs before the mismatch is answered).
    pub entry: Option<String>,
}

/// An arrival the plane will serve.
#[derive(Clone, Debug)]
pub struct Arrived {
    /// The provider word an ad-hoc route (`/{provider}/{model}/v1/messages`) names, read where its path is
    /// first parsed: the FORWARD states it to core as the walk's provider constraint (W_PROVIDER, plane
    /// revision 3), and core walks only that provider's members. `None` for every other arrival.
    pub adhoc_provider: Option<String>,
    /// The dialect it speaks.
    pub dialect: &'static str,
    /// The operation it asks for.
    pub operation: OpVerb,
    /// The model it names.
    pub model: String,
    /// Its `Content-Type`, or empty.
    pub content_type: Cow<'static, str>,
    /// The bytes a unit forwards: the caller's, or (for a path-model body) the caller's object with
    /// the model and the stream flag spliced in as byte-level members ([`splice_path_facts`]) where
    /// it does not state them already.
    /// Shared: an attempt that relays it untouched (and a hook's retry copy) hands it on without
    /// copying it.
    pub body: bytes::Bytes,
    /// Whether the body is JSON, and its bridge tree once read ([`Self::doc`]). The body bytes are
    /// always the authoritative document; no tree is held beside them unless a reader that is not
    /// yet native asked for one (or the door already read one: a body the dialect's own model source
    /// read).
    pub dom: LazyDom,
    /// The request path (a same-dialect relay keeps it where the dialect serves one operation on two
    /// paths: [`super::attempt::caller_operation_path`]).
    pub path: Cow<'static, str>,
    /// The query, without its `?`.
    pub query: Option<String>,
    /// Set when the URL names the model.
    pub path_model: Option<PathModel>,
}

/// A JSON arrival's body without a tree (SR5): validated by [`scan::valid`] (the DOM read's refusal
/// set), or read into a tree at the door; its tree built only when a reader that bridges asks for
/// it ([`crate::codec::proto_codec::Doc::tree`]), then kept.
#[derive(Clone, Debug, Default)]
pub struct LazyDom {
    /// The body is one JSON document (scanned, or read into a tree at the door).
    validated: bool,
    /// Top-level member spans and cache-control flag recorded during the arrival's single
    /// validating scan (`None` when parsed as a tree or after a hook rewrite).
    scan: Option<scan::ScanIndex>,
    /// The tree, once read.
    tree: std::sync::OnceLock<Option<Value>>,
    /// Cached result of `codec::json::validate_unique_json` for the current body bytes.
    unique: std::sync::OnceLock<bool>,
}

impl LazyDom {
    /// A scanned body's lazy tree (no cached member index, e.g. after a hook rewrite).
    fn scanned() -> Self {
        Self {
            validated: true,
            scan: None,
            tree: std::sync::OnceLock::new(),
            unique: std::sync::OnceLock::new(),
        }
    }

    /// A scanned body's lazy tree together with the index recorded during validation.
    fn scanned_with(index: scan::ScanIndex) -> Self {
        let unique_keys = index.unique_keys;
        Self {
            validated: true,
            scan: Some(index),
            tree: std::sync::OnceLock::new(),
            unique: std::sync::OnceLock::from(unique_keys),
        }
    }

    /// A body the door already read into `tree`: kept as its bridge tree.
    pub(crate) fn held(tree: Value) -> Self {
        Self {
            validated: true,
            scan: None,
            tree: std::sync::OnceLock::from(Some(tree)),
            unique: std::sync::OnceLock::new(),
        }
    }

    /// Drop and wipe any cached bridge tree. A subsequent [`Arrived::doc`] consumer that still
    /// needs a tree (such as failover or response echo) rebuilds it lazily from `body`.
    pub(crate) fn release_tree(&mut self) {
        if let Some(Some(tree)) = self.tree.take() {
            crate::codec::ir::ir_json::wipe_json_value(tree);
        }
    }
}

impl Drop for LazyDom {
    fn drop(&mut self) {
        self.release_tree();
    }
}

impl Arrived {
    /// An empty zero-allocation placeholder used when resetting a recycled `Relay` slot.
    pub(crate) fn empty() -> Self {
        Self {
            adhoc_provider: None,
            dialect: "",
            operation: OpVerb::CHAT,
            model: String::new(),
            content_type: Cow::Borrowed(""),
            body: bytes::Bytes::new(),
            dom: LazyDom::default(),
            path: Cow::Borrowed(""),
            query: None,
            path_model: None,
        }
    }

    /// Drop and wipe the cached bridge tree once request translation no longer needs it.
    pub(crate) fn release_tree(&mut self) {
        self.dom.release_tree();
    }

    /// Test-only: whether the lazy bridge tree is currently populated.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn has_dom_tree(&self) -> bool {
        self.dom.tree.get().is_some()
    }

    /// Whether the body is JSON (the scan validated it, or the door read it).
    #[must_use]
    pub fn is_json(&self) -> bool {
        self.dom.validated
    }

    /// The top-level member spans and cache-control flag recorded during the arrival's validating
    /// scan, when the body has not been rewritten since.
    #[must_use]
    pub(crate) fn scan_index(&self) -> Option<&scan::ScanIndex> {
        self.dom.scan.as_ref()
    }

    /// The value of the last top-level member named `name`, read from the arrival's recorded
    /// member index when present (avoiding a full body scan), else via [`Self::intent_view`].
    #[must_use]
    pub(crate) fn top_member(&self, name: &str) -> Option<Raw<'_>> {
        match self.dom.scan.as_ref() {
            Some(index) if index.object => index
                .members
                .iter()
                .rev()
                .find(|m| m.is(&self.body, name))
                .and_then(|m| self.body.get(m.value_start..m.value_end).map(Raw::new)),
            Some(_) => None,
            None => self.intent_view()?.member(name),
        }
    }

    /// Whether `self.body` has unique object keys at every nesting level, computed at most once
    /// per body revision so repeated relay/upstream checks and retries reuse the result.
    #[must_use]
    pub(crate) fn unique_json(&self) -> bool {
        *self
            .dom
            .unique
            .get_or_init(|| crate::codec::json::validate_unique_json(&self.body).is_ok())
    }

    /// The body as the caller's checked document, its bridge tree shared by every reader that
    /// bridges. `None`: the body is not JSON.
    #[must_use]
    pub fn doc(&self) -> Option<Doc<'_>> {
        if !self.dom.validated {
            return None;
        }
        let raw = match self.dom.scan.as_ref() {
            Some(index) => self.body.get(index.span.0..index.span.1).map(Raw::new),
            None => Raw::checked(&self.body),
        };
        raw.map(|raw| Doc::new(raw, &self.dom.tree))
    }

    /// The checked document itself, what a handler reads the stream intent off
    /// ([`super::attempt::stream_intent`]). Builds no tree.
    #[must_use]
    pub fn intent_view(&self) -> Option<Raw<'_>> {
        self.doc().map(Doc::raw)
    }

    /// Test-only: the body as a JSON tree, read now and kept ([`Doc::tree`]). `None`: the body is not
    /// JSON.
    #[cfg(test)]
    #[must_use]
    pub fn json(&self) -> Option<&Value> {
        self.doc().and_then(Doc::tree)
    }

    /// Replace the body with `body` (a hook's rewrite, written as bytes): the old tree is dropped and
    /// the new body's is read on first need. Hands back the body it replaced.
    pub fn replace_body(&mut self, body: bytes::Bytes) -> bytes::Bytes {
        self.dom = LazyDom::scanned();
        std::mem::replace(&mut self.body, body)
    }
}

/// What the plane knows of the configured catalogue at the door: the operator's default model. Which
/// models and providers exist is core's; an ad-hoc route's provider is judged by core's walk (W_PROVIDER).
pub trait Catalogue {
    /// The model or pool the operator configured for this arrival's route when its JSON body has no
    /// `model` member (`default_models`, on the routes whose specification makes `model` optional):
    /// read as if the body had named it. `None` (the default) keeps the missing-model refusal.
    fn default_model(&self) -> Option<&str> {
        None
    }
}

/// No catalogue: every route is taken as asked.
impl Catalogue for () {}

/// THE DETECTION FOLD: every dialect's claim on `(fields, path)`, the tightest winning, a tie going
/// to the earlier declaration.
#[must_use]
pub fn detect(path: &str, fields: HeadFields<'_>) -> Option<&'static str> {
    // Fast path for exact `/v1/chat/completions` (ClaimStrength 7): scan the 5 higher-priority
    // headers (ClaimStrength 1..4) in a single pass first, matching `head_field` validation and
    // first-valid-header precedence identically to the full fold.
    if path == "/v1/chat/completions" {
        let mut best: Option<(u16, &'static str)> = None;
        let mut saw_auth = false;
        for &(name, value) in fields {
            if !value
                .iter()
                .all(|&b| (b >= 0x20 && b != 0x7f) || b == b'\t')
            {
                continue;
            }
            if !saw_auth && name.eq_ignore_ascii_case(b"authorization") {
                saw_auth = true;
                if value.is_ascii() && value.starts_with(b"AWS4-HMAC-SHA256") {
                    return Some(crate::codec::registry::PROTO_BEDROCK);
                }
            } else if name.eq_ignore_ascii_case(b"anthropic-version")
                || name.eq_ignore_ascii_case(b"anthropic-beta")
            {
                if best.is_none_or(|(s, _)| 2 < s) {
                    best = Some((2, crate::codec::registry::PROTO_ANTHROPIC));
                }
            } else if name.eq_ignore_ascii_case(b"x-goog-api-key") {
                if best.is_none_or(|(s, _)| 3 < s) {
                    best = Some((3, crate::codec::registry::PROTO_GEMINI));
                }
            } else if name.eq_ignore_ascii_case(b"x-api-key") && best.is_none() {
                best = Some((4, crate::codec::registry::PROTO_ANTHROPIC));
            }
        }
        return Some(best.map_or(crate::codec::registry::PROTO_OPENAI, |(_, name)| name));
    }
    crate::codec::registry::arrivals()
        .filter_map(|d| d.claim_over(path, fields).map(|s| (s, d.name)))
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, name)| name)
}

/// The dialect a path names from its shape alone.
#[must_use]
pub fn residual(path: &str) -> Option<&'static str> {
    crate::codec::registry::arrivals()
        .filter_map(|d| d.residual_claims.and_then(|c| c(path)).map(|s| (s, d.name)))
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, name)| name)
}

/// The envelope a refusal on `path` is rendered in: the dialect the path's shape names, else the
/// residual default, else the agnostic envelope (empty).
#[must_use]
pub fn envelope_for(path: &str) -> &'static str {
    residual(path)
        .or_else(|| DECLS.iter().find(|d| d.residual_default).map(|d| d.name))
        .unwrap_or("")
}

fn declined(
    why: Decline,
    status: u16,
    envelope: &'static str,
    kind: &'static str,
    message: impl Into<Cow<'static, str>>,
) -> Declined {
    Declined {
        why,
        status,
        envelope,
        kind,
        message: message.into(),
        entry: None,
    }
}

/// The router's own not-found for a path no dialect serves.
fn no_resource(path: &str) -> Declined {
    declined(
        Decline::NoResource,
        404,
        envelope_for(path),
        KIND_NOT_FOUND,
        "the requested resource was not found",
    )
}

const ENDPOINT_UNSUPPORTED: &str = "This endpoint does not support that operation.";

/// The router's own 405 for a dialect path hit with another method.
fn method_not_allowed(path: &str) -> Declined {
    declined(
        Decline::MethodNotAllowed,
        405,
        envelope_for(path),
        crate::codec::protocol::ERR_TYPE_INVALID_REQUEST,
        "method not allowed for this resource",
    )
}

/// Intern common `Content-Type` header values without heap allocation.
fn intern_content_type(text: &str) -> Cow<'static, str> {
    match text {
        "" => Cow::Borrowed(""),
        "application/json" => Cow::Borrowed("application/json"),
        "application/json; charset=utf-8" => Cow::Borrowed("application/json; charset=utf-8"),
        "application/json;charset=utf-8" => Cow::Borrowed("application/json;charset=utf-8"),
        "application/json; charset=UTF-8" => Cow::Borrowed("application/json; charset=UTF-8"),
        other => Cow::Owned(other.to_string()),
    }
}

/// Intern common dialect request paths without heap allocation.
fn intern_path(path: &str) -> Cow<'static, str> {
    match path {
        "/v1/chat/completions" => Cow::Borrowed("/v1/chat/completions"),
        "/v1/responses" => Cow::Borrowed("/v1/responses"),
        "/v1/messages" => Cow::Borrowed("/v1/messages"),
        "/v2/chat" => Cow::Borrowed("/v2/chat"),
        "/v1/embeddings" => Cow::Borrowed("/v1/embeddings"),
        "/v2/embed" => Cow::Borrowed("/v2/embed"),
        "/v2/rerank" => Cow::Borrowed("/v2/rerank"),
        "/v1/images/generations" => Cow::Borrowed("/v1/images/generations"),
        "/v1/audio/transcriptions" => Cow::Borrowed("/v1/audio/transcriptions"),
        "/v1/audio/translations" => Cow::Borrowed("/v1/audio/translations"),
        "/v1/audio/speech" => Cow::Borrowed("/v1/audio/speech"),
        "/v1/moderations" => Cow::Borrowed("/v1/moderations"),
        "/v1/messages/count_tokens" => Cow::Borrowed("/v1/messages/count_tokens"),
        other => Cow::Owned(other.to_string()),
    }
}

/// The first `content-type` field's text, or empty.
fn content_type(fields: HeadFields<'_>) -> Cow<'static, str> {
    let text = fields
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(b"content-type"))
        .and_then(|(_, v)| super::reply::wire::head_text(v))
        .unwrap_or("");
    intern_content_type(text)
}

/// Recover a body-selected model from a core refusal's lent request without copying the body.
pub(crate) fn request_body_model(
    protocol: &str,
    path: &str,
    fields: HeadFields<'_>,
    body: &[u8],
    default_model: Option<&str>,
) -> Option<String> {
    let handler = decl(protocol)?.handler?;
    let operation = handler.resolve_operation(path, body)?;
    handler.operation_handler(operation)?;
    let ct = content_type(fields);
    let media_type = crate::codec::ir::media_type_essence(&ct);
    let model = if takes_form(operation, media_type) {
        super::multipart::multipart_model(&ct, body).map(Cow::into_owned)
    } else if json_or_unspecified(media_type) {
        scan::validate_and_index(body).and_then(|index| scanned_model(body, &index, default_model))
    } else {
        None
    };
    model.filter(|name| !name.is_empty())
}

/// Whether a media type is the form an upload is sent as. No other `multipart` type is one: the
/// attempt rewrites the model of a form only ([`super::attempt`]), so a model read out of another
/// would reach the far end as the caller wrote it.
pub(super) fn is_form_data(media_type: &str) -> bool {
    media_type.eq_ignore_ascii_case("multipart/form-data")
}

/// Whether the body is read as a form: an audio upload's, the one operation whose request is a form.
/// Every other operation's request is JSON.
fn takes_form(operation: OpVerb, media_type: &str) -> bool {
    operation == OpVerb::TRANSCRIPTION && is_form_data(media_type)
}

/// The scanned body's last `model` member wins. Only an object without it uses the default.
fn scanned_model(
    body: &[u8],
    index: &scan::ScanIndex,
    default_model: Option<&str>,
) -> Option<String> {
    match scan::model_span_from_index(body, index) {
        Some(Some(raw)) => {
            let inner = raw.get(1..raw.len().saturating_sub(1)).unwrap_or_default();
            if inner.contains(&b'\\') {
                serde_json::from_slice::<String>(raw).ok()
            } else {
                std::str::from_utf8(inner).ok().map(str::to_string)
            }
        }
        Some(None) => None,
        None if index.object => default_model.map(str::to_string),
        None => None,
    }
}

/// The two convenience surfaces: `/{name}/v1/messages` (a pool or model named in the path) and
/// `/{name}/{model}/v1/messages` (an ad-hoc route).
enum Convenience {
    Named(String),
    /// The ad-hoc form's model and the provider word its path names. The plane judges no word: it states
    /// it to core as the walk's provider constraint ([`Arrived::adhoc_provider`], W_PROVIDER), and core walks only
    /// the members that provider serves.
    Adhoc {
        provider: String,
        model: String,
    },
}

fn convenience(path: &str) -> Option<Convenience> {
    let rest = path.strip_prefix('/')?.strip_suffix("/v1/messages")?;
    let segs: Vec<&str> = rest.split('/').collect();
    match segs.as_slice() {
        [name] if !name.is_empty() => Some(Convenience::Named(percent_decode(name))),
        [provider, model] if !provider.is_empty() && !model.is_empty() => {
            Some(Convenience::Adhoc {
                provider: percent_decode(provider),
                model: percent_decode(model),
            })
        }
        _ => None,
    }
}

/// Read one arrival. `method` is the request method, `target` the request target (path and query),
/// `fields` its head fields, `body` the whole body.
pub fn arrive(
    method: &str,
    target: &str,
    fields: HeadFields<'_>,
    body: &[u8],
    catalogue: &dyn Catalogue,
) -> Result<Arrived, Declined> {
    arrive_with(false, method, target, fields, body, catalogue)
}

/// [`arrive`] over a body core lent past the call (SR5c: `plane::hold_body`): the arrival keeps `kept`
/// itself as its body, so the door makes no copy.
pub fn arrive_kept(
    method: &str,
    target: &str,
    fields: HeadFields<'_>,
    kept: bytes::Bytes,
    catalogue: &dyn Catalogue,
) -> Result<Arrived, Declined> {
    let body = kept.clone();
    arrive_in(false, method, target, fields, &body, Some(kept), catalogue)
}

/// [`arrive`], reading a body-model JSON body by the span scan (`dom` false: the production door) or
/// as a tree (`dom` true: the read the scan replaced, the oracle of the differential fuzz, SR5).
pub fn arrive_with(
    dom: bool,
    method: &str,
    target: &str,
    fields: HeadFields<'_>,
    body: &[u8],
    catalogue: &dyn Catalogue,
) -> Result<Arrived, Declined> {
    arrive_in(dom, method, target, fields, body, None, catalogue)
}

/// The one arrival: `kept`, when core lent the body past the call, is what the arrival keeps as its body
/// (`body` is its bytes); None: the door copies `body`.
fn arrive_in(
    dom: bool,
    method: &str,
    target: &str,
    fields: HeadFields<'_>,
    body: &[u8],
    kept: Option<bytes::Bytes>,
    catalogue: &dyn Catalogue,
) -> Result<Arrived, Declined> {
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };

    if let Some(c) = convenience(path) {
        if method != "POST" {
            return Err(method_not_allowed(path));
        }
        let proto = residual("/v1/messages").unwrap_or("");
        // The ad-hoc form's provider word is not this plane's to judge: it is kept on the arrival, and the
        // FORWARD states it to core (W_PROVIDER), whose walk takes only that provider's members.
        let (hint, adhoc_provider) = match c {
            Convenience::Named(name) => (name, None),
            Convenience::Adhoc { provider, model } => (model, Some(provider)),
        };
        return body_arrival(
            dom,
            proto,
            path,
            query,
            fields,
            body,
            kept,
            BodyModel::Hint(hint),
        )
        .map(|mut arrived| {
            arrived.adhoc_provider = adhoc_provider;
            arrived
        });
    }
    let Some(proto) = detect(path, fields) else {
        return Err(no_resource(path));
    };
    if method != "POST" {
        return Err(method_not_allowed(path));
    }
    let d = decl(proto).ok_or_else(|| no_resource(path))?;
    match crate::codec::registry::model_source(d, path, query, body) {
        Ok(ModelSource::Body) => body_arrival(
            dom,
            proto,
            path,
            query,
            fields,
            body,
            kept,
            BodyModel::Default(catalogue.default_model()),
        ),
        Ok(ModelSource::ParsedBody {
            model,
            operation,
            parsed,
        }) => body_arrival(
            dom,
            proto,
            path,
            query,
            fields,
            body,
            kept,
            BodyModel::Parsed {
                model,
                operation,
                parsed: parsed.into_tree(),
            },
        ),
        Ok(ModelSource::Path {
            model,
            operation,
            facts,
        }) => path_model_arrival(
            proto, path, query, fields, body, kept, model, operation, facts,
        ),
        Err(PathError::NotFound(message)) => Err(path_not_found(path, || message.to_string())),
        Err(PathError::Unsupported) => Err(declined(
            Decline::UnsupportedOperation,
            404,
            proto,
            KIND_NOT_FOUND,
            ENDPOINT_UNSUPPORTED,
        )),
        Err(PathError::BodyParse) => Err(body_parse_declined(proto)),
        Err(PathError::InvalidInvoke(message)) => Err(declined(
            Decline::InvokeBody,
            400,
            proto,
            KIND_INVALID_REQUEST,
            message,
        )),
        Err(PathError::NoResource) => Err(no_resource(path)),
    }
}

fn body_parse_declined(proto: &'static str) -> Declined {
    declined(
        Decline::BodyParse,
        400,
        proto,
        KIND_INVALID_REQUEST,
        "We could not parse the JSON body of your request.",
    )
}

enum BodyModel<'a> {
    Default(Option<&'a str>),
    Hint(String),
    Parsed {
        model: String,
        operation: OpVerb,
        parsed: Value,
    },
}

/// A body-model arrival: the operation off the path and body, then the arrival step (the body
/// read), then the decode step (the handler, then the model ladder). `default_model` is read only for
/// a JSON object with no `model` member: a `model` written empty, null or not a string stays refused.
#[allow(clippy::too_many_arguments)]
fn body_arrival(
    dom: bool,
    proto: &'static str,
    path: &str,
    query: Option<&str>,
    fields: HeadFields<'_>,
    body: &[u8],
    kept: Option<bytes::Bytes>,
    source: BodyModel<'_>,
) -> Result<Arrived, Declined> {
    let rh = decl(proto).and_then(|d| d.handler);
    let resolve = || {
        rh.and_then(|rh| rh.resolve_operation(path, body))
            .ok_or_else(|| no_resource(path))
    };
    let (model_hint, default_model, operation, parsed_body) = match source {
        BodyModel::Default(default) => (None, default, resolve()?, None),
        BodyModel::Hint(model) => (Some(model), None, resolve()?, None),
        BodyModel::Parsed {
            model,
            operation,
            parsed,
        } => (Some(model), None, operation, Some(parsed)),
    };

    let handled = match rh {
        None => Err(declined(
            Decline::UnsupportedOperation,
            404,
            proto,
            KIND_NOT_FOUND,
            "This protocol does not support that operation.",
        )),
        Some(rh) => rh.operation_handler(operation).map(|_| ()).ok_or_else(|| {
            declined(
                Decline::UnsupportedOperation,
                404,
                proto,
                KIND_NOT_FOUND,
                ENDPOINT_UNSUPPORTED,
            )
        }),
    };
    let ct = content_type(fields);
    let media_type = crate::codec::ir::media_type_essence(&ct);
    // The body read: a tree (the DOM path, or a body the dialect's model source already read), or
    // the validating span scan, which refuses exactly the bodies the tree read refuses (SR5).
    let mut scanned = None;
    let parsed = if handled.is_ok() && json_or_unspecified(media_type) {
        match (parsed_body, dom) {
            (Some(parsed), _) => Some(parsed),
            (None, true) => {
                counted_dom();
                Some(
                    crate::codec::json::legacy::parse(body)
                        .map_err(|_| body_parse_declined(proto))?,
                )
            }
            (None, false) => {
                let Some(index) = scan::validate_and_index(body) else {
                    return Err(body_parse_declined(proto));
                };
                scanned = Some(index);
                None
            }
        }
    } else {
        None
    };
    handled?;
    // The path names the model, but the body may name another. A body not read as JSON would go out
    // with the caller's own `model` in it, so the content type must say JSON (or say nothing) here
    // too. With no hint such a body names no model, and is refused below.
    if model_hint.is_some() && !json_or_unspecified(media_type) {
        return Err(body_parse_declined(proto));
    }
    let model = match model_hint {
        Some(m) => Some(m),
        None if takes_form(operation, media_type) => {
            super::multipart::multipart_model(&ct, body).map(std::borrow::Cow::into_owned)
        }
        None => match scanned.as_ref() {
            // The scanned body: its last `model` member, read directly from the recorded index.
            Some(index) => scanned_model(body, index, default_model),
            None => match parsed.as_ref().and_then(|v| v.get("model")) {
                Some(named) => named.as_str().map(str::to_string),
                None if parsed.as_ref().is_some_and(Value::is_object) => {
                    default_model.map(str::to_string)
                }
                None => None,
            },
        },
    };
    let model = match model {
        Some(m) if !m.is_empty() => m,
        _ => {
            return Err(declined(
                Decline::MissingModel,
                400,
                proto,
                KIND_INVALID_REQUEST,
                "Missing required parameter: 'model'.",
            ));
        }
    };
    Ok(Arrived {
        dialect: proto,
        operation,
        model,
        content_type: ct,
        body: kept.unwrap_or_else(|| copied(body)),
        dom: match (parsed, scanned) {
            (Some(tree), _) => LazyDom::held(tree),
            (None, Some(index)) => LazyDom::scanned_with(index),
            (None, None) => LazyDom::default(),
        },
        path: intern_path(path),
        query: query.map(str::to_string),
        adhoc_provider: None,
        path_model: None,
    })
}

pub(crate) use crate::codec::proto_codec::counted_dom;
#[cfg(test)]
pub(crate) use crate::codec::proto_codec::dom_count;

/// Test-only (SR5c): how many times this thread's arrivals copied the caller's body at the door, so a
/// test proves a body core lent past the call is kept, not copied.
#[cfg(test)]
pub(crate) mod copy_count {
    use std::cell::Cell;

    thread_local! {
        static COPIES: Cell<usize> = const { Cell::new(0) };
    }

    /// One door copy of the body.
    pub(crate) fn bump() {
        COPIES.with(|c| c.set(c.get() + 1));
    }

    /// The count since the last [`reset`].
    pub(crate) fn copies() -> usize {
        COPIES.with(Cell::get)
    }

    /// Start counting from zero.
    pub(crate) fn reset() {
        COPIES.with(|c| c.set(0));
    }
}

/// The door's copy of a borrowed body (counted in test builds), wiped when its last holder drops it.
pub(crate) fn copied(body: &[u8]) -> bytes::Bytes {
    #[cfg(test)]
    copy_count::bump();
    bytes::Bytes::from_owner(SecureVec::from(body))
}

pub(super) fn json_or_unspecified(essence: &str) -> bool {
    essence.is_empty() || essence.eq_ignore_ascii_case(crate::codec::protocol::APPLICATION_JSON)
}

/// The not-found a path-model dialect answers for its own URL space: its native sentence when it has
/// one, else the router's.
fn path_not_found(path: &str, native: impl FnOnce() -> String) -> Declined {
    let envelope = envelope_for(path);
    if decl(envelope).is_some_and(|d| d.has_native_path_not_found) {
        declined(
            Decline::PathNotFound,
            404,
            envelope,
            KIND_NOT_FOUND,
            native(),
        )
    } else {
        declined(
            Decline::PathNotFound,
            404,
            envelope,
            KIND_NOT_FOUND,
            "the requested resource was not found",
        )
    }
}

/// The path-model carry: the URL's facts (`model`, `stream`, and when asked the array-stream shim key)
/// spliced into the caller's object as byte-level member edits.
#[must_use]
pub fn splice_path_facts(
    body: &[u8],
    model: &str,
    stream: bool,
    shim_key: Option<&str>,
) -> Option<Vec<u8>> {
    use busbar_plugin_sdk::spans::{self, Edit};
    use std::borrow::Cow;
    let obj = spans::members(body, 0)?;
    let model = serde_json::to_vec(model).ok()?;
    let flag: &[u8] = if stream { b"true" } else { b"false" };
    let mut edits = vec![
        Edit::Set("model", Cow::Owned(model)),
        Edit::Set("stream", Cow::Borrowed(flag)),
    ];
    if let Some(key) = shim_key {
        edits.push(Edit::Set(key, Cow::Borrowed(b"true")));
    }
    spans::apply(body, &obj, &edits)
}

/// Whether the scanned object `body` states a fact under `key`: `None` when no top-level member is
/// named so, else whether every one that is reads as the fact (a repeated name must agree each time).
fn states(
    body: &[u8],
    index: &scan::ScanIndex,
    key: &str,
    reads: impl Fn(Raw<'_>) -> bool,
) -> Option<bool> {
    let mut agrees = None;
    for m in index.members.iter().filter(|m| m.is(body, key)) {
        let same = body
            .get(m.value_start..m.value_end)
            .is_some_and(|value| reads(Raw::new(value)));
        agrees = Some(agrees.unwrap_or(true) && same);
    }
    agrees
}

/// The URL's facts carried by the object `body`, whose scan is `index`: the bytes the arrival keeps
/// and their own index. The bytes are `None` when every fact is stated already and the caller's
/// stand as they are. `None`: the facts could not be written.
///
/// A body that names none of the facts (the common one) takes them after its opening brace, exactly
/// as [`splice_path_facts`] writes them, and its index is moved rather than scanned again. One that
/// names some takes the general edit and is scanned again: the edit may have replaced a value the
/// first scan judged.
fn carry_path_facts(
    body: &[u8],
    mut index: scan::ScanIndex,
    model: &str,
    stream: bool,
    shim_key: Option<&str>,
) -> Option<(Option<bytes::Bytes>, scan::ScanIndex)> {
    let is_model = |v: Raw<'_>| v.str().is_some_and(|s| s.is(model));
    let is_flag = |v: Raw<'_>| v.as_bool() == Some(stream);
    let is_true = |v: Raw<'_>| v.as_bool() == Some(true);
    let model_stated = states(body, &index, "model", is_model);
    let stream_stated = states(body, &index, "stream", is_flag);
    let shim_stated = shim_key.map(|key| states(body, &index, key, is_true));
    if model_stated == Some(true)
        && stream_stated == Some(true)
        && shim_stated.is_none_or(|shim| shim == Some(true))
    {
        return Some((None, index));
    }
    if model_stated.is_some() || stream_stated.is_some() || shim_stated.flatten().is_some() {
        let spliced = splice_path_facts(body, model, stream, shim_key)?;
        let spliced = bytes::Bytes::from_owner(SecureVec::from(spliced));
        let index = scan::validate_and_index(&spliced)?;
        return Some((Some(spliced), index));
    }

    let at = index.span.0 + 1;
    let model = serde_json::to_vec(model).ok()?;
    let flag: &[u8] = if stream { b"true" } else { b"false" };
    let mut facts = Vec::new();
    let mut members = Vec::with_capacity(index.members.len() + 3);
    for (key, value) in [("model", model.as_slice()), ("stream", flag)]
        .into_iter()
        .chain(shim_key.map(|key| (key, b"true".as_slice())))
    {
        if !facts.is_empty() {
            facts.push(b',');
        }
        let key_start = at + facts.len();
        facts.extend_from_slice(&serde_json::to_vec(key).ok()?);
        let key_end = at + facts.len();
        facts.push(b':');
        let value_start = at + facts.len();
        facts.extend_from_slice(value);
        members.push(scan::TopMember {
            key_start,
            key_end,
            value_start,
            value_end: at + facts.len(),
        });
    }
    if !index.members.is_empty() {
        facts.push(b',');
    }
    let by = facts.len();
    members.extend(index.members.iter().map(|m| scan::TopMember {
        key_start: m.key_start + by,
        key_end: m.key_end + by,
        value_start: m.value_start + by,
        value_end: m.value_end + by,
    }));
    index.members = members;
    index.span.1 += by;

    let (open, rest) = (body.get(..at)?, body.get(at..)?);
    let mut spliced = Vec::with_capacity(body.len() + by);
    spliced.extend_from_slice(open);
    spliced.extend_from_slice(&facts);
    spliced.extend_from_slice(rest);
    let spliced = bytes::Bytes::from_owner(SecureVec::from(spliced));
    Some((Some(spliced), index))
}

/// A path-model arrival's arrival step (the body read by the validating span scan, the model and the
/// stream flag spliced into the caller's object) and decode step (the handler, in the path surface's
/// one sentence). A body that already states the URL's facts is kept as it is: `kept` itself, when
/// core lent the body past the call.
#[allow(clippy::too_many_arguments)]
fn path_model_arrival(
    proto: &'static str,
    path: &str,
    query: Option<&str>,
    fields: HeadFields<'_>,
    body: &[u8],
    kept: Option<bytes::Bytes>,
    model: String,
    operation: OpVerb,
    facts: PathModel,
) -> Result<Arrived, Declined> {
    let handled = decl(proto)
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(operation));
    if handled.is_none() {
        return Err(declined(
            Decline::UnsupportedOperation,
            404,
            proto,
            KIND_NOT_FOUND,
            ENDPOINT_UNSUPPORTED,
        ));
    }
    let refuse =
        |why, message: &'static str| Err(declined(why, 400, proto, KIND_INVALID_REQUEST, message));
    let Some(index) = scan::validate_and_index(body) else {
        return Err(body_parse_declined(proto));
    };
    if !index.object {
        return refuse(Decline::NotAnObject, "Request body must be a JSON object.");
    }
    let shim = facts
        .json_array
        .then(|| decl(proto).and_then(|d| d.array_stream_shim_key))
        .flatten();
    let Some((spliced, index)) = carry_path_facts(body, index, &model, facts.stream, shim) else {
        return refuse(
            Decline::Reserialize,
            "The request body could not be processed.",
        );
    };
    Ok(Arrived {
        dialect: proto,
        operation,
        model,
        content_type: content_type(fields),
        body: spliced.or(kept).unwrap_or_else(|| copied(body)),
        dom: LazyDom::scanned_with(index),
        path: intern_path(path),
        query: query.map(str::to_string),
        adhoc_provider: None,
        path_model: Some(facts),
    })
}

#[cfg(test)]
#[path = "arrive/tests/linked_resolvers.rs"]
mod linked_resolvers;
