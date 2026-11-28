//! Adapter for a chat dialect that can open a metered pool stream but cannot serve a lane.
use super::arrival::{percent_decode, ModelSource, PathError, PathModel};
use super::cells::{CodecHost, EgressCtx, OperationHandler, RequestHandler};
use super::chat_handle::ChatOperation;
use super::proto_codec::{
    rewrite_by_tree, AnswerDoc, DialectEntry, Doc, EgressLane, Frames, Protocol, ProtocolReader,
    ProtocolWriter, RewriteOutcome, StreamCell, StreamFrame, WriteRefusal,
};
use super::protocol::{ClaimStrength, DialectCodec, IrError, ProtocolDecl, TEXT_EVENT_STREAM};
use super::provider::{Dialect, BEARER};
use super::surface::Route;
use super::{
    IrBlock, IrImageSource, IrMediaKind, IrMessage, IrRequest, IrResponse, IrRole, IrStreamEvent,
    IrSystemFold, IrSystemRole, StreamDecodeState,
};
use crate::sdk::operation::OpVerb;
use crate::sdk::upstream::RawUpstreamError;
use busbar_plugin_sdk::upstream::StatusClass;
use http::StatusCode;
use serde_json::Value;

pub(crate) struct Caller {
    pub entry: &'static DialectEntry,
    pub path: &'static PoolPath,
    pub route: Route,
    pub headers: &'static [(&'static str, &'static str)],
}

pub(crate) struct PoolPath(pub &'static str, pub ChatOperation);

impl PoolPath {
    fn pool<'a>(&self, path: &'a str) -> Option<&'a str> {
        path.strip_prefix(self.0)
            .filter(|p| !p.is_empty() && !p.contains('/'))
    }
    pub fn claim(&self, path: &str) -> Option<ClaimStrength> {
        self.pool(path).map(|_| ClaimStrength(0))
    }
    pub fn model_source(&self, path: &str) -> Result<ModelSource, PathError> {
        let pool = self.pool(path).ok_or(PathError::NoResource)?;
        Ok(ModelSource::Path {
            model: percent_decode(pool),
            operation: OpVerb::CHAT,
            facts: PathModel {
                stream: true,
                json_array: false,
                model_not_found_version: None,
            },
        })
    }
}

impl RequestHandler for PoolPath {
    #[cfg(test)]
    fn protocol_name(&self) -> &'static str {
        self.1 .0
    }
    fn operation_handler(&self, op: OpVerb) -> Option<&dyn OperationHandler> {
        (op == OpVerb::CHAT).then_some(&self.1)
    }
    fn resolve_operation(&self, path: &str, _: &[u8]) -> Option<OpVerb> {
        self.pool(path).map(|_| OpVerb::CHAT)
    }
    fn write_upstream_path(&self, _: &EgressCtx<'_>, _out: &mut String) {}
}

pub(crate) fn invalid(reason: impl Into<String>) -> IrError {
    IrError {
        class: StatusClass::ClientError,
        provider_signal: Some(reason.into()),
        retry_after: None,
    }
}

pub(crate) fn dropped(path: impl Into<std::borrow::Cow<'static, str>>) {
    super::drops::note(super::drops::Dropped::new(
        path,
        &super::diagnostics::IR_DROP_UNMODELED_KEYS,
        "the translated chat has no carrier for this field",
    ));
}

pub(crate) fn fold(ir: &mut IrRequest, role: IrSystemRole, blocks: Vec<IrBlock>) {
    let start = ir.system.len();
    ir.system.extend(blocks);
    IrSystemFold::record(
        &mut ir.system_folds,
        ir.messages.len(),
        role,
        start,
        ir.system.len(),
    );
    ir.system_role = if ir.system_turns_folded == 0 || ir.system_role == Some(role) {
        Some(role)
    } else {
        None
    };
    ir.system_turns_folded += 1;
}

pub(crate) fn grounding(ir: &mut IrRequest, blocks: Vec<IrBlock>) {
    if !blocks.is_empty() {
        ir.messages.push(IrMessage {
            role: IrRole::User,
            content: blocks,
        });
    }
}

pub(crate) fn attachment(
    kind: Option<IrMediaKind>,
    source: IrImageSource,
    name: Option<String>,
) -> IrBlock {
    match kind {
        None => IrBlock::Image {
            source,
            detail: None,
            cache_control: None,
        },
        Some(kind) => IrBlock::Media {
            kind,
            source,
            name,
            cache_control: None,
            citations: None,
            context: None,
        },
    }
}

pub(crate) trait ClientStream: Default + Clone + Send + Sync + 'static {
    const NAME: &'static str;
    fn read(body: &Value) -> Result<IrRequest, IrError>;
    fn echo(&mut self, request: &Value);
    fn limit(&mut self, _cap: usize) {}
    fn frames(
        &mut self,
        host: &dyn CodecHost,
        event: &IrStreamEvent,
    ) -> Result<Vec<Value>, IrError>;
    fn rewrite(
        obj: &mut serde_json::Map<String, Value>,
        messages: &[Value],
        tools: &[Value],
    ) -> bool;
}

#[derive(Clone, Copy)]
struct Reader(fn(&Value) -> Result<IrRequest, IrError>);

impl ProtocolReader for Reader {
    // The caller stream's reader takes the document's shared tree (read once, kept).
    fn read_request_doc(&self, doc: Doc<'_>) -> Result<IrRequest, IrError> {
        (self.0)(
            doc.tree()
                .ok_or_else(crate::codec::dialect::ir_parse_error)?,
        )
    }
    fn extract_error(&self, status: StatusCode, _: &[u8]) -> RawUpstreamError {
        RawUpstreamError::from_status(status.as_u16())
    }
    fn read_response_doc(
        &self,
        _: &dyn CodecHost,
        _: AnswerDoc<'_>,
    ) -> Result<IrResponse, IrError> {
        Err(invalid("a caller stream cannot be a provider"))
    }
    fn read_response_frame_events(
        &self,
        _: &dyn CodecHost,
        _: StreamFrame<'_>,
        _: &mut StreamDecodeState,
    ) -> Vec<IrStreamEvent> {
        Vec::new()
    }
    fn clone_box(&self) -> Box<dyn ProtocolReader> {
        Box::new(*self)
    }
}

#[derive(Clone)]
struct Writer<S>(StreamCell<S>);

impl<S: ClientStream> ProtocolWriter for Writer<S> {
    fn requires_terminal_event(&self) -> bool {
        true
    }
    fn encoding_error_frame_into(
        &self,
        host: &dyn CodecHost,
        error: &IrError,
        out: &mut Frames,
    ) -> bool {
        let mut frames = Frames::default();
        if self
            .write_response_frames(host, &IrStreamEvent::Error(error.clone()), &mut frames)
            .is_err()
        {
            return false;
        }
        match frames.iter().next() {
            Some((event, data)) => {
                out.push(event, |buf| buf.extend_from_slice(data));
                true
            }
            None => false,
        }
    }
    fn carries_tool_signatures(&self) -> bool {
        true
    }
    fn upstream_path(&self) -> &str {
        ""
    }
    fn write_request_into(
        &self,
        _: &dyn CodecHost,
        _: &IrRequest,
        _: &EgressLane<'_>,
        _: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal> {
        Err(WriteRefusal::Ir(invalid(
            "a caller stream cannot be a provider",
        )))
    }
    /// A caller stream writes no whole answer: the document is `null`, as its tree was.
    fn write_response_into(
        &self,
        _: &dyn CodecHost,
        _: &IrResponse,
        _: Option<crate::sdk::codec::ResponseMetrics>,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal> {
        out.extend_from_slice(b"null");
        Ok(())
    }
    fn set_request_echo_doc(&self, body: Doc<'_>) {
        if let Some(body) = body.tree() {
            self.0.lock().echo(body);
        }
    }
    fn set_translate_cap(&self, cap: usize) {
        self.0.lock().limit(cap);
    }
    fn try_write_response_events(
        &self,
        host: &dyn CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, Value)>, IrError> {
        Ok(self
            .0
            .lock()
            .frames(host, ev)?
            .into_iter()
            .map(|v| (String::new(), v))
            .collect())
    }
    fn write_response_frames(
        &self,
        host: &dyn CodecHost,
        ev: &IrStreamEvent,
        out: &mut Frames,
    ) -> Result<(), IrError> {
        for (event, data) in self.try_write_response_events(host, ev)? {
            out.push_tree(&event, &data);
        }
        Ok(())
    }
    fn rewrite_ingress_body_into(
        &self,
        body: Doc<'_>,
        messages: Option<crate::codec::wire::Raw<'_>>,
        tools: Option<crate::codec::wire::Raw<'_>>,
        out: &mut Vec<u8>,
    ) -> RewriteOutcome {
        rewrite_by_tree(body, messages, tools, out, S::rewrite)
    }
    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }
}

pub(crate) const fn entry<S: ClientStream>(decl: &'static ProtocolDecl) -> DialectEntry {
    DialectEntry {
        decl,
        protocol: || {
            Protocol::new(
                S::NAME,
                Reader(S::read),
                Writer(StreamCell::new(S::default())),
            )
        },
        with_reader: |f| f(&Reader(S::read)),
        with_writer: |f| f(&Writer(StreamCell::new(S::default()))),
        leaf: &super::leaf_codec::LeafCodecs::NONE,
    }
}

// The common refusal status is also read through ProtocolDecl::provider. This fallback row
// is never included in the provider, authentication or lane tables.
const REFUSALS: Dialect = Dialect {
    name: "",
    options: &[],
    presentation: BEARER,
    budget_status: 402,
    auth_status: None,
    budget_kind: None,
    cache_lifetimes: false,
    image_array: None,
    fixed_target: false,
    governed_headers: &[],
    governed_query: &[],
    governed_response_headers: &[],
};

pub(crate) const fn declaration(
    path: &'static PoolPath,
    codec: Option<&'static dyn DialectCodec>,
    claims: super::protocol::ClaimsFn,
    residual: super::protocol::ResidualClaimsFn,
    done: bool,
) -> ProtocolDecl {
    ProtocolDecl {
        name: path.1 .0,
        handler: Some(path),
        codec,
        provider: &REFUSALS,
        projection: super::projection::MESSAGES,
        verbs: &[OpVerb::CHAT],
        #[cfg(test)]
        head_keys: &[],
        streaming_content_type: Some(TEXT_EVENT_STREAM),
        array_stream_shim_key: None,
        native_tool_id_prefix: None,
        stream_usage_requires_opt_in: false,
        requires_max_tokens: false,
        #[cfg(test)]
        stop_sequence_cap: None,
        cache_markers_model_gated: false,
        fills_thought_signature: false,
        frame_after_message_start: None,
        max_cache_control_breakpoints: None,
        #[cfg(test)]
        quota_exceeded_status: 429,
        ingress_is_eventstream: false,
        emits_sse_done_terminator: done,
        max_citations_per_delta: None,
        egress_user_agent: "",
        has_model_in_url: true,
        auth_failure_status_and_kind: (401, "authentication_error"),
        ingress_relayed_response_header_names: &[],
        auth_failure_message: "unauthorized",
        has_native_path_not_found: false,
        egress_stream_accept: TEXT_EVENT_STREAM,
        models_list_envelope: None,
        model_object: None,
        claims: Some(claims),
        residual_claims: Some(residual),
        residual_default: false,
        vendor_response_metadata: None,
        list_models_fingerprint_headers: &[],
        static_headers: &[],
    }
}

pub(crate) fn thinking(text: String, carried: Option<String>) -> IrBlock {
    let (signature, signature_origin) = super::sig_envelope::read_carried_opt(carried, None);
    IrBlock::Thinking {
        text,
        signature,
        signature_origin,
        kind: None,
        redacted: false,
        cache_control: None,
    }
}

/// Apply the hook's full replacement prompt. Grounding was part of the projected prompt.
pub(crate) fn rewrite_prompt(
    obj: &mut serde_json::Map<String, Value>,
    messages: &[Value],
    tools: &[Value],
    turn: impl Fn(usize, &str, &str) -> Value,
) -> bool {
    let mut turns = Vec::with_capacity(messages.len());
    for (i, message) in messages.iter().enumerate() {
        let (Some(role), Some(text)) = (message["role"].as_str(), message["content"].as_str())
        else {
            return false;
        };
        turns.push(turn(i, role, text));
    }
    if !tools.is_empty() {
        let Some(existing) = obj
            .entry("tools")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
        else {
            return false;
        };
        existing.extend(tools.iter().cloned());
    }
    obj.remove("state");
    obj.remove("context");
    obj.insert("messages".into(), Value::Array(turns));
    true
}

pub(crate) fn media_url(block: &IrBlock) -> Option<(String, String)> {
    let source = match block {
        IrBlock::Image { source, .. } | IrBlock::Media { source, .. } => source,
        _ => return None,
    };
    match source {
        IrImageSource::Url(url) => Some((url.clone(), "application/octet-stream".into())),
        IrImageSource::UrlWithMime { url, media_type } => Some((url.clone(), media_type.clone())),
        IrImageSource::Base64 { data, media_type } => Some((
            format!("data:{media_type};base64,{data}"),
            media_type.clone(),
        )),
        _ => None,
    }
}
