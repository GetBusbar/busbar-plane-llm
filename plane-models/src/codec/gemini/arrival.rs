use super::STREAM_QUERY;
use crate::codec::ir::arrival::{percent_decode, ModelSource, PathError, PathModel};

fn query_asks_events(query: &str) -> bool {
    query
        .split('&')
        .any(|pair| pair.split_once('=') == Some(STREAM_QUERY))
}

fn gemini_api_version(path: &str) -> &'static str {
    if path.starts_with("/v1beta/") {
        "v1beta"
    } else if path.starts_with("/v1/") {
        "v1"
    } else {
        "v1beta"
    }
}

pub(crate) fn model_source(
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> Result<ModelSource, PathError> {
    let rest = percent_decode(path.split("/models/").nth(1).unwrap_or(""));
    let api_version = gemini_api_version(path);
    let (model, action) = rest
        .rsplit_once(':')
        .filter(|(m, a)| !m.is_empty() && !a.is_empty())
        .ok_or_else(|| {
            PathError::NotFound(format!(
                "Invalid resource path: models/{rest} is not found for API version {api_version}."
            ))
        })?;
    let operation = super::DECL.handler.and_then(|rh| rh.resolve_operation(path, body))
        .ok_or_else(|| PathError::NotFound(format!("models/{model} is not found for API version {api_version}, or is not supported for {action}.")))?;
    let stream = action == "streamGenerateContent";
    Ok(ModelSource::Path {
        model: model.to_owned(),
        operation,
        facts: PathModel {
            stream,
            json_array: stream && !query.is_some_and(query_asks_events),
            model_not_found_version: Some(api_version),
        },
    })
}
