//! Native Interactions serving. Provider semantics stay in the LLM plane; ownership and prices
//! cross only the generic authenticated-route, conditional-record and observation mechanisms.

mod recovery;
mod stream;

use super::*;
use crate::observations::{
    crossing::Crossing,
    inline::Inline,
    interactions::{self, Binding, Create, Operation, MAX_MODEL},
    lifecycle::Partition,
    lookup::{Found, IntentLookup, Lookup},
    native_request::{self, NativeConfig},
    session::{Session, Step},
};
use std::task::Poll;

pub(super) const SECTION: &str = "interactions";
const MAX_RESPONSE: usize = 1024 * 1024;

pub(super) struct Native {
    operation: Operation,
    create: Option<Create>,
    body: Vec<u8>,
    lookup: Option<Lookup>,
    found: Option<Found>,
    session: Option<Session>,
    head_sent: bool,
    response: Vec<u8>,
    response_fields: FlatFields,
    response_status: u16,
    response_queued: bool,
    streaming: bool,
    stream: Option<stream::State>,
    recovery_intent: Option<String>,
    intent_lookup: Option<IntentLookup>,
    work: Option<recovery::Work>,
    pending_answer: Option<Answer<'static>>,
}

pub(super) fn config(owned: &[u8], shaping: &Shaping) -> Result<NativeConfig, String> {
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        reason = "config: the native section is read once per generation, at open"
    )]
    let config = {
        let all: serde_json::Value = if owned.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_slice(owned).map_err(|e| format!("interactions: {e}"))?
        };
        match all.get(SECTION) {
            None | Some(serde_json::Value::Null) => NativeConfig::default(),
            Some(value) => serde_json::from_value::<NativeConfig>(value.clone())
                .map_err(|e| format!("interactions: {e}"))?,
        }
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "config: a refused native section is reported once, at open"
    )]
    config.validate(shaping).map_err(str::to_owned)?;
    Ok(config)
}

pub(super) fn push_claims(enabled: bool, all: &mut Vec<ClaimSpec>) {
    if !enabled {
        return;
    }
    all.extend(
        [
            ("POST", "/v1beta/interactions", CLAIM_EXACT),
            ("GET", "/v1beta/interactions/", 0),
            ("POST", "/v1beta/interactions/", 0),
            ("DELETE", "/v1beta/interactions/", 0),
            ("GET", recovery::PREFIX, 0),
        ]
        .into_iter()
        .map(|(verb, path, flags)| {
            let mut c = ClaimSpec::new(verb, path, TRANSPORT, flags);
            c.refusal_dialect = u16::try_from(dialect_index("gemini")).unwrap_or(0);
            c
        }),
    );
}

pub(super) fn recognizes(target: &str) -> bool {
    let path = target.split_once('?').map_or(target, |(path, _)| path);
    path == "/v1beta/interactions"
        || path.starts_with("/v1beta/interactions/")
        || path.starts_with(recovery::PREFIX)
}

pub(super) fn arrive(
    door: &LlmDoor,
    unit: &mut UnitState,
    method: &str,
    target: &str,
    body: &[u8],
    out: &mut Out<'_, ArriveOut>,
) -> Result<(), &'static str> {
    if door.native.models.is_empty() {
        return Err("native interactions are not enabled");
    }
    let recovery_intent = recovery::intent(method, target)?;
    let work = recovery_intent
        .as_deref()
        .map(|intent| recovery::Work::restore(intent, unit.caller_iter()))
        .transpose()?;
    let operation = if recovery_intent.is_some() {
        Operation::Get {
            id: String::new(),
            stream: false,
            last_event_id: None,
        }
    } else {
        interactions::operation(method, target)?
    };
    let create = if operation == Operation::Create {
        let create = interactions::create(body)?;
        // Continuation ownership is checked in the authenticated route callback before admission.
        let lane = unit
            .shaping
            .lane(&create.model)
            .ok_or("native model is not configured")?;
        let config = door
            .native
            .models
            .get(create.model.as_str())
            .ok_or("native model is not enabled")?;
        if create.previous_interaction_id.is_some() {
            out.route(busbar_contract::abi::plane::ROUTE_AUTHENTICATED, "");
        } else {
            native_request::check_create(lane, config, &create, body, None)?;
            out.route(ROUTE_DIRECT, &create.model);
        }
        Some(create)
    } else {
        if !body.is_empty() {
            return Err("stored interaction operation does not accept a body");
        }
        out.route(busbar_contract::abi::plane::ROUTE_AUTHENTICATED, "");
        None
    };
    let streaming = create.as_ref().is_some_and(|c| c.stream)
        || matches!(operation, Operation::Get { stream: true, .. });
    if streaming {
        out.stream();
    }
    out.once();
    out.set(|o| &o.dialect, dialect_index("gemini"));
    out.set(
        |o| &o.op_class,
        op_class_of(busbar_contract::operation::OpVerb::CHAT),
    );
    out.set(|o| &o.principal_need, PRINCIPAL_REQUIRED);
    let mut native = Native {
        operation,
        create,
        body: Vec::new(),
        lookup: None,
        found: None,
        session: None,
        head_sent: false,
        response: Vec::new(),
        response_fields: FlatFields::default(),
        response_status: 0,
        response_queued: false,
        streaming,
        stream: None,
        recovery_intent,
        intent_lookup: None,
        work,
        pending_answer: None,
    };
    // The caller's body is lent for this call only: it is kept, once, for the request it becomes.
    native.body.reserve_exact(body.len());
    native.body.extend_from_slice(body);
    unit.native = Some(native);
    Ok(())
}

pub(super) fn authenticated(
    door: &LlmDoor,
    unit: &mut UnitState,
    input: &Lent<'_, busbar_contract::abi::plane::AuthenticatedRouteIn>,
) -> Poll<Result<Inline<MAX_MODEL>, &'static str>> {
    let Some(native) = unit.native.as_mut() else {
        return Poll::Ready(Err("missing native request"));
    };
    let caller = match std::str::from_utf8(input.caller_ref().bytes()) {
        Ok(c) => c,
        Err(_) => return Poll::Ready(Err("invalid authenticated identity")),
    };
    if let Some(intent) = native.recovery_intent.as_deref() {
        let services = door.services.as_ref().ok_or("record lookup unavailable")?;
        if native.intent_lookup.is_none() {
            native.intent_lookup = Some(
                IntentLookup::new(caller, intent, input.head().ticket())
                    .map_err(|_| "invalid native intent lookup")?,
            );
        }
        let found = match native.intent_lookup.as_mut().unwrap().poll(
            services,
            input.head().ticket(),
            caller,
        ) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(_)) => {
                return Poll::Ready(Err("recovery intent is not attributable to this caller"))
            }
            Poll::Ready(Ok(found)) => found,
        };
        let id = found
            .run
            .provider_id()
            .ok_or("lost create has no provider ID; automatic resubmission forbidden")?;
        native.operation = Operation::Get {
            id: id.into(),
            stream: false,
            last_event_id: None,
        };
        let entry = found.run.binding().route_entry;
        let lane = unit
            .shaping
            .lane(&entry)
            .ok_or("original model is not configured")?;
        let config = door
            .native
            .models
            .get(entry.as_str())
            .ok_or("original native model is not enabled")?;
        native_request::check_stored(lane, config, found.run.binding(), &native.operation)?;
        native.found = Some(found);
        return Poll::Ready(Ok(entry));
    }
    let id = match &native.operation {
        Operation::Get { id, .. } | Operation::Cancel { id } | Operation::Delete { id } => {
            id.as_str()
        }
        Operation::Create => match native
            .create
            .as_ref()
            .and_then(|c| c.previous_interaction_id.as_deref())
        {
            Some(id) => id,
            None => return Poll::Ready(Err("missing continuation ID")),
        },
    };
    if native.lookup.is_none() {
        native.lookup = match Lookup::new(caller, id, input.head().ticket()) {
            Ok(l) => Some(l),
            Err(_) => return Poll::Ready(Err("invalid native lookup")),
        };
    }
    let Some(services) = &door.services else {
        return Poll::Ready(Err("record lookup unavailable"));
    };
    let found = match native
        .lookup
        .as_mut()
        .unwrap()
        .poll(services, input.head().ticket(), caller)
    {
        Poll::Pending => return Poll::Pending,
        Poll::Ready(Err(_)) => {
            return Poll::Ready(Err("interaction is not attributable to this caller"))
        }
        Poll::Ready(Ok(found)) => found,
    };
    let entry = found.run.binding().route_entry;
    let Some(lane) = unit.shaping.lane(&entry) else {
        return Poll::Ready(Err("original model is not configured"));
    };
    let Some(config) = door.native.models.get(entry.as_str()) else {
        return Poll::Ready(Err("original native model is not enabled"));
    };
    let prepared = if let Some(create) = &native.create {
        if create.model != *entry {
            return Poll::Ready(Err("continuation must use original route"));
        }
        native_request::check_create(
            lane,
            config,
            create,
            &native.body,
            Some(native_request::Continuation {
                id,
                binding: found.run.binding(),
            }),
        )
        .map(|_pristine| ())
    } else {
        native_request::check_stored(lane, config, found.run.binding(), &native.operation)
    };
    if let Err(error) = prepared {
        return Poll::Ready(Err(error));
    }
    native.found = Some(found);
    Poll::Ready(Ok(entry))
}

pub(super) enum PieceResult {
    Pending(Vec<u8>),
    Answer(Answer<'static>),
}

/// The action of a native answer's degraded row: its usage could not be settled.
const USAGE_UNRESOLVED: &[u8] = b"interaction.usage_unresolved";

/// Keep the far end's head fields, less those that frame its body for one hop.
fn keep_response_fields(native: &mut Native, input: &Lent<'_, OnPieceIn>) {
    native.response_fields.clear();
    for field in input.head_fields().iter() {
        let name = field.name().bytes();
        if !name.eq_ignore_ascii_case(b"content-length")
            && !name.eq_ignore_ascii_case(b"transfer-encoding")
            && !name.eq_ignore_ascii_case(b"connection")
        {
            native.response_fields.push(name, field.value().bytes());
        }
    }
}

pub(super) fn piece(
    door: &LlmDoor,
    unit: &mut UnitState,
    input: &Lent<'_, OnPieceIn>,
) -> Result<PieceResult, &'static str> {
    let mut native = unit.native.take().ok_or("missing native request")?;
    let result = if let Some(answer) = native.pending_answer.take() {
        Ok(PieceResult::Answer(answer))
    } else {
        piece_inner(door, unit, &mut native, input)
    };
    let result = match result {
        Ok(PieceResult::Answer(answer))
            if answer.done
                && native
                    .session
                    .as_ref()
                    .and_then(|s| s.run())
                    .is_some_and(crate::observations::lifecycle::Run::is_tombstone)
                && native.work.is_some() =>
        {
            match door
                .services
                .as_ref()
                .ok_or("recovery work unavailable")
                .and_then(|services| {
                    match native
                        .work
                        .as_mut()
                        .unwrap()
                        .settle(services, input.head().ticket())
                    {
                        Poll::Pending => Ok(false),
                        Poll::Ready(result) => result.map(|()| true),
                    }
                }) {
                Ok(true) => Ok(PieceResult::Answer(answer)),
                Ok(false) => {
                    native.pending_answer = Some(answer);
                    Ok(PieceResult::Pending(Vec::new()))
                }
                Err(error) => Err(error),
            }
        }
        result => result,
    };
    let result = match result {
        Err(message) if native.stream.as_ref().is_some_and(|s| s.head_delivered) => {
            if let Some(session) = native.session.as_mut() {
                let _ = session.incomplete_stream();
            }
            Ok(PieceResult::Answer(
                native.stream.as_mut().unwrap().error(message),
            ))
        }
        other => other,
    };
    unit.native = Some(native);
    result
}
fn piece_inner(
    door: &LlmDoor,
    unit: &mut UnitState,
    native: &mut Native,
    input: &Lent<'_, OnPieceIn>,
) -> Result<PieceResult, &'static str> {
    let extension = input.head().extensions().bytes();
    match input.from() {
        FROM_KERNEL => {
            if native.head_sent {
                return Err("native dispatch is not retryable");
            }
            if native.session.is_none() {
                Crossing::supported(extension)?;
                if !busbar_contract::abi::sdk::recovery::supported(extension) {
                    return Err("host autonomous recovery capability required");
                }
                let member = std::str::from_utf8(input.member().bytes())
                    .map_err(|_| "invalid selected native member")?;
                let lane = unit
                    .shaping
                    .lane(member)
                    .ok_or("selected native model missing")?;
                let config = door
                    .native
                    .models
                    .get(member)
                    .ok_or("selected native model not enabled")?;
                let (mut request, session) = if let Some(create) = &native.create {
                    let predecessor = native.found.as_ref().map(|f| native_request::Continuation {
                        id: f.run.provider_id().unwrap_or(""),
                        binding: f.run.binding(),
                    });
                    // The kept body becomes the request's own (moved unless the model is spliced).
                    let request = native_request::prepare_create(
                        lane,
                        config,
                        create,
                        std::mem::take(&mut native.body),
                        predecessor,
                    )?;
                    let caller = std::str::from_utf8(input.caller_ref().bytes())
                        .map_err(|_| "invalid host principal")?;
                    let partition = Partition::new(caller, &config.account_namespace)?;
                    let mut random = [0; 32];
                    door.services
                        .as_ref()
                        .ok_or("host random unavailable")?
                        .random_fill(
                            CompletionHandle {
                                ticket: input.head().ticket(),
                                seq: 90,
                                ..CompletionHandle::ZERO
                            },
                            &mut random,
                        )
                        .map_err(|_| "host random unavailable")?;
                    let classes = crate::observations::profiles::text_classes(create.pricing_mode)?;
                    // The partition bounds the account; a native lane, its model names.
                    let binding = Binding {
                        scope: [0; 32],
                        account_namespace: Inline::new(&config.account_namespace)
                            .ok_or("missing or invalid host principal/account partition")?,
                        route_entry: Inline::new(member).ok_or("selected native model missing")?,
                        model: Inline::new(lane.wire_model())
                            .ok_or("invalid selected native model")?,
                        pricing_mode: Cow::Borrowed(create.pricing_mode),
                        usage_schema: Cow::Borrowed(interactions::USAGE_SCHEMA),
                        input_class: classes.input,
                        cache_read_class: classes.cache_read,
                        output_class: classes.output,
                        tool_use_class: None,
                        priced_classes: Cow::Borrowed(
                            crate::observations::profiles::priced_classes(create.pricing_mode)?,
                        ),
                    };
                    (
                        request,
                        Session::create(partition, hex::encode(random), binding, extension)?,
                    )
                } else {
                    let found = native
                        .found
                        .take()
                        .ok_or("missing authenticated original run")?;
                    let request = native_request::prepare_stored(
                        lane,
                        config,
                        found.run.binding(),
                        &native.operation,
                    )?;
                    (request, Session::stored(found, extension)?)
                };
                request.fields = attempt::native_forward_fields(
                    lane,
                    request.fields,
                    unit.caller_iter()
                        .filter(|(name, _)| recovery::forwards(name)),
                );
                unit.request = Some(request);
                unit.member.clear();
                unit.member.push_str(member);
                native.session = Some(session);
            }
            match native.session.as_mut().unwrap().poll(extension)? {
                Step::Pending(bytes) => return Ok(PieceResult::Pending(bytes)),
                Step::Ready => {}
            }
            if native.create.is_some() && native.work.is_none() {
                native.work = Some(recovery::Work::new(
                    native
                        .session
                        .as_ref()
                        .unwrap()
                        .run()
                        .ok_or("missing durable create intent")?
                        .intent(),
                ));
            }
            if let Some(work) = native.work.as_mut() {
                let services = door
                    .services
                    .as_ref()
                    .ok_or("durable recovery work unavailable")?;
                match work.attach(services, input.head().ticket()) {
                    Poll::Pending => return Ok(PieceResult::Pending(Vec::new())),
                    Poll::Ready(result) => result?,
                }
            }
            if native.recovery_intent.is_some()
                && native
                    .session
                    .as_ref()
                    .and_then(|s| s.run())
                    .is_some_and(crate::observations::lifecycle::Run::is_tombstone)
            {
                return Ok(PieceResult::Answer(Answer {
                    status: 204,
                    done: true,
                    verdict: VERDICT_OK,
                    ..Answer::default()
                }));
            }
            native.session.as_mut().unwrap().dispatch()?;
            if native.streaming {
                let mode = if matches!(
                    &native.operation,
                    Operation::Get {
                        last_event_id: Some(_),
                        ..
                    }
                ) {
                    crate::observations::native_stream::StreamMode::Replay
                } else {
                    crate::observations::native_stream::StreamMode::Fresh
                };
                let id = native
                    .session
                    .as_ref()
                    .and_then(|s| s.run())
                    .and_then(|r| r.provider_id());
                native.stream = Some(stream::State::new(mode, id)?);
            }
            native.head_sent = true;
            if unit.request.is_none() {
                return Err("missing native upstream request");
            }
            // The verb, target and head fields are read off `unit.request` as the answer opens.
            Ok(PieceResult::Answer(Answer {
                to_far_end: true,
                request: true,
                fields: Fields::Request,
                ..Answer::default()
            }))
        }
        FROM_CALLER => Ok(PieceResult::Answer(Answer {
            to_far_end: true,
            bytes: Cow::Owned(
                unit.request
                    .as_mut()
                    .map(|r| std::mem::take(&mut r.body))
                    .unwrap_or_default(),
            ),
            ..Answer::default()
        })),
        FROM_FAR_END => {
            if native.streaming {
                if input.flags() & PIECE_HAS_STATUS != 0 && input.flags() & PIECE_FIELDS == 0 {
                    native.response_status = u16::try_from(input.status_code())
                        .map_err(|_| "invalid native stream status")?;
                }
                if (200..300).contains(&native.response_status) {
                    return stream::receive(native, input);
                }
                if native.response_status == 0 {
                    return Err("native stream has no upstream status");
                }
                native.streaming = false; // Preserve a provider's ordinary JSON error response.
            }
            if !native.response_queued {
                if input.flags() & busbar_contract::abi::plane::PIECE_REFUSED != 0 {
                    return Err("native upstream dispatch refused; accounting remains unresolved");
                }
                if input.flags() & PIECE_CUT != 0 {
                    return Err(
                        "native upstream response interrupted; create outcome may be unresolved",
                    );
                }
                let trailers = input.flags() & PIECE_FIELDS != 0;
                if !trailers {
                    if input.flags() & PIECE_HAS_STATUS != 0 {
                        native.response_status = u16::try_from(input.status_code())
                            .map_err(|_| "invalid native response status")?;
                        keep_response_fields(native, input);
                    }
                    let bytes = input.bytes().bytes();
                    if native.response.len().saturating_add(bytes.len()) > MAX_RESPONSE {
                        return Err(
                            "native response exceeds buffered limit; accounting remains unresolved",
                        );
                    }
                    native.response.extend(bytes);
                }
                if input.flags() & PIECE_LAST == 0 {
                    return Ok(PieceResult::Answer(Answer::default()));
                }
                native.response_queued = true;
                if !(100..600).contains(&native.response_status) {
                    return Err("native upstream response has no valid status");
                }
                let profile = native_request::final_text_profile(&native.response).is_ok();
                // The session holds the body from here until the answer takes it back.
                native
                    .session
                    .as_mut()
                    .ok_or("missing native session")?
                    .response(
                        native.response_status,
                        std::mem::take(&mut native.response),
                        matches!(native.operation, Operation::Delete { .. }),
                        profile,
                        extension,
                    )?;
            }
            match native
                .session
                .as_mut()
                .ok_or("missing native session")?
                .poll(extension)?
            {
                Step::Pending(bytes) => Ok(PieceResult::Pending(bytes)),
                Step::Ready => Ok(PieceResult::Answer(Answer {
                    status: u32::from(native.response_status),
                    fields: Fields::Flat(std::mem::take(&mut native.response_fields)),
                    bytes: Cow::Owned(
                        native
                            .session
                            .as_mut()
                            .map(Session::take_body)
                            .unwrap_or_default(),
                    ),
                    verdict: VERDICT_OK,
                    done: true,
                    audits: Audits {
                        fixed: native.session.as_ref().filter(|s| s.unresolved_final()).map(|_| (
                            AUDIT_DEGRADED,
                            USAGE_UNRESOLVED,
                            &b"terminal provider response lacks supported complete usage evidence"[..],
                        )),
                        ..Audits::default()
                    },
                    ..Answer::default()
                })),
            }
        }
        _ => Err("unexpected native piece"),
    }
}

pub(super) fn failure(message: &str) -> Answer<'static> {
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        reason = "error: a failed native exchange is answered once, as it ends"
    )]
    let bytes = serde_json::to_vec(
        &serde_json::json!({"error":{"code":503,"status":"UNAVAILABLE","message":message}}),
    )
    .unwrap_or_default();
    Answer {
        status: 503,
        fields: Fields::Json,
        bytes: Cow::Owned(bytes),
        verdict: VERDICT_HARD,
        done: true,
        ..Answer::default()
    }
}
