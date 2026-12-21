// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Dialect field mapping walker.

use std::borrow::Cow;

use serde_json::{Map, Value};

use crate::codec::ir::{IrReasoningAsk, IrReasoningEffort, IrRequest, IrServiceTier, IrVerbosity};
use crate::codec::wire::Json;

/// A flat IR request slot a field table can name, with one neutral JSON spelling (a number, flag,
/// string, string map, or the IR word); a row's [`ValueCodec`] maps it to the dialect's spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// `IrRequest::metadata`: a string → string map.
    Metadata,
    /// `IrRequest::service_tier`: the [`IrServiceTier`] word.
    ServiceTier,
    /// `IrRequest::store`.
    Store,
    /// `IrRequest::safety_identifier`.
    SafetyIdentifier,
    /// `IrRequest::prompt_cache_key`.
    PromptCacheKey,
    /// `IrRequest::verbosity`: the [`IrVerbosity`] word.
    Verbosity,
    /// `IrRequest::output_modalities` (carried by a hook).
    OutputModalities,
    /// A hosted web search in `IrRequest::hosted_tools` (carried by a hook).
    WebSearch,
    /// `IrRequest::temperature`.
    Temperature,
    /// `IrRequest::top_p`.
    TopP,
    /// `IrRequest::top_k`.
    TopK,
    /// `IrRequest::frequency_penalty`.
    FrequencyPenalty,
    /// `IrRequest::presence_penalty`.
    PresencePenalty,
    /// `IrRequest::seed`.
    Seed,
    /// `IrRequest::n`, the candidate count.
    N,
    /// `IrRequest::stop`: read from a string or an array of strings, written as an array.
    Stop,
    /// `IrRequest::reasoning` as an effort word (`IrReasoningEffort`): filled only when no other
    /// reasoning ask was read; written only when the ask is an effort.
    ReasoningEffort,
    /// An OpenAI custom (free-form grammar) tool in `IrRequest::hosted_tools` (carried by code).
    CustomTool,
    /// A member the dialect's own structural code models (`prim` rows): no slot of its own.
    Structure,
}

/// The control order: every request control a dialect may have no form for, in the order dropped
/// controls are warned and audited.
pub(crate) const CONTROL_ORDER: &[Slot] = &[
    Slot::TopK,
    Slot::Stop,
    Slot::FrequencyPenalty,
    Slot::PresencePenalty,
    Slot::Seed,
    Slot::N,
    Slot::Metadata,
    Slot::ServiceTier,
    Slot::Store,
    Slot::SafetyIdentifier,
    Slot::PromptCacheKey,
    Slot::Verbosity,
    Slot::OutputModalities,
    Slot::CustomTool,
];

/// How a dialect handles a control slot beyond its rows (`[controls]` in the mapping file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handled {
    /// No form and no text of the dialect's own (`silent = true`). A drop is never silent: it is
    /// dropped like a control with no row (the dialect's `drop_warn` and the seam's audit).
    Silent,
    /// Carried, warned or reported by the named dialect code (`code = "<name>"`).
    Code(&'static str),
    /// When dropped, warned with this text instead of the dialect's `drop_warn`; `true` names the
    /// dropped value in the warn's fields (`warn = "<text>"`, `value = true|false`).
    Warn(&'static str, bool),
}

/// Which way a [`Word`] row maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Read and written.
    Both,
    /// Read only: the wire word reads as the neutral one, which is written otherwise.
    Read,
    /// Written only: the dialect sends this word for the neutral one, but reading the wire word
    /// does not yield it.
    Write,
}

/// One row of a word table: `(wire word, neutral word, direction)`. Reading takes the FIRST
/// readable row whose wire word matches; writing takes the FIRST writable row whose neutral word
/// matches.
pub type Word = (&'static str, &'static str, Dir);

/// How a row's slot value is spelled on the wire.
#[derive(Clone, Copy)]
pub enum ValueCodec {
    /// The slot's neutral spelling, unchanged.
    Plain,
    /// The slot's neutral word through a word table.
    Words(&'static [Word]),
    /// Named irregular code from the [`Hook`] registry.
    Hook(Hook),
    /// A member the dialect's named structural code reads and writes (`prim = "<name>"`); the walker
    /// only counts it among the modelled keys.
    Prim(&'static str),
}

/// The hook registry: every named piece of irregular carry a mapping row may cite (`hook = "<name>"`
/// in the dialect file, snake case). Each is a reader (wire to IR) and a writer (IR to wire, `None`
/// to omit the member).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    /// Chat `modalities`: `audio` output is written only beside the caller's own `audio` member.
    ChatModalities,
    /// Chat `web_search_options`: one hosted web search per request, its location nested.
    ChatWebSearch,
}

impl Hook {
    /// Whether the hook writes a member for `req`.
    fn applies(self, req: &IrRequest) -> bool {
        self.write(req).is_some()
    }
}

/// One mapping row: the member's keys from the body's top level, its slot and codec, and the row
/// modifiers the mapping file states.
#[derive(Clone, Copy)]
pub struct Field {
    pub path: &'static [&'static str],
    pub slot: Slot,
    pub codec: ValueCodec,
    /// Same-dialect fidelity: a raw member the slot does not reproduce is parked in `extra`.
    pub park: bool,
    /// Clamp a number into a range before it is written.
    pub clamp: Option<Clamp>,
    /// Truncate a list to `(at most n entries, the dialect's name in the truncation diagnostic)`.
    pub cap: Option<(usize, &'static str)>,
    /// Omit the member, observably, under an egress condition.
    pub drop_if: Option<DropIf>,
}

/// The numeric range a row applies on write (`clamp`, `clamp_warn`, `clamp_parameter`). A changed
/// value warns through the existing drop path. Temperature retains its legacy
/// `requested_temperature` / `clamped_temperature` fields; other slots use `requested_value` /
/// `clamped_value` and name the slot and both values in the message, which survives a drop scope.
/// `parameter` controls the structured parameter field on direct writes, for either form.
#[derive(Clone, Copy)]
pub struct Clamp {
    pub min: f64,
    pub max: f64,
    pub warn: &'static str,
    pub parameter: bool,
}

/// An egress condition a row is dropped under (`drop_if` in the mapping file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cond {
    /// The writer emitted a thinking ask: the provider refuses a modified sampling knob beside it.
    /// A temperature of exactly 1 is what thinking runs at, so omitting it is not warned.
    Thinking,
}

/// The drop a row takes under [`Cond`] (`drop_if`, `drop_warn`, `drop_warn_value`): its warn, and
/// whether the warn names the dropped value.
#[derive(Clone, Copy)]
pub struct DropIf {
    pub when: Cond,
    pub warn: &'static str,
    pub value: bool,
}

/// A row with no modifiers.
pub const fn row(path: &'static [&'static str], slot: Slot, codec: ValueCodec) -> Field {
    Field {
        path,
        slot,
        codec,
        park: false,
        clamp: None,
        cap: None,
        drop_if: None,
    }
}

impl Field {
    /// `park = true`.
    pub const fn park(mut self) -> Field {
        self.park = true;
        self
    }

    /// `clamp = [min, max]`, `clamp_warn`, `clamp_parameter`: clamp finite numeric writes, warning
    /// only when changed.
    pub const fn clamp(mut self, min: f64, max: f64, warn: &'static str, parameter: bool) -> Field {
        self.clamp = Some(Clamp {
            min,
            max,
            warn,
            parameter,
        });
        self
    }

    /// `cap = n` (the dialect's `label` names it in the diagnostic).
    pub const fn cap(mut self, n: usize, label: &'static str) -> Field {
        self.cap = Some((n, label));
        self
    }

    /// `drop_if`, `drop_warn`, `drop_warn_value`.
    pub const fn drop_if(mut self, when: Cond, warn: &'static str, value: bool) -> Field {
        self.drop_if = Some(DropIf { when, warn, value });
        self
    }
}

/// What the egress writer knows that a row's modifiers may test.
#[derive(Debug, Clone, Copy, Default)]
pub struct Egress {
    /// The writer emitted a thinking ask.
    pub thinking: bool,
}

/// A dialect's field table: its row groups, walked in order (a group shared by two dialects is
/// written once and named by both).
pub type Table = &'static [&'static [Field]];

impl Slot {
    /// The slot's neutral JSON value, `None` when the request does not carry it.
    fn get(self, r: &IrRequest) -> Option<Value> {
        self.value(r).map(Carried::to_value)
    }

    /// The slot's neutral value as the request holds it, borrowed; `None` when the request does not
    /// carry it.
    fn value(self, r: &IrRequest) -> Option<Carried<'_>> {
        match self {
            Slot::Metadata => r.metadata.as_deref().map(Carried::Pairs),
            Slot::ServiceTier => r.service_tier.map(|t| Carried::Str(t.as_str())),
            Slot::Store => r.store.map(Carried::Bool),
            Slot::SafetyIdentifier => r.safety_identifier.as_deref().map(Carried::Str),
            Slot::PromptCacheKey => r.prompt_cache_key.as_deref().map(Carried::Str),
            Slot::Verbosity => r.verbosity.map(|v| Carried::Str(v.as_str())),
            Slot::OutputModalities | Slot::WebSearch => None,
            Slot::Temperature => r.temperature.map(Carried::F64),
            Slot::TopP => r.top_p.map(Carried::F64),
            Slot::TopK => r.top_k.map(|n| Carried::U64(u64::from(n))),
            Slot::FrequencyPenalty => r.frequency_penalty.map(Carried::F64),
            Slot::PresencePenalty => r.presence_penalty.map(Carried::F64),
            Slot::Seed => r.seed.map(Carried::I64),
            Slot::N => r.n.map(|n| Carried::U64(u64::from(n))),
            Slot::Stop => (!r.stop.is_empty()).then_some(Carried::Strs(&r.stop)),
            Slot::ReasoningEffort => match r.reasoning {
                Some(IrReasoningAsk::Effort(e)) => Some(Carried::Str(e.as_str())),
                _ => None,
            },
            Slot::CustomTool | Slot::Structure => None,
        }
    }

    /// The slot's name, the IR field's. A dropped control's warn and audit row use the caller's wire
    /// path for it ([`crate::codec::drops::wire_path`]), this name only with no caller row.
    pub fn name(self) -> &'static str {
        match self {
            Slot::Metadata => "metadata",
            Slot::ServiceTier => "service_tier",
            Slot::Store => "store",
            Slot::SafetyIdentifier => "safety_identifier",
            Slot::PromptCacheKey => "prompt_cache_key",
            Slot::Verbosity => "verbosity",
            Slot::OutputModalities => "output_modalities",
            Slot::WebSearch => "web_search",
            Slot::Temperature => "temperature",
            Slot::TopP => "top_p",
            Slot::TopK => "top_k",
            Slot::FrequencyPenalty => "frequency_penalty",
            Slot::PresencePenalty => "presence_penalty",
            Slot::Seed => "seed",
            Slot::N => "n",
            Slot::Stop => "stop",
            Slot::ReasoningEffort => "reasoning_effort",
            Slot::CustomTool => "custom_tool",
            Slot::Structure => "structure",
        }
    }

    /// Whether the request carries the control: set, or (stop) non-empty, or (output modalities)
    /// naming anything but text, or (custom tool) holding one.
    pub fn carried(self, r: &IrRequest) -> bool {
        match self {
            Slot::Metadata => r.metadata.is_some(),
            Slot::SafetyIdentifier => r.safety_identifier.is_some(),
            Slot::PromptCacheKey => r.prompt_cache_key.is_some(),
            Slot::Stop => !r.stop.is_empty(),
            Slot::OutputModalities => r
                .output_modalities
                .as_ref()
                .is_some_and(|m| m.iter().any(|m| *m != crate::codec::ir::IrModality::Text)),
            Slot::CustomTool => r
                .hosted_tools
                .iter()
                .any(|t| matches!(t, crate::codec::ir::IrHostedTool::Custom(_))),
            Slot::WebSearch => r
                .hosted_tools
                .iter()
                .any(|t| matches!(t, crate::codec::ir::IrHostedTool::WebSearch(_))),
            Slot::Structure => false,
            other => other.get(r).is_some(),
        }
    }

    /// Fill the slot from its neutral JSON value when it is still empty and the value is of the
    /// slot's type (an earlier row wins; a mistyped value fills nothing).
    fn fill<'a, J: Json<'a>>(self, r: &mut IrRequest, v: J) {
        fn first<T>(slot: &mut Option<T>, v: Option<T>) {
            if slot.is_none() {
                *slot = v;
            }
        }
        let text = || v.text().map(Cow::into_owned);
        let count = || v.as_u64().and_then(|n| u32::try_from(n).ok());
        match self {
            Slot::Metadata => first(&mut r.metadata, string_map(v)),
            Slot::ServiceTier => first(
                &mut r.service_tier,
                v.text().as_deref().and_then(IrServiceTier::parse),
            ),
            Slot::Store => first(&mut r.store, v.as_bool()),
            Slot::SafetyIdentifier => first(&mut r.safety_identifier, text()),
            Slot::PromptCacheKey => first(&mut r.prompt_cache_key, text()),
            Slot::Verbosity => first(
                &mut r.verbosity,
                v.text().as_deref().and_then(IrVerbosity::parse),
            ),
            Slot::OutputModalities | Slot::WebSearch => {}
            Slot::Temperature => first(&mut r.temperature, v.as_f64()),
            Slot::TopP => first(&mut r.top_p, v.as_f64()),
            Slot::TopK => first(&mut r.top_k, count()),
            Slot::FrequencyPenalty => first(&mut r.frequency_penalty, v.as_f64()),
            Slot::PresencePenalty => first(&mut r.presence_penalty, v.as_f64()),
            Slot::Seed => first(&mut r.seed, v.as_i64()),
            Slot::N => first(&mut r.n, count()),
            Slot::Stop => {
                if r.stop.is_empty() {
                    r.stop = crate::codec::ir::read_stop_sequences(Some(v));
                }
            }
            Slot::ReasoningEffort => first(
                &mut r.reasoning,
                v.text()
                    .as_deref()
                    .and_then(IrReasoningEffort::parse_extended)
                    .map(IrReasoningAsk::Effort),
            ),
            Slot::CustomTool | Slot::Structure => {}
        }
    }
}

/// An object of string values as `(key, value)` pairs, as a tree holds it: in name order, the last
/// member of a repeated name. `None` for any other shape.
fn string_map<'a, J: Json<'a>>(v: J) -> Option<Vec<(String, String)>> {
    let mut map = Vec::new();
    let object = v.members(|key, value| {
        map.push((key.into_owned(), value.text().map(Cow::into_owned)));
    });
    if !object {
        return None;
    }
    // A span meets every member as written; a stable sort keeps a repeated name's members in that
    // order, so the last of each run is the one a tree keeps.
    map.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    map.dedup_by(|later, kept| {
        let repeated = later.0 == kept.0;
        if repeated {
            core::mem::swap(later, kept);
        }
        repeated
    });
    map.into_iter()
        .map(|(key, value)| value.map(|value| (key, value)))
        .collect()
}

/// The neutral word for wire word `wire` (the first readable row), if any.
pub fn word_in(words: &[Word], wire: &str) -> Option<&'static str> {
    words
        .iter()
        .find(|(w, _, dir)| *w == wire && *dir != Dir::Write)
        .map(|(_, neutral, _)| *neutral)
}

/// The neutral word for the wire member `v` (absent, or not a string → `None`).
pub fn read_word<'a, J: crate::codec::wire::Json<'a>>(
    words: &[Word],
    v: Option<J>,
) -> Option<String> {
    let text = v?.text()?;
    word_in(words, &text).map(String::from)
}

/// The wire word for neutral word `neutral` (the first row), if the dialect has one.
pub fn word_out(words: &[Word], neutral: &str) -> Option<&'static str> {
    words
        .iter()
        .find(|(_, n, dir)| *n == neutral && *dir != Dir::Read)
        .map(|(wire, _, _)| *wire)
}

fn rows(table: Table) -> impl Iterator<Item = &'static Field> {
    table.iter().flat_map(|group| group.iter())
}

fn at<'a>(obj: &'a Map<String, Value>, path: &[&str]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    rest.iter().try_fold(obj.get(*first)?, |v, k| v.get(*k))
}

fn put(out: &mut Map<String, Value>, path: &[&str], v: Value) {
    match path {
        [] => {}
        [key] => {
            out.insert((*key).to_string(), v);
        }
        [key, rest @ ..] => {
            if let Some(inner) = out
                .entry((*key).to_string())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
            {
                put(inner, rest, v);
            }
        }
    }
}

/// The read walk: fill every slot `table` names from the wire body `obj`, then park in `extra` each
/// raw top-level member the filled slots do not write back identically (same-dialect fidelity).
pub fn read_fields(table: Table, obj: &Map<String, Value>, ir: &mut IrRequest) {
    for f in rows(table) {
        let Some(raw) = at(obj, f.path) else {
            continue;
        };
        match f.codec {
            ValueCodec::Plain => f.slot.fill(ir, raw),
            ValueCodec::Words(words) => {
                if let Some(neutral) = raw.as_str().and_then(|w| word_in(words, w)) {
                    f.slot.fill(ir, &Value::from(neutral));
                }
            }
            ValueCodec::Hook(hook) => hook.read(raw, ir),
            ValueCodec::Prim(_) => {}
        }
    }
    let mut written = Map::new();
    for f in rows(table).filter(|f| f.park) {
        if let Some(v) = value_of(f, ir) {
            put(&mut written, f.path, v);
        }
    }
    for f in rows(table).filter(|f| f.park) {
        if let [key] = f.path {
            if let Some(raw) = obj.get(*key) {
                if written.get(*key) != Some(raw) {
                    ir.extra.insert((*key).to_string(), raw.clone());
                }
            }
        }
    }
}

/// [`read_fields`] over the wire body as it lies: the top-level members `table` names are read out
/// of `obj` (the last of a repeated name, as the tree read keeps it) into the shared tree the slots
/// fill from; no other member is built. A body that is not an object fills nothing, as an empty
/// object does.
pub fn read_fields_doc(table: Table, obj: crate::codec::wire::Raw<'_>, ir: &mut IrRequest) {
    let mut members = Map::new();
    for f in rows(table) {
        if matches!(f.codec, ValueCodec::Prim(_)) && !f.park {
            continue;
        }
        let Some(key) = f.path.first() else {
            continue;
        };
        if members.contains_key(*key) {
            continue;
        }
        if let Some(raw) = obj.member(key) {
            members.insert((*key).to_string(), crate::codec::json::legacy::tree(raw));
        }
    }
    read_fields(table, &members, ir);
}

/// The wire value of `f` for `req` before any modifier.
fn value_of(f: &Field, req: &IrRequest) -> Option<Value> {
    match f.codec {
        ValueCodec::Plain => f.slot.get(req),
        ValueCodec::Words(words) => f
            .slot
            .get(req)
            .and_then(|v| v.as_str().and_then(|n| word_out(words, n)))
            .map(Value::from),
        ValueCodec::Hook(hook) => hook.write(req),
        ValueCodec::Prim(_) => None,
    }
}

/// The warn of a row dropped under its condition, with the slot's own static field name.
fn warn_drop(d: &DropIf, slot: Slot, req: &IrRequest) {
    use crate::codec::drops::{member, writer_drop};
    let diag = &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS;
    match slot {
        Slot::Temperature if req.temperature == Some(1.0) => {}
        Slot::Temperature if d.value => {
            writer_drop!(member(slot.name()), diag, [temperature = ?req.temperature,], "{}", d.warn);
        }
        Slot::TopP if d.value => {
            if let Some(top_p) = req.top_p {
                writer_drop!(member(slot.name()), diag, [top_p,], "{}", d.warn);
            }
        }
        Slot::TopK if d.value => {
            if let Some(top_k) = req.top_k {
                writer_drop!(member(slot.name()), diag, [top_k,], "{}", d.warn);
            }
        }
        _ => writer_drop!(member(slot.name()), diag, [], "{}", d.warn),
    }
}

/// Clamp `v` into `[min, max]`: `(the value to write, whether the clamp changed it)`. A non-finite
/// value (unreachable through JSON) is returned unchanged.
pub fn clamp(v: f64, min: f64, max: f64) -> (f64, bool) {
    if !v.is_finite() {
        return (v, false);
    }
    let clamped = v.clamp(min, max);
    (clamped, clamped != v)
}

/// The write walk: emit every slot of `table` that `req` carries into `out` at its wire path through
/// the row's modifiers (a dropped row is omitted with its warn, a clamp applied and warned when it
/// changed the value, a list capped).
#[cfg(test)]
pub fn write_fields(table: Table, req: &IrRequest, egress: Egress, out: &mut Map<String, Value>) {
    write_fields_into(table, req, egress, &mut MapSink { out, req });
}

/// A value a row carries to a dialect's request record, as the request holds it.
#[derive(Clone, Copy)]
pub enum Carried<'a> {
    /// A flag.
    Bool(bool),
    /// An unsigned count.
    U64(u64),
    /// A signed number.
    I64(i64),
    /// A real number.
    F64(f64),
    /// Text (a word, or the caller's string).
    Str(&'a str),
    /// A list of strings (the stop sequences, already capped).
    Strs(&'a [String]),
    /// An object of string values (`metadata`), as pairs.
    Pairs(&'a [(String, String)]),
    /// A member the named hook writes in the dialect's own code (the record asks the hook).
    Hook(Hook),
}

impl Carried<'_> {
    /// The neutral JSON value ([`Carried::Hook`] has none here: the hook writes it).
    fn to_value(self) -> Value {
        match self {
            Carried::Bool(b) => Value::from(b),
            Carried::U64(n) => Value::from(n),
            Carried::I64(n) => Value::from(n),
            Carried::F64(n) => Value::from(n),
            Carried::Str(s) => Value::from(s),
            Carried::Strs(items) => Value::from(items.to_vec()),
            Carried::Pairs(pairs) => Value::Object(
                pairs
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
            Carried::Hook(_) => Value::Null,
        }
    }

    /// The value as a number, when it is one.
    fn number(self) -> Option<f64> {
        match self {
            Carried::F64(n) => Some(n),
            Carried::U64(n) => Some(n as f64),
            Carried::I64(n) => Some(n as f64),
            _ => None,
        }
    }
}

/// A dialect's request record, as the carry table writes to it.
pub trait CarrySink {
    /// Set the member at `path` (a row's wire path). False: this record has no such member.
    fn put(&mut self, path: &[&'static str], value: Carried<'_>) -> bool;
}

/// The tree sink: each value written into a map at its path (the write walk as it was).
#[cfg(test)]
struct MapSink<'m> {
    out: &'m mut Map<String, Value>,
    req: &'m IrRequest,
}

#[cfg(test)]
impl CarrySink for MapSink<'_> {
    fn put(&mut self, path: &[&'static str], value: Carried<'_>) -> bool {
        let value = match value {
            Carried::Hook(hook) => match hook.write(self.req) {
                Some(value) => value,
                None => return false,
            },
            other => other.to_value(),
        };
        put(self.out, path, value);
        true
    }
}

/// One member of a nested record a writer fills and then writes once, in key order, with
/// `wire::Obj` (over the caller's object of the same name): a number or flag as the request holds
/// it, a word, or text already written.
pub enum Member<'a> {
    /// A number, as the request holds it.
    Num(crate::codec::wire::NumOut),
    /// A flag.
    Bool(bool),
    /// A word the writer chose.
    Str(&'a str),
    /// A value already written as JSON text.
    Raw(crate::codec::json::RawJson),
}

/// A nested record, by member name (byte order: the order `wire::Obj` writes in).
pub type Record<'a> = std::collections::BTreeMap<&'static str, Member<'a>>;

impl Member<'_> {
    /// Member `key` of `obj`, written.
    pub fn write_to(&self, obj: &mut crate::codec::wire::Obj<'_, '_>, key: &str) {
        match self {
            Member::Num(n) => obj.num(key, *n),
            Member::Bool(b) => obj.bool(key, *b),
            Member::Str(s) => obj.str(key, s),
            Member::Raw(text) => obj.canon(key, text.canon()),
        }
    }
}

/// The pass-through sink: each value a row carries written once as text into the ordered map a
/// writer opens its record over (`wire::Obj::open_over_extra`), numbers as the request holds them.
/// A row at `[under.0, name]` goes to the nested record `under.1` as a typed member. Any other row
/// whose path nests is gathered as a tree in `nested` and written when the walk ends.
struct ExtraSink<'m, 'r, 'k> {
    out: &'m mut crate::codec::json::ExtraOf<'k>,
    under: Option<(&'static str, &'m mut Record<'r>)>,
    nested: Map<String, Value>,
    req: &'m IrRequest,
    scratch: &'m mut crate::codec::wire::Scratch,
}

/// `value` as JSON text; `None` when it is a hook that writes nothing for this request.
fn carried_text(
    value: Carried<'_>,
    req: &IrRequest,
    scratch: &mut crate::codec::wire::Scratch,
) -> Option<crate::codec::json::RawJson> {
    use crate::codec::json::{legacy, RawJson};
    use crate::codec::wire::{put_bool, put_num, put_str, Arr, NumOut};
    Some(match value {
        Carried::Bool(b) => RawJson::written(|out| put_bool(out, b)),
        Carried::U64(n) => RawJson::written(|out| put_num(out, NumOut::U64(n))),
        Carried::I64(n) => RawJson::written(|out| put_num(out, NumOut::I64(n))),
        Carried::F64(n) => RawJson::written(|out| put_num(out, NumOut::F64(n))),
        Carried::Str(s) => RawJson::written(|out| put_str(out, s)),
        Carried::Strs(items) => RawJson::written(|out| {
            let mut list = Arr::open(out);
            for item in items {
                list.str(item);
            }
            list.close();
        }),
        // A map: a repeated name keeps its last value and members go in name order.
        Carried::Pairs(_) => legacy::raw(&value.to_value(), scratch),
        Carried::Hook(hook) => {
            let mut written = false;
            let text = RawJson::written(|out| written = hook.write_into(req, out));
            if !written {
                return None;
            }
            text
        }
    })
}

impl CarrySink for ExtraSink<'_, '_, '_> {
    fn put(&mut self, path: &[&'static str], value: Carried<'_>) -> bool {
        use crate::codec::wire::NumOut;
        if let (Some((name, record)), [head, key]) = (&mut self.under, path) {
            if *head == *name {
                let member = match value {
                    Carried::Bool(b) => Member::Bool(b),
                    Carried::U64(n) => Member::Num(NumOut::U64(n)),
                    Carried::I64(n) => Member::Num(NumOut::I64(n)),
                    Carried::F64(n) => Member::Num(NumOut::F64(n)),
                    other => match carried_text(other, self.req, self.scratch) {
                        Some(text) => Member::Raw(text),
                        None => return false,
                    },
                };
                record.insert(*key, member);
                return true;
            }
        }
        let [key] = path else {
            let value = match value {
                Carried::Hook(hook) => match hook.write(self.req) {
                    Some(value) => value,
                    None => return false,
                },
                other => other.to_value(),
            };
            put(&mut self.nested, path, value);
            return true;
        };
        let Some(text) = carried_text(value, self.req, self.scratch) else {
            return false;
        };
        self.out.insert(std::borrow::Cow::Borrowed(*key), text);
        true
    }
}

/// The write walk into the ordered map a writer opens its record over: every slot of `table` that
/// `req` carries, through the row's modifiers, as [`write_fields`] writes it into a tree.
pub fn write_fields_extra(
    table: Table,
    req: &IrRequest,
    egress: Egress,
    out: &mut crate::codec::json::Extra,
    scratch: &mut crate::codec::wire::Scratch,
) {
    write_fields_split(table, req, egress, out, None, scratch);
}

/// As [`write_fields_extra`], with every row at `[under.0, name]` gathered into the nested record
/// `under.1` (the writer adds its own members to it and writes it once, over the caller's object).
pub fn write_fields_split<'r, 'k>(
    table: Table,
    req: &IrRequest,
    egress: Egress,
    out: &mut crate::codec::json::ExtraOf<'k>,
    under: Option<(&'static str, &mut Record<'r>)>,
    scratch: &mut crate::codec::wire::Scratch,
) {
    let mut sink = ExtraSink {
        out,
        under,
        nested: Map::new(),
        req,
        scratch,
    };
    write_fields_into(table, req, egress, &mut sink);
    for (key, value) in &sink.nested {
        let text = crate::codec::json::legacy::raw(value, sink.scratch);
        sink.out.insert(std::borrow::Cow::Owned(key.clone()), text);
    }
}

/// The wire value of `f` for `req` before any modifier, as the request holds it.
fn carried_of<'a>(f: &Field, req: &'a IrRequest) -> Option<Carried<'a>> {
    match f.codec {
        ValueCodec::Plain => f.slot.value(req),
        ValueCodec::Words(words) => match f.slot.value(req) {
            Some(Carried::Str(neutral)) => word_out(words, neutral).map(Carried::Str),
            _ => None,
        },
        ValueCodec::Hook(hook) => Some(Carried::Hook(hook)),
        ValueCodec::Prim(_) => None,
    }
}

/// The write walk: emit every slot of `table` that `req` carries into `sink` at its wire path
/// through the row's modifiers (a dropped row is omitted with its warn, a clamp applied and warned
/// when it changed the value, a list capped).
pub fn write_fields_into(table: Table, req: &IrRequest, egress: Egress, sink: &mut dyn CarrySink) {
    for f in rows(table) {
        let Some(mut v) = carried_of(f, req) else {
            continue;
        };
        if let (Carried::Hook(hook), Some(_)) = (v, &f.drop_if) {
            if !hook.applies(req) {
                continue;
            }
        }
        if let Some(d) = &f.drop_if {
            if match d.when {
                Cond::Thinking => egress.thinking,
            } {
                warn_drop(d, f.slot, req);
                continue;
            }
        }
        if let (Some(c), Some(n)) = (&f.clamp, v.number()) {
            let (clamped, changed) = clamp(n, c.min, c.max);

            let at = crate::codec::drops::member(f.slot.name());
            let diag = &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS;
            if f.slot == Slot::Temperature {
                if changed && c.parameter {
                    crate::codec::drops::writer_drop!(
                        at,
                        diag,
                        [
                            requested_temperature = n,
                            clamped_temperature = clamped,
                            parameter = "temperature",
                        ],
                        "{}",
                        c.warn
                    );
                } else if changed {
                    crate::codec::drops::writer_drop!(
                        at,
                        diag,
                        [requested_temperature = n, clamped_temperature = clamped,],
                        "{}",
                        c.warn
                    );
                }
            } else if changed && c.parameter {
                crate::codec::drops::writer_drop!(
                    at,
                    diag,
                    [
                        requested_value = n,
                        clamped_value = clamped,
                        parameter = f.slot.name(),
                    ],
                    "{}; parameter={}, requested_value={}, clamped_value={}",
                    c.warn,
                    f.slot.name(),
                    n,
                    clamped
                );
            } else if changed {
                crate::codec::drops::writer_drop!(
                    at,
                    diag,
                    [requested_value = n, clamped_value = clamped,],
                    "{}; parameter={}, requested_value={}, clamped_value={}",
                    c.warn,
                    f.slot.name(),
                    n,
                    clamped
                );
            }
            v = Carried::F64(clamped);
        }
        if let (Some((cap, label)), Carried::Strs(items)) = (f.cap, v) {
            let kept = crate::codec::ir::stop_cap(items, cap, label);
            v = Carried::Strs(&items[..kept]);
        }
        sink.put(f.path, v);
    }
}

/// The derived drops: controls of [`CONTROL_ORDER`] that `req` carries and this dialect cannot write
/// (no row names the slot, or its word-table row has no word for the value), unless `controls` names
/// it carried by code.
pub fn dropped<'a>(
    table: Table,
    controls: &'a [(Slot, Handled)],
    req: &'a IrRequest,
) -> impl Iterator<Item = Slot> + 'a {
    CONTROL_ORDER.iter().copied().filter(move |&slot| {
        if !slot.carried(req) {
            return false;
        }
        match handled(controls, slot) {
            Some(Handled::Code(_)) => false,
            _ => match rows(table).find(|f| f.slot == slot) {
                None => true,
                Some(
                    f @ Field {
                        codec: ValueCodec::Words(_),
                        ..
                    },
                ) => value_of(f, req).is_none(),
                Some(_) => false,
            },
        }
    })
}

fn handled(controls: &[(Slot, Handled)], slot: Slot) -> Option<Handled> {
    controls.iter().find(|(s, _)| *s == slot).map(|(_, h)| *h)
}

/// The one drop warn: one per [`dropped`] control, in the dialect's words (its `[controls]` text for
/// the slot, else its `drop_warn`).
pub fn warn_drops(
    table: Table,
    controls: &[(Slot, Handled)],
    drop_warn: Option<&crate::codec::dialect::DropWarn>,
    req: &IrRequest,
) {
    for slot in dropped(table, controls, req) {
        match (handled(controls, slot), drop_warn) {
            (Some(Handled::Warn(text, value)), _) => warn_slot(slot, text, value, req),
            (_, Some(drop_warn)) => crate::codec::dialect::warn_dropped([slot.name()], drop_warn),
            (_, None) => crate::codec::plane_warn!(
                control = slot.name(),
                path = %crate::codec::drops::caller_path(slot.name()),
                "dropping a request control on egress: the dialect has no form for it"
            ),
        }
    }
}

/// A dropped control's own warn. With `value`, the warn names the dropped value under the slot's
/// field (and `parameter`, for a sampling control), as each writer always spelled it.
fn warn_slot(slot: Slot, text: &str, value: bool, req: &IrRequest) {
    let path = crate::codec::drops::caller_path(slot.name());
    match (slot, value) {
        (Slot::FrequencyPenalty, true) => {
            if let Some(frequency_penalty) = req.frequency_penalty {
                crate::codec::plane_warn!(
                    path = %path,
                    parameter = "frequency_penalty",
                    frequency_penalty,
                    "{}",
                    text
                );
            }
        }
        (Slot::PresencePenalty, true) => {
            if let Some(presence_penalty) = req.presence_penalty {
                crate::codec::plane_warn!(
                    parameter = "presence_penalty",
                    presence_penalty,
                    path = %path,
                    "{}",
                    text
                );
            }
        }
        (Slot::Seed, true) => {
            if let Some(seed) = req.seed {
                crate::codec::plane_warn!(parameter = "seed", seed, path = %path, "{}", text);
            }
        }
        (Slot::N, true) => {
            if let Some(n) = req.n {
                crate::codec::plane_warn!(parameter = "n", n, path = %path, "{}", text);
            }
        }
        (Slot::ServiceTier, true) => {
            if let Some(tier) = req.service_tier {
                crate::codec::plane_warn!(service_tier = tier.as_str(), path = %path, "{}", text);
            }
        }
        (Slot::Stop, true) => {
            let stop_count = req.stop.len();
            crate::codec::plane_warn!(
                    path = %path,
                stop_count,
                "{}",
                text.replace("{count}", &stop_count.to_string())
            );
        }
        _ => crate::codec::plane_warn!(path = %path, "{}", text),
    }
}

/// Keep in `extra` every top-level member of `doc` (as it lies, last of duplicates) that `table`
/// does not model, materializing only those unmodelled members into `extra`.
pub fn keep_unmodelled_doc(
    table: Table,
    doc: crate::codec::wire::Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
    extra: &mut crate::codec::ir::IrMembers,
) {
    doc.each_member(scratch, |key, value, _| {
        let key_cow: Cow<'_, str> = match key.plain() {
            Some(plain) => Cow::Borrowed(plain),
            None => Cow::Owned(key.decode()),
        };
        if !models(table, &key_cow) {
            extra.insert(
                key_cow.into_owned(),
                crate::codec::json::legacy::tree(value),
            );
        }
        true
    });
}

/// Keep in `extra` every top-level member of `obj` that `table` does not model (same-dialect
/// fidelity for what the dialect has no row or structural code for).
pub fn keep_unmodelled(
    table: Table,
    obj: &Map<String, Value>,
    extra: &mut crate::codec::ir::IrMembers,
) {
    for (key, value) in obj {
        if !models(table, key) {
            extra.insert(key.clone(), value.clone());
        }
    }
}

/// Whether `table` carries the wire path `path` ACROSS dialects: a row that names a slot. A `prim`
pub fn crosses(table: Table, path: &[&str]) -> bool {
    rows(table).any(|f| f.path == path && !matches!(f.codec, ValueCodec::Prim(_)))
}

/// The name resolver's table half: the notation-A wire path at which `table` spells the IR name
/// `name` (a slot's [`Slot::name`] or a `prim` row's name), `None` without a row.
pub fn wire_path(table: Table, name: &str) -> Option<String> {
    let slot_rows: Vec<&[&str]> = rows(table)
        .filter(|f| f.slot != Slot::Structure && f.slot.name() == name)
        .map(|f| f.path)
        .collect();
    let paths = if slot_rows.is_empty() {
        rows(table)
            .filter(|f| matches!(f.codec, ValueCodec::Prim(p) if p == name))
            .map(|f| f.path)
            .collect()
    } else {
        slot_rows
    };
    let first = *paths.first()?;
    let in_list = |p: &[&str]| p.iter().any(|step| step.ends_with("[]"));
    if let Some(top) = paths.iter().find(|p| !in_list(p)) {
        return Some(top.join("."));
    }
    if paths.iter().any(|p| p.len() != first.len()) {
        return Some(first.join("."));
    }
    let shared: Vec<&str> = (0..first.len())
        .filter(|&i| paths.iter().all(|p| p[i] == first[i]))
        .map(|i| first[i])
        .collect();
    Some(shared.join("."))
}

/// Whether `key` is a top-level member `table` models (the reader keeps every other member in
/// `extra`).
pub fn models(table: Table, key: &str) -> bool {
    keys(table).any(|k| k == key)
}

/// The top-level members `table` models: every single-key path. (A nested row's container is the
/// dialect's own structure, which may hold members no row names.)
pub fn keys(table: Table) -> impl Iterator<Item = &'static str> {
    rows(table).filter_map(|f| match f.path {
        [key] => Some(*key),
        _ => None,
    })
}

#[cfg(test)]
#[path = "../tests/carry_tests.rs"]
mod tests;
