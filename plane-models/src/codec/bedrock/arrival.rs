use crate::codec::ir::arrival::{percent_decode, ModelSource, PathError, PathModel};
pub(crate) fn model_source(path: &str, body: &[u8]) -> Result<ModelSource, PathError> {
    let rh = super::DECL.handler;
    let model = rh.and_then(|rh| rh.path_model(path)).map(percent_decode);
    let suffix = path.rsplit_once('/').map(|(_, suffix)| suffix);
    match suffix {
        Some(suffix @ ("converse" | "converse-stream")) => {
            let operation = rh
                .and_then(|rh| rh.resolve_operation(path, body))
                .ok_or(PathError::Unsupported)?;
            Ok(ModelSource::Path {
                model: model.unwrap_or_default(),
                operation,
                facts: PathModel {
                    stream: suffix == "converse-stream",
                    json_array: false,
                    model_not_found_version: None,
                },
            })
        }
        Some("invoke") => {
            let invalid = || {
                PathError::InvalidInvoke("InvokeModel body is not a supported operation (expected inputText or textToImageParams).")
            };
            let model = model.ok_or_else(invalid)?;
            let parsed: serde_json::Value =
                crate::codec::json::legacy::parse(body).map_err(|_| PathError::BodyParse)?;
            let operation = parsed
                .as_object()
                .and_then(|fields| {
                    super::handler::invoke_operation(
                        super::handler::INVOKE_MEMBERS.map(|name| fields.contains_key(name)),
                    )
                })
                .ok_or_else(invalid)?;
            Ok(ModelSource::ParsedBody {
                model,
                operation,
                parsed,
            })
        }
        _ => Err(PathError::NoResource),
    }
}
