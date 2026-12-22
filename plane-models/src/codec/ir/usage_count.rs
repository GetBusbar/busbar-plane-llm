//! The one seam every usage/billing count read in this crate goes through.

use crate::codec::wire::{with_path, DynJson, Json, Kind, Scratch};
use busbar_plugin_sdk::count::Count;

#[inline(never)]
pub(crate) fn read_count_dyn(v: &dyn DynJson<'_>) -> Option<Count> {
    let mut parsed = None;
    v.with_lexeme(&mut |spelled| {
        parsed = Count::parse(spelled).ok();
    });
    parsed.filter(|n| !n.is_negative())
}

/// Read a count from the number's original decimal spelling (its lexeme), in whichever reading
/// the value is: the span reader, the plane's tree or the legacy tree.
#[cfg(test)]
pub fn read_count<'a, J: Json<'a>>(v: J) -> Option<Count> {
    read_count_dyn(&v)
}

#[inline(never)]
fn read_count_u64_dyn(v: &dyn DynJson<'_>) -> Option<u64> {
    let count = read_count_dyn(v)?;
    (count.micros() % 1_000_000 == 0)
        .then(|| u64::try_from(count.micros() / 1_000_000).ok())
        .flatten()
}

/// Legacy integer projection: fractional counts are never truncated or rounded.
pub fn read_count_u64<'a, J: Json<'a>>(v: J) -> Option<u64> {
    read_count_u64_dyn(&v)
}

#[inline(never)]
fn exact_count_opt_dyn(
    usage: Option<&dyn DynJson<'_>>,
    field: &'static str,
) -> Result<Option<Count>, UnreadableCount> {
    let Some(usage) = usage else {
        return Ok(None);
    };
    let mut result = Ok(None);
    usage.with_member(field, &mut |v| {
        if v.kind() == Kind::Null {
            return;
        }
        result = read_count_dyn(v)
            .filter(|n| n.fits_a_64_bit_column())
            .map(Some)
            .ok_or_else(|| UnreadableCount {
                field,
                spelling: bounded_spelling_dyn(v),
            });
    });
    result
}

/// Exact optional usage count; absence is distinct from a present unreadable value.
pub fn exact_count_opt<'a, J: Json<'a>>(
    usage: Option<J>,
    field: &'static str,
) -> Result<Option<Count>, UnreadableCount> {
    exact_count_opt_dyn(usage.as_ref().map(|u| u as &dyn DynJson<'a>), field)
}

#[inline(never)]
fn token_usage_dyn(
    protocol: &'static str,
    usage: Option<&dyn DynJson<'_>>,
    fields: &[(&'static str, &'static str)],
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    let usage = usage?;
    let mut out = busbar_plugin_sdk::billing::TokenUsage::default();
    let mut exact = std::collections::BTreeMap::new();
    for &(field, class) in fields {
        match exact_count_opt_dyn(Some(usage), field) {
            Ok(Some(count)) => {
                exact.insert(class.to_owned(), count);
                let mut whole = None;
                usage.with_member(field, &mut |v| {
                    whole = read_count_u64_dyn(v);
                });
                if let Some(whole) = whole {
                    match class {
                        "input" => out.input = whole,
                        "output" => out.output = whole,
                        "cache_read" => out.cache_read = Some(whole),
                        "cache_write" => out.cache_creation = Some(whole),
                        _ => {
                            out.open_units.insert(class.to_owned(), whole);
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(refusal) => {
                refused_count(protocol, &refusal);
                // TODO(cold): a refused usage count is recorded with its reason.
                let refusal = refusal.to_string();
                out.refused_counts.push(refusal);
            }
        }
    }
    out.exact_counts = Some(exact);
    Some(out)
}

/// A leaf operation's exact count carrier, including explicit ingress refusals.
pub fn token_usage<'a, J: Json<'a>>(
    protocol: &'static str,
    usage: Option<J>,
    fields: &[(&'static str, &'static str)],
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    token_usage_dyn(
        protocol,
        usage.as_ref().map(|u| u as &dyn DynJson<'a>),
        fields,
    )
}

/// Serialize a leaf's authoritative exact class count, preserving legacy whole producers.
#[cfg(test)]
pub fn wire_token_count(
    usage: &busbar_plugin_sdk::billing::TokenUsage,
    class: &str,
    whole: u64,
) -> serde_json::Value {
    crate::codec::ir::num_value(wire_token_count_out(usage, class, whole))
}

/// [`wire_token_count`] as the number a writer writes (no tree).
pub fn wire_token_count_out(
    usage: &busbar_plugin_sdk::billing::TokenUsage,
    class: &str,
    whole: u64,
) -> crate::codec::wire::NumOut {
    use crate::codec::wire::NumOut;
    match &usage.exact_counts {
        Some(exact) => exact_class(exact, class).map_or_else(
            || {
                if usage.refused_counts.is_empty() {
                    NumOut::U64(0)
                } else {
                    NumOut::Null
                }
            },
            NumOut::Count,
        ),
        None => NumOut::U64(whole),
    }
}

/// The sum of a leaf response's named classes (the `TokenUsage` twin of `IrUsage::wire_total`), as
/// the number a writer writes: `null` if any count was refused, the exact sum of `classes` when
/// exact counts are carried, otherwise the legacy whole figure `whole`.
fn wire_token_sum_out(
    usage: &busbar_plugin_sdk::billing::TokenUsage,
    classes: &[&str],
    whole: u64,
) -> crate::codec::wire::NumOut {
    if !usage.refused_counts.is_empty() {
        return crate::codec::wire::NumOut::Null;
    }
    wire_known_token_sum_out(usage, classes, whole)
}

/// Render an exact sum when the caller knows the requested classes were not refused, as the
/// number a writer writes (no tree).
pub fn wire_known_token_sum_out(
    usage: &busbar_plugin_sdk::billing::TokenUsage,
    classes: &[&str],
    whole: u64,
) -> crate::codec::wire::NumOut {
    use crate::codec::wire::NumOut;
    match &usage.exact_counts {
        Some(exact) => Count::total(classes.iter().filter_map(|class| exact_class(exact, class)))
            .map_or(NumOut::Null, NumOut::Count),
        None => NumOut::U64(whole),
    }
}

/// Serialize the exact token total of a leaf response.
#[cfg(test)]
pub fn wire_token_total(usage: &busbar_plugin_sdk::billing::TokenUsage) -> serde_json::Value {
    crate::codec::ir::num_value(wire_token_total_out(usage))
}

/// [`wire_token_total`] as the number a writer writes (no tree).
pub fn wire_token_total_out(
    usage: &busbar_plugin_sdk::billing::TokenUsage,
) -> crate::codec::wire::NumOut {
    wire_token_sum_out(
        usage,
        &["input", "output", "cache_read", "cache_write"],
        usage
            .input
            .saturating_add(usage.output)
            .saturating_add(usage.cache_read.unwrap_or(0))
            .saturating_add(usage.cache_creation.unwrap_or(0)),
    )
}

/// Add `n` to `class`'s exact count in `exact` (the store's class-keyed map): a class already held
/// is summed in place, a new one keyed once. `false`, with `exact` unchanged, when the sum leaves
/// the store's 64-bit column.
pub fn add_exact_count(
    exact: &mut std::collections::BTreeMap<String, Count>,
    class: &str,
    n: Count,
) -> bool {
    let previous = exact.get(class).copied().unwrap_or(Count::ZERO);
    let sum = match previous.checked_add(n) {
        Ok(sum) if sum.fits_a_64_bit_column() => sum,
        _ => return false,
    };
    match exact.get_mut(class) {
        Some(held) => *held = sum,
        None => {
            exact.insert(class.to_owned(), sum);
        }
    }
    true
}

/// Make `held` equal to `latest` in the allocations `held` already owns: while a stream reports the
/// same classes, its exact counts are overwritten where they lie. The patterns name every field, so
/// a new one cannot be left stale.
pub(crate) fn refresh_usage(
    held: &mut crate::codec::ir::IrUsage,
    latest: &crate::codec::ir::IrUsage,
) {
    let crate::codec::ir::IrUsage {
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        detail: latest_detail,
    } = latest;
    let crate::codec::ir::IrUsageDetail {
        refused_counts,
        token_count_refusals,
        stated_token_total,
        openai_prompt,
        openai_cache_evidence,
        openai_prompt_refusals,
        openai_total_refusal,
        exact_tool_use_prompt_tokens,
        exact_counts,
        reasoning_tokens,
        cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens,
        cache_creation_30m_input_tokens,
        cache_creation_12h_input_tokens,
        search_units,
        web_search_requests,
        web_fetch_requests,
        code_execution_requests,
        service_tier,
        input_audio_tokens,
        output_audio_tokens,
        accepted_prediction_tokens,
        rejected_prediction_tokens,
        tool_use_prompt_tokens,
        traffic_type,
        create_time,
        billed_input_tokens,
        billed_output_tokens,
        billed_classifications,
        usage_identity_note,
        open_units,
        residual_units,
        by_modality,
    } = latest_detail;
    held.input_tokens = *input_tokens;
    held.output_tokens = *output_tokens;
    held.cache_creation_input_tokens = *cache_creation_input_tokens;
    held.cache_read_input_tokens = *cache_read_input_tokens;

    let detail = &mut held.detail;
    detail.refused_counts.clone_from(refused_counts);
    detail.token_count_refusals = *token_count_refusals;
    detail.stated_token_total = *stated_token_total;
    detail.openai_prompt = *openai_prompt;
    detail.openai_cache_evidence = *openai_cache_evidence;
    detail
        .openai_prompt_refusals
        .clone_from(openai_prompt_refusals);
    detail.openai_total_refusal.clone_from(openai_total_refusal);
    detail.exact_tool_use_prompt_tokens = *exact_tool_use_prompt_tokens;
    refresh_exact_counts(&mut detail.exact_counts, exact_counts.as_ref());
    detail.reasoning_tokens = *reasoning_tokens;
    detail.cache_creation_5m_input_tokens = *cache_creation_5m_input_tokens;
    detail.cache_creation_1h_input_tokens = *cache_creation_1h_input_tokens;
    detail.cache_creation_30m_input_tokens = *cache_creation_30m_input_tokens;
    detail.cache_creation_12h_input_tokens = *cache_creation_12h_input_tokens;
    detail.search_units = *search_units;
    detail.web_search_requests = *web_search_requests;
    detail.web_fetch_requests = *web_fetch_requests;
    detail.code_execution_requests = *code_execution_requests;
    detail.service_tier.clone_from(service_tier);
    detail.input_audio_tokens = *input_audio_tokens;
    detail.output_audio_tokens = *output_audio_tokens;
    detail.accepted_prediction_tokens = *accepted_prediction_tokens;
    detail.rejected_prediction_tokens = *rejected_prediction_tokens;
    detail.tool_use_prompt_tokens = *tool_use_prompt_tokens;
    detail.traffic_type.clone_from(traffic_type);
    detail.create_time.clone_from(create_time);
    detail.billed_input_tokens = *billed_input_tokens;
    detail.billed_output_tokens = *billed_output_tokens;
    detail.billed_classifications = *billed_classifications;
    detail.usage_identity_note.clone_from(usage_identity_note);
    detail.open_units.clone_from(open_units);
    detail.residual_units.clone_from(residual_units);
    detail.by_modality.clone_from(by_modality);
}

/// The exact counts of [`refresh_usage`]: values written in place under the same classes, the map
/// cloned only when the classes themselves changed.
fn refresh_exact_counts(
    held: &mut Option<std::collections::BTreeMap<String, Count>>,
    latest: Option<&std::collections::BTreeMap<String, Count>>,
) {
    match (held.as_mut(), latest) {
        (Some(counts), Some(latest)) if counts.keys().eq(latest.keys()) => {
            for (count, n) in counts.values_mut().zip(latest.values()) {
                *count = *n;
            }
        }
        _ => *held = latest.cloned(),
    }
}

/// Read a reporting total without putting a priced parent beside its priced children.
/// Split cache writes are stored only as open classes in the authoritative billed map.
pub fn exact_class(
    exact: &std::collections::BTreeMap<String, Count>,
    class: &str,
) -> Option<Count> {
    if class == "cache_write" {
        use crate::codec::ir::open_class::{CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS};
        if let (Some(a), Some(b)) = (
            exact.get(CACHE_WRITE_30M_CLASS),
            exact.get(CACHE_WRITE_12H_CLASS),
        ) {
            return a.checked_add(*b).ok();
        }
    }
    exact.get(class).copied()
}

/// A usage field that was there and could not be read as a count. Distinct from absence: "reported
/// nothing" (honestly zero) and "reported something this build does not understand" are different facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableCount {
    /// Which usage field it was.
    pub field: &'static str,
    /// How it was spelled on the wire, bounded so a hostile body cannot write an unbounded log line.
    pub spelling: String,
}

impl std::fmt::Display for UnreadableCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "usage field `{}` is present but is not a count: {}",
            self.field, self.spelling
        )
    }
}

impl std::error::Error for UnreadableCount {}

/// How much of an unreadable value is quoted back: enough to diagnose, bounded against a hostile body.
const SPELLING_BUDGET: usize = 64;

// Limit string scanning as well as output: a string or a name is cut to the budget before it is
// escaped, so a hostile one is never escaped whole.
fn spelling_string_prefix(s: &str) -> &str {
    let end = s
        .char_indices()
        .nth(SPELLING_BUDGET + 1)
        .map_or(s.len(), |(i, _)| i);
    &s[..end]
}

/// `value` as `serde_json` spells it, appended to `out` until `out` holds more than the budget:
/// a string or a name is cut to the budget before it is escaped, a number's lexeme likewise, an
/// array or object stops at the member that crosses it (each level writes a byte before it goes
/// down one, so a hostile depth is bounded by the budget too).
#[inline(never)]
fn spell_dyn(value: &dyn DynJson<'_>, out: &mut Vec<u8>, scratch: &mut Scratch) {
    if out.len() > SPELLING_BUDGET {
        return;
    }
    match value.kind() {
        Kind::Null => crate::codec::wire::put_null(out),
        Kind::Bool => crate::codec::wire::put_bool(out, value.as_bool() == Some(true)),
        Kind::Number => {
            value.with_lexeme(&mut |spelled| out.extend(spelled.bytes().take(SPELLING_BUDGET + 1)));
        }
        Kind::String => {
            if let Some(text) = value.text() {
                crate::codec::wire::put_str(out, spelling_string_prefix(&text));
            }
        }
        Kind::Array => {
            out.push(b'[');
            let mut i = 0usize;
            let mut stopped = false;
            value.for_each_elem_while(&mut |element| {
                if out.len() > SPELLING_BUDGET {
                    stopped = true;
                    return false;
                }
                if i > 0 {
                    out.push(b',');
                }
                i += 1;
                spell_dyn(element, out, scratch);
                true
            });
            if stopped {
                return;
            }
            out.push(b']');
        }
        Kind::Object => {
            out.push(b'{');
            let mut first = true;
            value.for_each_tree_member(scratch, &mut |name, member, scratch| {
                if out.len() > SPELLING_BUDGET {
                    return;
                }
                if !first {
                    out.push(b',');
                }
                first = false;
                crate::codec::wire::put_str(out, spelling_string_prefix(&name));
                out.push(b':');
                spell_dyn(member, out, scratch);
            });
            out.push(b'}');
        }
    }
}

/// `value` spelled for a refusal, in whichever reading it is: at most [`SPELLING_BUDGET`] bytes,
/// cut on a character boundary and marked `…` when cut.
#[inline(never)]
pub(crate) fn bounded_spelling_dyn(value: &dyn DynJson<'_>) -> String {
    let mut bytes = Vec::with_capacity(SPELLING_BUDGET);
    spell_dyn(value, &mut bytes, &mut Scratch::default());
    let truncated = bytes.len() > SPELLING_BUDGET;
    bytes.truncate(SPELLING_BUDGET);
    let valid = match std::str::from_utf8(&bytes) {
        Ok(_) => bytes.len(),
        Err(error) => error.valid_up_to(),
    };
    bytes.truncate(valid);
    let mut spelling = String::from_utf8(bytes).expect("validated UTF-8 prefix");
    if truncated {
        spelling.push('…');
    }
    spelling
}

#[cfg(test)]
fn bounded_spelling<'a, J: Json<'a>>(value: J) -> String {
    bounded_spelling_dyn(&value)
}

/// The refusal for a usage member present in a shape no count can be read from (a non-object
/// `usage`), spelled as every other [`UnreadableCount`] is, bounded against a hostile body.
pub fn unreadable<'a, J: Json<'a>>(field: &'static str, value: J) -> UnreadableCount {
    UnreadableCount {
        field,
        spelling: bounded_spelling_dyn(&value),
    }
}

/// Read one billed count out of a usage object: absent is zero, unreadable is a refusal.
#[cfg(test)]
pub fn billed_count(
    usage: &serde_json::Value,
    field: &'static str,
) -> Result<u64, UnreadableCount> {
    match usage.get(field) {
        None => Ok(0),
        Some(v) if v.is_null() => Ok(0),
        Some(v) => read_count_u64(v).ok_or_else(|| UnreadableCount {
            field,
            spelling: bounded_spelling(v),
        }),
    }
}

/// [`billed_count`] for a count whose absence is distinct from zero (a cache tier, a per-TTL
/// split): an absent usage object, field or `null` is `None` (never `Some(0)`), a readable count is
/// `Some(n)`, and a present-but-unreadable count is the same [`UnreadableCount`] refusal, never the
/// `None` that reads as "no cache reported".
#[cfg(test)]
pub fn billed_count_opt(
    usage: Option<&serde_json::Value>,
    field: &'static str,
) -> Result<Option<u64>, UnreadableCount> {
    match usage {
        Some(u) if u.get(field).is_some_and(|v| !v.is_null()) => billed_count(u, field).map(Some),
        _ => Ok(None),
    }
}

/// Where one usage count lands in the IR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountSlot {
    /// `IrUsage::input_tokens` (uncached input).
    Input,
    /// `IrUsage::output_tokens`.
    Output,
    /// `IrUsage::cache_creation_input_tokens`.
    CacheWrite,
    /// `IrUsage::cache_read_input_tokens`.
    CacheRead,
    /// `IrUsageDetail::reasoning_tokens`.
    Reasoning,
    /// `IrUsageDetail::cache_creation_5m_input_tokens`.
    CacheWrite5m,
    /// `IrUsageDetail::cache_creation_1h_input_tokens`.
    CacheWrite1h,
    /// `IrUsageDetail::web_search_requests`.
    WebSearchRequests,
    /// `IrUsageDetail::web_fetch_requests`.
    WebFetchRequests,
    /// Provider-reported execution request count; never seconds.
    CodeExecutionRequests,
    /// `IrUsageDetail::search_units`.
    SearchUnits,
    /// `IrUsageDetail::billed_input_tokens`.
    ProviderInput,
    /// `IrUsageDetail::billed_output_tokens`.
    ProviderOutput,
    /// `IrUsageDetail::billed_classifications`.
    Classifications,
    /// `IrUsageDetail::tool_use_prompt_tokens`.
    ToolUsePrompt,
    /// `IrUsageDetail::input_audio_tokens`.
    InputAudio,
    /// `IrUsageDetail::output_audio_tokens`.
    OutputAudio,
    /// `IrUsageDetail::accepted_prediction_tokens`.
    AcceptedPrediction,
    /// `IrUsageDetail::rejected_prediction_tokens`.
    RejectedPrediction,
    /// Responses disjoint thirty-minute cache writes.
    CacheWrite30m,
    /// Responses disjoint twelve-hour cache writes.
    CacheWrite12h,
}

const SLOTS: usize = 21;

/// How one count is read off the usage object and folded into its slot. A path names the member
/// from the usage object down; every member before the last is a parent object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountRead {
    /// A required counter: absent or `null` is 0, unreadable REFUSES. Sets the slot.
    Zero(&'static [&'static str]),
    /// An optional counter: absent or `null` is `None` (never `Some(0)`), unreadable REFUSES.
    /// Sets the slot.
    Opt(&'static [&'static str]),
    /// An attribution slice inside a total that is already read: unreadable is `None`, never a
    /// refusal. Sets the slot.
    Lenient(&'static [&'static str]),
    /// A slice the provider counts inside the slot's total (a cached prefix inside the prompt): read
    /// as [`CountRead::Opt`] and subtracted (saturating) from the slot.
    Less(&'static [&'static str]),
    /// A term the provider reports beside the slot's total (thinking beside the answer): read as
    /// [`CountRead::Opt`] and added (saturating) to the slot.
    More(&'static [&'static str]),
    /// The sum of `count` over every entry of the list at `list` whose `key` member is `value`;
    /// `None` when no such entry reports one, unreadable REFUSES (a per-TTL cache list).
    ListSum {
        /// The path to the list.
        list: &'static [&'static str],
        /// The member that names an entry.
        key: &'static str,
        /// The name this slot takes.
        value: &'static str,
        /// The entry's count member.
        count: &'static str,
    },
    /// `count` of the FIRST entry of the list at `list` whose `key` member is `value`, as an
    /// attribution slice: unreadable is `None` (a per-modality list).
    ListFirst {
        /// The path to the list.
        list: &'static [&'static str],
        /// The member that names an entry.
        key: &'static str,
        /// The name this slot takes.
        value: &'static str,
        /// The entry's count member.
        count: &'static str,
    },
    /// A provider-metered count preferred over a raw one (Cohere's `billed_units` over its
    /// `tokens`). `primary` readable sets the slot and `fallback` is never read; `primary` present
    /// but unreadable REFUSES (the slot is invalid, it never falls back); `primary` absent or
    /// `null` reads `fallback` as [`CountRead::Zero`] and warns that the raw count is recorded.
    Prefer(&'static [&'static str], &'static [&'static str]),
    /// `inner`, applied only when the member at the guard path is absent or `null`. A present
    /// guard, readable or not, skips `inner`: the guard's own refusal is its
    /// [`CountRead::Prefer`] row's. Never warns.
    IfAbsent(&'static [&'static str], &'static CountRead),
}

/// One row of a dialect's usage table.
pub type UsageCount = (CountSlot, CountRead);

/// One optional counter: absent or `null` is `None`, readable is `Some`, unreadable is the
/// [`UnreadableCount`] the walk refuses on.
#[inline(never)]
fn opt_dyn(
    usage: Option<&dyn DynJson<'_>>,
    path: &'static [&'static str],
) -> Result<Option<Count>, UnreadableCount> {
    let Some(usage) = usage else {
        return Ok(None);
    };
    let Some((&field, up)) = path.split_last() else {
        return Ok(None);
    };
    let mut out = Ok(None);
    with_path(usage, up, &mut |parent| {
        out = exact_count_opt_dyn(Some(parent), field);
    });
    out
}

/// One billed leaf-operation usage count that is present and unreadable, refused on its own: warned
/// loudly, it bills nothing, nothing stands in for it, and the answer it rode on is served.
pub fn refused_count(protocol: &'static str, unreadable: &UnreadableCount) {
    crate::codec::plane_warn!(
        protocol,
        field = unreadable.field,
        spelling = %unreadable.spelling,
        "usage count is present but unreadable: REFUSED, it bills nothing and is never read as \
         zero (#42, #81); the driver receives an explicit count refusal"
    );
}

/// Attribution is already included in a billed total: an unreadable split stays unknown,
/// while its diagnostic must remain visible without refusing or changing that total.
fn recorded_optional(
    protocol: &'static str,
    read: Result<Option<Count>, UnreadableCount>,
) -> Option<Count> {
    match read {
        Ok(count) => count,
        Err(unreadable) => {
            crate::codec::plane_warn!(
                protocol,
                field = unreadable.field,
                spelling = %unreadable.spelling,
                "recorded usage attribution is unreadable: recorded as unknown; billed totals stay as reported"
            );
            None
        }
    }
}

/// The one usage reader. Walks a dialect's usage table over one wire usage object (`None` when
/// absent) and builds the IR usage it states, each row under the `billed_count` contract (absent is
/// zero or `None`, readable is the count, present-but-unreadable is refused).
pub fn read_usage<'a, J: Json<'a>>(
    protocol: &'static str,
    usage: Option<J>,
    table: &[UsageCount],
) -> Result<crate::codec::ir::IrUsage, crate::codec::protocol::IrError> {
    read_usage_dyn(
        protocol,
        usage.as_ref().map(|u| u as &dyn DynJson<'a>),
        table,
    )
}

#[inline(never)]
pub(crate) fn read_usage_dyn(
    protocol: &'static str,
    usage: Option<&dyn DynJson<'_>>,
    table: &[UsageCount],
) -> Result<crate::codec::ir::IrUsage, crate::codec::protocol::IrError> {
    let refused_counts = std::cell::RefCell::new(Vec::new());
    let kept = |read: Result<Option<Count>, UnreadableCount>| match read {
        Ok(n) => n,
        Err(unreadable) => {
            // TODO(cold): a refused usage count is recorded with its reason.
            let refusal = unreadable.to_string();
            refused_counts.borrow_mut().push(refusal);
            crate::codec::plane_warn!(
                protocol,
                field = unreadable.field,
                spelling = %unreadable.spelling,
                "usage count is present but unreadable: REFUSED, it bills nothing and is never \
                 read as zero (#42, #81); the driver receives an explicit count refusal"
            );
            None
        }
    };
    let mut slots = [None::<Count>; SLOTS];
    let mut invalid = [false; SLOTS];
    for &(slot, read) in table {
        let Some(read) = unguarded_dyn(usage, read) else {
            continue;
        };
        let before = refused_counts.borrow().len();
        let s = &mut slots[slot as usize];
        match read {
            CountRead::Prefer(primary, fallback) => {
                *s = match opt_dyn(usage, primary) {
                    Ok(None) => {
                        if usage.is_some() {
                            crate::codec::plane_warn!(
                                protocol,
                                primary = ?primary,
                                "billed count absent: the raw count is recorded"
                            );
                        }
                        kept(opt_dyn(usage, fallback))
                    }
                    read => kept(read),
                };
            }
            // `unguarded_dyn` has applied every guard.
            CountRead::IfAbsent(..) => {}
            CountRead::Zero(path) | CountRead::Opt(path) => *s = kept(opt_dyn(usage, path)),
            CountRead::Lenient(path) => *s = recorded_optional(protocol, opt_dyn(usage, path)),

            CountRead::Less(path) => {
                if let Some(n) = kept(opt_dyn(usage, path)) {
                    *s = Some(
                        s.unwrap_or(Count::ZERO)
                            .checked_sub(n)
                            .expect("difference of non-negative counts")
                            .max(Count::ZERO),
                    );
                }
            }
            CountRead::More(path) => {
                if let Some(n) = kept(opt_dyn(usage, path)) {
                    *s = Some(
                        s.unwrap_or(Count::ZERO)
                            .checked_add(n)
                            .expect("sum of store-bounded usage counts"),
                    );
                }
            }
            CountRead::ListSum {
                list,
                key,
                value,
                count,
            } => {
                let mut sum: Option<Count> = None;
                if let Some(usage) = usage {
                    with_path(usage, list, &mut |entries| {
                        entries.for_each_elem_while(&mut |entry| {
                            let mut matches = false;
                            entry.with_member(key, &mut |k| matches = k.text_is(value));
                            if matches {
                                let read = exact_count_opt_dyn(Some(entry), count);
                                // One unreadable entry refuses the whole sum: the rest of the list
                                // can add nothing but repeats of the refusal.
                                let unreadable = read.is_err();
                                if let Some(n) = kept(read) {
                                    sum = Some(
                                        sum.unwrap_or(Count::ZERO)
                                            .checked_add(n)
                                            .expect("sum of store-bounded usage counts"),
                                    );
                                }
                                if unreadable {
                                    return false;
                                }
                            }
                            true
                        });
                    });
                }
                *s = sum;
            }
            CountRead::ListFirst {
                list,
                key,
                value,
                count,
            } => {
                let mut found = Ok(None);
                if let Some(usage) = usage {
                    with_path(usage, list, &mut |entries| {
                        entries.for_each_elem_while(&mut |entry| {
                            let mut matches = false;
                            entry.with_member(key, &mut |k| matches = k.text_is(value));
                            if matches {
                                found = exact_count_opt_dyn(Some(entry), count);
                                return false;
                            }
                            true
                        });
                    });
                }
                *s = recorded_optional(protocol, found);
            }
        }
        invalid[slot as usize] |= refused_counts.borrow().len() != before;
    }
    for (slot, count) in slots.iter_mut().enumerate() {
        if count.is_some_and(|n| !n.fits_a_64_bit_column()) {
            // TODO(cold): a refused usage count is recorded with its reason.
            let refusal = format!("normalized usage slot {slot} exceeds the store range");
            refused_counts.borrow_mut().push(refusal);
            invalid[slot] = true;
        }
        if invalid[slot] {
            *count = None;
        }
    }
    let mut exact_counts = std::collections::BTreeMap::new();
    for (slot, class) in [
        (
            CountSlot::CacheWrite30m,
            crate::codec::ir::open_class::CACHE_WRITE_30M_CLASS,
        ),
        (
            CountSlot::CacheWrite12h,
            crate::codec::ir::open_class::CACHE_WRITE_12H_CLASS,
        ),
        (CountSlot::Input, crate::codec::ir::open_class::INPUT_CLASS),
        (
            CountSlot::Output,
            crate::codec::ir::open_class::OUTPUT_CLASS,
        ),
        (
            CountSlot::CacheRead,
            crate::codec::ir::open_class::CACHE_READ_CLASS,
        ),
        (
            CountSlot::CacheWrite,
            crate::codec::ir::open_class::CACHE_WRITE_CLASS,
        ),
        (
            CountSlot::WebSearchRequests,
            crate::codec::ir::rerank::SEARCH_UNITS_CLASS,
        ),
        (
            CountSlot::SearchUnits,
            crate::codec::ir::rerank::SEARCH_UNITS_CLASS,
        ),
        (
            CountSlot::WebFetchRequests,
            crate::codec::ir::open_class::WEB_FETCH_REQUESTS_CLASS,
        ),
        (
            CountSlot::CodeExecutionRequests,
            crate::codec::ir::open_class::CODE_EXECUTION_REQUESTS_CLASS,
        ),
        (
            CountSlot::Classifications,
            crate::codec::ir::open_class::CLASSIFICATIONS_CLASS,
        ),
        (
            CountSlot::ToolUsePrompt,
            crate::codec::ir::open_class::TOOL_USE_PROMPT_TOKENS_CLASS,
        ),
    ] {
        if let Some(n) = slots[slot as usize] {
            let old = exact_counts.get(class).copied().unwrap_or(Count::ZERO);
            let total = old.checked_add(n).expect("bounded usage sum");
            if total.fits_a_64_bit_column() {
                exact_counts.insert(class.to_owned(), total);
            } else {
                // TODO(cold): a refused usage count is recorded with its reason.
                let refusal = format!("usage class {class} exceeds the store range");
                refused_counts.borrow_mut().push(refusal);
                invalid[slot as usize] = true;
                exact_counts.remove(class);
            }
        }
    }
    let get = |slot: CountSlot| {
        slots[slot as usize].and_then(|n| {
            let whole = n.micros() % 1_000_000 == 0;
            if !whole && matches!(slot, CountSlot::Reasoning) {
                // Reasoning is a non-billed sub-bucket of the output; a fractional one is kept out
                // of the reasoning split, which a writer cannot tell from an absent one.
                crate::codec::plane_warn!(
                    protocol,
                    field = "reasoning",
                    "reasoning count is not a whole number: kept out of the reasoning split; the \
                     billed output is unaffected"
                );
            }
            whole
                .then(|| u64::try_from(n.micros() / 1_000_000).ok())
                .flatten()
        })
    };
    Ok(crate::codec::ir::IrUsage {
        input_tokens: get(CountSlot::Input).unwrap_or(0),
        output_tokens: get(CountSlot::Output).unwrap_or(0),
        cache_creation_input_tokens: get(CountSlot::CacheWrite),
        cache_read_input_tokens: get(CountSlot::CacheRead),
        detail: crate::codec::ir::IrUsageDetail {
            exact_counts: Some(exact_counts),
            exact_tool_use_prompt_tokens: slots[CountSlot::ToolUsePrompt as usize],
            refused_counts: refused_counts.into_inner(),
            token_count_refusals: crate::codec::ir::TokenCountRefusals {
                input: invalid[CountSlot::Input as usize],
                cache_read: invalid[CountSlot::CacheRead as usize],
                cache_write: invalid[CountSlot::CacheWrite as usize],
                tool_use: invalid[CountSlot::ToolUsePrompt as usize],
                output: invalid[CountSlot::Output as usize],
            },
            reasoning_tokens: get(CountSlot::Reasoning),
            cache_creation_5m_input_tokens: get(CountSlot::CacheWrite5m),
            cache_creation_1h_input_tokens: get(CountSlot::CacheWrite1h),
            cache_creation_30m_input_tokens: get(CountSlot::CacheWrite30m),
            cache_creation_12h_input_tokens: get(CountSlot::CacheWrite12h),
            web_search_requests: get(CountSlot::WebSearchRequests),
            web_fetch_requests: get(CountSlot::WebFetchRequests),
            code_execution_requests: get(CountSlot::CodeExecutionRequests),
            search_units: get(CountSlot::SearchUnits),
            billed_input_tokens: get(CountSlot::ProviderInput),
            billed_output_tokens: get(CountSlot::ProviderOutput),
            billed_classifications: get(CountSlot::Classifications),
            tool_use_prompt_tokens: get(CountSlot::ToolUsePrompt),
            input_audio_tokens: get(CountSlot::InputAudio),
            output_audio_tokens: get(CountSlot::OutputAudio),
            accepted_prediction_tokens: get(CountSlot::AcceptedPrediction),
            rejected_prediction_tokens: get(CountSlot::RejectedPrediction),
            ..Default::default()
        },
    })
}

/// Whether [`read_usage`] refused a count of `usage` under `table` (a billed row present, not
/// `null`, not a count).
#[must_use]
pub fn refused_any<'a, J: Json<'a>>(usage: Option<J>, table: &[UsageCount]) -> bool {
    refused_any_dyn(usage.as_ref().map(|u| u as &dyn DynJson<'a>), table)
}

#[inline(never)]
fn refused_any_dyn(usage: Option<&dyn DynJson<'_>>, table: &[UsageCount]) -> bool {
    table.iter().any(|&(_, read)| refuses_dyn(usage, read))
}

/// Whether the member at `path` is present and not `null`.
fn present_dyn(usage: Option<&dyn DynJson<'_>>, path: &[&str]) -> bool {
    let Some(usage) = usage else {
        return false;
    };
    let mut found = false;
    with_path(usage, path, &mut |v| {
        found = v.kind() != Kind::Null;
    });
    found
}

/// The read a row applies once its [`CountRead::IfAbsent`] guards are taken: `None` when a
/// present guard skips it.
fn unguarded_dyn(usage: Option<&dyn DynJson<'_>>, mut read: CountRead) -> Option<CountRead> {
    while let CountRead::IfAbsent(guard, inner) = read {
        if present_dyn(usage, guard) {
            return None;
        }
        read = *inner;
    }
    Some(read)
}

/// Whether one row's read refuses a count of `usage`.
fn refuses_dyn(usage: Option<&dyn DynJson<'_>>, read: CountRead) -> bool {
    match read {
        CountRead::Prefer(primary, fallback) => match opt_dyn(usage, primary) {
            Err(_) => true,
            Ok(Some(_)) => false,
            Ok(None) => opt_dyn(usage, fallback).is_err(),
        },
        CountRead::IfAbsent(guard, inner) => {
            !present_dyn(usage, guard) && refuses_dyn(usage, *inner)
        }
        CountRead::Zero(path)
        | CountRead::Opt(path)
        | CountRead::Less(path)
        | CountRead::More(path) => opt_dyn(usage, path).is_err(),
        CountRead::ListSum {
            list,
            key,
            value,
            count,
        } => {
            let Some(usage) = usage else {
                return false;
            };
            let mut refused = false;
            with_path(usage, list, &mut |entries| {
                entries.for_each_elem_while(&mut |entry| {
                    let mut matches = false;
                    entry.with_member(key, &mut |k| matches = k.text_is(value));
                    if matches && exact_count_opt_dyn(Some(entry), count).is_err() {
                        refused = true;
                        return false;
                    }
                    true
                });
            });
            refused
        }
        CountRead::Lenient(_) | CountRead::ListFirst { .. } => false,
    }
}

/// The stated-total cross-check: the total a provider states beside its itemized counts, against
/// what the usage table ledgers from them (the four meter classes: uncached input, cache read, cache
/// write, output).
#[must_use]
pub fn stated_total_note<'a, J: Json<'a>>(
    protocol: &'static str,
    identity: &'static str,
    total: Option<J>,
    ledgered: &mut crate::codec::ir::IrUsage,
) -> Option<crate::codec::ir::UsageIdentityNote> {
    stated_total_note_if_dyn(
        protocol,
        identity,
        total.as_ref().map(|t| t as &dyn DynJson<'a>),
        ledgered,
        true,
    )
}

/// Record an explicitly stated total even when an independent count prevents reconciliation.
#[must_use]
pub fn stated_total_note_if<'a, J: Json<'a>>(
    protocol: &'static str,
    identity: &'static str,
    total: Option<J>,
    ledgered: &mut crate::codec::ir::IrUsage,
    reconcile: bool,
) -> Option<crate::codec::ir::UsageIdentityNote> {
    stated_total_note_if_dyn(
        protocol,
        identity,
        total.as_ref().map(|t| t as &dyn DynJson<'a>),
        ledgered,
        reconcile,
    )
}

#[inline(never)]
pub(crate) fn stated_total_note_if_dyn(
    protocol: &'static str,
    identity: &'static str,
    total: Option<&dyn DynJson<'_>>,
    ledgered: &mut crate::codec::ir::IrUsage,
    reconcile: bool,
) -> Option<crate::codec::ir::UsageIdentityNote> {
    use crate::codec::ir::{OpenAiPromptReport, StatedTokenTotal};

    let total = total.filter(|value| value.kind() != Kind::Null);
    let parsed = total.and_then(read_count_dyn);
    let reconcile = reconcile && ledgered.detail.refused_counts.is_empty();
    ledgered.detail.stated_token_total = match (total.is_some(), parsed) {
        (_, Some(count)) if count.fits_a_64_bit_column() => StatedTokenTotal::Known {
            count,
            identity,
            reconcile,
        },
        (true, _) => StatedTokenTotal::Refused,
        (false, _) => StatedTokenTotal::Absent,
    };
    match ledgered.detail.stated_token_total {
        StatedTokenTotal::Known { count, .. } if reconcile => {
            reconcile_stated_total(Some(protocol), identity, count, ledgered)
        }
        // OpenAI prompt refusals can be superseded by a later inclusive prompt. Keep an
        // independently malformed total active across that correction.
        StatedTokenTotal::Refused
            if reconcile || ledgered.detail.openai_prompt != OpenAiPromptReport::Unrelated =>
        {
            // TODO(cold): a refused usage count is recorded with its reason.
            let reason = if parsed.is_some() {
                "exceeds the store range"
            } else {
                "is not an exact count"
            };
            let refusal = format!("{identity} stated total {reason}");
            if ledgered.detail.openai_prompt != OpenAiPromptReport::Unrelated {
                ledgered.detail.openai_total_refusal = Some(refusal.clone());
            }
            ledgered.detail.refused_counts.push(refusal);
            None
        }
        _ => None,
    }
}

/// The classes a stated token total is the sum of: the four token classes and the tool-use prompt
/// count, which a provider reports beside its prompt and this plane ledgers as its own class. A
/// positive remainder is `unitemized_tokens`.
const STATED_TOTAL_TERMS: [&str; 5] = [
    "input",
    "output",
    "cache_read",
    "cache_write",
    crate::codec::ir::open_class::TOOL_USE_PROMPT_TOKENS_CLASS,
];

/// Reconcile a readable total against the itemized counts for the same usage snapshot.
pub fn reconcile_stated_total(
    protocol: Option<&str>,
    identity: &'static str,
    reported: Count,
    ledgered: &mut crate::codec::ir::IrUsage,
) -> Option<crate::codec::ir::UsageIdentityNote> {
    let mut exact_total: Option<u64> = None;
    if let Some(exact) = &mut ledgered.detail.exact_counts {
        let summed = Count::total(
            STATED_TOTAL_TERMS
                .iter()
                .filter_map(|class| exact_class(exact, class)),
        )
        .ok()?;
        if reported > summed {
            let gap = reported.checked_sub(summed).ok()?;
            exact.insert(
                crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS.to_owned(),
                gap,
            );
        }
        if reported.micros() % 1_000_000 != 0 || summed.micros() % 1_000_000 != 0 {
            if let Some(protocol) = protocol.filter(|_| reported != summed) {
                crate::codec::plane_warn!(protocol, identity, %reported, %summed, "exact usage total does not reconcile; positive gap remains an exact open count");
            }
            return None;
        }
        exact_total = u64::try_from(summed.micros() / 1_000_000).ok();
    }
    if reported.micros() % 1_000_000 != 0 {
        return None;
    }
    let reported_total = u64::try_from(reported.micros() / 1_000_000).ok()?;
    // The tool-use prompt count is its own class beside the four token classes (never inside
    // `input`): a stated total that counts it closes against it, never leaving it as a gap. The
    // exact counts are summed where they are known: fractional classes can add up to a whole total,
    // and their integer views read as zero.
    let summed_total = exact_total.unwrap_or_else(|| {
        ledgered
            .billable_tokens()
            .saturating_add(ledgered.detail.tool_use_prompt_tokens.unwrap_or(0))
    });
    if summed_total == reported_total {
        return None;
    }
    let unaccounted = if reported_total > summed_total {
        i64::try_from(reported_total - summed_total).unwrap_or(i64::MAX)
    } else {
        i64::try_from(summed_total - reported_total).map_or(i64::MIN, |gap| -gap)
    };
    if let Some(protocol) = protocol {
        crate::codec::plane_warn!(
            protocol,
            identity,
            reported_total,
            summed_total,
            unaccounted,
            "usage does not reconcile: the provider's stated total disagrees with the sum of the \
             meter classes its itemized counts ledger (input, cache read, cache write, output, tool-use \
             prompt). The itemized counts are ledgered as reported; a positive gap is ledgered as the open class \
             unitemized_tokens, a count the provider reports that this dialect's usage table does not \
             itemize."
        );
    }
    Some(crate::codec::ir::UsageIdentityNote {
        reported_total,
        summed_total,
        unaccounted,
        identity,
    })
}

#[cfg(test)]
#[path = "../tests/usage_count_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/usage_total_boundary_tests.rs"]
mod usage_total_boundary_tests;

#[cfg(test)]
#[path = "../tests/exact_count_tests.rs"]
mod exact_count_tests;
