//! A far end's error answer, judged: what the error means (the far end's dialect reads it, the
//! provider's error map places it in a class, the class names its disposition) and what the caller
//! reads for it.

use crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH;
use crate::codec::protocol::{HeadFields, KIND_AUTHENTICATION};
use crate::codec::wire::stage::wipe_string;
use crate::sdk::operation::OpVerb;
use crate::sdk::upstream::{CanonicalSignal, RawUpstreamError};
use busbar_plugin_sdk::upstream::{Disposition, StatusClass};

use super::super::decl;
use super::super::refuse::{render, Rendered};
use super::wire::{self, head_field, head_text, head_value};

/// The far end's error answer, as it arrived.
#[derive(Clone, Copy, Debug)]
pub struct FarError<'a> {
    /// Its status.
    pub status: u16,
    /// Its head fields.
    pub head: HeadFields<'a>,
    /// Its body.
    pub body: &'a [u8],
}

/// The request-id head field a caller of `ingress` reads, borrowed directly from `far_head` when
/// the upstream supplied one and returning `None` in O(1) for dialects that attach no request id.
pub(crate) fn request_id_pair<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    far_head: HeadFields<'a>,
) -> Option<(&'static str, std::borrow::Cow<'a, [u8]>)> {
    use crate::codec::registry::{PROTO_ANTHROPIC, PROTO_BEDROCK};
    let header_name = if ingress == PROTO_ANTHROPIC {
        "request-id"
    } else if ingress == PROTO_BEDROCK {
        "x-amzn-requestid"
    } else {
        return None;
    };
    if let Some(val) = head_value(far_head, header_name).filter(|v| head_text(v).is_some()) {
        return Some((header_name, std::borrow::Cow::Borrowed(val)));
    }
    let (name, id) = wire::response_request_id(host, ingress, None)?;
    wire::is_valid_head_name(name).then(|| (header_name, std::borrow::Cow::Owned(id.into_bytes())))
}

/// The request-id head field a caller of `ingress` reads, forwarding the far end's own id (the
/// first head field the caller's dialect relays) when it sent one.
pub(crate) fn request_id_field(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    far_head: HeadFields<'_>,
) -> Option<(String, Vec<u8>)> {
    request_id_pair(host, ingress, far_head).map(|(name, val)| (name.to_owned(), val.into_owned()))
}

/// Read the supported operation's error identity from its response heads and body.
#[must_use]
pub(crate) fn raw_error_with_head(
    far: &str,
    operation: OpVerb,
    status: u16,
    head: HeadFields<'_>,
    body: &[u8],
) -> RawUpstreamError {
    decl(far)
        .filter(|d| d.verbs.contains(&operation))
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(operation))
        .map_or_else(
            || RawUpstreamError::from_status(status),
            |_handler| crate::codec::proto_codec::protocol_error_with_head(far, status, head, body),
        )
}

/// The non-standard overload status a provider sends as its overloaded signal.
const OVERLOADED_STATUS: u16 = 529;
/// The standard overload status (RFC 9110 15.6.4), what a caller of another dialect reads for it.
const SERVICE_UNAVAILABLE: u16 = 503;

/// The class an operator's `error_map` entry names. An entry that names no class is ignored, and
/// the operator is told (an uncoded warning, as 1.5.5: [`crate::codec::diagnostics::warn_error_map_class_unrecognized`]):
/// a typo'd entry (`rate_limt`) does not silently never take effect.
fn mapped_class(value: &str) -> Option<StatusClass> {
    let class = StatusClass::parse(value);
    if class.is_none() {
        crate::codec::diagnostics::warn_error_map_class_unrecognized(value);
    }
    class
}

/// The class of a far-end error of `status` (the status its dialect's reading carries) under the
/// provider's `error_map`: a mapped provider code first, then the built-in context-length code on a
/// request-size status, then a mapped structured type, then the status.
#[must_use]
pub fn normalize(
    status: u16,
    raw: &RawUpstreamError,
    error_map: &foldhash::HashMap<String, String>,
) -> CanonicalSignal {
    let signal = |class, provider_signal| CanonicalSignal {
        class,
        provider_signal,
        retry_after: raw.retry_after_secs,
    };
    let masks_outage =
        |class: StatusClass| class == StatusClass::ContextLength && (500..600).contains(&status);
    let provider_signal = match &raw.provider_code {
        Some(code) => {
            let mapped = error_map.get(code).and_then(|m| mapped_class(m));
            if let Some(class) = mapped.filter(|c| !masks_outage(*c)) {
                return signal(class, Some(code.clone()));
            }
            if code == PROVIDER_CODE_CONTEXT_LENGTH && (status == 400 || status == 413) {
                return signal(StatusClass::ContextLength, Some(code.clone()));
            }
            Some(code.clone())
        }
        None => None,
    };
    if let Some(ty) = &raw.structured_type {
        let mapped = error_map.get(ty).and_then(|m| mapped_class(m));
        if let Some(class) = mapped.filter(|c| !masks_outage(*c)) {
            return signal(class, provider_signal.or_else(|| Some(ty.clone())));
        }
    }
    let class = match status {
        401 | 403 => StatusClass::Auth,
        429 => StatusClass::RateLimit,
        408 => StatusClass::Timeout,
        OVERLOADED_STATUS => StatusClass::Overloaded,
        500..=599 => StatusClass::ServerError,
        _ => StatusClass::ClientError,
    };
    signal(class, provider_signal)
}

/// The far end's error relayed as it arrived (busbar is invisible on a same-dialect answer): its
/// status, every head field except those busbar governs ([`wire::governed_response`]; the engine drops
/// the per-connection ones), and its body.
#[must_use]
pub fn relay_verbatim(ingress: &str, far: &FarError<'_>) -> Rendered {
    let fields: Vec<(String, Vec<u8>)> = far
        .head
        .iter()
        .filter_map(|(n, v)| head_field(std::str::from_utf8(n).ok()?, v))
        .filter(|(n, _)| !wire::governed_response(ingress, n))
        .collect();
    Rendered {
        status: far.status,
        fields,
        body: far.body.to_vec(),
    }
}

/// The far end's error as the caller reads it when the walk ends on it: across dialects, reshaped
/// into the caller's envelope (a foreign error body is never relayed); within one, verbatim.
/// `retry_after_s` is forwarded as a `Retry-After` header on cross-dialect 429/503 responses.
#[must_use]
pub fn relay(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    egress: &str,
    far: &FarError<'_>,
    retry_after_s: u32,
) -> Rendered {
    if ingress != egress {
        // A provider's non-standard overload status (529) is no status another dialect defines: the
        // caller reads 503 Service Unavailable (RFC 9110 15.6.4), the overload status its own
        // dialect states (Gemini `UNAVAILABLE`, Bedrock `ServiceUnavailableException`).
        let status = if far.status == OVERLOADED_STATUS {
            SERVICE_UNAVAILABLE
        } else {
            far.status
        };
        let (kind, mut msg) = wire::cross_protocol_error(status, far.body);
        let rendered = render(host, ingress, status, kind, &msg, retry_after_s);
        // The far end's own words can quote the prompt; the rendered answer is the one copy kept.
        wipe_string(&mut msg);
        return rendered;
    }
    relay_verbatim(ingress, far)
}

/// A client fault as the caller reads it: across dialects, reshaped with the kind its class names
/// and the far end's own message (else the generic one); within one, verbatim.
/// `retry_after_s` is forwarded as a `Retry-After` header on cross-dialect responses.
#[must_use]
fn client_fault(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    egress: &str,
    class: StatusClass,
    far: &FarError<'_>,
    retry_after_s: u32,
) -> Rendered {
    if ingress != egress {
        let mut msg = wire::extract_error_message(far.body)
            .unwrap_or_else(|| wire::GENERIC_REJECTED_DETAIL.to_string());
        let rendered = render(
            host,
            ingress,
            far.status,
            wire::client_fault_kind(class),
            &msg,
            retry_after_s,
        );
        wipe_string(&mut msg);
        return rendered;
    }
    relay_verbatim(ingress, far)
}

/// The caller dialect's own authentication refusal, for a far end that refused the deployment's
/// credential: its native status, kind and vendor sentence, never the far end's status or body.
#[must_use]
pub fn auth_failure(host: &dyn crate::codec::cells::CodecHost, ingress: &str) -> Rendered {
    let d = decl(ingress);
    let (status, kind) = d.map_or((401, KIND_AUTHENTICATION), |d| {
        d.auth_failure_status_and_kind
    });
    let message = d.map_or("authentication failed", |d| d.auth_failure_message);
    render(host, ingress, status, kind, message, 0)
}

/// A far-end error, judged.
#[derive(Clone, Debug, PartialEq)]
pub struct Judged {
    /// The class the error was placed in; `None` for a caller's own credential failing, which is
    /// not classified.
    pub signal: Option<CanonicalSignal>,
    /// What the error means for the far end's standing and the walk.
    pub disposition: Disposition,
    /// What the caller reads: the answer itself for a client fault, a caller's own credential and
    /// the deployment's refused credential; for every other disposition the relay the walk answers
    /// with if it ends on this far end.
    pub answer: Rendered,
}

/// JUDGE a far-end error: `caller_owned` says the member is the caller's own (core's fact), whose 401 or
/// 403 is the caller's and is relayed unjudged.
#[must_use]
pub fn judge(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    egress: &str,
    operation: OpVerb,
    error_map: &foldhash::HashMap<String, String>,
    caller_owned: bool,
    far: &FarError<'_>,
) -> Judged {
    if caller_owned && (far.status == 401 || far.status == 403) {
        return Judged {
            signal: None,
            disposition: Disposition::ClientFault,
            answer: relay(host, ingress, egress, far, 0),
        };
    }
    let sig = normalize(
        far.status,
        &raw_error_with_head(egress, operation, far.status, far.head, far.body),
        error_map,
    );
    let disposition = sig.class.disposition();
    let retry_s = u32::try_from(sig.retry_after.unwrap_or(0)).unwrap_or(u32::MAX);
    let answer = match disposition {
        Disposition::ClientFault => client_fault(host, ingress, egress, sig.class, far, retry_s),
        Disposition::HardDown if sig.class == StatusClass::Auth => auth_failure(host, ingress),
        Disposition::HardDown | Disposition::TransientUpstream | Disposition::ContextLength => {
            relay(host, ingress, egress, far, retry_s)
        }
    };
    Judged {
        signal: Some(sig),
        disposition,
        answer,
    }
}
