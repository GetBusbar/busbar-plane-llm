// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Core's work and caller-scoped lookup answers for the native cells; a run's final usage arrives as
//! ordinary USAGE rows (read by the table's own Told) beside one RUN_USAGE.
use super::{Flight, Told};
use busbar_plugin_abi::plane as p;
use busbar_plugin_abi::records::Reply;
use busbar_ports::codec::plane::{encode_lookup_hits, encode_work_answers};
use busbar_ports::plane::{PlaneOut, WorkAnswer};
use serde_json::json;

/// Use exactly the opt-ins configured in the matrix deployment.
pub(super) fn settings() -> Vec<u8> {
    fn yaml(bytes: &[u8]) -> serde_json::Value {
        let tree = busbar_plugin_test::spec::tree("deploy.yaml", bytes).expect("matrix deployment");
        serde_json::from_str(&tree.to_string()).expect("deployment as JSON")
    }
    let deploy = yaml(include_bytes!("deploy.yaml"));
    let config = yaml(
        deploy["config"]
            .as_str()
            .expect("deployment config")
            .as_bytes(),
    );
    let pools = &config["pools"];
    serde_json::to_vec(&json!({
        "format": 2, "interactions": pools["interactions"], "webhooks": pools["webhooks"]
    }))
    .expect("native settings are JSON")
}

#[derive(Default, Debug)]
pub(super) struct Intents {
    lookup: Option<Vec<u8>>,
    work: Option<u32>,
    /// The run a RUN_USAGE named.
    pub(super) run: Option<String>,
}

impl Intents {
    pub(super) fn opened_work(&self) -> bool {
        self.work.is_some() || self.lookup.is_some() || self.run.is_some()
    }

    pub(super) fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Work {
                check,
                op: p::WORK_OPEN,
                ..
            } => self.work = Some(check),
            PlaneOut::Lookup {
                flags: p::LK_CALLER,
                key,
                ..
            } => self.lookup = Some(key.to_vec()),
            PlaneOut::RunUsage(busbar_ports::plane::RunUsage { run, .. }) => {
                self.run = Some(run.to_owned())
            }
            _ => {}
        }
    }
}

pub(super) fn admit(flight: &mut Flight, door: &mut Told, owns_record: bool) -> Result<(), String> {
    if let Some(key) = &door.native.lookup {
        let mut reply = Reply::new();
        if key.as_slice() != b"ix/run-1" {
            return Err(format!("unexpected stored interaction lookup {key:?}"));
        }
        if owns_record {
            let record = serde_json::to_vec(&json!({
                "v":2, "model":"gemini-2.5-pro", "upstream":"far-gemini", "wire_model":"gemini-2.5-pro",
                "account_namespace":"matrix", "pricing_mode":"standard", "work":"work-1",
                "id":"run-1", "intent":"intent-1", "state":"live"
            }))
            .unwrap();
            encode_lookup_hits(&mut reply, &[(0, key, &record)]).expect("stored record fits");
        }
        *door = flight.piece(p::FROM_CORE, p::P_LOOKUP, reply.as_bytes())?;
    }
    // Core holds a WORK_OPEN (a write) until the unit is admitted, and admits the unit once, on the walk
    // the plane stated before it: no FORWARD beside the held work admits the route's unnamed walk, and the
    // FORWARD naming the model that would follow the work's answer is refused (`forward_walk_refused`, an
    // empty 502). Core keeps the admitted FORWARD across the work's answer.
    if door.native.work.is_some() && !door.forward {
        return Err(
            "the create's WORK_OPEN came with no FORWARD: core admits the unnamed walk and refuses the model's later FORWARD"
                .to_owned(),
        );
    }
    let forwarded = door.forward;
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
    if flags != 0 {
        *door = flight.piece(p::FROM_CORE, flags, reply.as_bytes())?;
        door.forward |= forwarded;
    }
    Ok(())
}
