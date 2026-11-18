//! A refusal, rendered: the status, head fields and body the caller reads, in the dialect envelope
//! the previous release answered in.

use crate::codec::framework::KIND_TIMEOUT;
use crate::codec::protocol::{
    APPLICATION_JSON, KIND_API_ERROR, KIND_AUTHENTICATION, KIND_INSUFFICIENT_QUOTA,
    KIND_INVALID_REQUEST, KIND_NOT_FOUND, KIND_OVERLOADED, KIND_PERMISSION, KIND_RATE_LIMIT,
    KIND_REQUEST_TOO_LARGE,
};
use busbar_plugin_abi::fail::refused;
use serde::Serialize;

use super::decl;

/// What the caller reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    /// The status.
    pub status: u16,
    /// The head fields, in order.
    pub fields: Vec<(String, Vec<u8>)>,
    /// The body.
    pub body: Vec<u8>,
}

/// The agnostic envelope: `{"error": {"message", "type"}}`, serialized straight from the borrowed
/// words (no JSON tree).
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Agnostic<'a> {
    error: AgnosticError<'a>,
}

/// The agnostic envelope's `error` member.
#[derive(Clone, Copy, Debug, Serialize)]
struct AgnosticError<'a> {
    message: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
}

/// The agnostic envelope for `kind` and `message`.
#[must_use]
pub fn agnostic_envelope<'a>(kind: &'a str, message: &'a str) -> Agnostic<'a> {
    Agnostic {
        error: AgnosticError { message, kind },
    }
}

/// RENDER one refusal in `envelope`'s dialect (empty or unknown: the agnostic envelope).
#[must_use]
pub fn render(
    host: &dyn crate::codec::cells::CodecHost,
    envelope: &str,
    status: u16,
    kind: &str,
    message: &str,
    retry_after_s: u32,
) -> Rendered {
    let agnostic = || {
        crate::codec::json::legacy::to_vec(&agnostic_envelope(kind, message)).unwrap_or_default()
    };
    let mut fields = vec![(
        "content-type".to_string(),
        APPLICATION_JSON.as_bytes().to_vec(),
    )];
    let body = match decl(envelope).and_then(|d| d.dialect()) {
        Some(di) => {
            let written = di.write_error(host, status, kind, message);
            fields.extend(di.error_response_fields(host, kind, &written));
            crate::codec::json::legacy::to_vec(&written).unwrap_or_else(|_| agnostic())
        }
        None => agnostic(),
    };
    if retry_after_s != 0 {
        fields.push((
            "retry-after".to_string(),
            retry_after_s.to_string().into_bytes(),
        ));
    }
    Rendered {
        status,
        fields,
        body,
    }
}

/// The kind a core refusal wears, by its generic code (IF §12.15: a REFUSAL carries an `R_*` or `F_*`
/// code, the two families sharing numbers); a failure status (5xx), a body over core's cap (413, whatever
/// the code) or an unknown code reads by its status.
#[must_use]
pub fn kind_of(code: u32, status: u16) -> &'static str {
    if status >= 500 || status == 413 {
        return kind_of_status(status);
    }
    match code {
        refused::R_INVALID | refused::R_REPLAYED | refused::R_CONFIG => KIND_INVALID_REQUEST,
        refused::R_DENIED
        | refused::R_POLICY
        | refused::R_NOT_TRUSTED
        | refused::R_CONNECT_REQUIRED => KIND_PERMISSION,
        refused::R_RATE_LIMITED => KIND_RATE_LIMIT,
        refused::R_BUDGET => KIND_INSUFFICIENT_QUOTA,
        refused::R_NOT_FOUND => KIND_NOT_FOUND,
        _ => kind_of_status(status),
    }
}

/// The kind a status alone reads as.
fn kind_of_status(status: u16) -> &'static str {
    match status {
        503 => KIND_OVERLOADED,
        s if s >= 500 => KIND_API_ERROR,
        429 => KIND_RATE_LIMIT,
        403 => KIND_PERMISSION,
        413 => KIND_REQUEST_TOO_LARGE,
        _ => KIND_INVALID_REQUEST,
    }
}

/// The kind a hook's refusal wears, by the status the hook chose (the previous release's
/// `reject_kind_for_status`): 429 a rate limit, 408 a timeout, the 503 of a load-bearing hook that
/// could not answer overloaded (retryable), any status with no natural kind an invalid request.
#[must_use]
pub(crate) fn gate_kind(status: u16) -> &'static str {
    match status {
        401 => KIND_AUTHENTICATION,
        403 => KIND_PERMISSION,
        404 => KIND_NOT_FOUND,
        408 => KIND_TIMEOUT,
        429 => KIND_RATE_LIMIT,
        503 => KIND_OVERLOADED,
        _ => KIND_INVALID_REQUEST,
    }
}

/// RENDER A HOOK'S REFUSAL in `envelope`'s dialect: the hook's own status and words, as the
/// kernel's hook engine clamped and sanitised them.
#[must_use]
pub fn gate_refusal(
    host: &dyn crate::codec::cells::CodecHost,
    envelope: &str,
    status: u16,
    text: &str,
) -> Rendered {
    render(host, envelope, status, gate_kind(status), text, 0)
}

/// The sentence the previous release answered a model with when it named no pool and no configured
/// model: the dialect's own copy where the path gave one (`shaped`), else the neutral sentence.
#[must_use]
pub fn model_not_found(model: &str, shaped: Option<&str>) -> String {
    // TODO(cold): failure text naming the model; build it in the central cold module.
    shaped.map_or_else(
        || format!("The model '{model}' does not exist or you do not have access to it."),
        str::to_string,
    )
}

/// RENDER A CORE REFUSAL in `envelope`'s dialect (IF §12.15): `code` is the REFUSAL's generic `R_*`/`F_*`
/// code, `status` the status core chose, `text` its message. An authentication refusal answers in the
/// dialect's own vendor terms and status ([`crate::refusal::status_for`]). An Anthropic operator-set
/// spend cap is invalid_request_error; upstream payment failures keep their separate billing mapping.
/// Other refusals wear the kind their code reads as and core's words.
#[must_use]
pub fn core_refusal(
    host: &dyn crate::codec::cells::CodecHost,
    envelope: &str,
    code: u32,
    status: u16,
    text: &str,
    retry_after_s: u32,
) -> Rendered {
    let status = crate::refusal::status_for(envelope, code, status);
    if crate::refusal::is_authentication(code) && status < 500 {
        let d = decl(envelope);
        let kind = d.map_or(crate::codec::protocol::KIND_AUTHENTICATION, |d| {
            d.auth_failure_status_and_kind.1
        });
        let message = d.map_or("authentication failed", |d| d.auth_failure_message);
        return render(host, envelope, status, kind, message, retry_after_s);
    }
    let kind = if envelope == "anthropic" && code == refused::R_BUDGET {
        KIND_INVALID_REQUEST
    } else {
        kind_of(code, status)
    };
    render(host, envelope, status, kind, text, retry_after_s)
}

/// RENDER one of the plane's own arrival refusals. A 405 carries `Allow: POST` per RFC 9110.
#[must_use]
pub fn declined(
    host: &dyn crate::codec::cells::CodecHost,
    d: &super::arrive::Declined,
) -> Rendered {
    let mut r = render(host, d.envelope, d.status, d.kind, &d.message, 0);
    if d.status == 405 {
        r.fields.push(("allow".to_string(), b"POST".to_vec()));
    }
    r
}

/// RENDER a refusal an attempt answers without reaching the far end.
#[must_use]
pub fn answered(host: &dyn crate::codec::cells::CodecHost, a: &super::attempt::Answer) -> Rendered {
    render(host, a.envelope, a.status, a.kind, &a.message, 0)
}
