//! `arrive`, sans I/O: which dialect an arrival speaks, which operation it asks for, which model it
//! names, and the bytes a unit forwards; or the refusal answered instead.

use std::borrow::Cow;

use crate::codec::protocol::{HeadFields, KIND_INVALID_REQUEST, KIND_NOT_FOUND};
use crate::sdk::operation::OpVerb;
use serde_json::Value;

use super::decl;
pub use crate::codec::ir::arrival::{percent_decode, PathModel};
use crate::codec::ir::arrival::{ModelSource, PathError};
use crate::codec::DECLS;

pub mod scan;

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
    pub content_type: String,
    /// The bytes a unit forwards: the caller's, or (for a path-model body) the caller's object with
    /// the model and the stream flag spliced in as byte-level members ([`splice_path_facts`]).
    /// Shared: an attempt that relays it untouched (and a hook's retry copy) hands it on without
    /// copying it.
    pub body: bytes::Bytes,
    /// The body as a JSON tree, when one was built at the door (a path-model arrival's, a body the
    /// dialect's own model source already read, a hook's rewrite). A body-model JSON arrival builds
    /// none: it is validated by the span scan and its tree is read on first need ([`Self::json`]).
    pub parsed: Option<Value>,
    /// The body's scanned facts and its tree on first need (SR5); empty when [`Self::parsed`] holds
    /// the tree or the body is not JSON.
    pub dom: LazyDom,
    /// The request path (a same-dialect relay keeps it where the dialect serves one operation on two
    /// paths: [`super::attempt::caller_operation_path`]).
    pub path: String,
    /// The query, without its `?`.
    pub query: Option<String>,
    /// Set when the URL names the model.
    pub path_model: Option<PathModel>,
}

/// A body-model JSON arrival's body without a tree (SR5): validated by [`scan::valid`] (the DOM read's
/// refusal set), the stream-intent members read off it ([`scan::Head`]), and its tree built only when
/// a path asks for it (a crossing attempt, a hook projection, a body affinity key, an echoing
/// writer), then kept.
#[derive(Clone, Debug, Default)]
pub struct LazyDom {
    /// The body was validated by the scan; no tree was built at the door.
    validated: bool,
    /// The stream-intent members, an object holding only them (`None`: the body is not an object).
    intent: Option<Value>,
    /// The tree, once read.
    tree: std::sync::OnceLock<Option<Value>>,
}

impl LazyDom {
    /// A scanned body's lazy tree.
    fn scanned(intent: Option<Value>) -> Self {
        Self {
            validated: true,
            intent,
            tree: std::sync::OnceLock::new(),
        }
    }
}

impl Arrived {
    /// Whether the body is JSON (a tree was built, or the scan validated it).
    #[must_use]
    pub fn is_json(&self) -> bool {
        self.parsed.is_some() || self.dom.validated
    }

    /// The body as a JSON tree: the one built at the door, or (a scanned body) read now and kept.
    /// `None`: the body is not JSON.
    #[must_use]
    pub fn json(&self) -> Option<&Value> {
        if let Some(v) = self.parsed.as_ref() {
            return Some(v);
        }
        if !self.dom.validated {
            return None;
        }
        self.dom
            .tree
            .get_or_init(|| {
                counted_dom();
                crate::codec::json::legacy::parse(&self.body).ok()
            })
            .as_ref()
    }

    /// What a handler reads the stream intent off ([`super::attempt::stream_intent`]): the tree when
    /// one is held, else the scanned intent members. Builds no tree.
    #[must_use]
    pub fn intent_view(&self) -> Option<&Value> {
        self.parsed
            .as_ref()
            .or_else(|| self.dom.tree.get().and_then(Option::as_ref))
            .or(self.dom.intent.as_ref())
    }

    /// The tree a hook's rewrite edits, moved into [`Self::parsed`] (read now if it was not).
    pub fn materialize(&mut self) {
        if self.parsed.is_some() || !self.dom.validated {
            return;
        }
        let tree = match self.dom.tree.take() {
            Some(tree) => tree,
            None => {
                counted_dom();
                crate::codec::json::legacy::parse(&self.body).ok()
            }
        };
        self.parsed = tree;
        self.dom = LazyDom::default();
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

/// The first `content-type` field's text, or empty.
fn content_type(fields: HeadFields<'_>) -> String {
    fields
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(b"content-type"))
        .and_then(|(_, v)| super::reply::wire::head_text(v))
        .unwrap_or("")
        .to_string()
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
        }) => path_model_arrival(proto, path, query, fields, body, model, operation, facts),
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
                if !scan::valid(body) {
                    return Err(body_parse_declined(proto));
                }
                scanned = Some(scan::head(body));
                None
            }
        }
    } else {
        None
    };
    handled?;
    let model = match model_hint {
        Some(m) => Some(m),
        None if media_type
            .split_once('/')
            .is_some_and(|(kind, _)| kind.eq_ignore_ascii_case("multipart")) =>
        {
            super::multipart::multipart_model(&ct, body).map(std::borrow::Cow::into_owned)
        }
        None => match scanned.as_mut() {
            // The scanned body: its last `model` member, read where it lies.
            Some(head) => match head.model.take() {
                Some(named) => named,
                None if head.object => default_model.map(str::to_string),
                None => None,
            },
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
        parsed,
        dom: scanned.map_or_else(LazyDom::default, |head| LazyDom::scanned(head.intent)),
        path: path.to_string(),
        query: query.map(str::to_string),
        adhoc_provider: None,
        path_model: None,
    })
}

/// Test-only: how many request-body JSON trees (DOMs) this thread's arrivals have built, so a test
/// proves which paths build none (SR5: a same-dialect passthrough builds none).
#[cfg(test)]
pub(crate) mod dom_count {
    use std::cell::Cell;

    thread_local! {
        static BUILDS: Cell<usize> = const { Cell::new(0) };
    }

    /// One request-body DOM was built.
    pub(crate) fn bump() {
        BUILDS.with(|b| b.set(b.get() + 1));
    }

    /// The count since the last [`reset`].
    pub(crate) fn builds() -> usize {
        BUILDS.with(Cell::get)
    }

    /// Start counting from zero.
    pub(crate) fn reset() {
        BUILDS.with(|b| b.set(0));
    }
}

/// Count one request-body DOM build (test builds only).
#[inline]
fn counted_dom() {
    #[cfg(test)]
    dom_count::bump();
}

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

/// The door's copy of a borrowed body (counted in test builds).
pub(crate) fn copied(body: &[u8]) -> bytes::Bytes {
    #[cfg(test)]
    copy_count::bump();
    bytes::Bytes::copy_from_slice(body)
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

/// A path-model arrival's arrival step (the model and the stream flag spliced into the caller's
/// object) and decode step (the handler, in the path surface's one sentence).
#[allow(clippy::too_many_arguments)]
fn path_model_arrival(
    proto: &'static str,
    path: &str,
    query: Option<&str>,
    fields: HeadFields<'_>,
    body: &[u8],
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
    counted_dom();
    let mut v: Value = match crate::codec::json::legacy::parse(body) {
        Ok(v) => v,
        Err(_) => {
            return refuse(
                Decline::BodyParse,
                "We could not parse the JSON body of your request.",
            );
        }
    };
    match v.as_object_mut() {
        Some(obj) => {
            obj.insert("model".to_string(), Value::String(model.clone()));
            obj.insert("stream".to_string(), Value::Bool(facts.stream));
            if facts.json_array {
                if let Some(key) = decl(proto).and_then(|d| d.array_stream_shim_key) {
                    obj.insert(key.to_string(), Value::Bool(true));
                }
            }
        }
        None => return refuse(Decline::NotAnObject, "Request body must be a JSON object."),
    }
    let shim = facts
        .json_array
        .then(|| decl(proto).and_then(|d| d.array_stream_shim_key))
        .flatten();
    let Some(spliced) = splice_path_facts(body, &model, facts.stream, shim) else {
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
        body: spliced.into(),
        parsed: Some(v),
        dom: LazyDom::default(),
        path: path.to_string(),
        query: query.map(str::to_string),
        adhoc_provider: None,
        path_model: Some(facts),
    })
}

#[cfg(test)]
#[path = "arrive/tests/linked_resolvers.rs"]
mod linked_resolvers;
