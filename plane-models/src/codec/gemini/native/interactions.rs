//! Gemini Interactions wire evidence; deliberately separate from generateContent usage.
//!
//! Field evidence: <https://ai.google.dev/api/interactions-api> and
//! <https://ai.google.dev/gemini-api/docs/background-execution>, checked 2026-11-10.
//! Thoughts are additional output. Tool-use prompts are an independent component whose rate
//! must be configured explicitly. `total_tokens` and modality breakdowns are diagnostic only.

use crate::codec::ir::inline::Inline;
use crate::codec::ir::json_view::Node;
use busbar_plugin_sdk::count::Count;
use busbar_plugin_sdk::spans;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

/// One economic component of a run's final usage. The plane states the components' counts as USAGE rows by
/// class, with one RUN_USAGE naming the run they belong to: the run's economic identity, the component name,
/// its counts by class index and the evidence reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// The run's economic identity, `[account, id]` as JSON: the same for every component of one run.
    pub event_key: Vec<u8>,
    /// The component (`prompt`, `cache_read`, `output`, `thoughts`, `tool_use_prompt`).
    pub component: Vec<u8>,
    /// The component's counts, by declared class index.
    pub counts: BTreeMap<u32, Count>,
    /// An authenticated revision identity (none: a final snapshot is the run's one total).
    pub revision: Option<Vec<u8>>,
    /// The protected evidence reference.
    pub evidence: Vec<u8>,
}

/// The largest create body, run evidence or final snapshot the plane buffers.
pub(super) const MAX_BODY: usize = 1024 * 1024;
/// The longest provider account namespace a binding holds.
pub const MAX_PARTITION: usize = 128;
/// The longest model name a create may select.
pub const MAX_MODEL: usize = 256;
/// The longest provider interaction ID.
pub const MAX_ID: usize = 192;
/// The longest provider event cursor.
pub const MAX_CURSOR: usize = 1024;
/// The longest encoded event cursor a query may carry.
const MAX_ENCODED_CURSOR: usize = 3072;
/// The one usage interpretation this adapter normalizes.
pub const USAGE_SCHEMA: &str = "gemini-interactions-2026-11-10";

/// A native Interactions operation. Retrieval and resumed streaming share an identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// A new paid interaction, including a new continuation with a previous ID.
    Create,
    /// Retrieve a stored interaction, optionally resuming its event stream.
    Get {
        /// Provider ID.
        id: String,
        /// Stream selection.
        stream: bool,
        /// Opaque provider event cursor; never an accounting revision.
        last_event_id: Option<Box<Inline<MAX_CURSOR>>>,
    },
    /// Request cancellation; authoritative incurred usage can still settle afterwards.
    Cancel {
        /// Provider ID.
        id: String,
    },
    /// Remove content while retaining accounting tombstones.
    Delete {
        /// Provider ID.
        id: String,
    },
}

/// A validated create envelope; the original body remains the bytes sent upstream.
#[derive(Debug, PartialEq, Eq)]
pub struct Create {
    /// Caller-selected route name, resolved and frozen before the run is opened.
    pub model: Inline<MAX_MODEL>,
    /// Requested provider service tier, frozen into the admitted accounting binding.
    pub pricing_mode: &'static str,
    /// Context from another run. This never reuses that run's accounting identity.
    pub previous_interaction_id: Option<Inline<MAX_ID>>,
    /// Background execution requested by the caller.
    pub background: bool,
    /// Event-stream response requested by the caller.
    pub stream: bool,
}

/// A create whose model was read but which the plane will not serve: the model core judges first, then
/// why the plane refuses the body once core admitted it.
#[derive(Debug, Clone, Copy)]
pub struct Unserved {
    pub model: Inline<MAX_MODEL>,
    pub why: &'static str,
}

/// Validate the supported model-run variant before any paid request.
/// Stored execution is required for request-driven reconciliation; agent variants and opaque
/// server continuation tokens need a separately approved identity/usage schema.
#[cfg(test)]
pub fn create(body: &[u8]) -> Result<Create, &'static str> {
    arrive(body)?
        .map(|read| read.create)
        .map_err(|unserved| unserved.why)
}

/// A create's arrival, in core's order: the model is read before anything else in the body is judged.
/// `Err` is a body whose model cannot be read, the one refusal that comes before core judged the model;
/// `Ok(Err)` names the model with every other refusal of the body, answered after core admitted it.
pub fn arrive(body: &[u8]) -> Result<Result<CreateRequest<'_>, Unserved>, &'static str> {
    if body.len() > MAX_BODY {
        return Err("oversized create request");
    }
    let root = Node::parse(body).ok_or("malformed create request")?;
    if !root.is_object() {
        return Err("create request is not an object");
    }
    let model = root
        .get("model")
        .and_then(Node::as_str)
        .filter(|s| !s.is_empty() && s.len() <= MAX_MODEL)
        .and_then(|s| Inline::new(&s))
        .ok_or("create requires a model")?;
    Ok(judge(root, model)
        .map(|create| CreateRequest { create, root, body })
        .map_err(|why| Unserved { model, why }))
}

/// A create envelope and the same validated document it was read from.
pub struct CreateRequest<'a> {
    pub create: Create,
    root: Node<'a>,
    body: &'a [u8],
}

impl<'a> CreateRequest<'a> {
    /// The text profile the native relay serves, read into the IR from the arrival document.
    pub fn prompt(&self) -> Result<crate::codec::ir::projection::TextPrompt<'a>, &'static str> {
        let root = self.root;
        let body = self.body;
        let top = unique_object(body, root.range().start)?;
        let known = root.keys_within(&[
            "model",
            "input",
            "system_instruction",
            "generation_config",
            "service_tier",
            "store",
            "background",
            "stream",
            "previous_interaction_id",
        ]);
        if known != Some(true) {
            return Err("unsupported native tool, modality or request field");
        }
        let input = root
            .get("input")
            .and_then(Node::as_str)
            .ok_or("native profile requires plain text input")?;
        let system = root
            .get("system_instruction")
            .map(|value| {
                value
                    .as_str()
                    .ok_or("native profile requires plain text input")
            })
            .transpose()?;
        let mut cap = None;
        if let Some(generation) = root.get("generation_config") {
            if !generation.is_object() {
                return Err("invalid native generation config");
            }
            let member = top
                .last("generation_config")
                .ok_or("missing generation config span")?;
            unique_object(body, member.value_start)?;
            let mut valid = true;
            generation.each_key(|key, value| {
                valid &= match key {
                    "seed" => value.as_i64().is_some(),
                    "max_output_tokens" => {
                        cap = value.as_u64().filter(|n| *n > 0);
                        cap.is_some()
                    }
                    "stop_sequences" => value
                        .elements()
                        .is_some_and(|mut items| items.all(Node::is_string)),
                    "thinking_level" => value
                        .as_str()
                        .is_some_and(|v| matches!(&*v, "minimal" | "low" | "medium" | "high")),
                    "thinking_summaries" => value
                        .as_str()
                        .is_some_and(|v| matches!(&*v, "auto" | "none")),
                    _ => false,
                };
            });
            if !valid {
                return Err("unsupported native generation config");
            }
        }
        Ok(crate::codec::ir::projection::TextPrompt {
            input,
            system,
            max_tokens: cap.map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
        })
    }
}

fn unique_object(body: &[u8], start: usize) -> Result<spans::Object, &'static str> {
    let object = spans::members(body, start).ok_or("invalid native object span")?;
    let mut keys = BTreeSet::new();
    if object
        .members
        .iter()
        .any(|member| !keys.insert(member.key.as_str()))
    {
        return Err("duplicate native request field");
    }
    Ok(object)
}

/// The body of a create whose model was read: everything the plane serves it by.
fn judge(root: Node<'_>, model: Inline<MAX_MODEL>) -> Result<Create, &'static str> {
    if root.get("agent").is_some() || root.get("continuation_token").is_some() {
        return Err("unsupported agent or continuation-token variant");
    }
    let boolean = |key: &str, default| match root.get(key) {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or("invalid create boolean"),
    };
    if !boolean("store", true)? {
        return Err("observation accounting requires stored execution");
    }
    let previous_interaction_id = match root.get("previous_interaction_id") {
        None => None,
        Some(value) => match value.as_str() {
            Some(id) if valid_id(&id) => Inline::new(&id),
            _ => None,
        }
        .map(Some)
        .ok_or("invalid previous interaction ID")?,
    };
    Ok(Create {
        model,
        pricing_mode: pricing_mode(root.get("service_tier"))?,
        previous_interaction_id,
        background: boolean("background", false)?,
        stream: boolean("stream", false)?,
    })
}

fn pricing_mode(value: Option<Node<'_>>) -> Result<&'static str, &'static str> {
    let Some(value) = value else {
        return Ok("standard");
    };
    match value.as_str().as_deref() {
        Some("standard") => Ok("standard"),
        Some("priority") => Ok("priority"),
        Some("flex") => Ok("flex"),
        _ => Err("unsupported provider service tier"),
    }
}

/// Recognize the native versioned operation table without interpreting an ID as a route/model.
pub fn operation(method: &str, target: &str) -> Result<Operation, &'static str> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let rest = path
        .strip_prefix("/v1beta/interactions")
        .ok_or("not an Interactions path")?;
    if rest.is_empty() {
        return if method == "POST" && query.is_empty() {
            Ok(Operation::Create)
        } else {
            Err("unsupported create method or query")
        };
    }
    let rest = rest.strip_prefix('/').ok_or("invalid Interactions path")?;
    let (id, cancel) = rest
        .strip_suffix("/cancel")
        .map_or((rest, false), |id| (id, true));
    if !valid_id(id) {
        return Err("invalid interaction ID");
    }
    if cancel {
        return if method == "POST" && query.is_empty() {
            Ok(Operation::Cancel { id: id.into() })
        } else {
            Err("unsupported cancel method or query")
        };
    }
    match method {
        "DELETE" if query.is_empty() => Ok(Operation::Delete { id: id.into() }),
        "GET" => {
            let mut stream = None;
            let mut event = None;
            for pair in query.split('&').filter(|p| !p.is_empty()) {
                let (key, value) = pair.split_once('=').ok_or("invalid query")?;
                match key {
                    "stream" if stream.is_none() => {
                        stream = Some(match value {
                            "true" => true,
                            "false" => false,
                            _ => return Err("invalid stream switch"),
                        })
                    }
                    "last_event_id" if event.is_none() => {
                        event = Some(Box::new(decode_cursor(value)?));
                    }
                    _ => return Err("unsupported or repeated query parameter"),
                }
            }
            if event.is_some() && stream != Some(true) {
                return Err("event cursor requires streaming");
            }
            Ok(Operation::Get {
                id: id.into(),
                stream: stream.unwrap_or(false),
                last_event_id: event,
            })
        }
        _ => Err("unsupported interaction operation"),
    }
}

pub(crate) fn valid_cursor(cursor: &str) -> bool {
    !cursor.is_empty() && cursor.len() <= 1024 && !cursor.chars().any(char::is_control)
}
fn decode_cursor(value: &str) -> Result<Inline<MAX_CURSOR>, &'static str> {
    if value.len() > MAX_ENCODED_CURSOR {
        return Err("oversized event cursor");
    }
    // A cursor that decodes past MAX_CURSOR bytes is never valid, so it is decoded straight into
    // the bounded cursor and refused when it overflows.
    let cursor = Inline::<MAX_CURSOR>::filled(
        |decoded| {
            let mut len = 0;
            let mut overflowed = false;
            let mut push = |byte: u8| {
                match decoded.get_mut(len) {
                    Some(slot) => *slot = byte,
                    None => overflowed = true,
                }
                len += 1;
            };
            let mut i = 0;
            let input = value.as_bytes();
            while i < input.len() {
                match input[i] {
                    b'%' => {
                        let hex = |v: u8| (v as char).to_digit(16).map(|n| n as u8);
                        let hi = input
                            .get(i + 1)
                            .copied()
                            .and_then(hex)
                            .ok_or("malformed event cursor escape")?;
                        let lo = input
                            .get(i + 2)
                            .copied()
                            .and_then(hex)
                            .ok_or("malformed event cursor escape")?;
                        push(hi * 16 + lo);
                        i += 3;
                    }
                    b'+' => {
                        push(b' ');
                        i += 1;
                    }
                    byte => {
                        push(byte);
                        i += 1;
                    }
                }
            }
            if overflowed {
                return Err("invalid event cursor");
            }
            Ok(len)
        },
        "event cursor is not UTF-8",
    )?;
    if !valid_cursor(&cursor) {
        return Err("invalid event cursor");
    }
    Ok(cursor)
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.len() <= 192
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

/// Original configuration pinned before dispatch; supplied only by the admitted adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// The run: the work reference (WK_REF text form) core opened for it. Its final usage is stated
    /// under this id (RUN_USAGE); core keeps who pays for it.
    pub run: String,
    /// Provider account namespace frozen at creation.
    pub account_namespace: Inline<MAX_PARTITION>,
    /// Original concrete destination entry, recorded after route selection; polls never fail over.
    pub route_entry: Inline<MAX_MODEL>,
    /// Actual model selected at creation, never selected by a poll response.
    pub model: Inline<MAX_MODEL>,
    /// Original service tier, frozen into the run's binding.
    pub pricing_mode: Cow<'static, str>,
    /// Operator-approved usage interpretation/version.
    pub usage_schema: Cow<'static, str>,
    /// Declared ordinary input class.
    pub input_class: u32,
    /// Declared cache-read class.
    pub cache_read_class: u32,
    /// Declared output class (thought component has the same output rate).
    pub output_class: u32,
    /// Explicitly priced tool-use prompt class; absent refuses nonzero tool usage.
    pub tool_use_class: Option<u32>,
    /// Classes confirmed priced by the admitted configuration, including explicit zero rates.
    pub priced_classes: Cow<'static, [u32]>,
}

/// A protected provider response and its attributable original run.
#[derive(Clone, Copy)]
pub struct Evidence<'a> {
    /// Original ID found through durable, principal-scoped lookup; `None` is historical/unknown.
    pub known_id: Option<&'a str>,
    /// Upstream response status, independent of interaction status.
    pub http_status: u16,
    /// Complete JSON object or one complete decoded SSE JSON event.
    pub body: &'a [u8],
    /// Protected raw-evidence reference; raw response is retained separately by its owner.
    pub evidence_ref: &'a [u8],
}

/// Normalization outcome, with unresolved evidence kept distinct from free usage.
#[derive(Debug, PartialEq, Eq)]
pub enum Normalized {
    /// Authoritative independent components; submit through the host, never `UnitCount` as well.
    Final {
        /// One observation per economic component.
        observations: Vec<Observation>,
        /// Where the wire-faithful usage object, including optional modality arrays, lies in the
        /// evidence body.
        usage: std::ops::Range<usize>,
    },
    /// More evidence or an explicitly supported tariff is necessary.
    Pending(&'static str),
    /// No original durable ownership binding exists; do not invent a charging run.
    Unattributed,
    /// A failed retrieval is not provider run usage.
    RetrievalFailed,
}

/// Normalize a final native snapshot without mutating the caller's response bytes.
pub fn normalize(binding: &Binding, evidence: Evidence<'_>) -> Normalized {
    let Some(known_id) = evidence.known_id else {
        return Normalized::Unattributed;
    };
    if !(200..300).contains(&evidence.http_status) {
        return Normalized::RetrievalFailed;
    }
    // The components are read straight into the outcome that returns them.
    let mut normalized = Normalized::Final {
        observations: Vec::new(),
        usage: 0..0,
    };
    if let Normalized::Final {
        observations,
        usage,
    } = &mut normalized
    {
        match normalize_inner(
            binding,
            known_id,
            evidence.body,
            evidence.evidence_ref,
            observations,
        ) {
            Ok(range) => *usage = range,
            Err(reason) => return Normalized::Pending(reason),
        }
    }
    normalized
}

/// The run's final components pushed onto `observations`; where the usage object lies in `bytes`.
fn normalize_inner(
    binding: &Binding,
    known_id: &str,
    bytes: &[u8],
    evidence: &[u8],
    observations: &mut Vec<Observation>,
) -> Result<std::ops::Range<usize>, &'static str> {
    if bytes.len() > MAX_BODY {
        return Err("oversized interaction evidence");
    }
    if binding.run.is_empty()
        || binding.account_namespace.is_empty()
        || binding.account_namespace.len() > 128
        || binding.model.is_empty()
        || evidence.is_empty()
        || evidence.len() > 1024
    {
        return Err("missing original binding or protected evidence");
    }
    if binding.usage_schema != USAGE_SCHEMA {
        return Err("unsupported usage schema");
    }
    if !matches!(
        binding.pricing_mode.as_ref(),
        "standard" | "priority" | "flex"
    ) {
        return Err("unsupported original pricing mode");
    }
    if binding.input_class == binding.cache_read_class
        || binding.input_class == binding.output_class
        || binding.cache_read_class == binding.output_class
    {
        return Err("overlapping declared token classes");
    }
    let root = Node::parse(bytes).ok_or("malformed interaction evidence")?;
    let event_type = root.get("event_type").and_then(Node::as_str);
    let object = match event_type.as_deref() {
        Some("interaction.completed") => root
            .get("interaction")
            .ok_or("event lacks complete interaction")?,
        Some(_) => return Err("event is not authoritative final usage"),
        None => root,
    };
    // Status first: a run still in flight is not final yet, whatever else its snapshot says; only a
    // terminal snapshot is judged (and, failing a judgement, stated unreadable).
    match object.get("status").and_then(Node::as_str).as_deref() {
        Some("completed" | "failed" | "cancelled" | "incomplete" | "budget_exceeded") => {}
        _ => return Err("run has no authoritative terminal snapshot"),
    }
    let id = object
        .get("id")
        .and_then(Node::as_str)
        .ok_or("missing interaction ID")?;
    if id != known_id || !valid_id(&id) {
        return Err("interaction identity mismatch");
    }
    if object
        .get("model")
        .is_some_and(|m| !m.str_is(&binding.model))
        || object.get("agent").is_some()
    {
        return Err("unknown or changed model variant");
    }
    if object
        .get("service_tier")
        .is_some_and(|value| !value.str_is(&binding.pricing_mode))
    {
        return Err("changed provider pricing mode");
    }
    if binding.pricing_mode != "standard" && object.get("service_tier").is_none() {
        return Err("nonstandard provider pricing mode is not confirmed");
    }
    let usage = object
        .get("usage")
        .filter(|u| u.is_object())
        .ok_or("terminal run has no usage")?;
    let input = integer(usage, "total_input_tokens")?;
    let cache = integer(usage, "total_cached_tokens")?;
    let output = integer(usage, "total_output_tokens")?;
    let thoughts = integer(usage, "total_thought_tokens")?;
    let tools = integer(usage, "total_tool_use_tokens")?;
    let ordinary = input
        .checked_sub(cache)
        .map_err(|_| "invalid cached input partition")?;
    if ordinary.is_negative() {
        return Err("cached input exceeds total input");
    }
    // These are preserved as evidence, never added to their parent totals.
    for (field, total) in MODALITY_FIELDS
        .into_iter()
        .zip([input, cache, output, tools])
    {
        modality_breakdown(usage, field, total)?;
    }
    if let Some(total) = usage.get("total_tokens") {
        integer_value(total)?;
    }
    // The host stores the SHA-256 of this preimage. The account and id are already bounded.
    // The run's economic identity, `[account, id]` as JSON, is written into each component's key.
    let identity = (binding.account_namespace.as_str(), id.as_ref());
    for (component, class, amount) in [
        ("prompt", binding.input_class, ordinary),
        ("cache_read", binding.cache_read_class, cache),
        ("output", binding.output_class, output),
        ("thoughts", binding.output_class, thoughts),
    ] {
        component_observation(
            binding,
            observations,
            identity,
            component,
            class,
            amount,
            evidence,
        )?;
    }
    match binding.tool_use_class {
        Some(class) => component_observation(
            binding,
            observations,
            identity,
            "tool_use_prompt",
            class,
            tools,
            evidence,
        )?,
        None if tools != Count::ZERO => return Err("tool-use prompt tariff is unresolved"),
        None => {}
    }
    Ok(usage.range())
}

/// One component pushed onto `observations`. The observation owns its bytes (the outcome outlives
/// the evidence it is read from): each written once, straight into it.
fn component_observation(
    binding: &Binding,
    observations: &mut Vec<Observation>,
    identity: (&str, &str),
    component: &str,
    class: u32,
    count: Count,
    evidence: &[u8],
) -> Result<(), &'static str> {
    if !binding.priced_classes.contains(&class) {
        return Err("component class has no approved price");
    }
    if count.is_negative() || !count.fits_a_64_bit_column() || component.len() > 128 {
        return Err("invalid usage observation");
    }
    let mut observation = Observation {
        event_key: Vec::new(),
        component: Vec::with_capacity(component.len()),
        counts: BTreeMap::new(),
        revision: None,
        evidence: Vec::with_capacity(evidence.len()),
    };
    serde_json::to_writer(&mut observation.event_key, &identity)
        .map_err(|_| "cannot encode economic event identity")?;
    observation
        .component
        .extend_from_slice(component.as_bytes());
    observation.counts.insert(class, count);
    observation.evidence.extend_from_slice(evidence);
    observations.push(observation);
    Ok(())
}

fn integer(usage: Node<'_>, field: &str) -> Result<Count, &'static str> {
    integer_value(usage.get(field).ok_or("missing usage component")?)
}
fn integer_value(value: Node<'_>) -> Result<Count, &'static str> {
    let count = value.count().ok_or("invalid usage number")?;
    if !count.fits_a_64_bit_column() || count.micros() % 1_000_000 != 0 {
        return Err("usage number is fractional or excessive");
    }
    Ok(count)
}
pub(super) const MODALITY_FIELDS: [&str; 4] = [
    "input_tokens_by_modality",
    "cached_tokens_by_modality",
    "output_tokens_by_modality",
    "tool_use_tokens_by_modality",
];

/// Both the text proof and the normalizer must agree on which original members carry each row.
pub(super) fn modality_rows<'a>(
    usage: Node<'a>,
    field: &str,
) -> Result<Option<crate::codec::ir::json_view::Elements<'a>>, &'static str> {
    let Some(value) = usage.get(field) else {
        return Ok(None);
    };
    let rows = value.elements().ok_or("invalid modality breakdown")?;
    for (index, row) in rows.clone().enumerate() {
        if index >= 5 {
            return Err("invalid modality breakdown");
        }
        let mut modality = false;
        let mut tokens = false;
        let mut duplicate = false;
        row.each_key(|name, _| match name {
            "modality" => duplicate |= std::mem::replace(&mut modality, true),
            "tokens" => duplicate |= std::mem::replace(&mut tokens, true),
            _ => (),
        })
        .ok_or("invalid modality breakdown")?;
        if duplicate {
            return Err("duplicate modality row member");
        }
    }
    Ok(Some(rows))
}

fn modality_breakdown(usage: Node<'_>, field: &str, total: Count) -> Result<(), &'static str> {
    let Some(rows) = modality_rows(usage, field)? else {
        return Ok(());
    };
    let mut seen = [false; 5];
    let mut sum = Count::ZERO;
    for row in rows {
        let modality = row
            .get("modality")
            .and_then(Node::as_str)
            .ok_or("missing modality")?;
        let slot = match modality.as_ref() {
            "text" => 0,
            "image" => 1,
            "audio" => 2,
            "video" => 3,
            "document" => 4,
            _ => return Err("unknown or duplicate modality"),
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err("unknown or duplicate modality");
        }
        // This first adapter's aggregate rates are valid only for text. Preserve other evidence
        // for a modality-specific tariff rather than pricing it as text.
        let amount = integer(row, "tokens")?;
        if modality != "text" && amount != Count::ZERO {
            return Err("modality-specific pricing is unresolved");
        }
        sum = sum
            .checked_add(amount)
            .map_err(|_| "modality sum overflows")?;
    }
    if sum != total {
        return Err("modality breakdown contradicts aggregate");
    }
    Ok(())
}

#[cfg(test)]
#[path = "interactions_tests.rs"]
mod tests;
