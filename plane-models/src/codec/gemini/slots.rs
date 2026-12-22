//! The Gemini spelling of the typed IR request slots: hosted tools, `labels`, `allowedFunctionNames`,
//! `responseModalities`, and the slots Gemini has no form for (dropped with a warn and reported).

use super::{
    FIELD_ALLOWED_FUNCTION_NAMES, FIELD_FUNCTION_CALLING_CONFIG, FIELD_FUNCTION_DECLARATIONS,
    FIELD_RESPONSE_MODALITIES, GEMINI_ANY, GEMINI_AUTO, GEMINI_VALIDATED,
};
use crate::codec::ir::{IrHostedTool, IrModality, IrTool, IrWebFetch, IrWebSearch};
use crate::codec::keys;
use crate::codec::wire::{Obj, Raw, Scratch};

/// Gemini's hosted-tool keys that have a neutral IR kind (IR-11).
const GEMINI_GOOGLE_SEARCH: &str = "googleSearch";
const GEMINI_CODE_EXECUTION: &str = "codeExecution";
const GEMINI_URL_CONTEXT: &str = "urlContext";

/// Whether `value` is an object holding at least one member.
fn object_filled(value: Raw<'_>) -> bool {
    value.is_object()
        && crate::codec::wire::Canon::from_canonical(value.bytes())
            .members()
            .next()
            .is_some()
}

/// The tool entries Gemini carries beside `functionDeclarations` in one `tools[]` entry (GEM-10). A
/// kind with a neutral form (`googleSearch` to WebSearch, `codeExecution` to CodeExecution,
/// `urlContext` to WebFetch) goes into the typed hosted-tool slot, which crosses the seam (IR-11); a
/// sub-config with no neutral member (e.g. `googleSearch.timeRangeFilter`) is dropped with a warn and
/// the tool kept. Any other key (`googleSearchRetrieval`, `fileSearch`, ...) stays a raw hosted
/// [`IrTool`], dropped by name on a cross-protocol hop. Members in name order (the last of a repeated
/// name), as the shared tree held them; pushed onto `typed` and `raw_tools`. `warned`: whether this
/// request already logged a raw hosted tool (a caller's thousandth writes no thousandth line).
pub(super) fn read_gemini_hosted_tools(
    tool_val: Raw<'_>,
    scratch: &mut Scratch,
    typed: &mut Vec<IrHostedTool>,
    raw_tools: &mut Vec<IrTool>,
    warned: &mut bool,
) {
    tool_val.each_member(scratch, |k, v, scratch| {
        let kind = if k.is(FIELD_FUNCTION_DECLARATIONS) {
            return true;
        } else if k.is(GEMINI_GOOGLE_SEARCH) {
            Some((
                IrHostedTool::WebSearch(IrWebSearch::default()),
                "tools[].googleSearch",
            ))
        } else if k.is(GEMINI_CODE_EXECUTION) {
            Some((IrHostedTool::CodeExecution, "tools[].codeExecution"))
        } else if k.is(GEMINI_URL_CONTEXT) {
            Some((
                IrHostedTool::WebFetch(IrWebFetch::default()),
                "tools[].urlContext",
            ))
        } else {
            None
        };
        let name = k.plain().unwrap_or_default();
        match kind {
            Some((hosted, path)) => {
                if object_filled(v) {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::wire(path),
                        &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                        [hosted_tool = %name,],
                        "dropping Gemini hosted tool options with no neutral IR representation"
                    );
                }
                typed.push(hosted);
            }
            None => {
                if !*warned {
                    *warned = true;
                    crate::codec::plane_warn!(
                        hosted_tool = %name,
                        "gemini hosted tool read as a raw hosted IR tool: no neutral hosted-tool \
                         kind exists for it, so a cross-protocol hop drops it (further ones in \
                         this request are not logged)"
                    );
                }
                // `{key: value}`, the one-member object the raw hosted slot keeps.
                let mut text = core::mem::take(&mut scratch.text);
                text.clear();
                text.push(b'{');
                text.extend_from_slice(k.bytes());
                text.push(b':');
                text.extend_from_slice(v.bytes());
                text.push(b'}');
                let hosted = crate::codec::json::RawJson::capture_text(&text, scratch)
                    .map(crate::codec::ir::IrJson::from_raw);
                scratch.text = text;
                raw_tools.push(IrTool {
                    name: String::new(),
                    description: None,
                    input_schema: crate::codec::json::RawJson::null(),
                    cache_control: None,
                    hosted,
                    strict: None,
                });
            }
        }
        true
    });
}

/// The key of the Gemini `tools[]` entry (`{key: {}}`) an IR hosted tool is written as (IR-11);
/// `None` for one Gemini has no form for.
pub(super) fn gemini_hosted_tool_key(tool: &IrHostedTool) -> Option<&'static str> {
    match tool {
        IrHostedTool::Custom(_) => None,
        IrHostedTool::WebSearch(_) => Some(GEMINI_GOOGLE_SEARCH),
        IrHostedTool::CodeExecution => Some(GEMINI_CODE_EXECUTION),
        IrHostedTool::WebFetch(_) => Some(GEMINI_URL_CONTEXT),
    }
}

/// Note what writing the IR hosted tools loses (IR-11): Gemini's three hosted tools take no neutral
/// parameter, so a source parameter (Anthropic `max_uses`/`allowed_domains`/`blocked_domains`/
/// `user_location`, Responses `search_context_size`) is dropped with a warn and the tool kept; a
/// custom tool is dropped. Whether any tool is written ([`gemini_hosted_tool_key`]).
pub(super) fn note_gemini_hosted_tool_drops(hosted: &[IrHostedTool]) -> bool {
    let mut any = false;
    for tool in hosted {
        let params_set = match tool {
            IrHostedTool::Custom(_) => {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOLS,
                    &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                    [hosted_tool = tool.kind_str(),],
                    "dropping an OpenAI custom tool on Gemini egress: Gemini has no free-text \
                     / grammar tool (lossy-by-target)"
                );
                continue;
            }
            IrHostedTool::WebSearch(search) => {
                search.max_uses.is_some()
                    || !search.allowed_domains.is_empty()
                    || !search.blocked_domains.is_empty()
                    || search.user_location.is_some()
                    || search.search_context_size.is_some()
            }
            IrHostedTool::CodeExecution => false,
            IrHostedTool::WebFetch(wf) => {
                wf.max_uses.is_some()
                    || !wf.allowed_domains.is_empty()
                    || !wf.blocked_domains.is_empty()
            }
        };
        let Some(key) = gemini_hosted_tool_key(tool) else {
            continue;
        };
        any = true;
        if params_set {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOOLS,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [hosted_tool = tool.kind_str(),],
                "dropping hosted-tool parameters on Gemini egress: {key} takes none of them; \
                 the tool is kept"
            );
        }
    }
    any
}

/// Gemini `labels` to the IR caller-metadata map (IR-03), in key order. Read only as an object of
/// string values (the only shape Gemini accepts); anything else stays raw in `extra` and maps to nothing.
pub(super) fn read_gemini_labels(
    labels: Option<Raw<'_>>,
    scratch: &mut Scratch,
) -> Option<Vec<(String, String)>> {
    let labels = labels.filter(|labels| labels.is_object())?;
    let mut read = Vec::new();
    let all_strings = labels.each_member(scratch, |key, value, _| match value.str() {
        Some(value) => {
            read.push((key.decode(), value.decode()));
            true
        }
        None => false,
    });
    all_strings.then_some(read)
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

/// The IR caller-metadata entries written as Gemini `labels`: their indices, at most Gemini's 64.
pub(super) struct GeminiLabels {
    picked: [usize; GEMINI_MAX_LABELS],
    len: usize,
}

/// The IR caller-metadata map to Gemini `labels` (IR-03). An entry breaking Gemini's label syntax (an
/// upper-case key, a space in a value) would 400 the request, so that entry is dropped with a warn
/// and the rest kept (the first of a repeated key), up to Gemini's cap of 64.
pub(super) fn pick_gemini_labels(metadata: &[(String, String)]) -> GeminiLabels {
    let mut labels = GeminiLabels {
        picked: [0; GEMINI_MAX_LABELS],
        len: 0,
    };
    let mut dropped = 0usize;
    for (index, (k, v)) in metadata.iter().enumerate() {
        let taken = labels
            .picked
            .get(..labels.len)
            .unwrap_or_default()
            .iter()
            .any(|&i| metadata.get(i).is_some_and(|(key, _)| key == k));
        let slot = labels.picked.get_mut(labels.len);
        match slot {
            Some(slot) if gemini_label_ok(k, v) && !taken => {
                *slot = index;
                labels.len += 1;
            }
            _ => dropped += 1,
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
    labels
}

/// The picked labels as one object, members in key order.
pub(super) fn write_gemini_labels(
    metadata: &[(String, String)],
    labels: &GeminiLabels,
    out: &mut Vec<u8>,
) {
    let picked = labels.picked.get(..labels.len).unwrap_or_default();
    let mut obj = Obj::open(out);
    let mut last: Option<&str> = None;
    for _ in picked {
        let next = picked
            .iter()
            .filter_map(|&i| metadata.get(i))
            .filter(|(key, _)| last.is_none_or(|last| key.as_str() > last))
            .min_by(|a, b| a.0.cmp(&b.0));
        let Some((key, value)) = next else {
            break;
        };
        obj.str(key, value);
        last = Some(key);
    }
    obj.close();
}

/// `toolConfig.functionCallingConfig.allowedFunctionNames` to the IR tool subset (IR-10), written
/// into `out` (the IR's slot). Read when it is a real restriction single-tool `tool_choice` cannot
/// say: mode `ANY` with more than one name (`tool_choice` Required), or mode `AUTO` with any names
/// (Auto).
pub(super) fn read_gemini_allowed_tools(
    tool_config: Option<Raw<'_>>,
    out: &mut Option<Vec<String>>,
) {
    if let Some((listed, named)) = restricting_names(tool_config) {
        let names = out.insert(Vec::with_capacity(named));
        for name in listed.elems().filter_map(Raw::str) {
            names.push(name.decode());
        }
    }
}

/// The `allowedFunctionNames` list when it is a real restriction ([`read_gemini_allowed_tools`]),
/// with how many names it holds.
fn restricting_names(tool_config: Option<Raw<'_>>) -> Option<(Raw<'_>, usize)> {
    let fcc = tool_config?.member(FIELD_FUNCTION_CALLING_CONFIG)?;
    let mode = fcc.member(keys::MODE).and_then(Raw::str)?;
    let listed = fcc
        .member(FIELD_ALLOWED_FUNCTION_NAMES)
        .filter(|listed| listed.is_array())?;
    let named = listed.elems().filter(|n| n.is_string()).count();
    let restricts = if mode.eq_ignore_ascii_case(GEMINI_ANY) {
        named > 1
    } else if mode.eq_ignore_ascii_case(GEMINI_AUTO) {
        named > 0
    } else {
        false
    };
    restricts.then_some((listed, named))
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
                .and_then(|mode| mode.as_str())
                .is_some_and(|mode| mode.eq_ignore_ascii_case(GEMINI_VALIDATED))
        })
    else {
        return Ok(());
    };
    // The VALIDATED subset is read straight into the IR's slot: each entry must name a declared
    // function, else the list is refused; a refused or empty list leaves the slot unset. A repeated
    // name is kept once, so the list is never longer than the declared tools.
    let invalid_subset = || {
        crate::codec::cells::CodecError::Malformed(
            "toolConfig.functionCallingConfig.allowedFunctionNames must be an array of declared function names".into(),
        )
    };
    let mut declared: foldhash::HashSet<&str> = foldhash::HashSet::default();
    for tool in req.tools.iter().filter(|tool| tool.hosted.is_none()) {
        declared.insert(tool.name.as_str());
    }
    let mut listed: foldhash::HashSet<&str> = foldhash::HashSet::default();
    let subset = req.allowed_tools.insert(Vec::new());
    let filled = 'subset: {
        let Some(names) = config.get(FIELD_ALLOWED_FUNCTION_NAMES) else {
            break 'subset Ok(());
        };
        let Some(names) = names.as_array() else {
            break 'subset Err(invalid_subset());
        };
        for name in names {
            let Some(name) = name
                .as_str()
                .filter(|name| !name.is_empty() && declared.contains(name))
            else {
                break 'subset Err(invalid_subset());
            };
            if !listed.insert(name) {
                continue;
            }
            // The name is written into the slot's own new entry.
            subset.push(String::with_capacity(name.len()));
            if let Some(entry) = subset.last_mut() {
                entry.push_str(name);
            }
        }
        Ok(())
    };
    if filled.is_err() || req.allowed_tools.as_ref().is_some_and(Vec::is_empty) {
        req.allowed_tools = None;
    }
    filled?;

    req.tool_choice = Some(crate::codec::ir::IrToolChoice::Auto);
    crate::codec::drops::note(crate::codec::drops::Dropped::new(
        "toolConfig.functionCallingConfig.mode",
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        "Gemini VALIDATED uses constrained decoding, which the target dialect cannot guarantee.",
    ));
    Ok(())
}

/// `generationConfig.responseModalities` → the IR output modalities (IR-19). An unknown word is
/// dropped with a warn. Written into `out` (the IR's slot), left `None` when the field is absent or
/// nothing in it is known.
pub(super) fn read_gemini_response_modalities(
    gen_config: Option<Raw<'_>>,
    out: &mut Option<Vec<IrModality>>,
) {
    let Some(arr) = gen_config
        .and_then(|gc| gc.member(FIELD_RESPONSE_MODALITIES))
        .filter(|arr| arr.is_array())
    else {
        return;
    };
    let words = out.insert(Vec::new());
    for word in arr.elems() {
        match word
            .str()
            .and_then(|word| super::short_text(word, IrModality::parse))
            .flatten()
        {
            Some(m) => words.push(m),
            None => crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("generationConfig.responseModalities[]"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [modality = ?word,],
                "gemini responseModalities entry has no IR modality; not carried"
            ),
        }
    }
    if words.is_empty() {
        *out = None;
    }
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
