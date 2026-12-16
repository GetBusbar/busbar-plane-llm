//! Gemini `usageMetadata` → [`crate::codec::ir::IrUsage`].

use super::*;
use crate::codec::carry::{Dir, Word};
use crate::codec::ir::IrUsage;
use crate::codec::usage_count::{CountRead, CountSlot, UsageCount};
use crate::codec::wire::{put_str, DynJson, Json};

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
    let u = data.member(FIELD_USAGE_METADATA);
    read_gemini_usage_metadata(
        u.as_ref().map(|x| x as &dyn DynJson<'a>),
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

#[inline(never)]
fn read_gemini_usage_metadata(
    u: Option<&dyn DynJson<'_>>,
    create_time: Option<String>,
    mut reuse: DetailText,
) -> Result<IrUsage, IrError> {
    let mut usage = crate::codec::usage_count::read_usage_dyn(COUNT_LABEL, u, USAGE)?;
    let mut note = None;
    let mut has_total = false;
    if let Some(u) = u {
        has_total = u.with_member(FIELD_TOTAL_TOKEN_COUNT, &mut |total| {
            note = crate::codec::usage_count::stated_total_note_if_dyn(
                COUNT_LABEL,
                GEMINI_USAGE_IDENTITY,
                Some(total),
                &mut usage,
                true,
            );
        });
    }
    if !has_total {
        note = crate::codec::usage_count::stated_total_note_if_dyn(
            COUNT_LABEL,
            GEMINI_USAGE_IDENTITY,
            None,
            &mut usage,
            true,
        );
    }
    usage.detail.usage_identity_note = note;
    let mut traffic_type = None;
    let mut service_tier = None;
    if let Some(u) = u {
        u.with_member(FIELD_TRAFFIC_TYPE, &mut |v| {
            if let Some(text) = v.text() {
                traffic_type = Some(rewritten(reuse.traffic_type.take(), &text));
            }
        });
        u.with_member(FIELD_SERVICE_TIER, &mut |v| {
            if let Some(text) = v.text() {
                if let Some(word) = crate::codec::carry::word_in(WORDS_SERVED_TIER, &text) {
                    service_tier = Some(rewritten(reuse.service_tier.take(), word));
                }
            }
        });
    }
    usage.detail.traffic_type = traffic_type;
    usage.detail.create_time = create_time;
    usage.detail.by_modality = u.and_then(|metadata| {
        read_by_modality_dyn(
            metadata,
            usage.detail.input_audio_tokens,
            usage.detail.output_audio_tokens,
        )
    });

    // The neutral word for the tier that served the turn (absent, or not a string: `None`).
    usage.detail.service_tier = service_tier;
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
            read_gemini_usage_metadata(None, None, DetailText::default())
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
        let raw = crate::codec::wire::Raw::new(&self.document);
        self.latest = read_gemini_usage_metadata(Some(&raw), create_time, reuse).ok();
    }

    pub(super) fn observe<'a, J: Json<'a>>(&mut self, frame: J) {
        self.observe_dyn(&frame);
    }

    #[inline(never)]
    fn observe_dyn<'a>(&mut self, frame: &dyn DynJson<'a>) {
        let mut changed = false;
        frame.with_member(FIELD_USAGE_METADATA, &mut |report| {
            if report.kind() != crate::codec::wire::Kind::Object {
                return;
            }
            // Omitted fields retain the previous cumulative report. Reconcile the latest
            // itemized counts against the last total Gemini actually supplied.
            for field in STREAM_COUNTS {
                report.with_member(field, &mut |value| {
                    if value.kind() == crate::codec::wire::Kind::Null {
                        return;
                    }
                    self.spare.clear();
                    snapshot_count_dyn(value, &mut self.spare);
                    self.keep(field);
                    changed = true;
                });
            }

            for field in [FIELD_TRAFFIC_TYPE, FIELD_SERVICE_TIER] {
                report.with_member(field, &mut |value| {
                    if let Some(text) = metadata_string_dyn(value) {
                        self.spare.clear();
                        put_str(&mut self.spare, &text);
                        self.keep(field);
                        changed = true;
                    }
                });
            }
            for list in MODALITY_LISTS {
                report.with_member(list, &mut |entries| {
                    self.spare.clear();
                    if snapshot_modality_list_dyn(
                        entries,
                        list != MODALITY_LISTS[2],
                        &mut self.spare,
                    ) {
                        self.keep(list);
                        changed = true;
                    }
                });
            }
        });
        let mut timestamp = None;
        frame.with_member(FIELD_CREATE_TIME, &mut |v| {
            timestamp = metadata_string_dyn(v);
        });
        if changed || timestamp.is_some() {
            self.reread(timestamp.as_deref());
        }
    }
}

/// Retain exact counts and a bounded diagnostic value for anything unreadable, written onto `out`.
#[inline(never)]
fn snapshot_count_dyn(value: &dyn DynJson<'_>, out: &mut Vec<u8>) {
    if value.kind() == crate::codec::wire::Kind::Number {
        let mut wrote_short = false;
        value.with_lexeme(&mut |lexeme| {
            if lexeme.len() <= 64 {
                out.extend_from_slice(lexeme.as_bytes());
                wrote_short = true;
            }
        });
        if wrote_short {
            return;
        }
        if let Some(count) = crate::codec::usage_count::read_count_dyn(value) {
            out.extend_from_slice(count.to_decimal_string().as_bytes());
            return;
        }
    }
    let spelling = crate::codec::usage_count::bounded_spelling_dyn(value);
    let mut scratch = crate::codec::wire::Scratch::default();
    match crate::codec::json::RawJson::capture_text(spelling.as_bytes(), &mut scratch) {
        Some(text) => out.extend_from_slice(text.canon().bytes()),
        None => put_str(out, &spelling),
    }
}

/// A non-empty informational word of at most 1 KiB.
fn metadata_string_dyn<'a>(value: &dyn DynJson<'a>) -> Option<std::borrow::Cow<'a, str>> {
    const MAX_METADATA_STRING_BYTES: usize = 1024;
    value
        .text()
        .filter(|s| !s.is_empty() && s.len() <= MAX_METADATA_STRING_BYTES)
}

/// Keep only the recognized modality counts, written onto `out`; false (keep nothing) when the
/// value is not a list or holds none. The first audio entry supplies audio attribution for input
/// and output. Other presentation-only counts use the last matching entry. A present empty list
/// clears the previous report for this side.
#[inline(never)]
fn snapshot_modality_list_dyn(
    value: &dyn DynJson<'_>,
    first_audio: bool,
    out: &mut Vec<u8>,
) -> bool {
    if value.kind() != crate::codec::wire::Kind::Array {
        return false;
    }
    const MODALITIES: [&str; 4] = [MODALITY_TEXT, MODALITY_IMAGE, MODALITY_VIDEO, GEMINI_AUDIO];
    let mut kept = crate::codec::wire::Arr::open(out);
    let mut winners: [Option<usize>; 4] = [None; 4];
    let mut any_entry = false;
    let mut index = 0usize;
    value.for_each_elem_while(&mut |entry| {
        any_entry = true;
        entry.with_member(FIELD_MODALITY, &mut |m| {
            for (slot, modality) in MODALITIES.iter().enumerate() {
                if m.text_is(modality) {
                    let want_first = *modality == GEMINI_AUDIO && first_audio;
                    if winners[slot].is_none() || !want_first {
                        winners[slot] = Some(index);
                    }
                    break;
                }
            }
        });
        index += 1;
        true
    });
    for (slot, &modality) in MODALITIES.iter().enumerate() {
        let Some(target) = winners[slot] else {
            continue;
        };
        let mut projected = kept.obj();
        projected.str(FIELD_MODALITY, modality);
        let mut seen = 0usize;
        value.for_each_elem_while(&mut |entry| {
            if seen == target {
                entry.with_member(FIELD_TOKEN_COUNT, &mut |count| {
                    if count.kind() != crate::codec::wire::Kind::Null {
                        if let Some(slot) = projected.key(FIELD_TOKEN_COUNT) {
                            snapshot_count_dyn(count, slot);
                        }
                    }
                });
                return false;
            }
            seen += 1;
            true
        });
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
#[inline(never)]
fn read_by_modality_dyn(
    u: &dyn DynJson<'_>,
    input_audio: Option<u64>,
    output_audio: Option<u64>,
) -> Option<crate::codec::ir::IrUsageByModality> {
    let mut any_list = false;
    for list in MODALITY_LISTS {
        if u.with_member(list, &mut |_| {}) {
            any_list = true;
            break;
        }
    }
    if !any_list {
        return None;
    }
    let side = |list: &str| {
        let mut c = crate::codec::ir::IrModalityCounts::default();
        u.with_member(list, &mut |entries| {
            entries.for_each_elem_while(&mut |e| {
                let mut n = None;
                e.with_member(FIELD_TOKEN_COUNT, &mut |v| n = v.as_u64());
                e.with_member(FIELD_MODALITY, &mut |modality| {
                    if modality.text_is(MODALITY_TEXT) {
                        c.text = n;
                    } else if modality.text_is(MODALITY_IMAGE) {
                        c.image = n;
                    } else if modality.text_is(GEMINI_AUDIO) {
                        c.audio = n;
                    } else if modality.text_is(MODALITY_VIDEO) {
                        c.video = n;
                    }
                });
                true
            });
        });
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
