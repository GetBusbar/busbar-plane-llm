use super::{handler::model_and_action, STREAM_QUERY};
use crate::codec::ir::arrival::{
    percent_decode_into, percent_decoded_eq, ModelSource, PathError, PathModel,
};

fn query_asks_events(query: &str) -> bool {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|(name, value)| {
            percent_decoded_eq(name, STREAM_QUERY.0) && percent_decoded_eq(value, STREAM_QUERY.1)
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
    let (model, action) = model_and_action(path)
        .map_err(|resource| crate::codec::cold::missing_resource(resource, api_version))?;
    let Some(operation) = super::DECL
        .handler
        .and_then(|rh| rh.resolve_operation(path, body))
    else {
        return Err(crate::codec::cold::missing_action(
            model,
            action,
            api_version,
        ));
    };
    let stream = action == "streamGenerateContent";
    // The model is percent-decoded straight into the source that owns it.
    let mut source = ModelSource::Path {
        model: String::with_capacity(model.len()),
        operation,
        facts: PathModel {
            stream,
            json_array: stream && !query.is_some_and(query_asks_events),
            model_not_found_version: Some(api_version),
        },
    };
    if let ModelSource::Path { model: decoded, .. } = &mut source {
        percent_decode_into(model, decoded);
    }
    Ok(source)
}
