// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Core's work, caller-scoped lookup and observation answers for the native cells.
use super::{Cell, Flight, Told};
use busbar_plugin_abi::plane as p;
use busbar_plugin_abi::records::Reply;
use busbar_ports::codec::plane::{encode_lookup_hits, encode_observed, encode_work_answers};
use busbar_ports::plane::{ObservedAnswer, PlaneOut, WorkAnswer};
use serde_json::json;
use std::collections::BTreeMap;

pub(super) fn settings(model: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "format": 2,
        "interactions": {"models": {(model): {"account_namespace": "matrix", "pricing_modes": ["standard"]}}},
        "webhooks": {"openai_responses": true}
    })).expect("native settings are JSON")
}

#[derive(Default, Debug)]
pub(super) struct Intents {
    lookup: Option<Vec<u8>>,
    work: Option<u32>,
    scope: Option<u32>,
    pub(super) receipts: Vec<u32>,
    pub(super) counts: BTreeMap<String, u64>,
}

impl Intents {
    pub(super) fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Work {
                check,
                op: p::WORK_OPEN,
                ..
            } => self.work = Some(check),
            PlaneOut::ObsScope {
                check,
                op: p::OBS_CREATE | p::OBS_ATTACH,
                ..
            } => self.scope = Some(check),
            PlaneOut::Lookup {
                flags: p::LK_CALLER,
                key,
                ..
            } => self.lookup = Some(key.to_vec()),
            PlaneOut::Observe { check, counts, .. } => {
                self.receipts.push(check);
                for count in counts {
                    let count = count.expect("validated observation count");
                    if count.tag == p::tag::OBS_COUNT {
                        let (usage, class) =
                            count.pod_tail::<p::UsageRec>().expect("count and class");
                        assert_eq!(usage.scale, 0, "the native cases report whole tokens");
                        let class = std::str::from_utf8(class).unwrap().to_owned();
                        *self.counts.entry(class).or_default() += usage.amount;
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn admit(flight: &mut Flight, door: &mut Told, cell: &Cell) -> Result<(), String> {
    let scope = [7; 32];
    if let Some(key) = &door.native.lookup {
        let mut reply = Reply::new();
        if key.as_slice() != b"ix/run-1" {
            return Err(format!("unexpected stored interaction lookup {key:?}"));
        }
        if cell.caller == "gemini" {
            let record = serde_json::to_vec(&json!({
                "v":1, "model":"gemini-2.5-pro", "upstream":"far-gemini", "wire_model":"gemini-2.5-pro",
                "account_namespace":"matrix", "pricing_mode":"standard", "scope":"07".repeat(32),
                "id":"run-1", "intent":"intent-1", "state":"live"
            }))
            .unwrap();
            encode_lookup_hits(&mut reply, &[(0, key, &record)]).expect("stored record fits");
        }
        *door = flight.piece(p::FROM_CORE, p::P_LOOKUP, reply.as_bytes())?;
    }
    let mut reply = Reply::new();
    let mut flags = 0;
    if let Some(check) = door.native.work {
        encode_work_answers(
            &mut reply,
            &[WorkAnswer {
                check,
                status: 0,
                state: 0,
                reference: "work-1",
                target: "",
            }],
        )
        .expect("work answer fits");
        flags |= p::P_WORK;
    }
    if let Some(check) = door.native.scope {
        encode_observed(
            &mut reply,
            &[ObservedAnswer::Scope {
                check,
                status: p::OBS_READY,
                scope: Some(scope),
            }],
        )
        .expect("scope answer fits");
        flags |= p::P_OBSERVED;
    }
    if flags != 0 {
        *door = flight.piece(p::FROM_CORE, flags, reply.as_bytes())?;
    }
    Ok(())
}

pub(super) fn receipt(checks: &[u32]) -> Reply {
    let answers: Vec<_> = checks
        .iter()
        .map(|&check| ObservedAnswer::Receipt {
            check,
            status: p::OBS_ACCEPTED,
            receipt: b"receipt",
        })
        .collect();
    let mut reply = Reply::new();
    encode_observed(&mut reply, &answers).expect("observation receipts fit");
    reply
}
