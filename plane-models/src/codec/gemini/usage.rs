//! Gemini `usageMetadata` → [`crate::codec::ir::IrUsage`].

use super::*;
use crate::codec::carry::{Dir, Word};
use crate::codec::ir::IrUsage;
use crate::codec::usage_count::{
    read_count, read_usage, unreadable, CountRead, CountSlot, UsageCount,
};
use serde_json::{Map, Value};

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
pub(super) fn read_gemini_usage(data: &Value) -> Result<IrUsage, IrError> {
    read_gemini_usage_metadata(
        data.get(FIELD_USAGE_METADATA),
        read_gemini_create_time(data),
    )
}

fn read_gemini_usage_metadata(
    u: Option<&Value>,
    create_time: Option<String>,
) -> Result<IrUsage, IrError> {
    let mut usage = read_usage(COUNT_LABEL, u, USAGE)?;
    usage.detail.usage_identity_note = crate::codec::usage_count::stated_total_note(
        COUNT_LABEL,
        GEMINI_USAGE_IDENTITY,
        u.and_then(|u| u.get(FIELD_TOTAL_TOKEN_COUNT)),
        &mut usage,
    );
    let read_string = |field| {
        u.and_then(|u| u.get(field))
            .and_then(Value::as_str)
            .map(String::from)
    };
    usage.detail.traffic_type = read_string(FIELD_TRAFFIC_TYPE);
    usage.detail.create_time = create_time;
    usage.detail.by_modality = u.and_then(|metadata| {
        read_by_modality(
            metadata,
            usage.detail.input_audio_tokens,
            usage.detail.output_audio_tokens,
        )
    });

    usage.detail.service_tier = crate::codec::carry::read_word(
        WORDS_SERVED_TIER,
        u.and_then(|u| u.get(FIELD_SERVICE_TIER)),
    );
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

/// Gemini's cumulative report can arrive with content or on either side of the finish reason.
/// Keep the latest report of each raw counter so corrections replace prior values and Gemini's
/// input/output arithmetic, count refusals and stated-total residual are recomputed together.
#[derive(Clone, Debug)]
pub(crate) struct StreamUsage {
    metadata: Value,
    latest: Option<IrUsage>,
    failure: Option<StreamFailure>,
    /// The far end's own terminal (a first-candidate `finishReason`, or a prompt block with no candidates) was
    /// read: the stream's source ended (designer 1A, l6).
    ended: bool,
}

impl Default for StreamUsage {
    fn default() -> Self {
        Self {
            metadata: Value::Object(Map::new()),
            latest: None,
            failure: None,
            ended: false,
        }
    }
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
        self.metadata.get(field).is_some()
    }

    /// Discard untrustworthy previous state when a native array's bounded projection
    /// cannot identify a unique metadata object or read an entire modality list.
    pub(crate) fn discard_array_field(&mut self, field: &str) {
        if field == FIELD_USAGE_METADATA {
            self.metadata = Value::Object(Map::new());
            self.latest = None;
        } else if let Some(metadata) = self.metadata.as_object_mut() {
            metadata.remove(field);
            let timestamp = self
                .latest
                .as_ref()
                .and_then(|u| u.detail.create_time.clone());
            self.latest = read_gemini_usage_metadata(Some(&self.metadata), timestamp).ok();
        }
    }

    pub(super) fn terminal_usage(&self) -> IrUsage {
        self.latest.clone().unwrap_or_else(|| {
            read_gemini_usage_metadata(None, None).expect("an absent usage report is readable")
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

    pub(super) fn observe(&mut self, frame: &Value) {
        let mut changed = false;
        if let Some(report) = frame.get(FIELD_USAGE_METADATA).and_then(Value::as_object) {
            let metadata = self
                .metadata
                .as_object_mut()
                .expect("usage snapshot is an object");
            // Omitted fields retain the previous cumulative report. Reconcile the latest
            // itemized counts against the last total Gemini actually supplied.
            for field in STREAM_COUNTS {
                if let Some(value) = report.get(field).filter(|value| !value.is_null()) {
                    metadata.insert(String::from(field), snapshot_count(field, value));
                    changed = true;
                }
            }

            for field in [FIELD_TRAFFIC_TYPE, FIELD_SERVICE_TIER] {
                if let Some(value) = report
                    .get(field)
                    .filter(|value| metadata_string(value).is_some())
                {
                    metadata.insert(String::from(field), value.clone());
                    changed = true;
                }
            }
            for list in MODALITY_LISTS {
                if let Some(entries) = report
                    .get(list)
                    .and_then(|entries| snapshot_modality_list(entries, list != MODALITY_LISTS[2]))
                {
                    metadata.insert(String::from(list), entries);
                    changed = true;
                }
            }
        }
        let timestamp = frame.get(FIELD_CREATE_TIME).and_then(metadata_string);
        if changed || timestamp.is_some() {
            let create_time = timestamp
                .map(String::from)
                .or_else(|| self.latest.as_ref()?.detail.create_time.clone());
            self.latest = read_gemini_usage_metadata(Some(&self.metadata), create_time).ok();
        }
    }
}

/// Retain exact counts and a bounded diagnostic value for anything unreadable.
fn snapshot_count(field: &'static str, value: &Value) -> Value {
    if let Some(number) = value.as_number() {
        if number.as_str().len() <= 64 {
            return value.clone();
        }
        if let Some(count) = read_count(value) {
            return crate::codec::json::legacy::parse_str(&count.to_decimal_string())
                .expect("an exact count is a JSON number");
        }
    }
    let spelling = unreadable(field, value).spelling;
    crate::codec::json::legacy::parse_str(&spelling).unwrap_or(Value::String(spelling))
}

fn metadata_string(value: &Value) -> Option<&str> {
    const MAX_METADATA_STRING_BYTES: usize = 1024;
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= MAX_METADATA_STRING_BYTES)
}

/// Keep only the recognized modality counts. The first audio entry supplies audio attribution
/// for input and output. Other presentation-only counts use the last matching entry.
/// A present empty list clears the previous report for this side.
fn snapshot_modality_list(value: &Value, first_audio: bool) -> Option<Value> {
    let entries = value.as_array()?;
    if entries.is_empty() {
        return Some(Value::Array(Vec::new()));
    }
    let modality_is = |entry: &Value, modality: &str| {
        entry.get(FIELD_MODALITY).and_then(Value::as_str) == Some(modality)
    };
    let project = |entry: &Value, modality: &str| {
        let mut projected = Map::new();
        projected.insert(String::from(FIELD_MODALITY), Value::from(modality));
        if let Some(count) = entry
            .get(FIELD_TOKEN_COUNT)
            .filter(|count| !count.is_null())
        {
            projected.insert(
                String::from(FIELD_TOKEN_COUNT),
                snapshot_count(FIELD_TOKEN_COUNT, count),
            );
        }
        Value::Object(projected)
    };
    let mut kept = Vec::new();
    for modality in [MODALITY_TEXT, MODALITY_IMAGE, MODALITY_VIDEO, GEMINI_AUDIO] {
        let mut matching = entries.iter().filter(|entry| modality_is(entry, modality));
        let Some(first) = matching.next() else {
            continue;
        };
        let entry = if modality == GEMINI_AUDIO && first_audio {
            first
        } else {
            matching.next_back().unwrap_or(first)
        };
        kept.push(project(entry, modality));
    }
    (!kept.is_empty()).then_some(Value::Array(kept))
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
fn read_by_modality(
    u: &serde_json::Value,
    input_audio: Option<u64>,
    output_audio: Option<u64>,
) -> Option<crate::codec::ir::IrUsageByModality> {
    if !MODALITY_LISTS.iter().any(|l| u.get(*l).is_some()) {
        return None;
    }
    let side = |list: &str| {
        let mut c = crate::codec::ir::IrModalityCounts::default();
        for e in u.get(list).and_then(|l| l.as_array()).into_iter().flatten() {
            let n = e.get(FIELD_TOKEN_COUNT).and_then(|v| v.as_u64());
            match e.get(FIELD_MODALITY).and_then(|v| v.as_str()) {
                Some(MODALITY_TEXT) => c.text = n,
                Some(MODALITY_IMAGE) => c.image = n,
                Some(GEMINI_AUDIO) => c.audio = n,
                Some(MODALITY_VIDEO) => c.video = n,
                _ => {}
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

/// The IR's by-modality split as Gemini's three detail lists (each list only when it has a count).
pub(super) fn write_by_modality(
    m: &crate::codec::ir::IrUsageByModality,
    out: &mut serde_json::Map<String, serde_json::Value>,
) {
    for (list, c) in MODALITY_LISTS.iter().zip([&m.input, &m.output, &m.cache]) {
        let entries: Vec<serde_json::Value> = [
            (MODALITY_TEXT, c.text),
            (MODALITY_IMAGE, c.image),
            (GEMINI_AUDIO, c.audio),
            (MODALITY_VIDEO, c.video),
        ]
        .into_iter()
        .filter_map(|(modality, n)| {
            n.map(|n| serde_json::json!({ (FIELD_MODALITY): modality, (FIELD_TOKEN_COUNT): n }))
        })
        .collect();
        if !entries.is_empty() {
            out.insert((*list).to_string(), serde_json::Value::Array(entries));
        }
    }
}

#[cfg(test)]
include!("tests/usage_gemini_usage_helper.rs");

/// This dialect's label on a refused usage count.
pub(super) const COUNT_LABEL: &str = "gemini";
