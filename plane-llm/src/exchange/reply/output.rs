//! OUTPUT-GATE: the models plane's OUTPUT document, what an attempt ANSWERED as an output gate reads it.
//!
//! Built from the answer's IR ([`IrResponse`]), never from dialect bytes, on a same-dialect relay too
//! (the owner's IR rule): the assistant text, the refusal text and every tool call (name, arguments).
//! Only a unit whose request carried RQ_OUTPUT keeps it; every other unit builds nothing.

use serde::Serialize;

use crate::codec::ir::{IrBlock, IrResponse};

/// The name of the output document this plane states as OUTPUT (describe D_OUTPUT_CONTENT_TYPE).
pub const CONTENT_TYPE: &str = "llm.output+json";

/// The OUTPUT document, borrowed from the IR; members in key order (the plane's JSON writer orders them).
#[derive(Serialize)]
struct Document<'a, A: Serialize> {
    /// The model's refusal text, its refusal blocks in order.
    refusal: String,
    /// The assistant's answered text, its text blocks in order.
    text: String,
    /// The tool calls the model asked for, in order.
    tool_calls: Vec<ToolCall<'a, A>>,
}

/// One tool call the model asked for: its name and its arguments, as the IR read them.
#[derive(Serialize)]
struct ToolCall<'a, A: Serialize> {
    arguments: &'a A,
    name: &'a str,
}

/// The OUTPUT document of one answer:
/// `{"refusal": .., "text": .., "tool_calls": [{"arguments": .., "name": ..}]}`.
/// `None` when it cannot be serialized: the plane then states no OUTPUT, and core's output gate refuses
/// the answer (fail closed).
#[must_use]
pub fn document(ir: &IrResponse) -> Option<Vec<u8>> {
    let mut doc = Document {
        refusal: String::new(),
        text: String::new(),
        tool_calls: Vec::new(),
    };
    for block in &ir.content {
        match block {
            IrBlock::Text {
                text,
                refusal: true,
                ..
            } => doc.refusal.push_str(text),
            IrBlock::Text { text, .. } => doc.text.push_str(text),
            IrBlock::ToolUse { name, input, .. } => doc.tool_calls.push(ToolCall {
                arguments: input,
                name,
            }),
            _ => {}
        }
    }
    let mut out = Vec::new();
    crate::codec::json::legacy::write_into(&mut out, &doc);
    (!out.is_empty()).then_some(out)
}

/// The OUTPUT document of a whole chat answer relayed byte for byte within one dialect: its `body` is read
/// into the models IR by `dialect`'s reader (as an answer taken whole is), and the document is built from
/// that IR, never from the dialect's bytes. `None` when the operation has no models IR or the body does not
/// read: the plane then states no OUTPUT, and core's output gate refuses the answer (fail closed).
#[must_use]
pub fn of_body(
    host: &dyn crate::codec::cells::CodecHost,
    dialect: &str,
    operation: crate::sdk::operation::OpVerb,
    body: &[u8],
) -> Option<Vec<u8>> {
    if operation != crate::sdk::operation::OpVerb::CHAT {
        return None;
    }
    let mut value = crate::codec::json::legacy::parse::<serde_json::Value>(body).ok()?;
    if dialect == "responses" {
        crate::codec::openai_responses::tool_usage::mask_ambiguous(body, &mut value);
    }
    crate::codec::proto_codec::with_reader(dialect, |reader| {
        reader.read_response(host, &value).ok()
    })
    .flatten()
    .and_then(|ir| document(&ir))
}
