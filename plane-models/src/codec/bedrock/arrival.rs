use crate::codec::ir::arrival::{percent_decode, ModelSource, PathError, PathModel};
pub(crate) fn model_source(path: &str, body: &[u8]) -> Result<ModelSource, PathError> {
    let rh = super::DECL.handler;
    let model = rh
        .and_then(|rh| rh.path_model(path))
        .map(percent_decode)
        .unwrap_or_default();
    let suffix = path.rsplit_once('/').map(|(_, suffix)| suffix);
    match suffix {
        Some(suffix @ ("converse" | "converse-stream")) => {
            let operation = rh
                .and_then(|rh| rh.resolve_operation(&format!("/model/{model}/{suffix}"), body))
                .ok_or(PathError::Unsupported)?;
            Ok(ModelSource::Path {
                model,
                operation,
                facts: PathModel {
                    stream: suffix == "converse-stream",
                    json_array: false,
                    model_not_found_version: None,
                },
            })
        }
        Some("invoke") => {
            rh.and_then(|rh| rh.resolve_operation(path, body)).ok_or(PathError::InvalidInvoke(
                "InvokeModel body is not a supported operation (expected inputText or textToImageParams)."
            ))?;
            Ok(ModelSource::BodyWithHint(model))
        }
        _ => Err(PathError::NoResource),
    }
}
