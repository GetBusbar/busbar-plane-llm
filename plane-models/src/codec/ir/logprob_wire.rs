// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The per-token logprob wire object two dialects speak alike: `{content: [{token, logprob, bytes,
//! top_logprobs[]}], refusal}` on a Chat choice, whose `content` entries are also the `LogProb`
//! entries a Responses `output_text` part carries.

use crate::codec::ir::{IrTokenLogprob, IrTopLogprob};
use crate::codec::keys;
use crate::codec::wire::{DynJson, Json, Kind};

fn malformed(field: &'static str) {
    crate::codec::drops::writer_drop!(
        crate::codec::drops::LOGPROBS,
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        [field,],
        "dropping malformed logprob entry: {field} cannot be represented without changing its data"
    );
}

/// The logprobs ask toward a far end whose dialect has no form for it: dropped, warned and audited
/// as a control the far end cannot express (`egress.control_unrepresentable`), never silently.
/// Anthropic and Bedrock model neither `logprobs` nor `top_logprobs`; Cohere's `logprobs` switch is
/// carried (`carries_logprobs`) but it has no count of alternatives per token.
pub(crate) fn drop_unrepresentable_ask(
    req: &crate::codec::ir::IrRequest,
    dialect: &str,
    carries_logprobs: bool,
) {
    if !carries_logprobs && req.logprobs == Some(true) {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::LOGPROBS,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping logprobs on {dialect} egress: the dialect has no per-token log-probability ask"
        );
    }
    if let Some(top_logprobs) = req.top_logprobs {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::TOP_LOGPROBS,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [top_logprobs,],
            "dropping top_logprobs on {dialect} egress: the dialect has no count of alternative tokens"
        );
    }
}

#[inline(never)]
fn read_bytes_dyn(entry: &dyn DynJson<'_>) -> Result<(Option<Vec<u8>>, bool), ()> {
    let mut out = Ok((None, false));
    entry.with_member(keys::BYTES, &mut |value| {
        out = match value.kind() {
            Kind::Null => Ok((None, true)),
            Kind::Array => {
                let mut bytes = Vec::new();
                let mut ok = true;
                value.for_each_elem_while(&mut |byte| match byte
                    .as_u64()
                    .and_then(|b| u8::try_from(b).ok())
                {
                    Some(b) => {
                        bytes.push(b);
                        true
                    }
                    None => {
                        ok = false;
                        false
                    }
                });
                if ok {
                    Ok((Some(bytes), false))
                } else {
                    Err(())
                }
            }
            _ => Err(()),
        };
    });
    out
}

#[inline(never)]
fn read_entry_dyn<'a>(entry: &dyn DynJson<'a>) -> Option<IrTopLogprob> {
    let mut token = None;
    entry.with_member(keys::TOKEN, &mut |v| {
        token = v.text();
    });
    let mut logprob = None;
    entry.with_member(keys::LOGPROB, &mut |v| {
        logprob = v.as_f64();
    });
    let parsed = token.zip(logprob).and_then(|(token, logprob)| {
        read_bytes_dyn(entry)
            .ok()
            .map(|(bytes, bytes_null)| IrTopLogprob {
                token: token.into_owned(),
                logprob,
                bytes,
                bytes_null,
            })
    });
    if parsed.is_none() {
        malformed("token/logprob/bytes");
    }
    parsed
}

/// OpenAI's `logprobs` object to neutral IR entries. Byte vectors are all-or-nothing: filtering an
/// invalid cell would change the token's byte sequence. Read in place from a span or a tree alike
/// ([`Json`]).
pub fn read_token_logprobs<'a, J: Json<'a>>(v: Option<J>) -> Vec<IrTokenLogprob> {
    read_logprob_content(v.and_then(|logprobs| logprobs.member(keys::CONTENT)))
}

/// The `content` array of a `logprobs` object (a Responses part's `logprobs` array is this array
/// itself) to neutral IR entries, as [`read_token_logprobs`].
pub fn read_logprob_content<'a, J: Json<'a>>(content: Option<J>) -> Vec<IrTokenLogprob> {
    read_logprob_content_dyn(content.as_ref().map(|c| c as &dyn DynJson<'a>))
}

#[inline(never)]
fn read_logprob_content_dyn(content: Option<&dyn DynJson<'_>>) -> Vec<IrTokenLogprob> {
    let content = match content {
        None => return Vec::new(),
        Some(content) if content.kind() == Kind::Null => return Vec::new(),
        Some(content) if content.kind() == Kind::Array => content,
        Some(_) => {
            malformed("content");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    content.for_each_elem_while(&mut |entry| {
        if let Some(chosen) = read_entry_dyn(entry) {
            let mut top = Vec::new();
            entry.with_member(keys::TOP_LOGPROBS, &mut |list| match list.kind() {
                Kind::Null => {}
                Kind::Array => {
                    list.for_each_elem_while(&mut |alt| {
                        if let Some(alt_entry) = read_entry_dyn(alt) {
                            top.push(alt_entry);
                        }
                        true
                    });
                }
                _ => malformed("top_logprobs"),
            });
            out.push(IrTokenLogprob {
                token: chosen.token,
                logprob: chosen.logprob,
                bytes: chosen.bytes,
                bytes_null: chosen.bytes_null,
                top,
            });
        }
        true
    });
    out
}

/// Neutral IR logprobs to OpenAI's `logprobs` object. `bytes` is synthesized from the token's UTF-8
/// when the source protocol (Gemini) carries none; an explicit null stays null.
#[cfg(test)]
pub fn write_token_logprobs(lps: &[IrTokenLogprob]) -> serde_json::Value {
    let content: Vec<serde_json::Value> = lps
        .iter()
        .map(|lp| {
            let bytes = write_bytes(&lp.token, lp.bytes.as_deref(), lp.bytes_null);
            let top: Vec<serde_json::Value> = lp
                .top
                .iter()
                .map(|t| {
                    let b = write_bytes(&t.token, t.bytes.as_deref(), t.bytes_null);
                    serde_json::json!({(keys::TOKEN): t.token, (keys::LOGPROB): t.logprob, (keys::BYTES): b})
                })
                .collect();
            serde_json::json!({
                (keys::TOKEN): lp.token,
                (keys::LOGPROB): lp.logprob,
                (keys::BYTES): bytes,
                (keys::TOP_LOGPROBS): top
            })
        })
        .collect();

    serde_json::json!({ (keys::CONTENT): content, (keys::REFUSAL): serde_json::Value::Null })
}

#[cfg(test)]
fn write_bytes(token: &str, bytes: Option<&[u8]>, bytes_null: bool) -> serde_json::Value {
    match bytes {
        Some(bytes) => serde_json::json!(bytes),
        None if bytes_null => serde_json::Value::Null,
        None => serde_json::json!(token.as_bytes()),
    }
}

/// [`write_token_logprobs`] written onto `out`, the same bytes the tree prints (members in name
/// order), with no tree built.
pub fn write_token_logprobs_into(lps: &[IrTokenLogprob], out: &mut Vec<u8>) {
    use crate::codec::wire::Obj;
    let mut logprobs = Obj::open(out);
    if let Some(mut content) = logprobs.arr(keys::CONTENT) {
        write_logprob_content_into(lps, &mut content);
        content.close();
    }
    logprobs.null(keys::REFUSAL);
    logprobs.close();
}

/// Neutral IR logprobs as `LogProb` entries (`bytes`, `logprob`, `token`, `top_logprobs`) written
/// onto `content` in member name order, with no tree built.
pub fn write_logprob_content_into(
    lps: &[IrTokenLogprob],
    content: &mut crate::codec::wire::Arr<'_>,
) {
    use crate::codec::wire::NumOut;
    for lp in lps {
        let mut entry = content.obj();
        write_bytes_into(&mut entry, &lp.token, lp.bytes.as_deref(), lp.bytes_null);
        entry.num(keys::LOGPROB, NumOut::F64(lp.logprob));
        entry.str(keys::TOKEN, &lp.token);
        if let Some(mut top) = entry.arr(keys::TOP_LOGPROBS) {
            for t in &lp.top {
                let mut alternative = top.obj();
                write_bytes_into(&mut alternative, &t.token, t.bytes.as_deref(), t.bytes_null);
                alternative.num(keys::LOGPROB, NumOut::F64(t.logprob));
                alternative.str(keys::TOKEN, &t.token);
                alternative.close();
            }
            top.close();
        }
        entry.close();
    }
}

/// Neutral IR logprobs as Responses `ResponseLogProb` entries (`logprob`, `token`, `top_logprobs`,
/// no `bytes`) written onto `list` in member name order, with no tree built.
pub fn write_event_logprobs_into(lps: &[IrTokenLogprob], list: &mut crate::codec::wire::Arr<'_>) {
    use crate::codec::wire::NumOut;
    for lp in lps {
        let mut entry = list.obj();
        entry.num(keys::LOGPROB, NumOut::F64(lp.logprob));
        entry.str(keys::TOKEN, &lp.token);
        if let Some(mut top) = entry.arr(keys::TOP_LOGPROBS) {
            for t in &lp.top {
                let mut alternative = top.obj();
                alternative.num(keys::LOGPROB, NumOut::F64(t.logprob));
                alternative.str(keys::TOKEN, &t.token);
                alternative.close();
            }
            top.close();
        }
        entry.close();
    }
}

/// The `bytes` member [`write_bytes`] makes, written onto `entry`.
fn write_bytes_into(
    entry: &mut crate::codec::wire::Obj<'_, '_>,
    token: &str,
    bytes: Option<&[u8]>,
    bytes_null: bool,
) {
    let Some(out) = entry.key(keys::BYTES) else {
        return;
    };
    let bytes = match bytes {
        Some(bytes) => bytes,
        None if bytes_null => {
            crate::codec::wire::put_null(out);
            return;
        }
        None => token.as_bytes(),
    };
    let mut list = crate::codec::wire::Arr::open(out);
    for &byte in bytes {
        list.u64(u64::from(byte));
    }
    list.close();
}
