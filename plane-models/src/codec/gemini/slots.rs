//! The Gemini spelling of the typed IR request slots: hosted tools, `labels`, `allowedFunctionNames`,
//! `responseModalities`, and the slots Gemini has no form for (dropped with a warn and reported).

use super::{
    FIELD_ALLOWED_FUNCTION_NAMES, FIELD_FUNCTION_CALLING_CONFIG, FIELD_FUNCTION_DECLARATIONS,
    FIELD_RESPONSE_MODALITIES, GEMINI_ANY, GEMINI_AUTO,
};
use crate::codec::ir::{IrHostedTool, IrModality, IrTool, IrWebFetch, IrWebSearch};
use crate::codec::keys;

/// Gemini's hosted-tool keys that have a neutral IR kind (IR-11).
const GEMINI_GOOGLE_SEARCH: &str = "googleSearch";
const GEMINI_CODE_EXECUTION: &str = "codeExecution";
const GEMINI_URL_CONTEXT: &str = "urlContext";

/// The tool entries Gemini carries beside `functionDeclarations` in one `tools[]` entry (GEM-10). A
/// kind with a neutral form (`googleSearch` to WebSearch, `codeExecution` to CodeExecution,
/// `urlContext` to WebFetch) goes into the typed hosted-tool slot, which crosses the seam (IR-11); a
/// sub-config with no neutral member (e.g. `googleSearch.timeRangeFilter`) is dropped with a warn and
/// the tool kept. Any other key (`googleSearchRetrieval`, `fileSearch`, ...) stays a raw hosted
/// [`IrTool`], dropped by name on a cross-protocol hop.
pub(super) fn read_gemini_hosted_tools(
    tool_val: &serde_json::Value,
) -> (Vec<IrHostedTool>, Vec<IrTool>) {
    let mut typed = Vec::new();
    let mut raw_tools = Vec::new();
    let Some(obj) = tool_val.as_object() else {
        return (typed, raw_tools);
    };
    for (k, v) in obj {
        let kind = match k.as_str() {
            FIELD_FUNCTION_DECLARATIONS => continue,
            GEMINI_GOOGLE_SEARCH => Some(IrHostedTool::WebSearch(IrWebSearch::default())),
            GEMINI_CODE_EXECUTION => Some(IrHostedTool::CodeExecution),
            GEMINI_URL_CONTEXT => Some(IrHostedTool::WebFetch(IrWebFetch::default())),
            _ => None,
        };
        match kind {
            Some(hosted) => {
                if v.as_object().is_some_and(|m| !m.is_empty()) {
                    let path = match k.as_str() {
                        GEMINI_GOOGLE_SEARCH => "tools[].googleSearch",
                        GEMINI_CODE_EXECUTION => "tools[].codeExecution",
                        _ => "tools[].urlContext",
                    };
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::wire(path),
                        &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                        [hosted_tool = %k,],
                        "gemini hosted tool config has no neutral IR member; the tool crosses the \
                         seam without it"
                    );
                }
                typed.push(hosted);
            }
            None => {
                tracing::warn!(
                    hosted_tool = %k,
                    "gemini hosted tool read as a raw hosted IR tool: no neutral hosted-tool kind \
                     exists for it, so a cross-protocol hop drops it"
                );
                let mut raw = serde_json::Map::new();
                raw.insert(k.clone(), v.clone());
                raw_tools.push(IrTool {
                    name: String::new(),
                    description: None,
                    input_schema: serde_json::Value::Null,
                    cache_control: None,
                    hosted: Some(serde_json::Value::Object(raw)),
                    strict: None,
                });
            }
        }
    }
    (typed, raw_tools)
}

/// The key of one Gemini `tools[]` entry (`{key: {}}`) per IR hosted tool (IR-11). Gemini's three hosted tools take no neutral
/// parameter, so a source parameter (Anthropic `max_uses`/`allowed_domains`/`blocked_domains`/
/// `user_location`, Responses `search_context_size`) is dropped with a warn and the tool kept.
pub(super) fn write_gemini_hosted_tools(hosted: &[IrHostedTool]) -> Vec<&'static str> {
    hosted
        .iter()
        .filter_map(|tool| {
            let (key, params_set) = match tool {
                IrHostedTool::Custom(_) => {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::TOOLS,
                        &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                        [hosted_tool = tool.kind_str(),],
                        "dropping an OpenAI custom tool on Gemini egress: Gemini has no free-text \
                         / grammar tool (lossy-by-target)"
                    );
                    return None;
                }
                IrHostedTool::WebSearch(search) => (
                    GEMINI_GOOGLE_SEARCH,
                    search.max_uses.is_some()
                        || !search.allowed_domains.is_empty()
                        || !search.blocked_domains.is_empty()
                        || search.user_location.is_some()
                        || search.search_context_size.is_some(),
                ),
                IrHostedTool::CodeExecution => (GEMINI_CODE_EXECUTION, false),
                IrHostedTool::WebFetch(wf) => (
                    GEMINI_URL_CONTEXT,
                    wf.max_uses.is_some()
                        || !wf.allowed_domains.is_empty()
                        || !wf.blocked_domains.is_empty(),
                ),
            };
            if params_set {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOLS,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [hosted_tool = tool.kind_str(),],
                    "dropping hosted-tool parameters on Gemini egress: {key} takes none of them; \
                     the tool is kept"
                );
            }
            Some(key)
        })
        .collect()
}

/// Gemini `labels` to the IR caller-metadata map (IR-03), in key order. Read only as an object of
/// string values (the only shape Gemini accepts); anything else stays raw in `extra` and maps to nothing.
pub(super) fn read_gemini_labels(
    labels: Option<&serde_json::Value>,
) -> Option<Vec<(String, String)>> {
    let obj = labels?.as_object()?;
    obj.iter()
        .map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

/// Google Cloud label limits: at most 64 labels; a key is 1-63 characters, a value 0-63.
const GEMINI_MAX_LABELS: usize = 64;
const GEMINI_LABEL_MAX_CHARS: usize = 63;

/// A label key/value character: lowercase letter, digit, `_` or `-`; international characters are
/// allowed but never an upper-case letter.
fn gemini_label_char_ok(c: char) -> bool {
    c.is_ascii_lowercase()
        || c.is_ascii_digit()
        || c == '_'
        || c == '-'
        || (!c.is_ascii() && c.is_alphanumeric() && !c.is_uppercase())
}

/// Whether one metadata entry is a valid Gemini label: the key starts with a lowercase letter (or
/// an international one), both stay inside the character set and the 63-character limit.
fn gemini_label_ok(key: &str, value: &str) -> bool {
    let key_len = key.chars().count();
    let starts_ok = key.chars().next().is_some_and(|c| {
        c.is_ascii_lowercase() || (!c.is_ascii() && c.is_alphabetic() && !c.is_uppercase())
    });
    starts_ok
        && key_len <= GEMINI_LABEL_MAX_CHARS
        && key.chars().all(gemini_label_char_ok)
        && value.chars().count() <= GEMINI_LABEL_MAX_CHARS
        && value.chars().all(gemini_label_char_ok)
}

/// The IR caller-metadata map to Gemini `labels` (IR-03). An entry breaking Gemini's label syntax (an
/// upper-case key, a space in a value) would 400 the request, so that entry is dropped with a warn
/// and the rest kept, up to Gemini's cap of 64.
pub(super) fn write_gemini_labels(metadata: &[(String, String)]) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    let mut dropped = 0usize;
    for (k, v) in metadata {
        if out.len() < GEMINI_MAX_LABELS && gemini_label_ok(k, v) && !out.contains_key(k) {
            out.insert(k.clone(), serde_json::Value::String(v.clone()));
        } else {
            dropped += 1;
        }
    }
    if dropped > 0 {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::METADATA,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [dropped,],
            "dropping metadata entries on Gemini egress: labels allow at most 64 entries of \
             lowercase letters, digits, '_' and '-' (a key starting with a letter), 63 characters each"
        );
    }
    serde_json::Value::Object(out)
}

/// `toolConfig.functionCallingConfig.allowedFunctionNames` to the IR tool subset (IR-10). Read when it
/// is a real restriction single-tool `tool_choice` cannot say: mode `ANY` with more than one name
/// (`tool_choice` Required), or mode `AUTO` with any names (Auto).
pub(super) fn read_gemini_allowed_tools(
    tool_config: Option<&serde_json::Value>,
) -> Option<Vec<String>> {
    let fcc = tool_config?.get(FIELD_FUNCTION_CALLING_CONFIG)?;
    let mode = fcc.get(keys::MODE).and_then(|m| m.as_str())?;
    let listed = fcc.get(FIELD_ALLOWED_FUNCTION_NAMES)?.as_array()?;
    let named = listed.iter().filter(|n| n.is_string()).count();
    let restricts = if mode.eq_ignore_ascii_case(GEMINI_ANY) {
        named > 1
    } else if mode.eq_ignore_ascii_case(GEMINI_AUTO) {
        named > 0
    } else {
        false
    };
    if !restricts {
        return None;
    }
    Some(
        listed
            .iter()
            .filter_map(|n| n.as_str().map(str::to_string))
            .collect(),
    )
}

/// Project Gemini's native selector only on the cross-protocol path, while its raw config is
/// still available. Native writes use the raw selector, unless a typed selector superseded it.
pub(crate) fn prepare_validated_tool_choice(
    req: &mut crate::codec::ir::IrRequest,
) -> Result<(), crate::codec::cells::CodecError> {
    if req.tool_choice.is_some() || req.allowed_tools.is_some() {
        return Ok(());
    }
    let Some(config) = req
        .extra
        .get(keys::TOOL_CONFIG)
        .and_then(|value| value.get(FIELD_FUNCTION_CALLING_CONFIG))
        .filter(|config| {
            config
                .get(keys::MODE)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|mode| mode.eq_ignore_ascii_case(GEMINI_VALIDATED))
        })
    else {
        return Ok(());
    };

    let mut subset = Vec::new();
    if let Some(names) = config.get(FIELD_ALLOWED_FUNCTION_NAMES) {
        let invalid_subset = || {
            crate::codec::cells::CodecError::Malformed(
                "toolConfig.functionCallingConfig.allowedFunctionNames must be an array of declared function names".into(),
            )
        };
        for name in names.as_array().ok_or_else(invalid_subset)? {
            let name = name
                .as_str()
                .filter(|name| {
                    !name.is_empty()
                        && req
                            .tools
                            .iter()
                            .any(|tool| tool.hosted.is_none() && tool.name == *name)
                })
                .ok_or_else(invalid_subset)?;
            subset.push(String::from(name));
        }
    }

    req.tool_choice = Some(crate::codec::ir::IrToolChoice::Auto);
    req.allowed_tools = (!subset.is_empty()).then_some(subset);
    crate::codec::drops::note(crate::codec::drops::Dropped::new(
        "toolConfig.functionCallingConfig.mode",
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        "Gemini VALIDATED uses constrained decoding, which the target dialect cannot guarantee.",
    ));
    Ok(())
}

/// `generationConfig.responseModalities` → the IR output modalities (IR-19). An unknown word is
/// dropped with a warn; `None` when the field is absent or nothing in it is known.
pub(super) fn read_gemini_response_modalities(
    gen_config: Option<&serde_json::Value>,
) -> Option<Vec<IrModality>> {
    let arr = gen_config?.get(FIELD_RESPONSE_MODALITIES)?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for word in arr {
        match word.as_str().and_then(IrModality::parse) {
            Some(m) => out.push(m),
            None => crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("generationConfig.responseModalities[]"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [modality = %word,],
                "gemini responseModalities entry has no IR modality; not carried"
            ),
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The IR output modalities in Gemini's upper-case spelling (IR-19).
pub(super) fn write_gemini_response_modalities(out: &mut Vec<u8>, modalities: &[IrModality]) {
    let mut list = crate::codec::wire::Arr::open(out);
    for modality in modalities {
        // The neutral words are lower-case ASCII letters: upper-cased in place, nothing to escape.
        let item = list.item();
        item.push(b'"');
        item.extend(modality.as_str().bytes().map(|b| b.to_ascii_uppercase()));
        item.push(b'"');
    }
    list.close();
}

/// Whether a Gemini model accepts `thinkingBudget: 0` (reasoning off, IR-09). Only the
/// gemini-2.5-flash family (flash and flash-lite, any version or preview suffix) can stop thinking;
/// gemini-2.5-pro rejects a budget under 128 and the Gemini 3 models cannot switch it off.
pub(super) fn gemini_model_accepts_thinking_off(model: &str) -> bool {
    let name = model.rsplit('/').next().unwrap_or(model);
    name.starts_with("gemini-2.5-flash")
}
