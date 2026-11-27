// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The plane's declared tables, read as data (IF §8.6 describe, §12.18, DescribeInvalid rules): what
//! core would refuse at `add` is caught here first.

use super::*;
use crate::common::tree::{self, JsonContainerTrait, Value};
use std::collections::BTreeSet;

/// A describe TEXT: at most 128 bytes of `[A-Za-z0-9._-]`.
fn charset(text: &str) -> bool {
    text.len() <= 128
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Whether a path segment is a parameter (`{name}` or `{*name}`).
fn is_param(segment: &str) -> bool {
    segment.starts_with('{')
}

/// THE DECLARED PATHS MOUNT IN CORE'S ROUTER: a catch-all segment (`{*rest}`) owns everything below
/// its parent there, so no other declared path may continue below that same parent (core's router
/// refuses the overlap and every boot is BUSBAR-9007: `/model/{model}/converse` beside
/// `/model/{*rest}`). Bedrock's operations are each declared explicitly instead: invoke, its response
/// stream, Converse, ConverseStream and CountTokens.
#[test]
fn no_declared_path_continues_below_a_catch_all() {
    for a in ROUTES {
        let catch_all: Vec<&str> = a.path.split('/').collect();
        let Some(at) = catch_all.iter().position(|s| s.starts_with("{*")) else {
            continue;
        };
        for b in ROUTES.iter().filter(|b| b.path != a.path) {
            let other: Vec<&str> = b.path.split('/').collect();
            if other.len() <= at {
                continue;
            }
            let same_parent = catch_all[..at]
                .iter()
                .zip(&other[..at])
                .all(|(x, y)| x == y || (is_param(x) && is_param(y)));
            assert!(
                !same_parent,
                "{} continues below the catch-all {}",
                b.path, a.path
            );
        }
    }
    let bedrock: BTreeSet<&str> = ROUTES
        .iter()
        .filter(|r| r.path.starts_with("/model/"))
        .map(|r| r.path)
        .collect();
    assert_eq!(
        bedrock,
        BTreeSet::from([
            "/model/{model}/invoke",
            "/model/{model}/invoke-with-response-stream",
            "/model/{model}/converse",
            "/model/{model}/converse-stream",
            "/model/{model}/count-tokens",
        ])
    );
    for r in ROUTES.iter().filter(|r| r.path.starts_with("/model/")) {
        assert_eq!(r.caller, plane::CALLER_HOLDER, "{}", r.path);
        assert_eq!(r.methods, POST, "{}", r.path);
        assert_eq!(
            r.charges.is_some_and(|names| names.is_empty()),
            r.path.ends_with("/count-tokens"),
            "Bedrock bills no token count: {}",
            r.path
        );
    }
}

/// Whether two distinct route patterns collide in core's router, by core's own rule
/// (ROUTE-CONFLICT-REFUSE, `port_routes::patterns_conflict`): walking segment by segment, equal
/// literals continue, differing literals or a literal beside a parameter or catch-all diverge, and two
/// parameters of different names, a parameter beside a catch-all, or two catch-alls collide.
fn patterns_conflict(a: &str, b: &str) -> bool {
    let catch_all = |s: &str| s.starts_with("{*") && s.ends_with('}');
    let param = |s: &str| s.starts_with('{') && s.ends_with('}') && !catch_all(s);
    for (x, y) in a.split('/').zip(b.split('/')) {
        let literal = |s: &str| !catch_all(s) && !param(s);
        if literal(x) && literal(y) {
            if x != y {
                return false;
            }
        } else if literal(x) || literal(y) {
            return false;
        } else if param(x) && param(y) {
            if x != y {
                return true;
            }
        } else {
            return true;
        }
    }
    false
}

/// CORE MOUNTS THE WHOLE DECLARED TABLE: core refuses a plane at admission when two routes of one
/// mounted surface (data, admin, recovery) collide in its router (BUSBAR-9007 "route pattern
/// /{pool}/v1/messages conflicts with /{provider}/{model}/v1/messages"); one pattern declared twice
/// collides only when the routes share a method.
#[test]
fn no_two_declared_routes_conflict_in_core_s_router() {
    let surface = |r: &Route| r.flags & (plane::ROUTE_ADMIN | plane::ROUTE_RECOVERY);
    for (i, a) in ROUTES.iter().enumerate() {
        for b in ROUTES[i + 1..].iter().filter(|b| surface(b) == surface(a)) {
            let clash = if a.path == b.path {
                a.methods & b.methods != 0
            } else {
                patterns_conflict(a.path, b.path)
            };
            assert!(!clash, "route pattern {} conflicts with {}", a.path, b.path);
        }
    }
    // The 1.5.5 convenience surfaces keep their paths; they share their first segment's name.
    let paths: BTreeSet<&str> = ROUTES.iter().map(|r| r.path).collect();
    assert!(paths.contains("/v1/ag-ui/{pool}"));
    assert!(paths.contains("/v1/ui-message-stream/{pool}"));
    assert!(paths.contains("/{name}/v1/messages"));
    assert!(paths.contains("/{name}/{model}/v1/messages"));
}

#[test]
fn the_routes_follow_the_describe_rules() {
    let ids: BTreeSet<u32> = ROUTES.iter().map(|r| r.id).collect();
    assert_eq!(ids.len(), ROUTES.len(), "a route id is declared twice");
    for r in ROUTES {
        let special = r.flags & !plane::ROUTE_CATALOG;
        if r.flags & plane::ROUTE_RECOVERY != 0 {
            assert_eq!(
                r.flags,
                plane::ROUTE_RECOVERY,
                "ROUTE_RECOVERY combines with no bit"
            );
            assert_eq!(r.methods, GET, "a recovery route is GET only");
            assert_eq!(
                r.caller,
                plane::CALLER_HOLDER,
                "a recovery route is a credential holder's"
            );
        } else if r.flags & plane::ROUTE_CATALOG != 0 {
            assert_eq!(special, 0);
            assert_eq!(r.methods, GET, "a catalog route is a listing");
        } else if r.flags & plane::ROUTE_ADMIN != 0 {
            assert_eq!(
                r.flags,
                plane::ROUTE_ADMIN,
                "ROUTE_ADMIN combines with no bit"
            );
            assert_eq!(r.methods, GET, "an admin view is GET only");
            assert_eq!(
                r.caller,
                plane::CALLER_HOLDER,
                "an admin route states HOLDER (core runs its admin chain because of ROUTE_ADMIN)"
            );
        }
        assert_eq!(r.flags & (plane::ROUTE_LINE | plane::ROUTE_UPGRADE), 0);
        assert!(r.path.starts_with('/'));
    }
}

#[test]
fn only_the_webhook_receiver_is_core_verified_and_it_is_post_only() {
    for r in ROUTES {
        let signed = r.caller == plane::CALLER_SIGNED;
        assert_eq!(signed, r.id == id::WEBHOOK, "route {}", r.id);
        if signed {
            assert_eq!(r.methods, POST);
            assert_eq!(r.flags, 0, "a signed route is a data route");
        }
    }
}

/// E01 PHASE 2 (1.6.0): every route states its caller class alone, a credential holder's but the
/// signed webhook receiver: an admin view is HOLDER with ROUTE_ADMIN, and the Bedrock routes stay
/// HOLDER (a SigV4 caller is a holder whose verifier the operator binds; PM ruling (b)).
#[test]
fn every_route_but_the_webhook_is_a_credential_holders() {
    for r in ROUTES {
        if r.id == id::WEBHOOK {
            continue;
        }
        assert_eq!(r.caller, plane::CALLER_HOLDER, "route {}", r.id);
    }
}

/// THE ADMITTED DESCRIBE STATES NO RETIRED ITEM (E01 phase 2, 1.6.0): the real describe entry point's
/// answer holds no tag on `plane::RETIRED_TAGS` (no route mask item, no route credential header, no
/// D_DIALECT* row, no CAT_MODEL), every D_ROUTE states `RouteRec.auth` 0, and each route states exactly
/// one D_ROUTE_CALLER with a class core knows.
#[test]
fn the_describe_answer_states_no_retired_item_and_every_route_its_class_alone() {
    use busbar_plugin_abi::host::{Host, HostFns};
    use busbar_plugin_abi::plugin::__rt::{host::OutLease, image::Admitted};
    use busbar_plugin_abi::records::Records;
    use busbar_plugin_abi::types::Status;

    static HOST: Host = Host::new(
        0,
        HostFns {
            now: None,
            mono: None,
            random: None,
            crypto: None,
            log: None,
            log_level: None,
            grow: None,
            deployment: None,
            service: None,
        },
    );
    let image = Admitted::linked(&crate::PLUGIN).expect("linked plane");
    let mut out = OutLease::new(vec![0; 65536], 65536).expect("answer storage");
    assert_eq!(image.describe(&HOST, &mut out), Status::OK);
    let items: Vec<(u16, Vec<u8>)> = out.with_answer(|bytes| {
        Records::new(bytes)
            .map(|r| r.expect("describe record"))
            .map(|r| (r.tag, r.body.to_vec()))
            .collect()
    });
    let word = |body: &[u8], at: usize| {
        u32::from_le_bytes(body[at * 4..at * 4 + 4].try_into().expect("a u32"))
    };
    for (tag, _) in &items {
        assert!(
            !plane::RETIRED_TAGS.contains(tag),
            "the describe states retired tag {tag:#06x}"
        );
    }
    let routes: Vec<&Vec<u8>> = items
        .iter()
        .filter(|(t, _)| *t == tag::D_ROUTE)
        .map(|(_, b)| b)
        .collect();
    assert_eq!(routes.len(), ROUTES.len());
    for body in routes {
        let route = word(body, 0);
        assert_eq!(word(body, 3), 0, "route {route} states a mask");
        let classes: Vec<u32> = items
            .iter()
            .filter(|(t, b)| *t == tag::D_ROUTE_CALLER && word(b, 0) == route)
            .map(|(_, b)| word(b, 1))
            .collect();
        let want = ROUTES
            .iter()
            .find(|r| r.id == route)
            .expect("declared")
            .caller;
        assert_eq!(classes, vec![want], "route {route}");
        assert!((plane::CALLER_HOLDER..=plane::CALLER_SIGNED).contains(&want));
    }
    // One D_PROTOCOL_AUTH per protocol word at most, each naming a word the describe states.
    let words: BTreeSet<Vec<u8>> = items
        .iter()
        .filter(|(t, _)| *t == tag::D_PROVIDER_PROTOCOL)
        .map(|(_, b)| b.clone())
        .collect();
    let bindings = items
        .iter()
        .filter(|(t, _)| *t == tag::D_PROTOCOL_AUTH)
        .count();
    assert_eq!(bindings, PROTOCOL_AUTH.len());
    assert_eq!(words.len(), PROTOCOL_AUTH.len());
}

#[test]
fn there_is_one_typed_credential_row_per_dialect_in_dialect_order() {
    let rows: Vec<&str> = PROTOCOL_AUTH.iter().map(|(d, _)| *d).collect();
    let declared: BTreeSet<&str> = dialect_words().collect();
    assert_eq!(rows.len(), declared.len());
    assert_eq!(rows.iter().copied().collect::<BTreeSet<_>>(), declared);
    for (dialect, presentation) in PROTOCOL_AUTH {
        match presentation {
            Presentation::Header {
                key_header,
                own_header,
                passthrough_header,
                families,
            } => {
                for h in [key_header, own_header, passthrough_header]
                    .into_iter()
                    .flatten()
                {
                    assert!(
                        charset(h) && h.bytes().all(|b| !b.is_ascii_uppercase()),
                        "{dialect}: {h}"
                    );
                }
                for (prefix, header, _) in *families {
                    assert!(charset(prefix) && charset(header), "{dialect}: {prefix}");
                }
            }
            Presentation::Sign {
                service,
                region_after,
                region_default,
            } => {
                assert!(charset(service) && charset(region_default));
                assert!(region_after.iter().all(|l| charset(l)));
            }
        }
    }
}

/// The rows the plane binds from (D_PROTOCOL_AUTH): anthropic with two key families, gemini on `x-goog-api-key` for
/// all three presentations, three bearer dialects, bedrock signing for `bedrock` in `us-east-1` by default.
#[test]
fn the_six_rows_are_the_ones_the_interface_states() {
    let row = |d: &str| {
        PROTOCOL_AUTH
            .iter()
            .find(|(n, _)| *n == d)
            .map(|(_, p)| *p)
            .unwrap()
    };
    assert_eq!(
        row("anthropic"),
        Presentation::Header {
            key_header: Some("x-api-key"),
            own_header: Some("x-api-key"),
            passthrough_header: None,
            families: &[("sk-ant-api", "x-api-key", true), ("sk-ant-oat", "", false)],
        }
    );
    assert_eq!(
        row("gemini"),
        Presentation::Header {
            key_header: Some("x-goog-api-key"),
            own_header: Some("x-goog-api-key"),
            passthrough_header: Some("x-goog-api-key"),
            families: &[],
        }
    );
    for bearer in ["openai", "responses", "cohere"] {
        assert_eq!(row(bearer), BEARER);
    }
    assert_eq!(
        row("bedrock"),
        Presentation::Sign {
            service: "bedrock",
            region_after: &[
                "bedrock-runtime",
                "bedrock-runtime-fips",
                "bedrock",
                "bedrock-fips"
            ],
            region_default: "us-east-1",
        }
    );
}

#[test]
fn the_usage_classes_are_unique_well_formed_and_cover_every_class_the_codec_reports() {
    let classes: Vec<&str> = usage_classes().map(|(c, _)| c).collect();
    let unique: BTreeSet<&str> = classes.iter().copied().collect();
    assert_eq!(unique.len(), classes.len(), "a class is declared twice");
    for c in &classes {
        assert!(
            (1..=64).contains(&c.len())
                && c.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'_' | b'.' | b':')),
            "{c}"
        );
    }
    for token in TOKEN_CLASSES {
        assert!(unique.contains(token));
    }
    assert!(unique.contains(FEE_CLASS));
    for (class, _) in OPEN_CLASSES {
        assert!(unique.contains(class), "open class {class} is not declared");
    }
    for class in TIER_CLASSES {
        assert!(unique.contains(class), "tier class {class} is not declared");
    }
}

/// THE PLANE DECLARES ONE UNIT SUM (D_UNIT_SUM 0x01C8): `tokens` over exactly its four token classes,
/// each one it declares, read back by the engine's own loader rule (`unit_sum::read`).
#[test]
fn the_tokens_sum_is_the_four_token_classes() {
    use busbar_plugin_abi::unit_sum;
    assert_eq!(tag::D_UNIT_SUM, 0x01C8);
    let declared: BTreeSet<&str> = usage_classes().map(|(c, _)| c).collect();
    let body = tokens_sum_item();
    let sum = unit_sum::read(&body, &|class| declared.contains(class)).expect("a loadable sum");
    assert_eq!(sum.name, "tokens");
    assert_eq!(
        sum.classes.collect::<Result<Vec<_>, _>>(),
        Ok(vec!["input", "output", "cache_read", "cache_write"])
    );
}

/// THE PLANE NAMES ITS OWN REQUEST FIELDS (D_PROJECT_KEY 0x01A6): exactly `max_tokens`, the name the
/// client's output cap is stated under (PROJECT_FIELD) and a hook reads it by, well formed by the
/// loader's rule (`[a-z][a-z0-9_.]{0,63}`, unique, at most 64).
#[test]
fn the_projection_keys_are_max_tokens_alone() {
    assert_eq!(tag::D_PROJECT_KEY, 0x01A6);
    assert_eq!(tag::PROJECT_FIELD, 0x015B);
    assert_eq!(
        PROJECT_KEYS,
        ["max_tokens", "tool_count", "message_count", "system_chars"]
    );
    assert_eq!(FIELD_MAX_TOKENS, "max_tokens");
    assert_eq!(FIELD_TOOL_COUNT, "tool_count");
    let unique: BTreeSet<&str> = PROJECT_KEYS.iter().copied().collect();
    assert_eq!(unique.len(), PROJECT_KEYS.len());
    for key in PROJECT_KEYS {
        let mut bytes = key.bytes();
        assert!(key.len() <= 64, "{key}");
        assert!(
            bytes.next().is_some_and(|b| b.is_ascii_lowercase()),
            "{key}"
        );
        assert!(
            bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.')),
            "{key}"
        );
    }
}

/// The schema names exactly the plane-owned keys the 1.5.5 grammar had, minus `protocol` (core's), plus
/// `path` and `path_base` (how this plane composes its request path; core composes none), and
/// is the closed object IF §8.6 provider keys require; the dialects' static options are its patterns.
#[test]
fn the_provider_schema_owns_the_entry_keys_but_protocol() {
    let schema: Value = tree::read_str(&provider_schema());
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    let owned: BTreeSet<String> = schema["properties"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, _)| key.to_string())
        .collect();
    let want: BTreeSet<String> = [
        "path",
        "path_base",
        "error_map",
        "max_output_key",
        "anthropic_adaptive_thinking",
        "native_structured_output",
        "model_capabilities",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(owned, want);
    assert!(!owned.contains("protocol"));
    // docs/providers.md: `error_map` is optional (default `{}`), so a catalog entry without one loads.
    assert!(
        schema.as_object().unwrap().get(&"required").is_none(),
        "the plane requires no provider key"
    );
    let row = &schema["properties"]["model_capabilities"]["items"];
    assert_eq!(
        row["additionalProperties"], false,
        "a capabilities row denies unknown keys"
    );
}

/// Every static option a dialect takes is a pattern of the schema, a head field in any case and a query
/// parameter exactly, so a 1.5.5 provider block naming one still loads; a credential field matches none.
#[test]
fn every_dialect_option_is_a_provider_schema_pattern() {
    let schema: Value = tree::read_str(&provider_schema());
    let patterns = schema["patternProperties"].as_object().unwrap();
    let matches = |key: &str| {
        patterns.iter().any(|(pattern, _)| {
            let body = pattern.trim_start_matches('^').trim_end_matches('$');
            // Each pattern is a sequence of `[Xx]` classes and literal characters.
            let mut want = body.chars().peekable();
            let mut got = key.chars();
            loop {
                match (want.next(), got.next()) {
                    (None, None) => return true,
                    (Some('['), Some(c)) => {
                        let upper = want.next();
                        let lower = want.next();
                        let _close = want.next();
                        if upper != Some(c) && lower != Some(c) {
                            return false;
                        }
                    }
                    (Some(w), Some(c)) if w == c => {}
                    _ => return false,
                }
            }
        })
    };
    for dialect in DIALECTS {
        for option in crate::options::catalogue(dialect.name) {
            assert!(matches(option.name), "{}", option.name);
            if option.place == crate::options::Place::Header {
                assert!(
                    matches(&option.name.to_ascii_lowercase()),
                    "{}",
                    option.name
                );
                assert!(
                    matches(&option.name.to_ascii_uppercase()),
                    "{}",
                    option.name
                );
            }
        }
    }
    assert!(matches("api-version"));
    assert!(!matches("API-VERSION"), "a query parameter matches exactly");
    for credential in ["authorization", "x-api-key", "api_key", "base_url"] {
        assert!(!matches(credential), "{credential}");
    }
}

/// The InvokeModel envelope is a dialect word of its own, signed as bedrock is.
#[test]
fn the_invoke_envelope_is_declared_and_signed_as_bedrock() {
    let words: Vec<&str> = dialect_words().collect();
    assert!(words.contains(&crate::exchange::invoke::PROTOCOL));
    assert_eq!(words.len(), DIALECTS.len() + 1);
    let row = |d: &str| PROTOCOL_AUTH.iter().find(|(n, _)| *n == d).map(|(_, p)| *p);
    assert_eq!(row(crate::exchange::invoke::PROTOCOL), row("bedrock"));
}

/// THE PLANE STATES ITS OWN OUTBOUND BINDINGS (E01 phase 2, 1.6.0: D_PROTOCOL_AUTH replaces the typed
/// D_DIALECT_AUTH rows): per protocol word, the style and settings byte for byte what core derived from
/// the row before, so a keyed provider entry with no `auth:` is bound exactly as in 1.5.5. Bedrock (and the
/// InvokeModel envelope) states the signer's host-label rule instead of a region core read from the host.
#[test]
fn every_protocol_word_states_the_binding_core_derived_from_its_row() {
    const SIGN: &str = r#"{"service":"bedrock","region_after":["bedrock-runtime","bedrock-runtime-fips","bedrock","bedrock-fips"],"region_default":"us-east-1"}"#;
    let want: &[(&str, &str, &str)] = &[
        (
            "anthropic",
            "api-key",
            r#"{"header":"x-api-key","own":{"header":"x-api-key"},"passthrough":{},"families":[{"prefix":"sk-ant-api","header":"x-api-key","trim_start":true},{"prefix":"sk-ant-oat"}],"protocol":"anthropic"}"#,
        ),
        (
            "openai",
            "bearer",
            r#"{"own":{},"passthrough":{},"families":[],"protocol":"openai"}"#,
        ),
        (
            "responses",
            "bearer",
            r#"{"own":{},"passthrough":{},"families":[],"protocol":"responses"}"#,
        ),
        (
            "cohere",
            "bearer",
            r#"{"own":{},"passthrough":{},"families":[],"protocol":"cohere"}"#,
        ),
        (
            "gemini",
            "api-key",
            r#"{"header":"x-goog-api-key","own":{"header":"x-goog-api-key"},"passthrough":{"header":"x-goog-api-key"},"families":[],"protocol":"gemini"}"#,
        ),
        ("bedrock", "sigv4", SIGN),
        (crate::exchange::invoke::PROTOCOL, "sigv4", SIGN),
    ];
    let stated: BTreeSet<&str> = PROTOCOL_AUTH.iter().map(|(w, _)| *w).collect();
    assert_eq!(stated.len(), PROTOCOL_AUTH.len(), "a word is stated twice");
    assert_eq!(
        stated,
        want.iter().map(|(w, _, _)| *w).collect::<BTreeSet<_>>()
    );
    for &(word, style, settings) in want {
        let (_, presentation) = PROTOCOL_AUTH
            .iter()
            .find(|(w, _)| *w == word)
            .expect("stated");
        let (got_style, got_settings) = presentation.binding(word);
        assert_eq!(got_style, style, "{word}");
        assert_eq!(got_settings, settings, "{word}");
        assert!(
            settings.len() <= 4096,
            "{word}: settings over the item bound"
        );
        assert!(
            settings.starts_with('{') && tree::try_read(settings).is_some(),
            "{word}: settings is a JSON object"
        );
    }
}

/// The 1.5.5 default routing score: the mean of a candidate's input and output token rates.
#[test]
fn only_the_input_and_output_token_classes_carry_an_expected_amount() {
    for (class, _) in usage_classes() {
        let expected = expected_units(class);
        if class == "input" || class == "output" {
            assert_eq!(expected, 0.5, "{class}");
        } else {
            assert!(expected.is_nan(), "{class}");
        }
    }
}

/// THE EIGHT v1.5.5 ENDPOINTS ARE DECLARED (inbound gap G5): embeddings, moderations, images, the
/// three audio operations, Cohere embed and rerank. Each is a POST a principal calls, walks core's
/// pools and opens a unit, as chat does. The codec already serves each path; without its route
/// core never mounts it.
#[test]
fn the_eight_one_shot_endpoints_are_declared() {
    use crate::route_record::{Admission, Callers, Money, Scope};
    let wanted = [
        "/v1/embeddings",
        "/v1/moderations",
        "/v1/images/generations",
        "/v1/audio/transcriptions",
        "/v1/audio/translations",
        "/v1/audio/speech",
        "/v2/embed",
        "/v2/rerank",
    ];
    for path in wanted {
        let route = ROUTES
            .iter()
            .find(|route| route.path == path)
            .unwrap_or_else(|| panic!("{path} is not declared"));
        assert_eq!(route.methods, POST, "{path}");
        assert_eq!(route.flags, 0, "{path}");
        assert_eq!(route.caller, plane::CALLER_HOLDER, "{path}");
        assert_eq!(
            route.admission,
            Admission {
                scope: Scope::Walk("pool"),
                money: Money::Unit,
                callers: Callers::Shared,
            },
            "{path}"
        );
    }
}

/// EVERY ROUTE STATES ITS RECORD, and the record agrees with the route's class and callers: a
/// listing walks the key's pools and moves no money; the signed webhook states scope none and
/// money none; every other route walks `pool` with a unit.
#[test]
fn every_route_states_a_record_that_fits_its_class() {
    use crate::route_record::{Money, Scope};
    for route in ROUTES {
        if route.flags & plane::ROUTE_CATALOG != 0 {
            assert_eq!(route.admission.scope, Scope::Walk("pool"), "{}", route.path);
            assert_eq!(route.admission.money, Money::None, "{}", route.path);
        } else if route.caller == plane::CALLER_SIGNED || route.flags & plane::ROUTE_ADMIN != 0 {
            assert_eq!(route.admission.scope, Scope::None, "{}", route.path);
            assert_eq!(route.admission.money, Money::None, "{}", route.path);
        } else {
            assert_eq!(route.caller, plane::CALLER_HOLDER, "{}", route.path);
            assert_eq!(route.admission.scope, Scope::Walk("pool"), "{}", route.path);
            // The token count included: a unit opens, so core counts it against the request limits.
            assert_eq!(route.admission.money, Money::Unit, "{}", route.path);
        }
    }
}

/// THE INTERACTIONS ROUTES KEEP STATE PER CALLER: a create opens the caller's durable work and
/// usage custody (WORK_OPEN, OBS_CREATE) and a stored operation reattaches it, so both routes state
/// CALLERS_DISTINCT (2) in their record's fourth word; core drives that custody on a DATA unit only
/// for a verified caller on such a route. Every other route states CALLERS_SHARED (1).
#[test]
fn only_the_interactions_routes_keep_state_per_caller() {
    for route in ROUTES {
        let item = route.admission.item(route.id);
        let distinct = matches!(route.id, id::INTERACTIONS | id::INTERACTION);
        let want: u32 = if distinct { 2 } else { 1 };
        assert_eq!(
            &item[12..16],
            &want.to_le_bytes(),
            "route {} {}",
            route.id,
            route.path
        );
    }
}

/// THE TOKEN COUNT IS DECLARED beside Messages and governed as one (owner ruling, 19 Nov): the same
/// method, callers and caller class, the key's pools walked under `pool` (an ungranted model is refused
/// before any dial), and the same admission: a unit opens, so core admits the count against the key's
/// and its groups' request limits and seals its one audit record. No money moves on it: the plane states
/// no usage and no request fee for a count (`plane_tests`).
#[test]
fn the_count_tokens_route_is_declared_beside_messages_and_admitted_as_one() {
    use crate::route_record::{Admission, Callers, Money, Scope};
    let find = |path: &str| {
        ROUTES
            .iter()
            .find(|r| r.path == path)
            .unwrap_or_else(|| panic!("{path} is not declared"))
    };
    let messages = find("/v1/messages");
    let count = find("/v1/messages/count_tokens");
    assert_eq!(count.id, id::COUNT_TOKENS);
    assert_eq!(
        (count.methods, count.flags, count.caller,),
        (messages.methods, messages.flags, messages.caller,)
    );
    assert_eq!(
        count.admission,
        Admission {
            scope: Scope::Walk("pool"),
            money: Money::Unit,
            callers: Callers::Shared,
        }
    );
    assert_eq!(count.admission, messages.admission);
}

#[test]
fn session_ceiling_is_stated_as_300_seconds() {
    // D_SESSION_CEILING_S (0x019C) is a U64Rec in whole seconds; the LLM plane states 300 s.
    assert_eq!(tag::D_SESSION_CEILING_S, 0x019C);
    let body = session_ceiling_item();
    assert_eq!(body, 300u64.to_le_bytes().to_vec());
}

/// THE PLANE OWNS ONE ROOT TERM (ARCH D1, D1b): `pools`, and the 1.5.5 roots it adopts move into it.
/// `limits.request_body_max_bytes` is never moved: it is core's inbound body cap as well.
#[test]
fn the_root_term_is_pools_and_the_legacy_roots_move_into_it() {
    assert_eq!(crate::pools::ROOT_TERM, "pools");
    let froms: BTreeSet<&str> = ADOPTED_ROOTS.iter().map(|(from, _)| *from).collect();
    assert_eq!(froms.len(), ADOPTED_ROOTS.len(), "a root is adopted twice");
    assert!(ADOPTED_ROOTS.len() <= 32);
    assert!(froms.contains("models"));
    assert!(froms.contains("limits.default_max_tokens"));
    assert!(froms.contains("limits.reasoning_effort_budgets"));
    assert!(!froms.contains("limits.request_body_max_bytes"));
    for (from, into) in ADOPTED_ROOTS {
        for path in [from, into] {
            assert!(
                path.len() <= 128
                    && path.split('.').all(|label| !label.is_empty()
                        && label.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')),
                "{path}"
            );
        }
    }
}

/// Every route states its caller class, the one thing core admits it by (no mask): the
/// webhook receiver is the one signed sender, every other route a credential holder's.
#[test]
fn every_route_states_the_caller_class_core_admits_it_by() {
    for r in ROUTES {
        let class = if r.id == id::WEBHOOK {
            plane::CALLER_SIGNED
        } else {
            plane::CALLER_HOLDER
        };
        assert_eq!(r.caller, class, "route {}", r.id);
    }
}

/// GENERIC-MEMBERS: the plane states its scope kind (D_CHECKED_KIND 0x019D) and its want key (D_WANT_KEY
/// 0x01A3) in the grammar the loader admits: the kind `[a-z][a-z0-9_]{0,63}`, the key at most 64 bytes of
/// `[A-Za-z0-9_.]`, none twice. `pool` is the walk kind of every walking route, so the stated kind adds no
/// new grant; `context_max` is the capacity a size refusal raises.
#[test]
fn the_scope_kind_and_the_want_key_are_stated_in_the_loader_s_grammar() {
    assert_eq!((tag::D_CHECKED_KIND, tag::D_WANT_KEY), (0x019D, 0x01A3));
    assert_eq!(CHECKED_KINDS, ["pool"]);
    assert_eq!(WANT_KEYS, ["context_max"]);
    for kind in CHECKED_KINDS {
        assert!(
            busbar_plugin_abi::resource_admission::valid_kind(kind),
            "{kind}"
        );
    }
    for key in WANT_KEYS {
        assert!(
            (1..=64).contains(&key.len())
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.'),
            "{key}"
        );
    }
    assert!(ROUTES
        .iter()
        .any(|r| r.admission.scope == crate::route_record::Scope::Walk("pool")));
}

/// THE ADMIN VIEWS (ARCH D4): `/pools` and `/models` are the plane's ROUTE_ADMIN routes, and the OpenAPI
/// fragment covers exactly them and states no `security` (core adds its admin auth).
#[test]
fn the_admin_views_are_declared_with_their_fragment() {
    let admin: BTreeSet<&str> = ROUTES
        .iter()
        .filter(|r| r.flags & plane::ROUTE_ADMIN != 0)
        .map(|r| r.path)
        .collect();
    assert_eq!(admin, BTreeSet::from(["/models", "/pools"]));
    let fragment: Value = tree::read_str(ADMIN_OPENAPI);
    let paths: BTreeSet<&str> = fragment
        .as_object()
        .expect("an object")
        .iter()
        .map(|(key, _)| key)
        .filter(|key| *key != "components")
        .collect();
    assert_eq!(paths, admin);
    assert!(!ADMIN_OPENAPI.contains("\"security\""));
}

#[test]
fn the_admin_models_schema_accepts_explicit_nulls_in_the_view() {
    use serde_json::json;

    let block = json!({
        "models": {
            "named": {
                "provider": "p",
                "protocol": null,
                "upstream_model": null,
                "default_max_tokens": null,
                "max_concurrent": null,
                "max_requests": 12,
                "attempt_timeout_ms": null,
                "reasoning": null,
                "prompt_caching": null,
                "resource": null
            },
            "inline": { "provider": null, "protocol": "openai" }
        }
    });
    let settings = crate::settings::Settings::read(block.clone()).unwrap();
    let mut view = settings.pools.models_view();
    assert_eq!(view, block);

    let fragment: serde_json::Value = serde_json::from_str(ADMIN_OPENAPI).unwrap();
    let model_schema = &fragment["components"]["schemas"]["LlmModels"];
    let validator = jsonschema::draft202012::new(model_schema).unwrap();
    validator.validate(&view).unwrap();

    view["models"]["named"]["max_requests"] = serde_json::Value::Null;
    assert!(!validator.is_valid(&view));
}

#[test]
fn admin_models_projects_only_public_fields_from_inline_connections() {
    let block = serde_json::json!({"models":{
        "named":{"provider":"shared", "reasoning":false},
        "inline":{"dialect":"openai", "default_max_tokens":128, "upstream_model":null,
            "destination":"private-endpoint", "credential":{"ref":"private-reference"},
            "future_connection_option":{"nested":true}}
    }});
    let settings = crate::settings::Settings::read(block).unwrap();
    assert_eq!(
        settings.pools.models_view(),
        serde_json::json!({"models":{
            "named":{"provider":"shared", "reasoning":false},
            "inline":{"protocol":"openai", "default_max_tokens":128, "upstream_model":null}
        }})
    );
}

/// THE DOCUMENTED SPANS ARE STATED (observability.md, request-path spans): `named`, `adhoc`,
/// `gemini_ingress`, `bedrock_converse` and `bedrock_converse_stream` each on their route, the Anthropic
/// Messages route none, and the two label facts `ingress` and `op` are declared (FK_LABEL) so core's
/// `forward` span keeps its four documented fields.
#[test]
fn the_documented_spans_are_stated() {
    let spans: Vec<(&str, &str)> = ROUTES
        .iter()
        .filter_map(|r| r.span.map(|s| (r.path, s)))
        .collect();
    assert_eq!(
        spans,
        [
            ("/v1beta/models/{*rest}", "gemini_ingress"),
            ("/v1/models/{*rest}", "gemini_ingress"),
            ("/model/{model}/converse", "bedrock_converse"),
            ("/model/{model}/converse-stream", "bedrock_converse_stream"),
            ("/{name}/v1/messages", "named"),
            ("/{name}/{model}/v1/messages", "adhoc"),
        ]
    );
    for r in ROUTES.iter().filter(|r| r.path == "/v1/messages") {
        assert!(r.span.is_none(), "a route read as Anthropic states no span");
    }
    for r in ROUTES {
        if let Some(name) = r.span {
            assert!(
                name.len() <= 32
                    && name.starts_with(|c: char| c.is_ascii_lowercase())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "{name}"
            );
            assert!(!matches!(name, "forward" | "forward_once"), "{name}");
        }
    }
    let labels: Vec<(u32, &str)> = LABEL_FACTS.to_vec();
    assert_eq!(labels, [(0x300, "ingress"), (0x301, "op")]);
    for (key, name) in labels {
        assert!((plane::FACT_KEY_FIRST..=plane::FACT_KEY_LAST).contains(&key));
        assert!(charset(name));
    }
    // The record facts core fills (`model` served, `pool` named) take the next keys, one per source.
    assert_eq!(
        RECORD_FACTS.to_vec(),
        [
            (0x302, plane::FK_CORE_SERVED, "model"),
            (0x303, plane::FK_CORE_NAMED, "pool"),
        ]
    );
    for &(key, _, name) in RECORD_FACTS {
        assert!((plane::FACT_KEY_FIRST..=plane::FACT_KEY_LAST).contains(&key));
        assert!(charset(name));
        assert!(LABEL_FACTS.iter().all(|&(label, _)| label != key));
    }
}

/// THE ENTRY SPAN IS CHOSEN BY HEAD FIELDS FIRST (observability.md; 1.5.5 proto/detect.rs rung 1): the
/// head rules are the ladder's head rung in its order; Bedrock's keeps the Converse routes' own spans
/// and opens none elsewhere, Anthropic's open none, Gemini's opens `gemini_ingress`. They are read on
/// every dialect arrival but the two convenience surfaces (read by their path ahead of the ladder) and
/// the routes the plane answers itself.
#[test]
fn the_head_rules_are_the_ladders_head_rung() {
    let rules: Vec<(&str, Option<&str>, Option<&str>)> = HEAD_SPANS
        .iter()
        .map(|&(field, prefix, span, _)| (field, prefix, span))
        .collect();
    assert_eq!(
        rules,
        [
            ("authorization", Some("AWS4-HMAC-SHA256"), None),
            ("anthropic-version", None, None),
            ("anthropic-beta", None, None),
            ("x-goog-api-key", None, Some("gemini_ingress")),
            ("x-api-key", None, None),
        ]
    );
    let kept: Vec<Option<&str>> = HEAD_SPANS[0]
        .3
        .iter()
        .map(|id| ROUTES.iter().find(|r| r.id == *id).and_then(|r| r.span))
        .collect();
    assert_eq!(
        kept,
        [Some("bedrock_converse"), Some("bedrock_converse_stream")]
    );
    assert!(HEAD_SPANS[1..].iter().all(|rule| rule.3.is_empty()));
    let unread: Vec<&str> = ROUTES
        .iter()
        .filter(|r| !read_by_ladder(r.id))
        .map(|r| r.path)
        .collect();
    for path in [
        "/{name}/v1/messages",
        "/{name}/{model}/v1/messages",
        "/v1/ag-ui/{pool}",
        "/v1/ui-message-stream/{pool}",
    ] {
        assert!(unread.contains(&path), "{path} is read ahead of the ladder");
    }
    for path in [
        "/v1/messages",
        "/v1/chat/completions",
        "/v1beta/models/{*rest}",
        "/model/{model}/converse",
    ] {
        assert!(!unread.contains(&path), "{path} is read by the ladder");
    }
}

/// Every 1.5.5 usage column, API member and rate-card field maps to a class this plane declares, and
/// every token class has its 1.5.5 names.
#[test]
fn every_legacy_name_maps_to_a_declared_class() {
    let classes: BTreeSet<&str> = usage_classes().map(|(class, _)| class).collect();
    let froms: BTreeSet<&str> = LEGACY_CLASSES.iter().map(|(from, _)| *from).collect();
    assert_eq!(
        froms.len(),
        LEGACY_CLASSES.len(),
        "a legacy name is listed twice"
    );
    assert!(LEGACY_CLASSES.len() <= 64);
    for (from, class) in LEGACY_CLASSES {
        assert!(classes.contains(class), "{from} -> {class}");
    }
    for token in TOKEN_CLASSES {
        assert!(
            LEGACY_CLASSES.iter().any(|(_, class)| *class == token),
            "{token} has its 1.5.5 names"
        );
    }
    assert_eq!(MEMBER_PATH, "/models/*");
    assert_eq!(GROUP_PATH, "/*");
}

/// RULING (c) EXACT PER PROTOCOL: every 1.5.5 rate-card field this plane maps has, for every 1.5.5
/// protocol word, one row `<field>.<protocol>` naming a declared token class, and the rows are the truth
/// table read from the v1.5.5 readers (writes inside input on `openai`/`responses`, cached reads inside
/// input on `cohere`, every other tier its own); the legacy names stay unique and within 64.
#[test]
fn every_1_5_5_rate_field_converts_by_every_1_5_5_protocol() {
    let fields = [
        "input_utok",
        "output_utok",
        "cache_read_utok",
        "cache_write_utok",
    ];
    let protocols = [
        "anthropic",
        "bedrock",
        "openai",
        "responses",
        "gemini",
        "cohere",
    ];
    let all: Vec<&str> = LEGACY_CLASSES
        .iter()
        .chain(LEGACY_PROTOCOL_CLASSES)
        .map(|(from, _)| *from)
        .collect();
    let unique: BTreeSet<&str> = all.iter().copied().collect();
    assert_eq!(unique.len(), all.len(), "a legacy name is listed twice");
    assert!(all.len() <= 64);
    assert_eq!(
        LEGACY_PROTOCOL_CLASSES.len(),
        fields.len() * protocols.len()
    );
    for field in fields {
        let own = LEGACY_CLASSES
            .iter()
            .find(|(from, _)| *from == field)
            .map(|(_, class)| *class)
            .expect("the field is mapped");
        for protocol in protocols {
            let qualified = format!("{field}.{protocol}");
            let class = LEGACY_PROTOCOL_CLASSES
                .iter()
                .find(|(from, _)| *from == qualified)
                .map(|(_, class)| *class)
                .unwrap_or_else(|| panic!("{qualified} is stated"));
            assert!(TOKEN_CLASSES.contains(&class), "{qualified} -> {class}");
            let inside_input = (field == "cache_write_utok"
                && matches!(protocol, "openai" | "responses"))
                || (field == "cache_read_utok" && protocol == "cohere");
            let want = if inside_input { "input" } else { own };
            assert_eq!(class, want, "{qualified}");
        }
    }
}

/// MONEY-DECLARED-UNITS (DESIGN-REFINE point 8): every route's money units, stated. The two token
/// counts are counted units (D_ROUTE_CHARGES with no name): core admits them by grant, limits and
/// audit and never prices them nor refuses them for a budget. Every other route that opens a unit
/// states no item, so it charges every class this plane declares (tokens, open and tier classes, the
/// request fee) exactly as before; a route that opens no unit states none either.
#[test]
fn every_route_states_its_money_units() {
    use crate::route_record::Money;
    let declared: BTreeSet<&str> = usage_classes().map(|(class, _)| class).collect();
    for r in ROUTES {
        let counted = matches!(r.id, id::COUNT_TOKENS | id::BEDROCK_COUNT_TOKENS);
        let want: Option<&[&str]> = if counted { Some(&[]) } else { None };
        assert_eq!(r.charges, want, "route {} {}", r.id, r.path);
        if let Some(names) = r.charges {
            assert_eq!(
                r.admission.money,
                Money::Unit,
                "{}: charges where money moves",
                r.path
            );
            assert!(
                names.iter().all(|name| declared.contains(name)),
                "{}: only declared classes",
                r.path
            );
        }
    }
}

/// THE PLANE STATES THE METRIC WORDS CORE'S SERIES CARRY (D287, D_METRIC_LABEL 0x01B6 with nested ML_SLOT
/// 0x01B7 and ML_WORD 0x01B8; 0x01B5 is D_OUTPUT_CONTENT_TYPE): the `pool` and `model` label keys, its producer drive's name and the help
/// text of every family that spells them, each a pair the loader keeps (`metric_labels::pair_ok`), each
/// slot once, the words the 1.5.5 exposition carries; and the four noun slots (GENERIC-MEMBERS 3.1) in the
/// noun grammar core admits them under.
#[test]
fn the_plane_states_the_metric_words_of_core_s_series() {
    use busbar_contract::plane::metric_labels;
    assert_eq!(
        (tag::D_METRIC_LABEL, tag::ML_SLOT, tag::ML_WORD),
        (0x01B6, 0x01B7, 0x01B8)
    );
    let slots: BTreeSet<&str> = METRIC_LABELS.iter().map(|(slot, _)| *slot).collect();
    assert_eq!(slots.len(), METRIC_LABELS.len(), "a slot is stated twice");
    for &(slot, word) in METRIC_LABELS {
        if NOUN_SLOTS.contains(&slot) {
            // A noun word: 1..=64 bytes of `[a-z][a-z0-9_-]*` (the loader's noun grammar).
            let b = word.as_bytes();
            assert!(
                (1..=64).contains(&b.len())
                    && b[0].is_ascii_lowercase()
                    && b.iter()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(c)),
                "{slot} = {word:?}"
            );
        } else {
            assert!(metric_labels::pair_ok(slot, word), "{slot} = {word:?}");
        }
    }
    let word = |slot: &str| {
        METRIC_LABELS
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, w)| *w)
    };
    assert_eq!(word("member_set_label"), Some("pool"));
    assert_eq!(word("member_label"), Some("model"));
    assert_eq!(word("producer_drive"), Some("LlmProducerDrive"));
    assert_eq!(word("noun.member_set"), Some("pool"));
    assert_eq!(word("noun.member_sets"), Some("pools"));
    assert_eq!(word("noun.member"), Some("model"));
    assert_eq!(word("noun.members"), Some("models"));
    // The noun slots are the engine's own (ZW-128/136/147 read them by these names).
    assert_eq!(
        NOUN_SLOTS,
        [
            metric_labels::NOUN_MEMBER_SET,
            metric_labels::NOUN_MEMBER_SETS,
            metric_labels::NOUN_MEMBER,
            metric_labels::NOUN_MEMBERS
        ]
    );
    assert_eq!(
        NOUN_SLOTS,
        [
            "noun.member_set",
            "noun.member_sets",
            "noun.member",
            "noun.members"
        ]
    );
    let families: Vec<&str> = METRIC_LABELS
        .iter()
        .filter_map(|(slot, _)| metric_labels::help_family(slot))
        .collect();
    assert_eq!(
        families,
        [
            "busbar_requests_total",
            "busbar_plane_requests_total",
            "busbar_lane_request_duration_seconds",
            "busbar_upstream_attempts_total",
            "busbar_upstream_failures_total",
            "busbar_breaker_trips_total",
            "busbar_failovers_total",
            "busbar_route_policy_selections_total",
            "busbar_route_policy_rejections_total",
            "busbar_request_phase_duration_seconds",
            "busbar_bucket_tokens",
            "busbar_lane_state",
            "busbar_lane_available",
            "busbar_lane_recovery_hint_ms",
            "busbar_lane_inflight",
            "busbar_lane_available_permits",
            "busbar_pool_queued",
        ]
    );
    assert_eq!(
        word("help.busbar_requests_total"),
        Some("Total ingress requests, by ingress protocol, pool, and outcome")
    );
    assert_eq!(
        word("help.busbar_pool_queued"),
        Some("Per-pool requests currently parked in the on_exhausted queue bounded wait (scrape-time)")
    );
}

/// A ROUTE THAT STATES ITS REFUSAL ENVELOPE NAMES THE DIALECT ITS REFUSALS WEAR: core renders an
/// unverified caller's refusal through `render(RENDER_REFUSAL)` with no head the caller did not send,
/// and the path ladder names only Bedrock's Converse and `invoke` operations, so the route's own
/// dialect is what keeps InvokeModelWithResponseStream and CountTokens in Bedrock's 403 (PM
/// D-ENGINE-OWNER-Q-2) instead of the residual default's 401. No other route names one.
#[test]
fn every_refusal_envelope_route_names_its_refusal_dialect() {
    use crate::codec::registry::refusal_protocol;
    for r in ROUTES {
        assert_eq!(
            refusal_protocol(r.id).is_some(),
            r.refusal_envelope,
            "{}",
            r.path
        );
        if let Some(dialect) = refusal_protocol(r.id) {
            assert_eq!(
                crate::refusal::status_for(
                    dialect,
                    busbar_plugin_abi::fail::refused::R_AUTH_REQUIRED,
                    401
                ),
                403,
                "an unverified caller of {} hears Bedrock's 403",
                r.path
            );
        }
    }
}

/// INTERFACE-MOVE ROW 15 (BYOK-MODEL rule 1, D_PROTOCOL_CALLER_CARRIER): every protocol word this plane
/// serves states, through the real describe entry point, the head fields a caller may present ITS OWN
/// upstream key on (`upstream_credentials: passthrough`), in preference order: the carriers 1.5.5 read a
/// passthrough caller's credential from, in its fixed order, for every protocol alike (`Authorization:
/// Bearer`, then `x-api-key`, then `x-goog-api-key`). Absent, core refuses every passthrough member of the
/// plane at assembly. A protocol with no caller key (an ingress-only registration, which owns no provider
/// entry) states none. Each item is a header carrier with no flag, and `Bearer` is stated only on
/// `authorization`.
#[test]
fn every_protocol_word_states_the_1_5_5_caller_carriers_and_no_other_word_states_one() {
    use busbar_plugin_abi::auth;
    use busbar_plugin_abi::host::{Host, HostFns};
    use busbar_plugin_abi::plugin::__rt::{host::OutLease, image::Admitted};
    use busbar_plugin_abi::records::Records;
    use busbar_plugin_abi::types::Status;

    static HOST: Host = Host::new(
        0,
        HostFns {
            now: None,
            mono: None,
            random: None,
            crypto: None,
            log: None,
            log_level: None,
            grow: None,
            deployment: None,
            service: None,
        },
    );
    let image = Admitted::linked(&crate::PLUGIN).expect("linked plane");
    let mut out = OutLease::new(vec![0; 65536], 65536).expect("answer storage");
    assert_eq!(image.describe(&HOST, &mut out), Status::OK);
    let items: Vec<(u16, Vec<u8>)> = out.with_answer(|bytes| {
        Records::new(bytes)
            .map(|r| r.expect("describe record"))
            .map(|r| (r.tag, r.body.to_vec()))
            .collect()
    });
    let text = |body: &[u8]| std::str::from_utf8(body).expect("UTF-8").to_owned();
    let head = std::mem::size_of::<auth::CarrierRec>();
    let mut stated: Vec<(String, String, Option<String>)> = Vec::new();
    for (_, body) in items
        .iter()
        .filter(|(t, _)| *t == tag::D_PROTOCOL_CALLER_CARRIER)
    {
        let word = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().expect("a u32"));
        assert_eq!(word(0), auth::CF_HEADER, "a head field carrier");
        assert_eq!(word(4), 0, "no flag (no proof)");
        let mut parts = Records::new(&body[head..]).map(|r| r.expect("a nested record"));
        let protocol = parts.next().expect("the protocol word");
        assert_eq!(protocol.tag, rec::TEXT);
        let field = parts.next().expect("the field");
        assert_eq!(field.tag, auth::tag::DC_FIELD);
        let scheme = parts.next().map(|scheme| {
            assert_eq!(scheme.tag, auth::tag::DC_SCHEME);
            text(scheme.body)
        });
        assert!(parts.next().is_none(), "nothing after the carrier");
        stated.push((text(protocol.body), text(field.body), scheme));
    }
    let want: Vec<(&str, Option<&str>)> = vec![
        ("authorization", Some("Bearer")),
        ("x-api-key", None),
        ("x-goog-api-key", None),
    ];
    let words: BTreeSet<&str> = dialect_words().collect();
    assert_eq!(words.len(), DIALECTS.len() + 1, "every word served");
    for word in &words {
        let got: Vec<(&str, Option<&str>)> = stated
            .iter()
            .filter(|(w, ..)| w == word)
            .map(|(_, field, scheme)| (field.as_str(), scheme.as_deref()))
            .collect();
        assert_eq!(
            got, want,
            "{word}: the 1.5.5 caller carriers, in 1.5.5 order"
        );
    }
    assert!(want.len() <= plane::CALLER_CARRIERS_PER_PROTOCOL);
    for (word, ..) in &stated {
        assert!(
            words.contains(word.as_str()),
            "{word}: a caller carrier for a word that is no D_PROVIDER_PROTOCOL"
        );
    }
    let ingress_only: Vec<&str> = crate::codec::registry::arrivals()
        .map(|decl| decl.name)
        .filter(|name| !words.contains(name))
        .collect();
    assert!(!ingress_only.is_empty(), "the ingress-only registrations");
    for name in ingress_only {
        assert!(
            stated.iter().all(|(w, ..)| w != name),
            "{name}: no provider entry speaks it, so no caller key: no carrier"
        );
    }
}
