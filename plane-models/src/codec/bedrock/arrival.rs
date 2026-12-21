// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

use crate::codec::ir::arrival::{ModelSource, PathError, PathModel};

/// `%XX` decoding of the path's model segment straight into the model the arrival owns (a
/// malformed escape is left as it was; invalid UTF-8 a valid escape produces is U+FFFD), with no
/// intermediate copy.
fn decode_model_into(segment: &str, model: &mut String) {
    model.push_str(&percent_encoding::percent_decode_str(segment).decode_utf8_lossy());
}

pub(crate) fn model_source(path: &str, body: &[u8]) -> Result<ModelSource, PathError> {
    let rh = super::DECL.handler;
    let segment = rh.and_then(|rh| rh.path_model(path));
    let suffix = path.rsplit_once('/').map(|(_, suffix)| suffix);
    match suffix {
        Some(suffix @ ("converse" | "converse-stream")) => {
            let operation = rh
                .and_then(|rh| rh.resolve_operation(path, body))
                .ok_or(PathError::Unsupported)?;
            let mut source = ModelSource::Path {
                model: String::new(),
                operation,
                facts: PathModel {
                    stream: suffix == "converse-stream",
                    json_array: false,
                    model_not_found_version: None,
                },
            };
            if let (ModelSource::Path { model, .. }, Some(segment)) = (&mut source, segment) {
                decode_model_into(segment, model);
            }
            Ok(source)
        }
        Some("invoke") => {
            let invalid = || {
                PathError::InvalidInvoke("InvokeModel body is not a supported operation (expected inputText or textToImageParams).")
            };
            let segment = segment.ok_or_else(invalid)?;
            let parsed = crate::codec::ir::IrJson::parse(body).ok_or(PathError::BodyParse)?;
            let operation = parsed
                .tree()
                .as_object()
                .and_then(|fields| {
                    super::handler::invoke_operation(
                        super::handler::INVOKE_MEMBERS.map(|name| fields.contains_key(name)),
                    )
                })
                .ok_or_else(invalid)?;
            let mut source = ModelSource::ParsedBody {
                model: String::new(),
                operation,
                parsed,
            };
            if let ModelSource::ParsedBody { model, .. } = &mut source {
                decode_model_into(segment, model);
            }
            Ok(source)
        }
        _ => Err(PathError::NoResource),
    }
}
