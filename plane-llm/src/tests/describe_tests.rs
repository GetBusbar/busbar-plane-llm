// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The plane's declared tables, read as data (IF §8.6 describe, §12.18, DescribeInvalid rules): what
//! core would refuse at `add` is caught here first.

use super::*;
use std::collections::BTreeSet;

/// A describe TEXT: at most 128 bytes of `[A-Za-z0-9._-]`.
fn charset(text: &str) -> bool {
    text.len() <= 128
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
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
                r.auth,
                plane::AUTH_PRINCIPAL,
                "a recovery route is AUTH_PRINCIPAL"
            );
        } else if r.flags & plane::ROUTE_CATALOG != 0 {
            assert_eq!(special, 0);
            assert_eq!(r.methods, GET, "a catalog route is a listing");
        }
        assert_eq!(
            r.flags & (plane::ROUTE_ADMIN | plane::ROUTE_LINE | plane::ROUTE_UPGRADE),
            0
        );
        assert!(r.path.starts_with('/'));
        if let Some(h) = r.cred_header {
            assert!(r.auth & (plane::AUTH_PRINCIPAL | plane::AUTH_OPTIONAL) != 0);
            assert!(h.len() <= 128 && h.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));
        }
    }
}

#[test]
fn only_the_webhook_receiver_is_core_verified_and_it_is_post_only() {
    for r in ROUTES {
        let signed = r.auth == plane::AUTH_SIGNED_INGRESS;
        assert_eq!(signed, r.id == id::WEBHOOK, "route {}", r.id);
        if signed {
            assert_eq!(r.methods, POST);
        }
    }
}

#[test]
fn there_is_one_typed_credential_row_per_dialect_in_dialect_order() {
    let rows: Vec<&str> = DIALECT_AUTH.iter().map(|(d, _)| *d).collect();
    let declared: BTreeSet<&str> = DIALECTS.iter().map(|d| d.name).collect();
    assert_eq!(rows.len(), declared.len());
    assert_eq!(rows.iter().copied().collect::<BTreeSet<_>>(), declared);
    for (dialect, presentation) in DIALECT_AUTH {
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

/// The six rows ARE the IF's (§12.18): anthropic with two key families, gemini on `x-goog-api-key` for
/// all three presentations, three bearer dialects, bedrock signing for `bedrock` in `us-east-1` by default.
#[test]
fn the_six_rows_are_the_ones_the_interface_states() {
    let row = |d: &str| {
        DIALECT_AUTH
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

/// The schema names exactly the plane-owned keys the 1.5.5 grammar had, minus `protocol` (core's), and
/// is the closed object IF §8.6 provider keys require.
#[test]
fn the_provider_schema_owns_the_entry_keys_but_protocol() {
    let schema: serde_json::Value = serde_json::from_str(PROVIDER_SCHEMA).expect("a JSON schema");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    let owned: BTreeSet<String> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let grammar: serde_json::Value = serde_json::from_str(crate::meta::PROVIDER_KEYS).unwrap();
    let want: BTreeSet<String> = grammar["entry"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["name"].as_str().unwrap().to_owned())
        .filter(|n| n != "protocol")
        .collect();
    assert_eq!(owned, want);
    assert!(!owned.contains("protocol"));
    let row = &schema["properties"]["model_capabilities"]["items"];
    assert_eq!(
        row["additionalProperties"], false,
        "a capabilities row denies unknown keys"
    );
}
