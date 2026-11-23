//! `arrive`, sans I/O: which dialect an arrival speaks, which operation it asks for, which model it
//! names, and the bytes a unit forwards; or the refusal answered instead.

use std::borrow::Cow;

use crate::codec::protocol::{HeadFields, KIND_INVALID_REQUEST, KIND_NOT_FOUND};
use crate::sdk::operation::OpVerb;
use serde_json::Value;

use super::decl;
use crate::codec::bedrock::handler::{invoke_operation, INVOKE_MEMBERS};
use crate::codec::gemini::{handler::model_and_action, STREAM_QUERY};
use crate::codec::proto_codec::{PROTO_BEDROCK, PROTO_GEMINI};
use crate::codec::DECLS;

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
    /// The ad-hoc surface names a model another provider serves.
    ProviderMismatch = 9,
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

/// Where the model came from, when the URL names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathModel {
    /// The caller asked for a stream.
    pub stream: bool,
    /// The stream is a JSON array rather than an event stream (gemini asked without the query's event-stream switch).
    pub json_array: bool,
    /// The API version the dialect's own model-not-found sentence names, when it has one.
    pub model_not_found_version: Option<&'static str>,
}

impl PathModel {
    /// The dialect's own model-not-found sentence for `model`, when it has one: written only when a
    /// refusal reads it.
    #[must_use]
    pub fn model_not_found_message(&self, model: &str) -> Option<String> {
        let version = self.model_not_found_version?;
        // TODO(cold): failure text naming the model; build it in the central cold module.
        Some(format!(
            "models/{model} is not found for API version {version}, \
             or is not supported for the task you are trying to perform."
        ))
    }
}

/// An arrival the plane will serve.
#[derive(Clone, Debug)]
pub struct Arrived {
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
    /// The body as JSON, when it is JSON.
    pub parsed: Option<Value>,
    /// The request path (a same-dialect relay keeps it where the dialect serves one operation on two
    /// paths: [`super::attempt::caller_operation_path`]).
    pub path: String,
    /// The query, without its `?`.
    pub query: Option<String>,
    /// Set when the URL names the model.
    pub path_model: Option<PathModel>,
}

/// What the plane knows of the configured catalogue, for the one surface that checks it at the door.
pub trait Catalogue {
    /// The provider serving `model`, when a configured model of that name exists.
    fn provider_of(&self, model: &str) -> Option<&str>;

    /// The model or pool the operator configured for this arrival's route when its JSON body has no
    /// `model` member (`default_models`, on the routes whose specification makes `model` optional):
    /// read as if the body had named it. `None` (the default) keeps the missing-model refusal.
    fn default_model(&self) -> Option<&str> {
        None
    }
}

/// No catalogue: every ad-hoc route is taken as asked.
impl Catalogue for () {
    fn provider_of(&self, _model: &str) -> Option<&str> {
        None
    }
}

/// THE DETECTION FOLD: every dialect's claim on `(fields, path)`, the tightest winning, a tie going
/// to the earlier declaration.
#[must_use]
pub fn detect(path: &str, fields: HeadFields<'_>) -> Option<&'static str> {
    DECLS
        .iter()
        .filter_map(|d| d.claim_over(path, fields).map(|s| (s, d.name)))
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, name)| name)
}

/// The dialect a path names from its shape alone.
#[must_use]
pub fn residual(path: &str) -> Option<&'static str> {
    DECLS
        .iter()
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

/// `%XX` decoding of a path segment; a malformed escape is left as it was. Invalid UTF-8
/// produced by a valid escape (e.g. `%FF`) is replaced with U+FFFD.
#[must_use]
pub fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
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
    Adhoc(String, String),
}

fn convenience(path: &str) -> Option<Convenience> {
    let rest = path.strip_prefix('/')?.strip_suffix("/v1/messages")?;
    let segs: Vec<&str> = rest.split('/').collect();
    match segs.as_slice() {
        [name] if !name.is_empty() => Some(Convenience::Named(percent_decode(name))),
        [provider, model] if !provider.is_empty() && !model.is_empty() => Some(Convenience::Adhoc(
            percent_decode(provider),
            percent_decode(model),
        )),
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
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };

    if let Some(c) = convenience(path) {
        if method != "POST" {
            return Err(method_not_allowed(path));
        }
        let proto = residual("/v1/messages").unwrap_or("");
        let hint = match c {
            Convenience::Named(name) => name,
            Convenience::Adhoc(provider, model) => {
                if let Some(serving) = catalogue.provider_of(&model) {
                    if serving != provider {
                        let mut refused = declined(
                            Decline::ProviderMismatch,
                            400,
                            proto,
                            KIND_INVALID_REQUEST,
                            super::refuse::model_not_found(&model, None),
                        );
                        refused.entry = Some(model);
                        return Err(refused);
                    }
                }
                model
            }
        };
        return body_arrival(proto, path, query, fields, body, Some(hint), None);
    }
    let Some(proto) = detect(path, fields) else {
        return Err(no_resource(path));
    };
    if method != "POST" {
        return Err(method_not_allowed(path));
    }
    if proto == PROTO_GEMINI {
        return gemini_arrival(path, query, fields, body);
    }
    let d = decl(proto).ok_or_else(|| no_resource(path))?;
    if proto == PROTO_BEDROCK && path.ends_with("/invoke") {
        // SigV4 can claim an unrelated path. Require a model before reading the InvokeModel body.
        let model = d
            .handler
            .and_then(|rh| rh.path_model(path))
            .ok_or_else(invoke_body_declined)?;
        return body_arrival(
            proto,
            path,
            query,
            fields,
            body,
            Some(percent_decode(model)),
            None,
        );
    }
    if let Some(rh) = d.handler {
        if let Some(op) = rh.resolve_operation(path, body) {
            if rh.operation_handler(op).is_none() {
                return Err(declined(
                    Decline::UnsupportedOperation,
                    404,
                    proto,
                    KIND_NOT_FOUND,
                    ENDPOINT_UNSUPPORTED,
                ));
            }
        }
    }
    match proto {
        PROTO_BEDROCK => bedrock_arrival(path, query, fields, body),
        _ => body_arrival(
            proto,
            path,
            query,
            fields,
            body,
            None,
            catalogue.default_model(),
        ),
    }
}

fn parse_body(proto: &'static str, body: &[u8]) -> Result<Value, Declined> {
    crate::codec::json::legacy::parse(body).map_err(|_| {
        declined(
            Decline::BodyParse,
            400,
            proto,
            KIND_INVALID_REQUEST,
            "We could not parse the JSON body of your request.",
        )
    })
}

fn invoke_body_declined() -> Declined {
    declined(
        Decline::InvokeBody,
        400,
        PROTO_BEDROCK,
        KIND_INVALID_REQUEST,
        "InvokeModel body is not a supported operation (expected inputText or textToImageParams).",
    )
}

/// A body-model arrival: the operation off the path and body, then the arrival step (the body
/// read), then the decode step (the handler, then the model ladder). `default_model` is read only for
/// a JSON object with no `model` member: a `model` written empty, null or not a string stays refused.
fn body_arrival(
    proto: &'static str,
    path: &str,
    query: Option<&str>,
    fields: HeadFields<'_>,
    body: &[u8],
    model_hint: Option<String>,
    default_model: Option<&str>,
) -> Result<Arrived, Declined> {
    let rh = decl(proto).and_then(|d| d.handler);
    let (operation, invoke_body) = if proto == PROTO_BEDROCK && path.ends_with("/invoke") {
        let parsed = parse_body(proto, body)?;
        let operation = parsed
            .as_object()
            .and_then(|object| invoke_operation(INVOKE_MEMBERS.map(|key| object.contains_key(key))))
            .ok_or_else(invoke_body_declined)?;
        (operation, Some(parsed))
    } else {
        let operation = rh
            .and_then(|rh| rh.resolve_operation(path, body))
            .ok_or_else(|| no_resource(path))?;
        (operation, None)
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
    let parsed = if handled.is_ok() && json_or_unspecified(media_type) {
        Some(match invoke_body {
            Some(parsed) => parsed,
            None => parse_body(proto, body)?,
        })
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
            super::multipart::multipart_model(&ct, body)
        }
        None => match parsed.as_ref().and_then(|v| v.get("model")) {
            Some(named) => named.as_str().map(str::to_string),
            None if parsed.as_ref().is_some_and(Value::is_object) => {
                default_model.map(str::to_string)
            }
            None => None,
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
        body: bytes::Bytes::copy_from_slice(body),
        parsed,
        path: path.to_string(),
        query: query.map(str::to_string),
        path_model: None,
    })
}

pub(super) fn json_or_unspecified(essence: &str) -> bool {
    essence.is_empty() || essence.eq_ignore_ascii_case(crate::codec::protocol::APPLICATION_JSON)
}

fn query_asks_events(query: &str) -> bool {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|(name, value)| {
            percent_encoding::percent_decode_str(name).eq(STREAM_QUERY.0.bytes())
                && percent_encoding::percent_decode_str(value).eq(STREAM_QUERY.1.bytes())
        })
}

fn gemini_api_version(path: &str) -> &'static str {
    if path.starts_with("/v1beta/") {
        "v1beta"
    } else if path.starts_with("/v1/") {
        "v1"
    } else {
        "v1beta"
    }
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

/// GEMINI: `…/models/{model}:{action}`.
fn gemini_arrival(
    path: &str,
    query: Option<&str>,
    fields: HeadFields<'_>,
    body: &[u8],
) -> Result<Arrived, Declined> {
    let api_version = gemini_api_version(path);
    let (model, action) = match model_and_action(path) {
        Ok((model, action)) => (percent_decode(model), action),
        Err(resource) => {
            // TODO(cold): failure text naming the path; build it in the central cold module.
            return Err(path_not_found(path, || {
                let rest = percent_decode(resource);
                format!(
                    "Invalid resource path: models/{rest} is not found for API version {api_version}."
                )
            }));
        }
    };
    let operation = decl(PROTO_GEMINI)
        .and_then(|d| d.handler)
        .and_then(|rh| rh.resolve_operation(path, body));
    let Some(operation) = operation else {
        // TODO(cold): failure text naming the model and action; build it in the central cold module.
        return Err(path_not_found(path, || {
            let action = percent_decode(action);
            format!(
                "models/{model} is not found for API version {api_version}, \
                 or is not supported for {action}."
            )
        }));
    };
    let stream = action == "streamGenerateContent";
    let json_array = stream && !query.is_some_and(query_asks_events);
    let facts = PathModel {
        stream,
        json_array,
        model_not_found_version: Some(api_version),
    };
    path_model_arrival(
        PROTO_GEMINI,
        path,
        query,
        fields,
        body,
        model,
        operation,
        facts,
    )
}

/// BEDROCK: `/model/{id}/converse` and `/converse-stream`.
fn bedrock_arrival(
    path: &str,
    query: Option<&str>,
    fields: HeadFields<'_>,
    body: &[u8],
) -> Result<Arrived, Declined> {
    let rh = decl(PROTO_BEDROCK).and_then(|d| d.handler);
    let model_id = rh
        .and_then(|rh| rh.path_model(path))
        .map(percent_decode)
        .unwrap_or_default();
    let unsupported = || {
        declined(
            Decline::UnsupportedOperation,
            404,
            PROTO_BEDROCK,
            KIND_NOT_FOUND,
            ENDPOINT_UNSUPPORTED,
        )
    };
    let converse = |suffix: &str, stream: bool| {
        let op =
            rh.and_then(|rh| rh.resolve_operation(&format!("/model/{model_id}/{suffix}"), body));
        match op {
            Some(op) => path_model_arrival(
                PROTO_BEDROCK,
                path,
                query,
                fields,
                body,
                model_id.clone(),
                op,
                PathModel {
                    stream,
                    json_array: false,
                    model_not_found_version: None,
                },
            ),
            None => Err(unsupported()),
        }
    };
    if path.ends_with("/converse") {
        return converse("converse", false);
    }
    if path.ends_with("/converse-stream") {
        return converse("converse-stream", true);
    }
    Err(no_resource(path))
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
    use busbar_contract::spans::{self, Edit};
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
    let refuse =
        |why, message: &'static str| Err(declined(why, 400, proto, KIND_INVALID_REQUEST, message));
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
    Ok(Arrived {
        dialect: proto,
        operation,
        model,
        content_type: content_type(fields),
        body: spliced.into(),
        parsed: Some(v),
        path: path.to_string(),
        query: query.map(str::to_string),
        path_model: Some(facts),
    })
}

#[cfg(test)]
#[path = "arrive/tests/linked_resolvers.rs"]
mod linked_resolvers;
