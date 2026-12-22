/// The model source resolved from a dialect's request target.
pub(crate) enum ModelSource {
    Body,
    ParsedBody {
        model: String,
        operation: crate::sdk::operation::OpVerb,
        /// The body as the dialect's model source already read it (read once; the arrival takes it).
        parsed: crate::codec::ir::IrJson,
    },
    Path {
        model: String,
        operation: crate::sdk::operation::OpVerb,
        facts: PathModel,
    },
}

pub(crate) struct MissingAction {
    pub resource: String,
    pub version: &'static str,
    pub split: Option<usize>,
}

impl std::fmt::Display for MissingAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let resource = &self.resource;
        let version = self.version;
        if let Some(i) = self.split {
            let model = &resource[..i];
            let action = &resource[i + 1..];
            write!(f, "models/{model} is not found for API version {version}, or is not supported for {action}.")
        } else {
            write!(
                f,
                "Invalid resource path: models/{resource} is not found for API version {version}."
            )
        }
    }
}

pub(crate) enum PathError {
    NotFound(MissingAction),
    Unsupported,
    BodyParse,
    InvalidInvoke(&'static str),
    NoResource,
}

/// Where the model came from, when the URL names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathModel {
    /// The caller asked for a stream.
    pub stream: bool,
    /// The stream is a JSON array rather than an event stream (gemini asked without the query's event-stream switch).
    pub json_array: bool,
    /// The API version the dialect's own model-not-found sentence names, when it has one.
    pub model_not_found_version: Option<&'static str>,
}

impl PathModel {
    /// The dialect's own model-not-found sentence for `model`, when it has one: written only when a
    /// refusal reads it.
    #[must_use]
    pub fn model_not_found_message(&self, model: &str) -> Option<String> {
        let version = self.model_not_found_version?;
        // TODO(cold): failure text naming the model; build it in the central cold module.
        Some(format!(
            "models/{model} is not found for API version {version}, \
             or is not supported for the task you are trying to perform."
        ))
    }
}

/// `%XX` decoding of a path segment into `dst`; a malformed escape is left as it was. Invalid
/// UTF-8 produced by a valid escape (e.g. `%FF`) is replaced with U+FFFD. When `s` contains no
/// `%`, this appends `s` directly with zero intermediate allocation.
pub(crate) fn percent_decode_into(s: &str, dst: &mut String) {
    if !s.contains('%') {
        dst.push_str(s);
        return;
    }
    let decoded = busbar_plugin_sdk::codec::percent_decode_lossy(s.as_bytes(), false);
    dst.push_str(&String::from_utf8_lossy(&decoded));
}

/// Whether `%XX` lossy-decoded `encoded` equals `target` byte-for-byte, with zero allocation when
/// `encoded` contains no `%`.
pub(crate) fn percent_decoded_eq(encoded: &str, target: &str) -> bool {
    if !encoded.contains('%') {
        return encoded == target;
    }
    let decoded = busbar_plugin_sdk::codec::percent_decode_lossy(encoded.as_bytes(), false);
    decoded.as_slice() == target.as_bytes()
}

/// `%XX` decoding of a path segment; a malformed escape is left as it was. Invalid UTF-8
/// produced by a valid escape (e.g. `%FF`) is replaced with U+FFFD.
#[must_use]
pub fn percent_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    percent_decode_into(s, &mut out);
    out
}
