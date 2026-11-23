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
    let mut rest = percent_decode(path.split("/models/").nth(1).unwrap_or(""));
    let api_version = gemini_api_version(path);
    let Some(split) = rest.rfind(':').filter(|&i| i != 0 && i + 1 < rest.len()) else {
        return Err(PathError::NotFound(
            crate::codec::ir::arrival::MissingAction {
                resource: rest,
                version: api_version,
                split: None,
            },
        ));
    };
    let Some(operation) = super::DECL
        .handler
        .and_then(|rh| rh.resolve_operation(path, body))
    else {
        return Err(PathError::NotFound(
            crate::codec::ir::arrival::MissingAction {
                resource: rest,
                version: api_version,
                split: Some(split),
            },
        ));
    };
    let stream = &rest[split + 1..] == "streamGenerateContent";
    rest.truncate(split);
    Ok(ModelSource::Path {
        model: rest,
        operation,
        facts: PathModel {
            stream,
            json_array: stream && !query.is_some_and(query_asks_events),
            model_not_found_version: Some(api_version),
        },
    })
}
