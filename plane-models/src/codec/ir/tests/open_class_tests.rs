// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Open usage classes and their tail declarations.

use super::*;

/// Every class is named exactly once: two spellings of one class, or one class under two names,
/// would split one reported count across two prices.
#[test]
fn every_open_class_is_named_once() {
    let mut names: Vec<&str> = OPEN_CLASSES.iter().map(|(c, _)| *c).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), OPEN_CLASSES.len(), "{OPEN_CLASSES:?}");
    for (class, family) in OPEN_CLASSES {
        assert!(!class.is_empty() && !family.is_empty(), "{class}/{family}");
        assert!(
            !TOKEN_CLASSES.contains(class),
            "{class} is a reserved token tier, never an open class"
        );
    }
}

/// Disjoint cache-write children and image-tool token partitions join the token family.
#[test]
fn only_disjoint_token_classes_count_toward_a_token_cap() {
    for (class, family) in OPEN_CLASSES {
        assert_eq!(
            *family == TOKEN_FAMILY,
            matches!(*class, CACHE_WRITE_30M_CLASS | CACHE_WRITE_12H_CLASS)
                || RESPONSES_TOOL_CLASSES[..12].contains(class),
            "unexpected token family for {class}"
        );
    }
}

/// The plane's own token family and token classes keep the texts core stated before 1.6 dropped its
/// copies (`TOKEN_FAMILY`, `RESERVED_UNITS`): the classes are the unit words core prices, limits and
/// sums under `tokens`.
#[test]
fn token_family_and_classes_keep_their_texts() {
    assert_eq!(TOKEN_FAMILY, "token");
    assert_eq!(
        TOKEN_CLASSES,
        ["input", "output", "cache_read", "cache_write"]
    );
}

/// Every guardrail count lands in a declared open class, and no two counts share one (AWS prices
/// each policy's units at its own rate).
#[test]
fn every_guardrail_count_has_its_own_declared_class() {
    let declared: Vec<&str> = OPEN_CLASSES.iter().map(|(c, _)| *c).collect();
    let mut classes: Vec<&str> = GUARDRAIL_COUNT_CLASSES.iter().map(|(_, c)| *c).collect();
    for class in &classes {
        assert!(declared.contains(class), "{class} is not declared");
    }
    classes.sort();
    classes.dedup();
    assert_eq!(classes.len(), GUARDRAIL_COUNT_CLASSES.len());
}

/// A zero is no hit; a repeat adds (saturating).
#[test]
fn add_skips_a_zero_and_sums_a_repeat() {
    let mut m = std::collections::BTreeMap::new();
    add(&mut m, IMAGES_CLASS, 0);
    assert!(m.is_empty());
    add(&mut m, IMAGES_CLASS, 2);
    add(&mut m, IMAGES_CLASS, 3);
    add(&mut m, AUDIO_MS_CLASS, u64::MAX);
    add(&mut m, AUDIO_MS_CLASS, 1);
    assert_eq!(m.get(IMAGES_CLASS), Some(&5));
    assert_eq!(m.get(AUDIO_MS_CLASS), Some(&u64::MAX));
}
