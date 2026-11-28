// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S LADDER, PINNED BY GOLDENS (DESIGN-REFINE M3, M6, flag 10; MG-5): one golden bag per rung the
//! plane converts from, each settled to the current format and compared byte for byte with its expected
//! bag (`plane-llm/tests/goldens/format-<n>/`: `bag.json` and `current.json`, one line each). Format 0 is
//! the bag with no marker: the block core hands from a 1.5.5 config after its step 0 has moved the roots
//! this plane adopts (`D_ADOPTS_ROOT`, `AR_INTO`) into it, the adopted-root landing case. That rung and the
//! declarations core's step consumes for it (`AR_INTO` and the `D_LEGACY_CLASS` map) are frozen: a later
//! restructure is a new rung, never an edit of these.

use super::*;
use crate::describe::{ADOPTED_ROOTS, LEGACY_CLASSES};

/// One rung: the marker it carries (0 = none), its golden bag and the current bag it settles to.
struct Rung {
    format: u64,
    bag: &'static [u8],
    current: &'static [u8],
}

/// Every rung the plane converts from, oldest first. Format 1 was never a plane-llm bag shape (it is
/// refused as unknown); format [`FORMAT`] is current and has no rung.
const RUNGS: &[Rung] = &[
    Rung {
        format: 0,
        bag: include_bytes!("../../tests/goldens/format-0/bag.json"),
        current: include_bytes!("../../tests/goldens/format-0/current.json"),
    },
    Rung {
        format: 2,
        bag: include_bytes!("../../tests/goldens/format-2/bag.json"),
        current: include_bytes!("../../tests/goldens/format-2/current.json"),
    },
    Rung {
        format: 3,
        bag: include_bytes!("../../tests/goldens/format-3/bag.json"),
        current: include_bytes!("../../tests/goldens/format-3/current.json"),
    },
    Rung {
        format: 4,
        bag: include_bytes!("../../tests/goldens/format-4/bag.json"),
        current: include_bytes!("../../tests/goldens/format-4/current.json"),
    },
];

/// A golden bag of the current format.
const CURRENT_BAG: &[u8] = include_bytes!("../../tests/goldens/format-5/bag.json");

/// A golden file's bytes without the line end the file is stored with.
fn golden(file: &[u8]) -> &[u8] {
    file.strip_suffix(b"\n").unwrap_or(file)
}

/// The marker a golden bag carries (0 = none).
fn marker(bag: &[u8]) -> u64 {
    let value: Value = serde_json::from_slice(bag).expect("a golden bag is JSON");
    value.get(FORMAT_KEY).map_or(0, |format| {
        format.as_u64().expect("a golden marker is a number")
    })
}

#[test]
fn every_rung_settles_to_its_golden_current_bag_byte_for_byte() {
    for rung in RUNGS {
        assert_eq!(
            marker(rung.bag),
            rung.format,
            "format-{} bag carries its rung's marker",
            rung.format
        );
        let settled = settle(rung.bag)
            .unwrap_or_else(|fail| panic!("format-{} settles: {}", rung.format, fail.text()));
        let written = settled.write_back.unwrap_or_else(|| {
            panic!(
                "format-{} is older: the current bag is written",
                rung.format
            )
        });
        assert_eq!(
            String::from_utf8_lossy(&written),
            String::from_utf8_lossy(golden(rung.current)),
            "format-{} settles to its golden current bag",
            rung.format
        );
        assert_eq!(written.as_slice(), golden(rung.current));
        assert_eq!(marker(&written), FORMAT, "format-{}", rung.format);
    }
}

#[test]
fn a_current_bag_writes_nothing() {
    assert_eq!(marker(CURRENT_BAG), FORMAT);
    for bag in std::iter::once(CURRENT_BAG).chain(RUNGS.iter().map(|rung| golden(rung.current))) {
        let settled = settle(bag).expect("a current bag reads");
        assert!(
            settled.write_back.is_none(),
            "a current bag is written as it is: nothing written back"
        );
        assert!(settled.report.is_empty());
    }
}

#[test]
fn every_rung_reads_to_the_settings_its_current_bag_reads_to() {
    for rung in RUNGS {
        let older = settle(rung.bag).expect("the rung settles");
        let current = settle(golden(rung.current)).expect("the current bag reads");
        assert_eq!(older.settings, current.settings, "format-{}", rung.format);
    }
}

#[test]
fn a_marker_above_current_is_refused_newer_and_writes_nothing() {
    let newer = FORMAT.saturating_add(1);
    let bag = format!(r#"{{"format":{newer}}}"#);
    let fail = settle(bag.as_bytes()).expect_err("a newer bag is refused");
    assert_eq!(fail.code(), refused::R_VERSION);
    assert!(fail.text().starts_with("NEWER"), "{}", fail.text());
}

/// `check` and `open` settle every golden through the one conversion: the same bag gives the same bytes
/// every time it is settled.
#[test]
fn check_and_open_settle_the_same_bytes_for_every_golden() {
    for rung in RUNGS {
        let first = settle(rung.bag).expect("the rung settles").write_back;
        let again = settle(rung.bag).expect("the rung settles").write_back;
        assert_eq!(first, again, "format-{}", rung.format);
    }
}

/// THE ADOPTED-ROOT LANDING CASE: the roots core's step 0 moves into the block land where `AR_INTO` puts
/// them, and the format-0 rung reads and keeps each. The `AR_INTO` paths and the legacy class map are the
/// plane's first rung: frozen.
#[test]
fn the_adopted_roots_land_in_the_first_rung_and_are_frozen() {
    assert_eq!(
        ADOPTED_ROOTS,
        &[
            ("models", "models"),
            ("limits.default_max_tokens", "limits.default_max_tokens"),
            (
                "limits.reasoning_effort_budgets",
                "limits.reasoning_effort_budgets"
            ),
            ("rate_card", "rate_card"),
            ("per_request_fee", "fees.per_request"),
        ],
        "AR_INTO is the first rung's shape: a restructure is a new rung, never an edit here"
    );
    assert_eq!(
        LEGACY_CLASSES,
        &[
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
        ],
        "the legacy class map core's step reads is frozen with the first rung"
    );
    let landed = RUNGS.first().expect("the plane converts a 1.5.5 block");
    assert_eq!(landed.format, 0);
    let bag: Value = serde_json::from_slice(landed.bag).unwrap();
    let current: Value = serde_json::from_slice(golden(landed.current)).unwrap();
    for &(_, into) in ADOPTED_ROOTS {
        let pointer = format!("/{}", into.replace('.', "/"));
        let moved = bag
            .pointer(&pointer)
            .unwrap_or_else(|| panic!("the landing bag holds `{into}`"));
        assert!(
            current.pointer(&pointer).is_some(),
            "`{into}` is kept by the first rung"
        );
        if into != "limits.reasoning_effort_budgets" {
            assert_eq!(
                current.pointer(&pointer),
                Some(moved),
                "`{into}` kept as moved"
            );
        }
    }
    assert!(settle(landed.bag)
        .expect("the landing bag settles")
        .report
        .is_empty());
}

// Exercise the real describe/check/open entry points, including CONFIG and CORE_CFG framing.
#[test]
fn declared_formats_and_check_records_match_open_for_all_goldens() {
    use busbar_plugin_sdk::host::{Host, HostFns};
    use busbar_plugin_sdk::plugin::__rt::{
        host::{OpenAnswer, OutLease},
        image::Admitted,
        kind,
    };
    use busbar_plugin_sdk::plugin::OPEN_DRY_RUN;
    use busbar_plugin_sdk::records::{tag, Records, FMT_CHECK_SETTLES};
    use busbar_plugin_sdk::types::Status;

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
    let formats = out.with_answer(|bytes| {
        Records::new(bytes)
            .map(|r| r.expect("describe record"))
            .find(|r| r.tag == tag::D_FORMATS)
            .expect("D_FORMATS")
            .body
            .to_vec()
    });
    let words: Vec<u32> = formats
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().expect("format word")))
        .collect();
    assert_eq!(
        words,
        vec![
            u32::try_from(FORMAT).unwrap(),
            0,
            0,
            0,
            FMT_CHECK_SETTLES | busbar_plugin_sdk::records::FMT_NARRATES,
            0
        ]
    );
    let declared: Vec<u64> = (u64::from(words[1])..u64::from(words[0]))
        .filter(|format| *format != 1)
        .collect();
    assert_eq!(RUNGS.iter().map(|r| r.format).collect::<Vec<_>>(), declared);
    assert_eq!(
        settle(br#"{"format":1}"#)
            .expect_err("format 1 never shipped")
            .code(),
        refused::R_VERSION
    );

    let records = |bytes: &[u8]| -> Vec<(u16, Vec<u8>)> {
        Records::new(bytes)
            .map(|r| r.expect("settled record"))
            .filter(|r| matches!(r.tag, tag::CONFIG | tag::CORE_CFG))
            .map(|r| (r.tag, r.body.to_vec()))
            .collect()
    };
    for bag in RUNGS
        .iter()
        .map(|r| r.bag)
        .chain(std::iter::once(golden(CURRENT_BAG)))
    {
        let mut checked = OutLease::new(vec![0; 65536], 65536).unwrap();
        let OpenAnswer::Done(status, instance) =
            image.open::<kind::Plane>(&HOST, bag.to_vec(), OPEN_DRY_RUN, &mut checked)
        else {
            panic!("check must perform no I/O")
        };
        assert_eq!(status, Status::OK, "check format {}", marker(bag));
        assert!(instance.is_none());
        let mut opened = OutLease::new(vec![0; 65536], 65536).unwrap();
        let OpenAnswer::Done(status, instance) =
            image.open::<kind::Plane>(&HOST, bag.to_vec(), 0, &mut opened)
        else {
            panic!("opening the golden needs no I/O")
        };
        assert_eq!(status, Status::OK, "open format {}", marker(bag));
        assert!(instance.is_some());
        assert_eq!(
            checked.with_answer(records),
            opened.with_answer(records),
            "format {}",
            marker(bag)
        );
        drop(instance);
    }
}
