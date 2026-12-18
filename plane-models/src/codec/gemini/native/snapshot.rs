use serde::Deserialize;

/// Check a complete buffered final snapshot for the supported text-only economics.
///
/// Call on original provider bytes before redaction and alongside `interactions::normalize`.
/// Success alone proves neither usage totals, ownership, rates nor complete lifecycle.
/// The complete documented `steps` collection is required; legacy/unknown `outputs`,
/// hidden tool charges, non-text content, citations and unknown fields stay unresolved.
/// The caller must persist this validation outcome with the protected evidence before
/// submitting its final manifest, rather than reconstructing success from redacted text.
pub fn final_text_profile(body: &[u8]) -> Result<(), &'static str> {
    if body.len() > super::interactions::MAX_BODY {
        return Err("oversized native final snapshot");
    }
    let root =
        crate::codec::ir::json_view::Node::parse(body).ok_or("malformed native final snapshot")?;
    if let Some(usage) = root.get("usage") {
        for field in super::interactions::MODALITY_FIELDS {
            let _ = super::interactions::modality_rows(usage, field)?;
        }
    }
    let snapshot: TextSnapshot =
        serde_json::from_slice(body).map_err(|_| "unsupported native final snapshot shape")?;
    if !matches!(
        snapshot.status.as_str(),
        "completed" | "failed" | "cancelled" | "incomplete" | "budget_exceeded"
    ) {
        return Err("native snapshot is not terminal");
    }
    if snapshot.usage.total_tool_use_tokens != busbar_plugin_sdk::count::Count::ZERO
        || snapshot
            .usage
            .grounding_tool_count
            .is_some_and(|rows| !rows.is_empty())
    {
        return Err("native final snapshot contains unsupported tool economics");
    }
    for step in snapshot.steps {
        let content = match step {
            TextStep::ModelOutput { content } | TextStep::UserInput { content } => content,
            TextStep::Thought { summary, .. } => summary.unwrap_or_default(),
        };
        for block in content {
            if block.kind != "text" || block.annotations.is_some_and(|rows| !rows.is_empty()) {
                return Err("native final snapshot contains unsupported content economics");
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextSnapshot {
    #[serde(rename = "id")]
    _id: String,
    #[serde(rename = "model")]
    _model: Option<String>,
    #[serde(rename = "object")]
    _object: Option<String>,
    #[serde(rename = "created")]
    _created: Option<String>,
    #[serde(rename = "updated")]
    _updated: Option<String>,
    #[serde(rename = "previous_interaction_id")]
    _previous_interaction_id: Option<String>,
    #[serde(rename = "service_tier")]
    _service_tier: Option<String>,
    #[serde(rename = "output_text")]
    _output_text: Option<String>,
    #[serde(rename = "error")]
    _error: Option<serde::de::IgnoredAny>,
    status: String,
    steps: Vec<TextStep>,
    usage: TextUsage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextUsage {
    #[serde(rename = "total_input_tokens")]
    _total_input_tokens: busbar_plugin_sdk::count::Count,
    #[serde(rename = "total_cached_tokens")]
    _total_cached_tokens: busbar_plugin_sdk::count::Count,
    #[serde(rename = "total_output_tokens")]
    _total_output_tokens: busbar_plugin_sdk::count::Count,
    #[serde(rename = "total_thought_tokens")]
    _total_thought_tokens: busbar_plugin_sdk::count::Count,
    total_tool_use_tokens: busbar_plugin_sdk::count::Count,
    #[serde(rename = "total_tokens")]
    _total_tokens: Option<busbar_plugin_sdk::count::Count>,
    #[serde(rename = "initial_input_tokens")]
    _initial_input_tokens: Option<busbar_plugin_sdk::count::Count>,
    // The authoritative usage adapter validates these partitions and rejects any
    // nonzero non-text component. This shape check does not replace normalization.
    #[serde(rename = "input_tokens_by_modality")]
    _input_tokens_by_modality: Option<serde::de::IgnoredAny>,
    #[serde(rename = "cached_tokens_by_modality")]
    _cached_tokens_by_modality: Option<serde::de::IgnoredAny>,
    #[serde(rename = "output_tokens_by_modality")]
    _output_tokens_by_modality: Option<serde::de::IgnoredAny>,
    #[serde(rename = "tool_use_tokens_by_modality")]
    _tool_use_tokens_by_modality: Option<serde::de::IgnoredAny>,
    grounding_tool_count: Option<Vec<serde::de::IgnoredAny>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum TextStep {
    ModelOutput {
        content: Vec<TextContent>,
    },
    UserInput {
        content: Vec<TextContent>,
    },
    Thought {
        summary: Option<Vec<TextContent>>,
        #[serde(rename = "signature")]
        _signature: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextContent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "text")]
    _text: String,
    annotations: Option<Vec<serde::de::IgnoredAny>>,
}
