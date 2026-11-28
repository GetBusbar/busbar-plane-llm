// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The kind's conformance (IF section 14, through `busbar-plugin-test` only, no unsafe): the plane suite over the
//! plugin's own static and, in CI, its release cdylib through admit (`BUSBAR_PLUGIN_CDYLIB`); the migrate suite
//! (round 31: `open` is the migration, keyed on the plane's own `format` marker; a 1.5.5 bag carries no marker);
//! and C-ERRORS' plane arm. The plane's own flows are `tests/flows.rs`.

use busbar_plugin_abi::fail::refused;
use busbar_plugin_abi::plane::CALLER_HOLDER;
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_test::errors;
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::{self, MigrateExpect, PlaneCase, PlaneIn};

/// The canonical bag (the plane's `pools:` block IS the bag): format 5, every member defaulted.
const CANONICAL: &[u8] = br#"{"format": 5}"#;

/// The canonical bag every member written (what a converted bag reads back as).
const CANONICAL_FULL: &[u8] = br#"{"format": 5,
    "fast": {"members": ["haiku"]},
    "models": {"haiku": {"provider": "anthropic"}},
    "limits": {"default_max_tokens": 2048,
               "reasoning_effort_budgets": {"minimal": 1024, "low": 2048, "medium": 8192, "high": 16384}},
    "webhooks": {"openai_responses": true},
    "interactions": {"models": {}}, "discovery": {"codex": {"version":1,"profiles":[]}}}"#;

/// What an operator wrote in 1.5.5, as core hands it: the `pools:` block with the roots core's migrate
/// moved into it (`models`, the plane's `limits` keys; `providers` and core's other `limits` keys stay
/// core's and never reach the plane), no `format`.
const OLDER: &[u8] = br#"{
    "fast": {"members": ["haiku"]},
    "models": {"haiku": {"provider": "anthropic"}},
    "limits": {"default_max_tokens": 2048, "reasoning_effort_budgets": {"low": 2048}},
    "webhooks": {"openai_responses": true}}"#;

const ANTHROPIC_HEAD: &[Pair<'static>] = &[
    Pair {
        name: Str::new("content-type"),
        value: Bytes::new(b"application/json"),
    },
    Pair {
        name: Str::new("anthropic-version"),
        value: Bytes::new(b"2023-06-01"),
    },
];

const fn req(route: u32, method: &'static str, path: &'static str) -> PlaneIn<'static> {
    PlaneIn {
        route,
        flags: 0,
        auth: CALLER_HOLDER,
        method,
        path,
        query: "",
        headers: ANTHROPIC_HEAD,
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    }
}

/// The suite's member speaks the plane's first declared dialect (anthropic): a Messages answer.
const MESSAGE: &[u8] = br#"{"id":"msg_1","type":"message","role":"assistant","model":"m",
    "content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","stop_sequence":null,
    "usage":{"input_tokens":3,"output_tokens":1}}"#;

#[test]
fn the_plane_suite() {
    suites::plane(
        &busbar_plane_models::PLUGIN,
        CANONICAL,
        FakeNeeds::new(),
        &[
            // A Messages request served by a Messages member.
            PlaneCase {
                req: req(1, "POST", "/v1/messages"),
                body:
                    br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#,
                upstream: &[&[MESSAGE]],
                lookups: &[],
                expect_status: 200,
            },
            // A body that does not read: answered by the plane, never forwarded.
            PlaneCase {
                req: req(1, "POST", "/v1/messages"),
                body: b"{not json",
                upstream: &[],
                lookups: &[],
                expect_status: 400,
            },
            // A listing is core's (ROUTE_CATALOG, render): a request on it is refused not-found.
            PlaneCase {
                req: req(8, "GET", "/v1/models"),
                body: b"",
                upstream: &[],
                lookups: &[],
                expect_status: 404,
            },
        ],
    );
}

#[test]
fn a_canonical_bag_opens_with_nothing_to_write_back() {
    for bag in [CANONICAL, CANONICAL_FULL] {
        suites::migrate(
            &busbar_plane_models::PLUGIN,
            bag,
            FakeNeeds::new(),
            MigrateExpect::Settled {
                config: None,
                core_cfg: &[],
            },
        );
    }
}

/// A 1.5.5 block as core hands it converts to the canonical one: its pools, models and the plane's
/// shaping defaults kept, the plane's own settings written beside them; no CORE_CFG, no destination and
/// no credential need (WBS r11 (c)).
#[test]
fn a_1_5_5_bag_converts_and_hands_core_nothing_of_its_own() {
    suites::migrate(
        &busbar_plane_models::PLUGIN,
        OLDER,
        FakeNeeds::new(),
        MigrateExpect::Settled {
            config: Some(CANONICAL_FULL),
            core_cfg: &[],
        },
    );
}

#[test]
fn settings_newer_than_the_plugin_are_refused() {
    suites::migrate(
        &busbar_plane_models::PLUGIN,
        br#"{"format": 6}"#,
        FakeNeeds::new(),
        MigrateExpect::Refused(refused::R_VERSION),
    );
}

#[test]
fn the_declared_error_numbers_are_the_diagnostics_file() {
    let file = errors::diagnostics(
        include_bytes!("../../docs/diagnostics.json"),
        "busbar-plane-models",
    )
    .expect("docs/diagnostics.json is well formed");
    assert_eq!(file, busbar_plane_models::ERRORS);
}

#[test]
fn the_image_declares_only_its_own_registration_maps() {
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let paths: Vec<&str> = described
        .items
        .iter()
        .filter_map(|(tag, bytes)| {
            (*tag == 0x004D).then(|| std::str::from_utf8(bytes).expect("pointer text"))
        })
        .collect();
    assert_eq!(paths, [] as [&str; 0]);
}

/// THE PLANE STATES ITS MEMBERS, GROUPS AND LEGACY CLASSES GENERICALLY (ARCH D1, D3, E07 ROOT-TERM-CUT):
/// every model of its `pools:` block is a registration member (D_UPSTREAM_PATH `/models/*`), every pool a
/// member group (D_GROUP_PATH `/*`), and each 1.5.5 usage column, API member and rate-card field maps to the
/// class it now is (D_LEGACY_CLASS), so core routes and prices LLM requests without reading the block.
#[test]
fn the_image_states_its_members_groups_and_legacy_classes() {
    use busbar_plugin_abi::records::tag as t;
    use busbar_plugin_abi::records::Records;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let texts = |want: u16| -> Vec<String> {
        described
            .items
            .iter()
            .filter(|(tag, _)| *tag == want)
            .map(|(_, bytes)| String::from_utf8(bytes.clone()).expect("pointer text"))
            .collect()
    };
    assert_eq!(texts(t::D_UPSTREAM_PATH), ["/models/*"]);
    assert_eq!(texts(t::D_GROUP_PATH), ["/*"]);
    let mut legacy: Vec<(String, String)> = Vec::new();
    for (tag, bytes) in &described.items {
        if *tag != t::D_LEGACY_CLASS {
            continue;
        }
        let (mut from, mut class) = (None, None);
        for record in Records::new(bytes) {
            let record = record.expect("a nested record");
            let text = record.text().expect("text").to_owned();
            match record.tag {
                t::LG_FROM => from = Some(text),
                t::LG_CLASS => class = Some(text),
                other => panic!("D_LEGACY_CLASS nests only LG_FROM and LG_CLASS, not {other:#x}"),
            }
        }
        legacy.push((from.expect("LG_FROM"), class.expect("LG_CLASS")));
    }
    let expected: Vec<(String, String)> = [
        ("tokens_input", "input"),
        ("tokens_output", "output"),
        ("tokens_cache_read", "cache_read"),
        ("tokens_cache_write", "cache_write"),
        ("tokens_cache_creation", "cache_write"),
        ("input_utok", "input"),
        ("output_utok", "output"),
        ("cache_read_utok", "cache_read"),
        ("cache_write_utok", "cache_write"),
        ("per_request_fee", "per_request"),
    ]
    .iter()
    .map(|(from, class)| ((*from).to_owned(), (*class).to_owned()))
    .collect();
    // Then the 1.5.5 rate fields qualified by 1.5.5 protocol (RULING (c)): the class 1.5.5 billed each
    // field's tokens in on that protocol.
    let mut expected = expected;
    for protocol in [
        "anthropic",
        "bedrock",
        "openai",
        "responses",
        "gemini",
        "cohere",
    ] {
        for (field, own) in [
            ("input_utok", "input"),
            ("output_utok", "output"),
            ("cache_read_utok", "cache_read"),
            ("cache_write_utok", "cache_write"),
        ] {
            let inside_input = (field == "cache_write_utok"
                && matches!(protocol, "openai" | "responses"))
                || (field == "cache_read_utok" && protocol == "cohere");
            let class = if inside_input { "input" } else { own };
            expected.push((format!("{field}.{protocol}"), class.to_owned()));
        }
    }
    assert_eq!(legacy, expected);
}

/// GENERIC LEDGER (D_LEDGER_SUM): the admitted image states exactly one unit sum, `tokens`, over its four
/// token classes, each one of its declared D_LEDGER things, as the engine's loader reads it.
#[test]
fn the_image_states_the_tokens_sum_over_its_token_classes() {
    use busbar_plugin_abi::records::tag as t;
    use busbar_plugin_abi::unit_sum;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    // A D_LEDGER body is the LedgerDeclRec followed by the thing text.
    let head = std::mem::size_of::<busbar_plugin_abi::records::LedgerDeclRec>();
    let declared: Vec<String> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_LEDGER)
        .map(|(_, bytes)| String::from_utf8(bytes[head..].to_vec()).expect("class text"))
        .collect();
    let sums: Vec<&Vec<u8>> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_LEDGER_SUM)
        .map(|(_, bytes)| bytes)
        .collect();
    assert_eq!(sums.len(), 1, "one ledger sum");
    let sum = unit_sum::read(sums[0], &|class| declared.iter().any(|d| d == class))
        .expect("a loadable sum");
    assert_eq!(sum.name, "tokens");
    assert_eq!(
        sum.classes.collect::<Result<Vec<_>, _>>(),
        Ok(vec!["input", "output", "cache_read", "cache_write"])
    );
}

/// UNITS-COUNT-DRIFT C1 (A-33a): the admitted image declares the Gemini tool-use prompt count as its
/// own class `tool_use_prompt_tokens`, and it is one of exactly TWO price-optional classes
/// (LD_PRICE_OPTIONAL: metered, unpriced by default), with Cohere chat `classifications` (PM ruling
/// C3-COHERE-CLASSIFICATIONS); every other declared class stays price-required (fail closed).
#[test]
fn the_image_declares_tool_use_prompt_tokens_and_classifications_as_its_price_optional_classes() {
    use busbar_plugin_abi::records::ledger::LD_PRICE_OPTIONAL;
    use busbar_plugin_abi::records::{tag as t, LedgerDeclRec};
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    // A D_LEDGER body is the LedgerDeclRec followed by the thing text.
    let head = std::mem::size_of::<LedgerDeclRec>();
    let at = std::mem::offset_of!(LedgerDeclRec, flags);
    let classes: Vec<(String, u32)> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_LEDGER)
        .map(|(_, bytes)| {
            let flags = u32::from_ne_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
            let class = String::from_utf8(bytes[head..].to_vec()).expect("class text");
            (class, flags)
        })
        .collect();
    assert!(
        classes
            .iter()
            .any(|(class, _)| class == "tool_use_prompt_tokens"),
        "the tool-use prompt count is a declared class: {classes:?}"
    );
    let mut optional: Vec<&str> = classes
        .iter()
        .filter(|(_, flags)| flags & LD_PRICE_OPTIONAL != 0)
        .map(|(class, _)| class.as_str())
        .collect();
    optional.sort_unstable();
    assert_eq!(
        optional,
        ["classifications", "tool_use_prompt_tokens"],
        "{classes:?}"
    );
    assert!(
        classes
            .iter()
            .all(|(_, flags)| flags & !LD_PRICE_OPTIONAL == 0),
        "no other flag bit: {classes:?}"
    );
}

/// The admitted image declares one projection key, `max_tokens` (D_PROJECT_KEY), as the engine's loader
/// reads it: the name its RQ_PROJECT answer states the client's output cap under (PROJECT_FIELD).
#[test]
fn the_image_declares_max_tokens_as_its_projection_key() {
    use busbar_plugin_abi::records::tag as t;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let keys: Vec<&[u8]> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_PROJECT_KEY)
        .map(|(_, bytes)| bytes.as_slice())
        .collect();
    assert_eq!(keys, [b"max_tokens".as_slice(), b"tool_count".as_slice()]);
}

/// MONEY-DECLARED-UNITS (DESIGN-REFINE point 8): the image states its money units per route
/// (D_ROUTE_CHARGES) only where they differ from every declared class: the two token counts, each
/// with no name (a counted unit, never priced, never refused for a budget). Every paid route states
/// no item and so charges every class it did.
#[test]
fn the_image_states_the_token_counts_as_counted_units() {
    use busbar_plugin_abi::records::tag as t;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let mut counted: Vec<(u32, usize)> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_ROUTE_CHARGES)
        .map(|(_, body)| {
            let id = u32::from_le_bytes(body[..4].try_into().expect("a route id"));
            (id, body.len() - 4)
        })
        .collect();
    counted.sort_unstable();
    // Anthropic's count (route 27) and Bedrock's CountTokens (route 31), each naming no class.
    assert_eq!(counted, [(27, 0), (31, 0)]);
}

/// SIGV4-REFUSE-STATUS: every Bedrock runtime route (`/model/{model}/<op>`) asks core to render each of
/// its refusals through the plane (D_REFUSAL_ENVELOPE, `RouteHeaderRec` with no tail), so a caller whose
/// SigV4 signature core refuses before any dial hears Bedrock's documented 403 with
/// `x-amzn-errortype`, not core's neutral 401. No other route states one: core's envelope stays theirs.
#[test]
fn the_bedrock_routes_and_only_they_state_their_refusal_envelope() {
    use busbar_plugin_abi::records::tag as t;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let word = |body: &[u8], at: usize| {
        u32::from_le_bytes(body[at * 4..at * 4 + 4].try_into().expect("a word"))
    };
    let mut bedrock: Vec<u32> = described
        .items
        .iter()
        .filter(|(tag, body)| *tag == t::D_ROUTE && body.len() > 16)
        .filter(|(_, body)| body[16..].starts_with(b"/model/"))
        .map(|(_, body)| word(body, 0))
        .collect();
    bedrock.sort();
    assert_eq!(bedrock.len(), 5, "the five Bedrock runtime operations");
    let envelopes: Vec<&Vec<u8>> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_REFUSAL_ENVELOPE)
        .map(|(_, body)| body)
        .collect();
    assert!(
        envelopes.iter().all(|b| b.len() == 8 && word(b, 1) == 0),
        "a refusal envelope item is one route id and a reserved zero"
    );
    let mut declared: Vec<u32> = envelopes.iter().map(|b| word(b, 0)).collect();
    declared.sort();
    assert_eq!(
        declared, bedrock,
        "exactly one per Bedrock route, none elsewhere"
    );
}

/// PLANE-LLM-REQUIRES-PROVIDERS: the plane states the one top-level config section it requires a document
/// to carry (D_REQUIRES_SECTION, TEXT): `providers`, so core's read refuses a document that omits it with
/// the 1.5.5 missing-field text. `models` is not required (a providers-only config serves).
#[test]
fn the_plane_requires_the_providers_section_and_no_other() {
    use busbar_plugin_abi::records::tag as t;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let required: Vec<&[u8]> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_REQUIRES_SECTION)
        .map(|(_, body)| body.as_slice())
        .collect();
    assert_eq!(required, [b"providers".as_slice()]);
}

/// GENERIC-MEMBERS (pm/GENERIC-MEMBERS.md section 3.1): the image states its scope kind `pool`
/// (D_CHECKED_KIND) and the one capacity a request may need of a member, `context_max` (D_WANT_KEY), each
/// once, so core reads both from the declaration and names neither.
#[test]
fn the_image_states_its_scope_kind_and_its_want_key_once() {
    use busbar_plugin_abi::records::tag as t;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let bodies = |want: u16| -> Vec<&[u8]> {
        described
            .items
            .iter()
            .filter(|(tag, _)| *tag == want)
            .map(|(_, body)| body.as_slice())
            .collect()
    };
    assert_eq!(bodies(t::D_CHECKED_KIND), [b"pool".as_slice()]);
    assert_eq!(bodies(t::D_WANT_KEY), [b"context_max".as_slice()]);
}

/// ZERO-WAVE ZW-128 / ZW-136 / ZW-147: core reads the scope kind of a group limit or grant, the set path
/// and the words an operator reads for a member set and a member off this plane's declaration alone, so
/// the admitted image states, each once: D_CHECKED_KIND `pool` (a 1.5.5 `pool:` limit key loads), its
/// set path D_GROUP_PATH `/*`, and the noun slots (D_METRIC_LABEL) `noun.member_set` = `pool`,
/// `noun.member_sets` = `pools`, `noun.member` = `model`, `noun.members` = `models`.
#[test]
fn the_image_states_its_scope_kind_set_path_and_nouns() {
    use busbar_plugin_abi::records::tag as t;
    use busbar_plugin_abi::records::Records;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let bodies = |want: u16| -> Vec<&[u8]> {
        described
            .items
            .iter()
            .filter(|(tag, _)| *tag == want)
            .map(|(_, body)| body.as_slice())
            .collect()
    };
    assert_eq!(bodies(t::D_CHECKED_KIND), [b"pool".as_slice()]);
    assert_eq!(bodies(t::D_GROUP_PATH), [b"/*".as_slice()]);
    let mut nouns: Vec<(String, String)> = Vec::new();
    for body in bodies(t::D_METRIC_LABEL) {
        let (mut slot, mut word) = (None, None);
        for record in Records::new(body) {
            let record = record.expect("a nested record");
            let text = record.text().expect("text").to_owned();
            match record.tag {
                t::ML_SLOT => slot = Some(text),
                t::ML_WORD => word = Some(text),
                _ => {}
            }
        }
        let (slot, word) = (slot.expect("ML_SLOT"), word.expect("ML_WORD"));
        if slot.starts_with("noun.") {
            nouns.push((slot, word));
        }
    }
    let want = [
        ("noun.member_set", "pool"),
        ("noun.member_sets", "pools"),
        ("noun.member", "model"),
        ("noun.members", "models"),
    ];
    assert_eq!(
        nouns,
        want.map(|(slot, word)| (slot.to_owned(), word.to_owned()))
    );
}

/// OUTPUT-GATE (pm/OUTPUT-GATE-DESIGN.md section 2.4): the plane states, once, the name of the output
/// document it states as OUTPUT under RQ_OUTPUT (D_OUTPUT_CONTENT_TYPE), so core lets an output gate
/// screen the scopes it serves instead of refusing the attachment at load.
#[test]
fn the_image_states_its_output_document_type_once() {
    use busbar_plugin_abi::records::tag as t;
    let harness = busbar_plugin_test::suites::harness::Harness::admit_linked(
        &busbar_plane_models::PLUGIN,
        FakeNeeds::new(),
    )
    .expect("admitted");
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("describe");
    let stated: Vec<&[u8]> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == t::D_OUTPUT_CONTENT_TYPE)
        .map(|(_, bytes)| bytes.as_slice())
        .collect();
    assert_eq!(stated, [&b"llm.output+json"[..]]);
}
