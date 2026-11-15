//! The one seam every usage/billing count read in this crate goes through.

use busbar_contract::Count;

/// Read the original decimal spelling retained by serde_json's arbitrary_precision feature.
pub fn read_count(v: &serde_json::Value) -> Option<Count> {
    let serde_json::Value::Number(number) = v else {
        return None;
    };
    Count::parse(number.as_str())
        .ok()
        .filter(|n| !n.is_negative())
}

/// Legacy integer projection: fractional counts are never truncated or rounded.
pub fn read_count_u64(v: &serde_json::Value) -> Option<u64> {
    let count = read_count(v)?;
    (count.micros() % 1_000_000 == 0)
        .then(|| u64::try_from(count.micros() / 1_000_000).ok())
        .flatten()
}

/// Exact optional usage count; absence is distinct from a present unreadable value.
pub fn exact_count_opt(
    usage: Option<&serde_json::Value>,
    field: &'static str,
) -> Result<Option<Count>, UnreadableCount> {
    match usage.and_then(|u| u.get(field)).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => read_count(v)
            .filter(|n| n.fits_a_64_bit_column())
            .map(Some)
            .ok_or_else(|| UnreadableCount {
                field,
                spelling: bounded_spelling(v),
            }),
    }
}

/// A leaf operation's exact count carrier, including explicit ingress refusals.
pub fn token_usage(
    protocol: &'static str,
    usage: Option<&serde_json::Value>,
    fields: &[(&'static str, &'static str)],
) -> Option<busbar_contract::billing::TokenUsage> {
    let usage = usage?;
    let mut out = busbar_contract::billing::TokenUsage::default();
    let mut exact = std::collections::BTreeMap::new();
    for &(field, class) in fields {
        match exact_count_opt(Some(usage), field) {
            Ok(Some(count)) => {
                exact.insert(class.to_owned(), count);
                if let Some(whole) = usage.get(field).and_then(read_count_u64) {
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

/// Serialize a leaf's authoritative exact class count, preserving legacy whole producers.
pub fn wire_token_count(
    usage: &busbar_contract::billing::TokenUsage,
    class: &str,
    whole: u64,
) -> serde_json::Value {
    match &usage.exact_counts {
        Some(exact) => exact_class(exact, class).map_or_else(
            || {
                if usage.refused_counts.is_empty() {
                    serde_json::Value::from(0)
                } else {
                    serde_json::Value::Null
                }
            },
            |n| serde_json::json!(n),
        ),
        None => serde_json::Value::from(whole),
    }
}

/// Serialize the sum of a leaf response's named classes (the `TokenUsage` twin of
/// `IrUsage::wire_total`): `null` if any count was refused, the exact sum of `classes` when exact
/// counts are carried, otherwise the legacy whole figure `whole`.
pub fn wire_token_sum(
    usage: &busbar_contract::billing::TokenUsage,
    classes: &[&str],
    whole: u64,
) -> serde_json::Value {
    if !usage.refused_counts.is_empty() {
        return serde_json::Value::Null;
    }
    match &usage.exact_counts {
        Some(exact) => Count::total(classes.iter().filter_map(|class| exact_class(exact, class)))
            .map_or(serde_json::Value::Null, |n| serde_json::json!(n)),
        None => serde_json::Value::from(whole),
    }
}

/// Serialize the exact token total of a leaf response.
pub fn wire_token_total(usage: &busbar_contract::billing::TokenUsage) -> serde_json::Value {
    wire_token_sum(
        usage,
        &["input", "output", "cache_read", "cache_write"],
        usage
            .input
            .saturating_add(usage.output)
            .saturating_add(usage.cache_read.unwrap_or(0))
            .saturating_add(usage.cache_creation.unwrap_or(0)),
    )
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

// Limit string scanning as well as output: serde_json otherwise scans the entire
// unescaped string before submitting its first fragment to the capped writer.
fn spelling_string_prefix(s: &str) -> &str {
    let end = s
        .char_indices()
        .nth(SPELLING_BUDGET + 1)
        .map_or(s.len(), |(i, _)| i);
    &s[..end]
}

struct SpellingValue<'a>(&'a serde_json::Value);

impl serde::Serialize for SpellingValue<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self.0 {
            serde_json::Value::String(s) => serializer.serialize_str(spelling_string_prefix(s)),
            serde_json::Value::Array(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    seq.serialize_element(&SpellingValue(value))?;
                }
                seq.end()
            }
            serde_json::Value::Object(values) => {
                let mut map = serializer.serialize_map(Some(values.len()))?;
                for (key, value) in values {
                    map.serialize_entry(spelling_string_prefix(key), &SpellingValue(value))?;
                }
                map.end()
            }
            value => serde::Serialize::serialize(value, serializer),
        }
    }
}

fn bounded_spelling(value: &serde_json::Value) -> String {
    struct Prefix {
        bytes: Vec<u8>,
        truncated: bool,
    }
    impl std::io::Write for Prefix {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let keep = bytes.len().min(SPELLING_BUDGET - self.bytes.len());
            self.bytes.extend_from_slice(&bytes[..keep]);
            if keep < bytes.len() {
                self.truncated = true;
                return Err(std::io::Error::other("diagnostic prefix complete"));
            }
            Ok(keep)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut prefix = Prefix {
        bytes: Vec::with_capacity(SPELLING_BUDGET),
        truncated: false,
    };
    // The only possible error for a JSON Value is our deliberate writer cutoff.
    let _ = serde_json::to_writer(&mut prefix, &SpellingValue(value));
    let valid = match std::str::from_utf8(&prefix.bytes) {
        Ok(_) => prefix.bytes.len(),
        Err(error) => error.valid_up_to(),
    };
    prefix.bytes.truncate(valid);
    let mut spelling = String::from_utf8(prefix.bytes).expect("validated UTF-8 prefix");
    if prefix.truncated {
        spelling.push('…');
    }
    spelling
}

/// The refusal for a usage member present in a shape no count can be read from (a non-object
/// `usage`), spelled as every other [`UnreadableCount`] is, bounded against a hostile body.
pub fn unreadable(field: &'static str, value: &serde_json::Value) -> UnreadableCount {
    UnreadableCount {
        field,
        spelling: bounded_spelling(value),
    }
}

/// Read one billed count out of a usage object: absent is zero, unreadable is a refusal.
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

/// A recorded count (one the ledger notes and never bills): absent or `null` is `Some(0)` (as
/// [`billed_count`] reads it), a readable count is `Some(n)`, and a present unreadable one is
/// unknown, `None`.
pub fn recorded_count(
    usage: &serde_json::Value,
    field: &'static str,
    warnings: &mut Vec<String>,
) -> Option<u64> {
    match billed_count(usage, field) {
        Ok(n) => Some(n),
        Err(unreadable) => {
            ::tracing::warn!(
                field = unreadable.field,
                spelling = %unreadable.spelling,
                "a recorded usage count is unreadable: recorded as unknown, never as 0"
            );
            // TODO(cold): a refused usage count is recorded with its reason.
            let refusal = unreadable.to_string();
            warnings.push(refusal);
            None
        }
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

/// The member at `path` under `usage` (`None` when any step is absent).
fn at<'a>(usage: Option<&'a serde_json::Value>, path: &[&str]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(usage?, |v, k| v.get(*k))
}

/// The parent object of the last member of `path`, and that member's name.
fn parent<'a>(
    usage: Option<&'a serde_json::Value>,
    path: &'static [&'static str],
) -> (Option<&'a serde_json::Value>, &'static str) {
    match path.split_last() {
        Some((last, up)) => (at(usage, up), last),
        None => (None, ""),
    }
}

/// One optional counter: absent or `null` is `None`, readable is `Some`, unreadable is the
/// [`UnreadableCount`] the walk refuses on.
fn opt(
    usage: Option<&serde_json::Value>,
    path: &'static [&'static str],
) -> Result<Option<Count>, UnreadableCount> {
    let (up, field) = parent(usage, path);
    exact_count_opt(up, field)
}

/// One billed leaf-operation usage count that is present and unreadable, refused on its own: warned
/// loudly, it bills nothing, nothing stands in for it, and the answer it rode on is served.
pub fn refused_count(protocol: &'static str, unreadable: &UnreadableCount) {
    tracing::warn!(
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
            tracing::warn!(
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
/// absent) and builds the IR usage it states, each row under [`billed_count`]'s contract (absent is
/// zero or `None`, readable is the count, present-but-unreadable is refused).
pub fn read_usage(
    protocol: &'static str,
    usage: Option<&serde_json::Value>,
    table: &[UsageCount],
) -> Result<crate::codec::ir::IrUsage, crate::codec::protocol::IrError> {
    let refused_counts = std::cell::RefCell::new(Vec::new());
    let kept = |read: Result<Option<Count>, UnreadableCount>| match read {
        Ok(n) => n,
        Err(unreadable) => {
            // TODO(cold): a refused usage count is recorded with its reason.
            let refusal = unreadable.to_string();
            refused_counts.borrow_mut().push(refusal);
            tracing::warn!(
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
        let Some(read) = unguarded(usage, read) else {
            continue;
        };
        let before = refused_counts.borrow().len();
        let s = &mut slots[slot as usize];
        match read {
            CountRead::Prefer(primary, fallback) => {
                *s = match opt(usage, primary) {
                    Ok(None) => {
                        if usage.is_some() {
                            tracing::warn!(
                                protocol,
                                primary = ?primary,
                                "billed count absent: the raw count is recorded"
                            );
                        }
                        let (up, field) = parent(usage, fallback);
                        kept(exact_count_opt(up, field))
                    }
                    read => kept(read),
                };
            }
            // `unguarded` has applied every guard.
            CountRead::IfAbsent(..) => {}
            CountRead::Zero(path) => {
                let (up, field) = parent(usage, path);
                *s = kept(exact_count_opt(up, field));
            }
            CountRead::Opt(path) => *s = kept(opt(usage, path)),
            CountRead::Lenient(path) => *s = recorded_optional(protocol, opt(usage, path)),

            CountRead::Less(path) => {
                if let Some(n) = kept(opt(usage, path)) {
                    *s = Some(
                        s.unwrap_or(Count::ZERO)
                            .checked_sub(n)
                            .expect("difference of non-negative counts")
                            .max(Count::ZERO),
                    );
                }
            }
            CountRead::More(path) => {
                if let Some(n) = kept(opt(usage, path)) {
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
                for entry in at(usage, list)
                    .and_then(|l| l.as_array())
                    .into_iter()
                    .flatten()
                {
                    if entry.get(key).and_then(|k| k.as_str()) != Some(value) {
                        continue;
                    }
                    if let Some(n) = kept(exact_count_opt(Some(entry), count)) {
                        sum = Some(
                            sum.unwrap_or(Count::ZERO)
                                .checked_add(n)
                                .expect("sum of store-bounded usage counts"),
                        );
                    }
                }
                *s = sum;
            }
            CountRead::ListFirst {
                list,
                key,
                value,
                count,
            } => {
                let entry = at(usage, list).and_then(|l| l.as_array()).and_then(|l| {
                    l.iter()
                        .find(|e| e.get(key).and_then(|k| k.as_str()) == Some(value))
                });
                *s = recorded_optional(protocol, exact_count_opt(entry, count));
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
        (CountSlot::Input, busbar_contract::records::UNIT_INPUT),
        (CountSlot::Output, busbar_contract::records::UNIT_OUTPUT),
        (
            CountSlot::CacheRead,
            busbar_contract::records::UNIT_CACHE_READ,
        ),
        (
            CountSlot::CacheWrite,
            busbar_contract::records::UNIT_CACHE_WRITE,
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
                tracing::warn!(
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
pub fn refused_any(usage: Option<&serde_json::Value>, table: &[UsageCount]) -> bool {
    table.iter().any(|&(_, read)| refuses(usage, read))
}

/// Whether the member at `path` is present and not `null`.
fn present(usage: Option<&serde_json::Value>, path: &[&str]) -> bool {
    at(usage, path).is_some_and(|v| !v.is_null())
}

/// The read a row applies once its [`CountRead::IfAbsent`] guards are taken: `None` when a
/// present guard skips it.
fn unguarded(usage: Option<&serde_json::Value>, mut read: CountRead) -> Option<CountRead> {
    while let CountRead::IfAbsent(guard, inner) = read {
        if present(usage, guard) {
            return None;
        }
        read = *inner;
    }
    Some(read)
}

/// Whether one row's read refuses a count of `usage`.
fn refuses(usage: Option<&serde_json::Value>, read: CountRead) -> bool {
    match read {
        CountRead::Prefer(primary, fallback) => match opt(usage, primary) {
            Err(_) => true,
            Ok(Some(_)) => false,
            Ok(None) => opt(usage, fallback).is_err(),
        },
        CountRead::IfAbsent(guard, inner) => !present(usage, guard) && refuses(usage, *inner),
        CountRead::Zero(path)
        | CountRead::Opt(path)
        | CountRead::Less(path)
        | CountRead::More(path) => opt(usage, path).is_err(),
        CountRead::ListSum {
            list,
            key,
            value,
            count,
        } => at(usage, list)
            .and_then(|l| l.as_array())
            .into_iter()
            .flatten()
            .filter(|entry| entry.get(key).and_then(|k| k.as_str()) == Some(value))
            .any(|entry| exact_count_opt(Some(entry), count).is_err()),
        CountRead::Lenient(_) | CountRead::ListFirst { .. } => false,
    }
}

/// The stated-total cross-check: the total a provider states beside its itemized counts, against
/// what the usage table ledgers from them (the four meter classes: uncached input, cache read, cache
/// write, output).
#[must_use]
pub fn stated_total_note(
    protocol: &'static str,
    identity: &'static str,
    total: Option<&serde_json::Value>,
    ledgered: &mut crate::codec::ir::IrUsage,
) -> Option<crate::codec::ir::UsageIdentityNote> {
    if !ledgered.detail.refused_counts.is_empty() {
        return None;
    }
    if let Some(value) = total.filter(|v| !v.is_null()) {
        if read_count(value).is_none() {
            // TODO(cold): a refused usage count is recorded with its reason.
            let refusal = format!("{identity} stated total is not an exact count");
            ledgered.detail.refused_counts.push(refusal);
            return None;
        }
    }
    if let (Some(reported), Some(exact)) = (
        total.and_then(read_count),
        &mut ledgered.detail.exact_counts,
    ) {
        let summed = Count::total(
            ["input", "output", "cache_read", "cache_write"]
                .iter()
                .filter_map(|class| exact_class(exact, class)),
        )
        .ok()?;
        if !reported.fits_a_64_bit_column() {
            // TODO(cold): a refused usage count is recorded with its reason.
            let refusal = format!("{identity} stated total exceeds the store range");
            ledgered.detail.refused_counts.push(refusal);
            return None;
        }
        if reported > summed {
            let gap = reported.checked_sub(summed).ok()?;
            exact.insert(
                crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS.to_owned(),
                gap,
            );
        }
        if reported.micros() % 1_000_000 != 0 || summed.micros() % 1_000_000 != 0 {
            if reported != summed {
                tracing::warn!(protocol, identity, %reported, %summed, "exact usage total does not reconcile; positive gap remains an exact open count");
            }
            return None;
        }
    }
    let reported_total = total.and_then(read_count_u64)?;
    let summed_total = ledgered.billable_tokens();
    if summed_total == reported_total {
        return None;
    }
    let unaccounted = if reported_total > summed_total {
        i64::try_from(reported_total - summed_total).unwrap_or(i64::MAX)
    } else {
        i64::try_from(summed_total - reported_total).map_or(i64::MIN, |gap| -gap)
    };
    tracing::warn!(
        protocol,
        identity,
        reported_total,
        summed_total,
        unaccounted,
        "usage does not reconcile: the provider's stated total disagrees with the sum of the \
         meter classes its itemized counts ledger (input, cache read, cache write, output). The \
         itemized counts are ledgered as reported; a positive gap is ledgered as the open class \
         unitemized_tokens, a count the provider reports that this dialect's usage table does not \
         itemize."
    );
    Some(crate::codec::ir::UsageIdentityNote {
        reported_total,
        summed_total,
        unaccounted,
        identity,
    })
}

#[cfg(test)]
#[path = "tests/usage_count_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/usage_total_boundary_tests.rs"]
mod usage_total_boundary_tests;

#[cfg(test)]
#[path = "tests/exact_count_tests.rs"]
mod exact_count_tests;
