//! The OpenAI Responses webhook receiver, sans I/O: the plane's inbound leg for a background
//! Responses turn's completion webhook.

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

use std::borrow::Cow;

use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// The path the OpenAI Responses receiver answers on: exact, POST only.
pub const PATH: &str = "/v1/llm/webhooks/openai";

/// The section's grammar: which receivers this deployment serves. Every receiver is off unless
/// named `true`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Webhooks {
    /// Serve the OpenAI Responses background-turn webhook at [`PATH`].
    #[serde(default)]
    pub openai_responses: bool,
}

impl Webhooks {
    pub(crate) fn enabled(&self) -> bool {
        self.openai_responses
    }
}

/// Whether `(method, path)` is the Responses receiver's arrival.
#[must_use]
pub fn is_receiver(method: &str, path: &str) -> bool {
    method == "POST" && path == PATH
}

/// A verified delivery, read: the fields the acknowledgement echoes, borrowed from the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event<'a> {
    /// The event kind verbatim (`response.completed`, `response.failed`, …).
    pub event_type: Cow<'a, str>,
    /// The `resp_…` correlation id at `data.id`.
    pub response_id: Cow<'a, str>,
}

/// Why a delivery was refused (401): core did not admit it as signed ingress, so its signature over
/// the body was never verified and it is never acknowledged.
pub const UNVERIFIED: &str =
    "the OpenAI webhook receiver accepts only a delivery whose signature was verified";

/// Why a delivery's body was refused (400): it is not a JSON object, or a field the receiver reads
/// is absent or wrong-typed.
pub const MALFORMED: &str =
    "malformed OpenAI Responses webhook event: expected a JSON object with a \
     non-empty string `type` and a `data` object carrying a non-empty string `id`";

/// The members a delivery's reader looks at; every other member is skipped unread.
#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum Key {
    Type,
    Data,
    Id,
    CreatedAt,
    #[serde(other)]
    Other,
}

/// A JSON object's members the reader looks at, each its last occurrence, unparsed.
#[derive(Default)]
struct Members<'a> {
    kind: Option<&'a RawValue>,
    data: Option<&'a RawValue>,
    id: Option<&'a RawValue>,
    created_at: Option<&'a RawValue>,
}

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Members<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut m = Members::default();
                while let Some(key) = map.next_key::<Key>()? {
                    let slot = match key {
                        Key::Type => &mut m.kind,
                        Key::Data => &mut m.data,
                        Key::Id => &mut m.id,
                        Key::CreatedAt => &mut m.created_at,
                        Key::Other => {
                            map.next_value::<IgnoredAny>()?;
                            continue;
                        }
                    };
                    *slot = Some(map.next_value()?);
                }
                Ok(m)
            }
        }
        d.deserialize_map(Read)
    }
}

/// One JSON string, borrowed when it carries no escape.
#[derive(Deserialize)]
struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

/// The non-empty string `raw` holds, else `None`.
fn non_empty(raw: Option<&RawValue>) -> Option<Cow<'_, str>> {
    let raw = raw?;
    if !raw.get().starts_with('"') {
        return None;
    }
    let Text(s) = serde_json::from_str(raw.get()).ok()?;
    (!s.is_empty()).then_some(s)
}

/// Read a delivery's body. `type` and `data.id` are required non-empty strings; the optional `id`
/// is null or a string and the optional `created_at` null or an unsigned integer; every other member
/// is ignored.
pub fn read_event(body: &[u8]) -> Result<Event<'_>, &'static str> {
    let obj: Members<'_> = serde_json::from_slice(body).map_err(|_| MALFORMED)?;
    let event_type = non_empty(obj.kind).ok_or(MALFORMED)?;
    let data = obj.data.ok_or(MALFORMED)?;
    if !data.get().starts_with('{') {
        return Err(MALFORMED);
    }
    let data: Members<'_> = serde_json::from_str(data.get()).map_err(|_| MALFORMED)?;
    let response_id = non_empty(data.id).ok_or(MALFORMED)?;
    if let Some(id) = obj.id {
        if id.get() != "null" && !id.get().starts_with('"') {
            return Err(MALFORMED);
        }
    }
    if let Some(at) = obj.created_at {
        let at = at.get();
        let unsigned =
            at.starts_with(|c: char| c.is_ascii_digit()) && serde_json::from_str::<u64>(at).is_ok();
        if at != "null" && !unsigned {
            return Err(MALFORMED);
        }
    }
    Ok(Event {
        event_type,
        response_id,
    })
}

/// The acknowledgement's members, in the order the receiver this ports wrote them.
#[derive(Serialize)]
struct Ack<'a> {
    received: bool,
    response_id: &'a str,
    #[serde(rename = "type")]
    event_type: &'a str,
}

/// THE ACKNOWLEDGEMENT a read delivery is answered with (200, `application/json`), written into
/// `out`: receipt, and the correlation id and kind echoed back, as the receiver this ports answered.
pub fn ack(event: &Event<'_>, out: &mut Vec<u8>) {
    out.clear();
    let ack = Ack {
        received: true,
        response_id: &event.response_id,
        event_type: &event.event_type,
    };
    if serde_json::to_writer(&mut *out, &ack).is_err() {
        out.clear();
    }
}
