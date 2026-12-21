// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Observed Responses tool quantities, separate from base-model usage. No prices or invoice rules.
//! `tool_usage.image_gen` is an available-record aggregate, not a complete per-call manifest.
//! https://developers.openai.com/api/reference/resources/responses/methods/retrieve

// TODO(cold): not yet marked request-path. It still masks the parsed serde_json DOM in place.

use crate::codec::ir::stream_state::{CallFact, ItemBindings, ShellEnvironment, StreamCalls};
use crate::codec::ir::{open_class::RESPONSES_TOOL_CLASSES as C, IrUsage};
use busbar_plugin_sdk::count::Count;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type Object = serde_json::Map<String, Value>;

/// The `(class, count)` rows one pass yields, on the stack. Four is the most any pass emits: the
/// input pass splits two modalities into a fresh and a cached row each; output emits two, calls three.
#[derive(Debug, Clone, Copy, Default)]
struct Quantities {
    rows: [(usize, u64); 4],
    len: usize,
}
impl Quantities {
    fn push(&mut self, row: (usize, u64)) {
        debug_assert!(
            self.len < self.rows.len(),
            "a quantity pass emits at most four rows"
        );
        if let Some(slot) = self.rows.get_mut(self.len) {
            *slot = row;
            self.len += 1;
        }
    }
    fn of(rows: &[(usize, u64)]) -> Self {
        let mut out = Self::default();
        for row in rows {
            out.push(*row);
        }
        out
    }
    fn as_slice(&self) -> &[(usize, u64)] {
        &self.rows[..self.len]
    }
}
const BAD: &str = "Responses hosted-tool quantity is malformed or inconsistent";

fn number(value: Option<&Value>) -> Result<Option<u64>, &'static str> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let n = value.as_u64().ok_or(BAD)?;
    if !Count::from_micros(i128::from(n) * 1_000_000).fits_a_64_bit_column() {
        return Err(BAD);
    }
    Ok(Some(n))
}
fn object(value: Option<&Value>) -> Result<Option<&Object>, &'static str> {
    value
        .filter(|v| !v.is_null())
        .map(|v| v.as_object().ok_or(BAD))
        .transpose()
}
fn pair(value: Option<&Value>, a: &str, b: &str) -> Result<[Option<u64>; 2], &'static str> {
    let v = object(value)?;
    Ok([
        number(v.and_then(|v| v.get(a)))?,
        number(v.and_then(|v| v.get(b)))?,
    ])
}
fn sum(a: u64, b: u64) -> Result<u64, &'static str> {
    a.checked_add(b).ok_or(BAD)
}
/// A stated total must equal a known sum, or cover all the parts that were reported.
fn total_fits(total: u64, lower: u128, complete: bool) -> bool {
    if complete {
        u128::from(total) == lower
    } else {
        u128::from(total) >= lower
    }
}

/// Two nonoverlapping parts of an inclusive count. A partial breakdown supplies a lower
/// bound for consistency checks but does not invent a quantity to bill.
#[derive(Clone, Copy)]
struct Component {
    exact: Option<u64>,
    lower: u64,
    parts: [Option<u64>; 2],
}
impl Component {
    fn read(
        image: &Object,
        scalar: &str,
        details: &str,
        keys: [&str; 2],
    ) -> Result<Self, &'static str> {
        let total = number(image.get(scalar))?;
        let [a, b] = pair(image.get(details), keys[0], keys[1])?;
        let parts_sum = sum(a.unwrap_or(0), b.unwrap_or(0))?;
        let complete = a.is_some() && b.is_some();
        if total.is_some_and(|n| !total_fits(n, u128::from(parts_sum), complete)) {
            return Err(BAD);
        }
        let exact = total.or(complete.then_some(parts_sum));
        Ok(Self {
            exact,
            lower: exact.unwrap_or(parts_sum),
            parts: [a, b],
        })
    }

    /// A scalar and one part also constrain the other part, even when its attribution is
    /// omitted on the wire.
    fn constrained_parts(self) -> [Option<u64>; 2] {
        match (self.exact, self.parts) {
            (Some(total), [Some(a), None]) => [Some(a), Some(total - a)],
            (Some(total), [None, Some(b)]) => [Some(total - b), Some(b)],
            _ => self.parts,
        }
    }
}

fn partition(
    out: &mut Quantities,
    total: u64,
    cached: Option<u64>,
    first: usize,
) -> Result<(), &'static str> {
    if let Some(cached) = cached {
        out.push((first, total.checked_sub(cached).ok_or(BAD)?));
        out.push((first + 1, cached));
    } else {
        out.push((first + 2, total));
    }
    Ok(())
}
fn input(
    image: &Object,
    counts: Component,
    ceiling: Option<u64>,
) -> Result<Quantities, &'static str> {
    let cache = Component::read(
        image,
        "cached_tokens",
        "cached_tokens_details",
        ["cached_text_tokens", "cached_image_tokens"],
    )?;
    let mut minimum = 0;
    for (part, cached) in counts.parts.into_iter().zip(cache.constrained_parts()) {
        if part.zip(cached).is_some_and(|(part, cached)| cached > part) {
            return Err(BAD);
        }
        minimum = sum(minimum, part.unwrap_or(0).max(cached.unwrap_or(0)))?;
    }
    // An overall image-tool total can also bound input after the measured output is reserved.
    if counts
        .exact
        .or(ceiling)
        .is_some_and(|n| n < minimum.max(cache.lower))
    {
        return Err(BAD);
    }
    let [text, picture] = counts.parts;
    let [cached_text, cached_image] = cache.parts;
    let cached = cache.exact;
    let mut out = Quantities::default();
    match (text, picture) {
        (Some(text), Some(picture)) => {
            // A scalar cache total with incomplete modality attribution cannot be distributed.
            // Preserve its exact aggregate partition instead of charging inclusive modality rows.
            if cached.is_some() && (cached_text.is_none() || cached_image.is_none()) {
                partition(&mut out, sum(text, picture)?, cached, 6)?;
            } else {
                partition(&mut out, text, cached_text, 0)?;
                partition(&mut out, picture, cached_image, 3)?;
            }
        }
        _ => {
            if let Some(total) = counts.exact {
                partition(&mut out, total, cached, 6)?;
                return Ok(out);
            }
            if let Some(n) = text {
                partition(&mut out, n, cached_text, 0)?;
            }
            if let Some(n) = picture {
                partition(&mut out, n, cached_image, 3)?;
            }
        }
    }
    Ok(out)
}
fn output(counts: Component) -> Quantities {
    let [text, picture] = counts.parts;
    match (text, picture, counts.exact) {
        (Some(a), Some(b), _) => Quantities::of(&[(9, a), (10, b)]),
        (_, _, Some(n)) => Quantities::of(&[(11, n)]),
        (Some(n), None, None) => Quantities::of(&[(9, n)]),
        (None, Some(n), None) => Quantities::of(&[(10, n)]),
        _ => Quantities::default(),
    }
}
fn identity(value: Option<&Value>) -> Result<&str, &'static str> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(BAD)
}
fn call_fact(item: &Value, final_item: bool) -> Result<Option<(String, CallFact)>, &'static str> {
    let kind = match item.get("type").and_then(Value::as_str).ok_or(BAD)? {
        "image_generation_call" => 0,
        "code_interpreter_call" => 1,
        "shell_call" => 2,
        _ => return Ok(None),
    };
    let id = identity(item.get("id"))?.to_owned();
    let status = match item.get("status").and_then(Value::as_str).ok_or(BAD)? {
        "completed" => "completed",
        "in_progress" => "in_progress",
        "incomplete" => "incomplete",
        "failed" => "failed",
        "generating" => "generating",
        "interpreting" => "interpreting",
        _ => return Err(BAD),
    };
    let container = if kind == 1 {
        Some(identity(item.get("container_id"))?.to_owned())
    } else {
        None
    };
    let environment = if kind == 2 {
        let env = object(item.get("environment"))?;
        match env.and_then(|e| e.get("type")) {
            None | Some(Value::Null) => None,
            Some(Value::String(kind)) if kind == "local" => Some(ShellEnvironment::Local),
            Some(Value::String(kind)) if kind == "container_reference" => {
                Some(ShellEnvironment::Container(
                    identity(env.and_then(|e| e.get("container_id")))?.to_owned(),
                ))
            }
            _ => return Err(BAD),
        }
    } else {
        None
    };
    Ok(Some((
        id,
        CallFact {
            kind,
            container,
            environment,
            final_status: final_item.then_some(status),
        },
    )))
}
fn call_rows(items: &BTreeMap<String, CallFact>, snapshot: bool) -> Quantities {
    let mut counts = [0u64; 3];
    let mut unknown = [false; 3];
    for item in items.values() {
        if item.final_status != Some("completed") {
            continue;
        }
        match item.kind {
            0 => counts[0] += 1,
            1 if item.container.is_some() => counts[1] += 1,
            1 => unknown[1] = true,
            2 if matches!(item.environment, Some(ShellEnvironment::Container(_))) => counts[2] += 1,
            2 if item.environment.is_none() => unknown[2] = true,
            _ => {}
        }
    }
    let mut rows = Quantities::default();
    for (i, n) in counts.into_iter().enumerate() {
        if !unknown[i] && (n > 0 || (snapshot && items.values().any(|item| item.kind == i))) {
            rows.push((12 + i, n));
        }
    }
    rows
}

impl ItemBindings {
    fn bind_item(&mut self, index: u64, item: &Value) -> Result<(), &'static str> {
        let kind = identity(item.get("type"))?;
        let id = item
            .get("id")
            .filter(|value| !value.is_null())
            .map(|value| identity(Some(value)))
            .transpose()?;
        self.bind(index, kind, id)
    }

    // Both callers validate kinds and supplied IDs before storing them.
    fn bind(&mut self, index: u64, kind: &str, id: Option<&str>) -> Result<(), &'static str> {
        if index >= 4096 {
            return Err(BAD);
        }
        if let Some(id) = id {
            if let Some((prior_kind, prior_index)) = self.identities.get(id) {
                if prior_kind != kind || *prior_index != index {
                    return Err(BAD);
                }
            } else {
                if self.identities.len() == 4096 {
                    return Err(BAD);
                }
                self.identities
                    .insert(id.to_owned(), (kind.to_owned(), index));
            }
        }
        let (prior_kind, prior_id) = self
            .positions
            .entry(index)
            .or_insert_with(|| (kind.to_owned(), None));
        if prior_kind.as_str() != kind
            || prior_id
                .as_deref()
                .zip(id)
                .is_some_and(|(old, new)| old != new)
        {
            return Err(BAD);
        }
        if prior_id.is_none() {
            *prior_id = id.map(str::to_owned);
        }
        Ok(())
    }
}

fn snapshot_calls(
    response: &Value,
    mut bindings: Option<&mut ItemBindings>,
) -> Result<Option<BTreeMap<String, CallFact>>, &'static str> {
    let Some(output) = response.as_object().ok_or(BAD)?.get("output") else {
        return Ok(None);
    };
    let output = output.as_array().ok_or(BAD)?;
    if bindings
        .as_ref()
        .and_then(|bindings| bindings.positions.last_key_value())
        .is_some_and(|(&index, _)| index >= output.len() as u64)
    {
        return Err(BAD);
    }
    let mut items = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for (index, item) in output.iter().enumerate() {
        let fact = call_fact(item, true)?;
        if let Some(bindings) = bindings.as_deref_mut() {
            bindings.bind_item(index as u64, item)?;
        } else if let Some(id) = item.get("id").and_then(Value::as_str) {
            // Every position in a buffered output array is distinct.
            if !ids.insert(id) || ids.len() > 4096 {
                return Err(BAD);
            }
        }
        if let Some((id, fact)) = fact {
            items.insert(id, fact);
        }
    }
    Ok(Some(items))
}
fn calls(response: &Value) -> Result<Quantities, &'static str> {
    Ok(snapshot_calls(response, None)?
        .map_or_else(Quantities::default, |items| call_rows(&items, true)))
}

impl StreamCalls {
    fn insert(&mut self, id: String, fact: CallFact) -> Result<(), &'static str> {
        if let Some(previous) = self.items.get_mut(&id) {
            fn refine<T: PartialEq>(
                old: &mut Option<T>,
                new: Option<T>,
            ) -> Result<(), &'static str> {
                if let Some(new) = new {
                    if old.as_ref().is_some_and(|old| old != &new) {
                        return Err(BAD);
                    }
                    *old = Some(new);
                }
                Ok(())
            }
            if previous.kind != fact.kind {
                return Err(BAD);
            }
            refine(&mut previous.container, fact.container)?;
            refine(&mut previous.environment, fact.environment)?;
            refine(&mut previous.final_status, fact.final_status)?;
        } else {
            if self.items.len() == 4096 {
                return Err(BAD);
            }
            self.items.insert(id, fact);
        }
        Ok(())
    }
    fn event(&mut self, event: &str, data: &Value) -> Result<(), &'static str> {
        match event {
            "response.output_item.added" | "response.output_item.done" => {
                let index = event_index(data)?;
                let item = data.get("item").ok_or(BAD)?;
                self.bindings.bind_item(index, item)?;
                if let Some((id, fact)) = call_fact(item, event.ends_with(".done"))? {
                    self.insert(id, fact)?;
                }
            }
            "response.image_generation_call.completed"
            | "response.code_interpreter_call.completed" => {
                let index = event_index(data)?;
                let id = identity(data.get("item_id"))?.to_owned();
                let kind = if event == "response.image_generation_call.completed" {
                    "image_generation_call"
                } else {
                    "code_interpreter_call"
                };
                self.bindings.bind(index, kind, Some(&id))?;
                self.insert(
                    id,
                    CallFact {
                        kind: usize::from(event == "response.code_interpreter_call.completed"),
                        container: None,
                        environment: None,
                        final_status: Some("completed"),
                    },
                )?;
            }
            _ => {
                let Some(response) = data.get("response") else {
                    return Ok(());
                };
                if let Some(items) = snapshot_calls(response, Some(&mut self.bindings))? {
                    for (id, fact) in items {
                        self.insert(id, fact)?;
                    }
                    self.snapshot = true;
                }
            }
        }
        Ok(())
    }
    /// Observe item evidence and snapshots from terminal events accepted by the decoder.
    /// Malformed relevant evidence is sticky.
    fn observe(&mut self, event: &str, data: &Value, accepted_terminal: bool) -> bool {
        if !watches_event(event, accepted_terminal) {
            return false;
        }
        if !self.refused && self.event(event, data).is_err() {
            self.refused = true;
        }
        true
    }
    /// Replace only call classes. This also removes an earlier plausible count after contradictory
    /// evidence, while independent parent and image-token observations remain available.
    fn apply(&self, usage: &mut IrUsage) {
        let exact = usage
            .detail
            .exact_counts
            .get_or_insert_with(Default::default);
        for name in &C[12..] {
            exact.remove(*name);
            usage.detail.open_units.remove(*name);
        }
        record(
            usage,
            if self.refused {
                Err(BAD)
            } else {
                Ok(call_rows(&self.items, self.snapshot))
            },
        );
    }
}
/// Whether [`capture_tool_usage`] inspects frames of `event` (so hot per-token frames skip the
/// bridge tree entirely).
pub(crate) fn watches_event(event: &str, accepted_terminal: bool) -> bool {
    match event {
        "response.output_item.added"
        | "response.output_item.done"
        | "response.image_generation_call.completed"
        | "response.code_interpreter_call.completed" => true,
        super::EVT_RESPONSE_COMPLETED
        | super::EVT_RESPONSE_INCOMPLETE
        | super::EVT_RESPONSE_FAILED => accepted_terminal,
        _ => false,
    }
}

/// Preserve hosted tool usage across stream cuts when the wire carries per-call evidence.
pub(crate) fn capture_tool_usage(
    event: &str,
    data: &serde_json::Value,
    accepted_terminal: bool,
    state: &mut crate::codec::ir::StreamDecodeState,
    last_usage: &mut Option<crate::codec::ir::IrUsage>,
) {
    if state
        .responses_tool_calls
        .observe(event, data, accepted_terminal)
    {
        let mut usage = last_usage.clone().unwrap_or_default();
        state.responses_tool_calls.apply(&mut usage);
        if last_usage.is_some()
            || usage
                .detail
                .exact_counts
                .as_ref()
                .is_some_and(|counts| !counts.is_empty())
            || !usage.detail.refused_counts.is_empty()
        {
            *last_usage = Some(usage);
        }
    }
}

fn event_index(data: &Value) -> Result<u64, &'static str> {
    let index = data
        .get("output_index")
        .and_then(Value::as_u64)
        .filter(|i| *i < 4096)
        .ok_or(BAD)?;
    if data
        .get("sequence_number")
        .is_some_and(|n| n.as_u64().is_none())
    {
        return Err(BAD);
    }
    Ok(index)
}
fn record(ir: &mut IrUsage, result: Result<Quantities, &'static str>) {
    let result =
        result.and_then(|rows| {
            if rows.as_slice().iter().any(|(_, n)| {
                !Count::from_micros(i128::from(*n) * 1_000_000).fits_a_64_bit_column()
            }) {
                Err(BAD)
            } else {
                Ok(rows)
            }
        });
    match result {
        Ok(rows) => {
            for &(class, n) in rows.as_slice() {
                ir.detail
                    .exact_counts
                    .get_or_insert_with(Default::default)
                    .insert(
                        C[class].into(),
                        Count::from_micros(i128::from(n) * 1_000_000),
                    );
                ir.detail.open_units.insert(C[class].into(), n);
            }
        }
        Err(reason) => {
            if !ir.detail.refused_counts.iter().any(|r| r == reason) {
                ir.detail.refused_counts.push(reason.into());
            }
        }
    }
}
/// Parent usage stays untouched. Every emitted image partition is nonoverlapping, and missing
/// counters are unknown. Totals validate supplied parts but never become additional token rows.
pub(super) fn read(response: Option<&Value>, ir: &mut IrUsage) {
    let Some(response) = response else { return };
    let image = object(response.get("tool_usage"))
        .and_then(|tools| object(tools.and_then(|t| t.get("image_gen"))));
    match image {
        Ok(Some(image)) => {
            let keys = ["text_tokens", "image_tokens"];
            let incoming = Component::read(image, "input_tokens", "input_tokens_details", keys);
            let outgoing = Component::read(image, "output_tokens", "output_tokens_details", keys);
            let total = match number(image.get("total_tokens")) {
                Ok(total) => total,
                Err(reason) => {
                    record(ir, Err(reason));
                    None
                }
            };
            // Only readable components constrain each other. A malformed side is refused
            // independently unless the other side itself exceeds the authoritative total.
            let input_bound = incoming.ok();
            let output_bound = outgoing.ok();
            let output_min = output_bound.map_or(0, |v| v.lower);
            let minimum = u128::from(input_bound.map_or(0, |v| v.lower)) + u128::from(output_min);
            let complete = input_bound.and_then(|v| v.exact).is_some()
                && output_bound.and_then(|v| v.exact).is_some();
            if total.is_some_and(|n| !total_fits(n, minimum, complete)) {
                record(ir, Err(BAD));
            } else {
                record(
                    ir,
                    incoming.and_then(|counts| input(image, counts, total.map(|n| n - output_min))),
                );
                record(ir, outgoing.map(output));
            }
        }
        Ok(None) => {}
        Err(reason) => record(ir, Err(reason)),
    }
    record(ir, calls(response));
}

// Borrow raw component spans so duplicate quantity members cannot acquire last-wins semantics.
// Generated image strings are scanned, never copied by this validation pass. Only the watched
// member names are tallied: each one's count and first raw span, with no per-member copy of the name.
type Seen<'a, const N: usize> = [(usize, Option<&'a serde_json::value::RawValue>); N];

/// The watched slot a member name falls in, if any.
type Slot = fn(&str) -> Option<usize>;

struct MemberName(Slot);
impl<'de> serde::de::DeserializeSeed<'de> for MemberName {
    type Value = Option<usize>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_str(self)
    }
}
impl<'de> serde::de::Visitor<'de> for MemberName {
    type Value = Option<usize>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a member name")
    }
    fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Self::Value, E> {
        Ok((self.0)(name))
    }
}

struct Members<const N: usize>(Slot);
impl<'de, const N: usize> serde::de::Visitor<'de> for Members<N> {
    type Value = Seen<'de, N>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut seen: Self::Value = [(0, None); N];
        while let Some(slot) = map.next_key_seed(MemberName(self.0))? {
            let raw: &'de serde_json::value::RawValue = map.next_value()?;
            if let Some(i) = slot {
                if let Some((count, first)) = seen.get_mut(i) {
                    *count += 1;
                    if first.is_none() {
                        *first = Some(raw);
                    }
                }
            }
        }
        Ok(seen)
    }
}

/// Tally the watched members of the object `bytes` holds; `None` when it is not one JSON object.
fn members<'a, const N: usize>(bytes: &'a [u8], slot: Slot) -> Option<Seen<'a, N>> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let seen = serde::Deserializer::deserialize_map(&mut de, Members::<N>(slot)).ok()?;
    de.end().ok()?;
    Some(seen)
}

/// Whether a watched member is ambiguous: named twice, or holding a duplicate-key value.
fn ambiguous((count, first): (usize, Option<&serde_json::value::RawValue>)) -> bool {
    count > 1
        || first.is_some_and(|raw| {
            crate::codec::json::validate_unique_json(raw.get().as_bytes()).is_err()
        })
}

/// The top-level answer members [`mask_ambiguous`] masks, in its slot order.
pub(super) const RESPONSE_KEYS: [&str; 3] = ["usage", "tool_usage", "output"];

/// The output item types whose call facts this module reads (`call_fact`); of any other item it
/// reads only `type` and `id`.
pub(super) const CALL_ITEM_TYPES: [&str; 3] = [
    "image_generation_call",
    "code_interpreter_call",
    "shell_call",
];
fn response_slot(name: &str) -> Option<usize> {
    match name {
        "usage" => Some(0),
        "tool_usage" => Some(1),
        "output" => Some(2),
        _ => None,
    }
}

const EVENT_KEYS: [&str; 4] = ["item", "item_id", "output_index", "sequence_number"];
fn event_slot(name: &str) -> Option<usize> {
    match name {
        "item" => Some(0),
        "item_id" => Some(1),
        "output_index" => Some(2),
        "sequence_number" => Some(3),
        "response" => Some(4),
        _ => None,
    }
}

/// Only the internal accounting/translation view is masked; original relayed bytes are unchanged.
/// Independent components survive ambiguity in another component.
pub(crate) fn mask_ambiguous(bytes: &[u8], value: &mut Value) {
    let Some(seen) = members::<3>(bytes, response_slot) else {
        return;
    };
    let Some(value) = value.as_object_mut() else {
        return;
    };
    for (key, member) in RESPONSE_KEYS.into_iter().zip(seen) {
        if ambiguous(member) {
            value.insert(key.into(), Value::Bool(false));
        }
    }
}
/// Which of [`RESPONSE_KEYS`] [`mask_ambiguous`] masks `false` on an answer of these bytes, by
/// slot (SR5 ASK-1: an answer read over spans reads a masked member as `false`, as the tree read
/// sees it). All false when the bytes are not an object [`mask_ambiguous`] reads.
pub(super) fn ambiguous_members(bytes: &[u8]) -> [bool; 3] {
    members::<3>(bytes, response_slot).map_or([false; 3], |seen| seen.map(ambiguous))
}
pub(crate) fn mask_ambiguous_event(bytes: &[u8], value: &mut Value) {
    let Some(seen) = members::<5>(bytes, event_slot) else {
        return;
    };
    if let Some(value) = value.as_object_mut() {
        for (key, member) in EVENT_KEYS.into_iter().zip(seen) {
            if ambiguous(member) {
                value.insert(key.into(), Value::Bool(false));
            }
        }
    }
    let (responses, first) = seen[4];
    let Some(raw) = first else {
        return;
    };
    let Some(value) = value.get_mut("response") else {
        return;
    };
    if responses != 1 {
        let masked = serde_json::json!({"usage":false,"tool_usage":false,"output":false});
        *value = masked;
    } else {
        mask_ambiguous(raw.get().as_bytes(), value);
    }
}
