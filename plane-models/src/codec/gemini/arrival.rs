use super::{handler::model_and_action, STREAM_QUERY};
use crate::codec::ir::arrival::{percent_decode, ModelSource, PathError, PathModel};

fn query_asks_events(query: &str) -> bool {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|(name, value)| {
            percent_encoding::percent_decode_str(name).eq(STREAM_QUERY.0.bytes())
                && percent_encoding::percent_decode_str(value).eq(STREAM_QUERY.1.bytes())
        })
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
    let api_version = gemini_api_version(path);
    let (model, action) = model_and_action(path).map_err(|resource| {
        PathError::NotFound(crate::codec::ir::arrival::MissingAction {
            resource: percent_decode(resource),
            version: api_version,
            split: None,
        })
    })?;
    let model = percent_decode(model);
    let Some(operation) = super::DECL
        .handler
        .and_then(|rh| rh.resolve_operation(path, body))
    else {
        let split = model.len();
        let mut resource = model;
        resource.push(':');
        resource.push_str(&percent_decode(action));
        return Err(PathError::NotFound(
            crate::codec::ir::arrival::MissingAction {
                resource,
                version: api_version,
                split: Some(split),
            },
        ));
    };
    let stream = action == "streamGenerateContent";
    Ok(ModelSource::Path {
        model,
        operation,
        facts: PathModel {
            stream,
            json_array: stream && !query.is_some_and(query_asks_events),
            model_not_found_version: Some(api_version),
        },
    })
}
