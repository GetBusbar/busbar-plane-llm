//! Gemini `usageMetadata` → [`crate::codec::ir::IrUsage`].

use super::*;
use crate::codec::carry::{Dir, Word};
use crate::codec::ir::IrUsage;
use crate::codec::usage_count::{
    read_count, read_usage, unreadable, CountRead, CountSlot, UsageCount,
};
use crate::codec::wire::put_str;
use crate::codec::wire::Json;

/// Gemini's usage counts, as data. `cachedContentTokenCount` is a slice inside `promptTokenCount`, so
/// it is subtracted (saturating) there and carried as `cache_read_input_tokens`, as Bedrock's and
/// Anthropic's cache reads are. `toolUsePromptTokenCount` is an additive term beside the prompt, read
/// into its own slot only: never into `input` (1.5.5 never counted it there); it is ledgered as the
/// price-optional class `tool_use_prompt_tokens` (UNITS-COUNT-DRIFT C1).
pub(super) const USAGE: &[UsageCount] = &[
    (
        CountSlot::Input,
        CountRead::Zero(&[FIELD_PROMPT_TOKEN_COUNT]),
    ),
    (
        CountSlot::Input,
        CountRead::Less(&[FIELD_CACHED_CONTENT_TOKEN_COUNT]),
    ),
    (
        CountSlot::Output,
        CountRead::Zero(&[FIELD_CANDIDATES_TOKEN_COUNT]),
    ),
    (
        CountSlot::Output,
        CountRead::More(&[FIELD_THOUGHTS_TOKEN_COUNT]),
    ),
    (
        CountSlot::CacheRead,
        CountRead::Opt(&[FIELD_CACHED_CONTENT_TOKEN_COUNT]),
    ),
    (
        CountSlot::Reasoning,
        CountRead::Opt(&[FIELD_THOUGHTS_TOKEN_COUNT]),
    ),
    (
        CountSlot::ToolUsePrompt,
        CountRead::Opt(&[FIELD_TOOL_USE_PROMPT_TOKEN_COUNT]),
    ),
    (
        CountSlot::InputAudio,
        CountRead::ListFirst {
            list: &[MODALITY_LISTS[0]],
            key: FIELD_MODALITY,
            value: GEMINI_AUDIO,
            count: FIELD_TOKEN_COUNT,
        },
    ),
    (
        CountSlot::OutputAudio,
        CountRead::ListFirst {
            list: &[MODALITY_LISTS[1]],
            key: FIELD_MODALITY,
            value: GEMINI_AUDIO,
            count: FIELD_TOKEN_COUNT,
        },
    ),
];

/// A Gemini response (or stream frame) to IR usage: `usageMetadata` through [`USAGE`], plus what
/// rides beside the counts: the identity cross-check against Google's `totalTokenCount` (`None` when
/// they agree), `usageMetadata.trafficType` (informational, ON_DEMAND vs PROVISIONED) and the
/// top-level `createTime` (a sibling of `usageMetadata`).
pub(super) fn read_gemini_usage<'a, J: Json<'a>>(data: J) -> Result<IrUsage, IrError> {
    read_gemini_usage_metadata(
        data.member(FIELD_USAGE_METADATA),
        read_gemini_create_time(data),
        DetailText::default(),
    )
}

/// The usage detail's text a stream's previous report owned, its allocations reused for the next
/// report's words (none for a whole answer's one read).
#[derive(Default)]
struct DetailText {
    traffic_type: Option<String>,
    service_tier: Option<String>,
}

/// `text` written into `slot`'s own allocation when a previous report left one.
fn rewritten(slot: Option<String>, text: &str) -> String {
    let mut kept = slot.unwrap_or_default();
    kept.clear();
    kept.push_str(text);
    kept
}

fn read_gemini_usage_metadata<'a, J: Json<'a>>(
    u: Option<J>,
    create_time: Option<String>,
    mut reuse: DetailText,
) -> Result<IrUsage, IrError> {
    let mut usage = read_usage(COUNT_LABEL, u, USAGE)?;
    usage.detail.usage_identity_note = crate::codec::usage_count::stated_total_note(
        COUNT_LABEL,
        GEMINI_USAGE_IDENTITY,
        u.and_then(|u| u.member(FIELD_TOTAL_TOKEN_COUNT)),
        &mut usage,
    );
    usage.detail.traffic_type = u
        .and_then(|u| u.member(FIELD_TRAFFIC_TYPE))
        .and_then(J::text)
        .map(|text| rewritten(reuse.traffic_type.take(), &text));
    usage.detail.create_time = create_time;
    usage.detail.by_modality = u.and_then(|metadata| {
        read_by_modality(
            metadata,
            usage.detail.input_audio_tokens,
            usage.detail.output_audio_tokens,
        )
    });

    // The neutral word for the tier that served the turn (absent, or not a string: `None`).
    usage.detail.service_tier = u
        .and_then(|u| u.member(FIELD_SERVICE_TIER))
        .and_then(J::text)
        .and_then(|text| crate::codec::carry::word_in(WORDS_SERVED_TIER, &text))
        .map(|word| rewritten(reuse.service_tier.take(), word));
    Ok(usage)
}

const STREAM_COUNTS: [&str; 6] = [
    FIELD_PROMPT_TOKEN_COUNT,
    FIELD_CANDIDATES_TOKEN_COUNT,
    FIELD_THOUGHTS_TOKEN_COUNT,
    FIELD_CACHED_CONTENT_TOKEN_COUNT,
    FIELD_TOOL_USE_PROMPT_TOKEN_COUNT,
    FIELD_TOTAL_TOKEN_COUNT,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamField {
    Count,
    Modality,
    Info,
}

pub(crate) fn stream_field(name: &str) -> Option<StreamField> {
    if STREAM_COUNTS.contains(&name) {
        Some(StreamField::Count)
    } else if MODALITY_LISTS.contains(&name) {
        Some(StreamField::Modality)
    } else if matches!(name, FIELD_TRAFFIC_TYPE | FIELD_SERVICE_TIER) {
        Some(StreamField::Info)
    } else {
        None
    }
}

/// A root error refunds the stream even if a candidate also reported a failed generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamFailure {
    Generation,
    Provider,
}

/// The members a stream's usage snapshot keeps, in key order: the counts ([`STREAM_COUNTS`]), the
/// informational words and the modality lists.
const SNAPSHOT_FIELDS: [&str; 11] = [
    MODALITY_LISTS[2],
    FIELD_CACHED_CONTENT_TOKEN_COUNT,
    FIELD_CANDIDATES_TOKEN_COUNT,
    MODALITY_LISTS[1],
    FIELD_PROMPT_TOKEN_COUNT,
    MODALITY_LISTS[0],
    FIELD_SERVICE_TIER,
    FIELD_THOUGHTS_TOKEN_COUNT,
    FIELD_TOOL_USE_PROMPT_TOKEN_COUNT,
    FIELD_TOTAL_TOKEN_COUNT,
    FIELD_TRAFFIC_TYPE,
];

fn snapshot_slot(field: &str) -> Option<usize> {
    SNAPSHOT_FIELDS.iter().position(|known| *known == field)
}

/// Gemini's cumulative report can arrive with content or on either side of the finish reason.
/// Keep the latest report of each raw counter so corrections replace prior values and Gemini's
/// input/output arithmetic, count refusals and stated-total residual are recomputed together.
/// The snapshot is each kept member's text (empty when absent), assembled into one
/// `usageMetadata` document when it changes; the buffers live as long as the stream.
#[derive(Clone, Debug, Default)]
pub(crate) struct StreamUsage {
    fields: [Vec<u8>; 11],
    /// One member's new text, swapped into its slot once it is known to be kept.
    spare: Vec<u8>,
    /// The assembled snapshot document.
    document: Vec<u8>,
    latest: Option<IrUsage>,
    failure: Option<StreamFailure>,
    /// The far end's own terminal (a first-candidate `finishReason`, or a prompt block with no candidates) was
    /// read: the stream's source ended (designer 1A, l6).
    ended: bool,
}

impl StreamUsage {
    pub(crate) fn failure(&self) -> Option<StreamFailure> {
        self.failure
    }

    pub(super) fn note_failure(&mut self, failure: StreamFailure) {
        if self.failure != Some(StreamFailure::Provider) {
            self.failure = Some(failure);
        }
    }

    pub(crate) fn latest(&self) -> Option<&IrUsage> {
        self.latest.as_ref()
    }

    pub(crate) fn retains_array_field(&self, field: &str) -> bool {
        snapshot_slot(field)
            .and_then(|slot| self.fields.get(slot))
            .is_some_and(|text| !text.is_empty())
    }

    /// Discard untrustworthy previous state when a native array's bounded projection
    /// cannot identify a unique metadata object or read an entire modality list.
    pub(crate) fn discard_array_field(&mut self, field: &str) {
        if field == FIELD_USAGE_METADATA {
            for text in &mut self.fields {
                text.clear();
            }
            self.latest = None;
        } else {
            if let Some(text) = snapshot_slot(field).and_then(|slot| self.fields.get_mut(slot)) {
                text.clear();
            }
            self.reread(None);
        }
    }

    pub(super) fn terminal_usage(&self) -> IrUsage {
        self.latest.clone().unwrap_or_else(|| {
            read_gemini_usage_metadata(
                None::<crate::codec::wire::Raw<'_>>,
                None,
                DetailText::default(),
            )
            .expect("an absent usage report is readable")
        })
    }

    /// Whether the far end's own terminal was read (designer 1A, l6): one fact, the same for an SSE stream,
    /// a same-dialect relay and a native JSON array.
    pub(crate) fn ended(&self) -> bool {
        self.ended
    }

    pub(super) fn note_terminal(&mut self) {
        self.ended = true;
        if self.latest.is_none() {
            self.latest = Some(self.terminal_usage());
        }
    }

    /// Keep `spare` as the snapshot member `field`.
    fn keep(&mut self, field: &str) {
        if let Some(text) = snapshot_slot(field).and_then(|slot| self.fields.get_mut(slot)) {
            core::mem::swap(text, &mut self.spare);
        }
    }

    /// Assemble the snapshot document and read the latest usage from it, stamped `timestamp` when
    /// the frame named one, else the previous report's. The previous report is replaced either way,
    /// so its text (the stamp and the informational words) is moved into the new one's slots.
    fn reread(&mut self, timestamp: Option<&str>) {
        let (create_time, reuse) = match self.latest.take() {
            Some(previous) => (
                previous.detail.create_time,
                DetailText {
                    traffic_type: previous.detail.traffic_type,
                    service_tier: previous.detail.service_tier,
                },
            ),
            None => (None, DetailText::default()),
        };
        let create_time = match timestamp {
            Some(time) => Some(rewritten(create_time, time)),
            None => create_time,
        };
        self.document.clear();
        let mut metadata = crate::codec::wire::Obj::open(&mut self.document);
        for (field, text) in SNAPSHOT_FIELDS.iter().zip(&self.fields) {
            if !text.is_empty() {
                if let Some(out) = metadata.key(field) {
                    out.extend_from_slice(text);
                }
            }
        }
        metadata.close();
        self.latest = read_gemini_usage_metadata(
            Some(crate::codec::wire::Raw::new(&self.document)),
            create_time,
            reuse,
        )
        .ok();
    }

    pub(super) fn observe<'a, J: Json<'a>>(&mut self, frame: J) {
        let mut changed = false;
        if let Some(report) = frame
            .member(FIELD_USAGE_METADATA)
            .filter(|report| report.kind() == crate::codec::wire::Kind::Object)
        {
            // Omitted fields retain the previous cumulative report. Reconcile the latest
            // itemized counts against the last total Gemini actually supplied.
            for field in STREAM_COUNTS {
                if let Some(value) = report
                    .member(field)
                    .filter(|value| value.kind() != crate::codec::wire::Kind::Null)
                {
                    self.spare.clear();
                    snapshot_count(field, value, &mut self.spare);
                    self.keep(field);
                    changed = true;
                }
            }

            for field in [FIELD_TRAFFIC_TYPE, FIELD_SERVICE_TIER] {
                if let Some(text) = report.member(field).and_then(metadata_string) {
                    self.spare.clear();
                    put_str(&mut self.spare, &text);
                    self.keep(field);
                    changed = true;
                }
            }
            for list in MODALITY_LISTS {
                if let Some(entries) = report.member(list) {
                    self.spare.clear();
                    if snapshot_modality_list(entries, list != MODALITY_LISTS[2], &mut self.spare) {
                        self.keep(list);
                        changed = true;
                    }
                }
            }
        }
        let timestamp = frame.member(FIELD_CREATE_TIME).and_then(metadata_string);
        if changed || timestamp.is_some() {
            self.reread(timestamp.as_deref());
        }
    }
}

/// Retain exact counts and a bounded diagnostic value for anything unreadable, written onto `out`.
fn snapshot_count<'a, J: Json<'a>>(field: &'static str, value: J, out: &mut Vec<u8>) {
    if value.kind() == crate::codec::wire::Kind::Number {
        let short = value.lexeme(|lexeme| {
            if lexeme.len() <= 64 {
                out.extend_from_slice(lexeme.as_bytes());
                true
            } else {
                false
            }
        });
        if short == Some(true) {
            return;
        }
        if let Some(count) = read_count(value) {
            out.extend_from_slice(count.to_decimal_string().as_bytes());
            return;
        }
    }
    let spelling = unreadable(field, value).spelling;
    let mut scratch = crate::codec::wire::Scratch::default();
    match crate::codec::json::RawJson::capture_text(spelling.as_bytes(), &mut scratch) {
        Some(text) => out.extend_from_slice(text.canon().bytes()),
        None => put_str(out, &spelling),
    }
}

/// A non-empty informational word of at most 1 KiB.
fn metadata_string<'a, J: Json<'a>>(value: J) -> Option<std::borrow::Cow<'a, str>> {
    const MAX_METADATA_STRING_BYTES: usize = 1024;
    value
        .text()
        .filter(|s| !s.is_empty() && s.len() <= MAX_METADATA_STRING_BYTES)
}

/// Keep only the recognized modality counts, written onto `out`; false (keep nothing) when the
/// value is not a list or holds none. The first audio entry supplies audio attribution for input
/// and output. Other presentation-only counts use the last matching entry. A present empty list
/// clears the previous report for this side.
fn snapshot_modality_list<'a, J: Json<'a>>(value: J, first_audio: bool, out: &mut Vec<u8>) -> bool {
    if value.kind() != crate::codec::wire::Kind::Array {
        return false;
    }
    let mut kept = crate::codec::wire::Arr::open(out);
    let mut any_entry = false;
    for modality in [MODALITY_TEXT, MODALITY_IMAGE, MODALITY_VIDEO, GEMINI_AUDIO] {
        let mut first = None;
        let mut last = None;
        for entry in value.elems() {
            any_entry = true;
            if entry
                .member(FIELD_MODALITY)
                .is_some_and(|m| m.text_is(modality))
            {
                first = first.or(Some(entry));
                last = Some(entry);
            }
        }
        let Some(first) = first else {
            continue;
        };
        let entry = if modality == GEMINI_AUDIO && first_audio {
            first
        } else {
            last.unwrap_or(first)
        };
        let mut projected = kept.obj();
        projected.str(FIELD_MODALITY, modality);
        if let Some(count) = entry
            .member(FIELD_TOKEN_COUNT)
            .filter(|count| count.kind() != crate::codec::wire::Kind::Null)
        {
            if let Some(slot) = projected.key(FIELD_TOKEN_COUNT) {
                snapshot_count(FIELD_TOKEN_COUNT, count, slot);
            }
        }
        projected.close();
    }
    let kept_any = !kept.is_empty();
    kept.close();
    !any_entry || kept_any
}

/// The `usageMetadata` member naming the tier that served the turn.
pub(super) const FIELD_SERVICE_TIER: &str = "serviceTier";

/// The response normalizes the actual serving tier to the shared response vocabulary.
pub(super) const WORDS_SERVED_TIER: &[Word] = &[
    ("standard", "standard", Dir::Both),
    ("unspecified", "standard", Dir::Read),
    ("standard", "default", Dir::Write),
    ("flex", "flex", Dir::Both),
    ("priority", "priority", Dir::Both),
];

/// The per-modality detail lists of `usageMetadata`, in the IR's input / output / cache order.
pub(super) const MODALITY_LISTS: [&str; 3] = [
    "promptTokensDetails",
    "candidatesTokensDetails",
    "cacheTokensDetails",
];

/// The `modality` words of a detail entry other than audio ([`GEMINI_AUDIO`]).
const MODALITY_TEXT: &str = "TEXT";
const MODALITY_IMAGE: &str = "IMAGE";
const MODALITY_VIDEO: &str = "VIDEO";

/// `usageMetadata.{prompt,candidates,cache}TokensDetails[]{modality,tokenCount}` -> the IR's
/// by-modality split (presentation only, never billed).
fn read_by_modality<'a, J: Json<'a>>(
    u: J,
    input_audio: Option<u64>,
    output_audio: Option<u64>,
) -> Option<crate::codec::ir::IrUsageByModality> {
    if !MODALITY_LISTS.iter().any(|l| u.member(l).is_some()) {
        return None;
    }
    let side = |list: &str| {
        let mut c = crate::codec::ir::IrModalityCounts::default();
        for e in u.member(list).into_iter().flat_map(J::elems) {
            let n = e.member(FIELD_TOKEN_COUNT).and_then(J::as_u64);
            let Some(modality) = e.member(FIELD_MODALITY) else {
                continue;
            };
            if modality.text_is(MODALITY_TEXT) {
                c.text = n;
            } else if modality.text_is(MODALITY_IMAGE) {
                c.image = n;
            } else if modality.text_is(GEMINI_AUDIO) {
                c.audio = n;
            } else if modality.text_is(MODALITY_VIDEO) {
                c.video = n;
            }
        }
        c
    };
    let [mut input, mut output, cache] = MODALITY_LISTS.map(side);
    // Use the same first matching AUDIO row as token attribution, including its exact refusal.
    input.audio = input_audio;
    output.audio = output_audio;
    Some(crate::codec::ir::IrUsageByModality {
        input,
        output,
        cache,
    })
}

/// One side of the IR's by-modality split as Gemini's detail list member `list` of `metadata`
/// (written only when it has a count).
pub(super) fn write_modality_list(
    metadata: &mut crate::codec::wire::Obj<'_, '_>,
    list: &str,
    counts: &crate::codec::ir::IrModalityCounts,
) {
    let entries = [
        (MODALITY_TEXT, counts.text),
        (MODALITY_IMAGE, counts.image),
        (GEMINI_AUDIO, counts.audio),
        (MODALITY_VIDEO, counts.video),
    ];
    if entries.iter().all(|(_, n)| n.is_none()) {
        return;
    }
    let Some(mut items) = metadata.arr(list) else {
        return;
    };
    for (modality, n) in entries {
        if let Some(n) = n {
            let mut entry = items.obj();
            entry.str(FIELD_MODALITY, modality);
            entry.u64(FIELD_TOKEN_COUNT, n);
            entry.close();
        }
    }
    items.close();
}

#[cfg(test)]
include!("tests/usage_gemini_usage_helper.rs");

/// This dialect's label on a refused usage count.
pub(super) const COUNT_LABEL: &str = "gemini";
