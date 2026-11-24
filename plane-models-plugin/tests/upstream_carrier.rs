// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE UPSTREAM CREDENTIAL CARRIERS THIS PLANE PRESENTS (SECURITY ABI wave 2, Z2-16 step 2): the plane states, as
//! `D_UPSTREAM_CARRIER`, each head field its upstream protocols carry a credential in; core unions them into its
//! declared carrier set (never lent, never labelled, never seen by a hook). With them stated, core holds no vendor
//! credential literal. Read from the describe the loader admitted, the bytes core sees.

use busbar_plugin_abi::plane::{self, tag};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;

/// The vendor credential fields, written out by hand from the codecs: Anthropic `x-api-key`
/// (codec/anthropic/provider.rs), Azure OpenAI `api-key` (codec/ir/provider.rs TENANT_GOVERNED), Gemini
/// `x-goog-api-key` (codec/gemini/provider.rs), Bedrock SigV4 `x-amz-security-token` (codec/bedrock/provider.rs).
const PRESENTS: &[&str] = &[
    "x-api-key",
    "api-key",
    "x-goog-api-key",
    "x-amz-security-token",
];

fn stated() -> Vec<String> {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new()).expect("admitted");
    harness
        .registry()
        .described(harness.identity())
        .expect("the admitted image has a describe")
        .items
        .into_iter()
        .filter(|(t, _)| *t == tag::D_UPSTREAM_CARRIER)
        .map(|(_, body)| String::from_utf8(body).expect("a D_UPSTREAM_CARRIER body is text"))
        .collect()
}

#[test]
fn the_describe_states_exactly_the_vendor_credential_fields() {
    let mut stated = stated();
    let mut presents: Vec<String> = PRESENTS.iter().map(|s| (*s).to_owned()).collect();
    stated.sort();
    presents.sort();
    assert_eq!(
        stated, presents,
        "D_UPSTREAM_CARRIER is exactly the vendor credential fields"
    );
}

#[test]
fn every_stated_name_is_legal_unique_and_within_the_limit() {
    let stated = stated();
    assert!(stated.len() <= 16, "at most 16 D_UPSTREAM_CARRIER items");
    for (i, name) in stated.iter().enumerate() {
        assert!(
            plane::upstream_carrier_ok(name),
            "{name:?} is a legal carrier name"
        );
        assert!(!stated[..i].contains(name), "{name:?} is stated once");
    }
}

#[test]
fn no_stated_head_read_name_is_a_stated_carrier() {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new()).expect("admitted");
    let items = harness
        .registry()
        .described(harness.identity())
        .expect("the admitted image has a describe")
        .items;
    let carriers: Vec<&[u8]> = items
        .iter()
        .filter(|(t, _)| *t == tag::D_UPSTREAM_CARRIER)
        .map(|(_, b)| b.as_slice())
        .collect();
    for (t, body) in &items {
        if *t == tag::D_HEAD_READ {
            assert!(
                !carriers.contains(&body.as_slice()),
                "a carrier is never a field the plane reads"
            );
        }
    }
}
