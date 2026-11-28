//! Caller-scoped publication of a provider ID and its original recovery intent.
//! LOOKUP can report a read failure as a miss. Every read, including a miss, is
//! therefore rechecked by the host in the same COMMIT as the writes.
use super::*;
use busbar_plugin_sdk::plane::{CommitRec, CommittedRec};
use busbar_plugin_sdk::records::{commit, RecPredRec, RecPutRec};

const CHECK_INDEX: u32 = 3;
const MAX_ATTEMPTS: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Bind,
    Final,
    ArmDelete,
    UndoDelete,
    Delete,
}

/// The first collision may involve a legacy singleton with no private intent. Keep its
/// live run id (`work`) here until retirement. Each subsequent owner carries a generation in its
/// own private intent. Its first bind and retirement update the count in the same CAS.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ambiguous {
    generation: Option<String>,
    /// The original singleton's run id while its claim is live (stored name kept from format 1).
    #[serde(rename = "original_live_scope")]
    original_live_run: Option<String>,
    live_intents: u128,
}

impl Ambiguous {
    fn has_live_claims(&self) -> bool {
        self.original_live_run.is_some() || self.live_intents != 0
    }

    fn add(&mut self, run: &mut Record) -> Result<(), Fail> {
        self.live_intents = self.live_intents.checked_add(1).ok_or_else(invalid)?;
        let generation = self.generation.get_or_insert_with(|| run.work.clone());
        run.claim_generation = Some(generation.clone());
        Ok(())
    }

    fn retire(&mut self, run: &Record, private: Option<&Record>) -> Result<bool, Fail> {
        if self.original_live_run.as_deref() == Some(run.work.as_str()) {
            self.original_live_run = None;
        } else if self.generation.is_some()
            && private.is_some_and(|p| p.claim_generation == self.generation)
        {
            self.live_intents = self.live_intents.checked_sub(1).ok_or_else(invalid)?;
        } else {
            return Ok(false);
        }
        if !self.has_live_claims() {
            self.generation = None;
        }
        Ok(true)
    }
}

pub(super) enum Public {
    Missing,
    Ambiguous,
    Run(Box<Record>),
}

pub(super) fn read_public(id: &str, input: &[u8]) -> Result<Public, Fail> {
    let keys = [key(KEY_INTERACTION, id)];
    let hits = snapshots(&keys, input)?;
    match hits[0] {
        None => Ok(Public::Missing),
        Some(bytes) if serde_json::from_slice::<Ambiguous>(bytes).is_ok() => Ok(Public::Ambiguous),
        Some(bytes) => Ok(Public::Run(Box::new(public_record(bytes, id)?))),
    }
}

pub(super) fn read_private(intent: &str, input: &[u8]) -> Result<Option<Record>, Fail> {
    let keys = [key(KEY_INTENT, intent)];
    let hits = snapshots(&keys, input)?;
    hits[0]
        .map(|bytes| private_record(intent, bytes))
        .transpose()
}

fn private_record(intent: &str, bytes: &[u8]) -> Result<Record, Fail> {
    let mut row = record(bytes)?;
    if row.intent.is_empty() {
        // Old private rows can omit the redundant intent. The host-returned exact key supplied it.
        intent.clone_into(&mut row.intent);
    }
    if row.intent != intent {
        return Err(invalid());
    }
    Ok(row)
}

/// A legacy public row may omit the intent. The provider ID and original run id,
/// account, route, member, model and tier must still match the authenticated private binding.
pub(super) fn same_public_run(public: &Record, private: &Record) -> bool {
    if public.intent.is_empty() {
        let mut public = public.clone();
        private.intent.clone_into(&mut public.intent);
        return same_bound(&public, private);
    }
    same_bound(public, private)
}

fn public_record(bytes: &[u8], id: &str) -> Result<Record, Fail> {
    let mut row = record(bytes)?;
    // A legacy public singleton may omit the redundant ID stored in its exact lookup key.
    if row.id.is_empty() && row.intent.is_empty() {
        id.clone_into(&mut row.id);
    }
    if row.id != id || row.binding().is_err() {
        return Err(invalid());
    }
    Ok(row)
}

pub(super) struct Publication {
    change: Change,
    record: Record,
    pub(super) held: Reply,
    pub(super) head_sent: bool,
    awaiting_commit: bool,
    attempts: u8,
}

fn invalid() -> Fail {
    Fail::failed(failed::F_INTERNAL)
}

pub(super) fn send(held: &Reply, out: &mut Out<'_>) -> Result<(), Fail> {
    for record in Records::new(held.as_bytes()) {
        let record = record?;
        out.put(record.tag, record.body)?;
    }
    Ok(())
}

impl Publication {
    /// What this publication writes.
    pub(super) fn change(&self) -> Change {
        self.change
    }

    pub(super) fn new(change: Change, record: Record, held: Reply, head_sent: bool) -> Self {
        Self {
            change,
            record,
            held,
            head_sent,
            awaiting_commit: false,
            attempts: 0,
        }
    }

    fn keys(&self) -> Vec<Vec<u8>> {
        let mut keys = vec![key(KEY_INTERACTION, &self.record.id)];
        if !self.record.intent.is_empty() {
            keys.push(key(KEY_INTENT, &self.record.intent));
        }
        keys
    }

    pub(super) fn lookup(&self, out: &mut Out<'_>) -> Result<(), Fail> {
        for key in self.keys() {
            put_lookup(out, &key)?;
        }
        Ok(())
    }

    pub(super) fn advance(
        &mut self,
        from: u32,
        flags: u32,
        bytes: &[u8],
        out: &mut Out<'_>,
    ) -> Result<bool, Fail> {
        if from != plane::FROM_CORE {
            return Err(invalid());
        }
        if !self.awaiting_commit && flags & plane::P_LOOKUP != 0 {
            let keys = self.keys();
            let hits = snapshots(&keys, bytes)?;
            let writes = writes(
                self.change,
                &self.record,
                hits[0],
                hits.get(1).copied().flatten(),
            )?;
            let mut ops = Reply::new();
            for (key, hit) in keys.iter().zip(&hits) {
                let mut tail = key.clone();
                tail.extend_from_slice(hit.unwrap_or_default());
                ops.put_pod_tail(
                    rtag::REC_PRED,
                    &RecPredRec {
                        flags: commit::REC_CALLER
                            | if hit.is_some() {
                                commit::PRED_EQUALS
                            } else {
                                commit::PRED_ABSENT
                            },
                        key_len: u32::try_from(key.len()).map_err(|_| invalid())?,
                    },
                    &tail,
                )?;
            }
            for (key, write) in keys.iter().zip(writes) {
                if let Some((value, ttl_s)) = write {
                    let mut tail = key.clone();
                    tail.extend_from_slice(&value);
                    ops.put_pod_tail(
                        rtag::REC_PUT,
                        &RecPutRec {
                            flags: commit::REC_CALLER,
                            key_len: u32::try_from(key.len()).map_err(|_| invalid())?,
                            ttl_s,
                        },
                        &tail,
                    )?;
                }
            }
            out.put_pod_tail(
                tag::COMMIT,
                &CommitRec {
                    check: CHECK_INDEX,
                    _r: 0,
                },
                ops.as_bytes(),
            )?;
            self.attempts += 1;
            self.awaiting_commit = true;
            return Ok(false);
        }
        if !self.awaiting_commit || flags & plane::P_COMMITTED == 0 {
            return Err(invalid());
        }
        let mut replies = Records::new(bytes);
        let rec = replies.next().ok_or_else(invalid)??;
        if rec.tag != tag::COMMITTED || replies.next().is_some() {
            return Err(invalid());
        }
        let answer = rec.pod::<CommittedRec>()?;
        if answer.check != CHECK_INDEX || answer.status != 0 {
            return Err(invalid());
        }
        match answer.outcome {
            commit::APPLIED => Ok(true),
            commit::CONFLICT
                if self.change != Change::ArmDelete && self.attempts < MAX_ATTEMPTS =>
            {
                self.awaiting_commit = false;
                self.lookup(out)?;
                Ok(false)
            }
            _ => Err(invalid()),
        }
    }
}

fn snapshots<'a>(keys: &[Vec<u8>], bytes: &'a [u8]) -> Result<Vec<Option<&'a [u8]>>, Fail> {
    let mut values = vec![None; keys.len()];
    for rec in Records::new(bytes) {
        let rec = rec?;
        if rec.tag != tag::LOOKUP_HIT {
            return Err(invalid());
        }
        let (hit, tail) = rec.pod_tail::<LookupHit>()?;
        let n = hit.lookup as usize;
        let key = keys.get(n).ok_or_else(invalid)?;
        if hit.key_len as usize != key.len() || !tail.starts_with(key) || values[n].is_some() {
            return Err(invalid());
        }
        values[n] = Some(&tail[key.len()..]);
    }
    Ok(values)
}

type Write = Option<(Vec<u8>, u64)>;

fn encode(value: &impl Serialize, live: bool) -> Result<Write, Fail> {
    Ok(Some((
        serde_json::to_vec(value).map_err(|_| invalid())?,
        if live { 0 } else { SETTLED_TTL_S },
    )))
}

fn same_run(a: &Record, b: &Record) -> bool {
    a.v == b.v
        && a.intent == b.intent
        && a.work == b.work
        && a.model == b.model
        && a.account_namespace == b.account_namespace
        && a.pricing_mode == b.pricing_mode
}

fn same_bound(a: &Record, b: &Record) -> bool {
    same_run(a, b) && a.id == b.id && a.upstream == b.upstream && a.wire_model == b.wire_model
}

fn record(bytes: &[u8]) -> Result<Record, Fail> {
    let row: Record = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if row.v != RECORD_V || !matches!(row.state.as_str(), "live" | "final" | "deleted") {
        return Err(invalid());
    }
    Ok(row)
}

fn transitioned(mut row: Record, state: &str) -> Result<Write, Fail> {
    let cleared = state == "deleted" && row.delete_intent.take().is_some();
    if !cleared && (row.state == state || row.state == "deleted") {
        return Ok(None);
    }
    state.clone_into(&mut row.state);
    encode(&row, false)
}

fn owns_delete(row: &Record, run: &Record) -> bool {
    row.delete_intent.as_ref().map(|i| &i.generation)
        == run.delete_intent.as_ref().map(|i| &i.generation)
}

fn encode_private(row: &Record) -> Result<Write, Fail> {
    encode(
        row,
        !row.settled()
            || row.content == Content::DeletedWithPendingUsage
            || row
                .delete_intent
                .as_ref()
                .is_some_and(|intent| intent.unsettled),
    )
}

/// Arm only a current singleton with its own private intent. Undo may still release
/// that private intent after the public key collides, expires, or is reassigned.
fn reserve_delete(
    change: Change,
    run: &Record,
    public: Option<&[u8]>,
    private: Option<Record>,
) -> Result<[Write; 2], Fail> {
    let intent = run.delete_intent.as_ref().ok_or_else(invalid)?;
    let mut private = private
        .filter(|row| same_bound(row, run))
        .ok_or_else(invalid)?;
    let singleton = match public {
        Some(bytes) if serde_json::from_slice::<Ambiguous>(bytes).is_err() => {
            Some(public_record(bytes, &run.id)?)
        }
        _ => None,
    };
    let mut current = singleton.filter(|row| same_bound(row, run));
    if change == Change::ArmDelete {
        let row = current.as_mut().ok_or_else(invalid)?;
        if row.state != run.state
            || row.delete_intent.is_some()
            || private.delete_intent.is_some()
            || (row.state != "deleted" && (row.state != private.state || private.content.deleted()))
        {
            return Err(invalid());
        }
        row.delete_intent = Some(intent.clone());
        // A public legacy tombstone can outlive a still-live private economic row.
        private.delete_intent = Some(DeleteIntent {
            generation: intent.generation.clone(),
            unsettled: !private.settled(),
        });
    } else {
        if !owns_delete(&private, run) {
            return Err(invalid());
        }
        private.delete_intent = None;
        if let Some(row) = current.as_mut() {
            if row.delete_intent.as_ref() != Some(intent) {
                return Err(invalid());
            }
            row.delete_intent = None;
        }
    }
    let public_write = match current {
        Some(row) => encode(&row, !row.settled())?,
        None => None,
    };
    Ok([public_write, encode_private(&private)?])
}

fn writes(
    change: Change,
    run: &Record,
    public: Option<&[u8]>,
    private: Option<&[u8]>,
) -> Result<[Write; 2], Fail> {
    let private = private
        .map(|bytes| private_record(&run.intent, bytes))
        .transpose()?;
    if matches!(change, Change::ArmDelete | Change::UndoDelete) {
        return reserve_delete(change, run, public, private);
    }
    if change == Change::Delete
        && match &private {
            Some(row) => !owns_delete(row, run),
            None => run.delete_intent.is_some(),
        }
    {
        return Err(invalid());
    }
    let first_bind = change == Change::Bind && private.as_ref().is_some_and(|p| p.id.is_empty());
    let mut next_private = match (&private, change) {
        (None, _) if run.intent.is_empty() && change != Change::Bind => None,
        (Some(p), Change::Bind)
            if first_bind
                && same_run(p, run)
                && p.state == "live"
                && p.claim_generation.is_none() =>
        {
            let mut bound = run.clone();
            bound.content = Content::Bound;
            Some(bound)
        }
        (Some(p), Change::Final) if same_bound(p, run) && p.state == "live" => {
            let mut final_row = p.clone();
            "final".clone_into(&mut final_row.state);
            final_row.claim_generation = None;
            Some(final_row)
        }
        (Some(p), Change::Delete)
            if same_bound(p, run)
                && (!p.content.deleted()
                    || p.claim_generation.is_some()
                    || p.delete_intent.is_some()) =>
        {
            let mut tombstone = p.clone();
            if !tombstone.content.deleted() {
                tombstone.content = if p.state == "final"
                    && !p.delete_intent.as_ref().is_some_and(|i| i.unsettled)
                {
                    Content::Deleted
                } else {
                    Content::DeletedWithPendingUsage
                };
            }
            tombstone.delete_intent = None;
            tombstone.claim_generation = None;
            Some(tombstone)
        }
        (Some(p), _) if same_bound(p, run) => None,
        (None, Change::Delete) => None,
        _ => return Err(invalid()),
    };

    let index = match public {
        None if first_bind => encode(run, true)?,
        // Never recreate an expired or replaced public record from a finalizer or DELETE.
        None if change != Change::Bind => None,
        None => return Err(invalid()),
        Some(bytes) => match serde_json::from_slice::<Ambiguous>(bytes) {
            Ok(mut marker) => {
                let changed = match change {
                    Change::Bind if first_bind => {
                        marker.add(next_private.as_mut().ok_or_else(invalid)?)?;
                        true
                    }
                    Change::Bind => false,
                    Change::Final | Change::Delete => marker.retire(run, private.as_ref())?,
                    Change::ArmDelete | Change::UndoDelete => return Err(invalid()),
                };
                if changed {
                    encode(&marker, marker.has_live_claims())?
                } else {
                    None
                }
            }
            Err(_) => {
                let current = public_record(bytes, &run.id)?;
                if same_bound(&current, run) {
                    match change {
                        Change::Bind => None,
                        Change::Final => transitioned(current, "final")?,
                        Change::Delete if current.delete_intent == run.delete_intent => {
                            transitioned(current, "deleted")?
                        }
                        Change::Delete | Change::ArmDelete | Change::UndoDelete => {
                            return Err(invalid())
                        }
                    }
                } else if change == Change::Bind {
                    if !first_bind || current.work == run.work {
                        return Err(invalid());
                    }
                    let mut marker = Ambiguous {
                        generation: None,
                        original_live_run: (!current.settled()).then_some(current.work),
                        live_intents: 0,
                    };
                    marker.add(next_private.as_mut().ok_or_else(invalid)?)?;
                    encode(&marker, true)?
                } else {
                    // This operation belonged to the former owner; its private intent alone may advance.
                    None
                }
            }
        },
    };
    let intent = match &next_private {
        Some(row) => encode_private(row)?,
        None => None,
    };
    Ok([index, intent])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_run(account: &str, run: u64) -> Record {
        Record {
            v: RECORD_V,
            model: "entry".into(),
            upstream: "lane".into(),
            wire_model: "gemini".into(),
            account_namespace: account.into(),
            pricing_mode: "standard".into(),
            work: format!("work-{run}"),
            id: "provider-id".into(),
            intent: format!("{run:064x}"),
            claim_generation: None,
            delete_intent: None,
            content: Content::Untracked,
            state: "live".into(),
        }
    }

    fn bytes(row: &Record) -> Vec<u8> {
        serde_json::to_vec(row).unwrap()
    }

    #[test]
    fn a_collision_keeps_both_private_runs_and_ambiguity_until_the_last_claim_retires() {
        for next_account in ["other-account", "original"] {
            let first = make_run("original", 1);
            let second = make_run(next_account, 2);
            let mut pending = second.clone();
            pending.id.clear();
            pending.upstream.clear();
            pending.wire_model.clear();
            let [public, private] = writes(
                Change::Bind,
                &second,
                Some(&bytes(&first)),
                Some(&bytes(&pending)),
            )
            .unwrap();
            let (public, ttl) = public.unwrap();
            assert_eq!(ttl, 0);
            let (private, _) = private.unwrap();
            assert!(same_bound(&record(&private).unwrap(), &second));
            assert!(writes(Change::Bind, &second, Some(&public), Some(&private))
                .unwrap()
                .iter()
                .all(Option::is_none));
            let [public, finalized_first] =
                writes(Change::Final, &first, Some(&public), Some(&bytes(&first))).unwrap();
            assert_eq!(record(&finalized_first.unwrap().0).unwrap().state, "final");
            let (public, ttl) = public.unwrap();
            assert_eq!(ttl, 0);
            let [public, _] =
                writes(Change::Final, &second, Some(&public), Some(&private)).unwrap();
            let (public, ttl) = public.unwrap();
            assert_eq!(ttl, SETTLED_TTL_S);
            let marker: Ambiguous = serde_json::from_slice(&public).unwrap();
            assert!(!marker.has_live_claims());
        }
    }

    fn pending(run: &Record) -> Vec<u8> {
        let mut row = run.clone();
        row.id.clear();
        row.upstream.clear();
        row.wire_model.clear();
        bytes(&row)
    }

    #[test]
    fn more_than_a_thousand_live_owners_fit_and_retire_once_each() {
        let mut original = make_run("legacy", 0);
        original.intent.clear();
        let mut public = bytes(&original);
        let mut owners = Vec::new();
        for i in 1..=1024 {
            let run = make_run("account", i);
            let [claim, private] =
                writes(Change::Bind, &run, Some(&public), Some(&pending(&run))).unwrap();
            (public, _) = claim.unwrap();
            assert!(public.len() < 256);
            let (private, ttl) = private.unwrap();
            assert_eq!(ttl, 0);
            let marker: Ambiguous = serde_json::from_slice(&public).unwrap();
            assert_eq!(marker.live_intents, u128::from(i));
            owners.push((run, private));
        }
        let [claim, _] = writes(Change::Final, &original, Some(&public), None).unwrap();
        (public, _) = claim.unwrap();
        assert!(writes(Change::Final, &original, Some(&public), None).unwrap()[0].is_none());
        for (i, (run, private)) in owners.iter().enumerate() {
            let change = if i % 2 == 0 {
                Change::Delete
            } else {
                Change::Final
            };
            let [claim, cleared] = writes(change, run, Some(&public), Some(private)).unwrap();
            let (claim, ttl) = claim.unwrap();
            public = claim;
            let (cleared, _) = cleared.unwrap();
            assert!(record(&cleared).unwrap().claim_generation.is_none());
            assert!(writes(change, run, Some(&public), Some(&cleared))
                .unwrap()
                .iter()
                .all(Option::is_none));
            assert!(writes(Change::Bind, run, Some(&public), Some(&cleared))
                .unwrap()
                .iter()
                .all(Option::is_none));
            let remaining = owners.len() - i - 1;
            let marker: Ambiguous = serde_json::from_slice(&public).unwrap();
            assert_eq!(marker.live_intents, remaining as u128);
            assert_eq!(ttl, if remaining == 0 { SETTLED_TTL_S } else { 0 });
            assert_eq!(marker.generation.is_none(), remaining == 0);
        }
    }

    #[test]
    fn missing_or_previous_generation_private_claims_cannot_retire_a_new_owner() {
        let original = make_run("first", 1);
        let new = make_run("new", 2);
        let [public, _] = writes(
            Change::Bind,
            &new,
            Some(&bytes(&original)),
            Some(&pending(&new)),
        )
        .unwrap();
        let (public, _) = public.unwrap();
        let mut stale = make_run("former", 3);
        stale.claim_generation = Some("old-generation".into());
        assert!(writes(Change::Delete, &stale, Some(&public), None)
            .unwrap()
            .iter()
            .all(Option::is_none));
        assert!(writes(Change::Final, &stale, Some(&public), None).is_err());
        let [index, private] =
            writes(Change::Final, &stale, Some(&public), Some(&bytes(&stale))).unwrap();
        assert!(index.is_none());
        assert!(record(&private.unwrap().0)
            .unwrap()
            .claim_generation
            .is_none());
        let [index, _] = writes(Change::Final, &stale, None, Some(&bytes(&stale))).unwrap();
        assert!(index.is_none());
    }

    #[test]
    fn a_delete_reservation_preserves_custody_and_releases_only_its_own_run() {
        let run = make_run("original", 1);
        let mut owner = run.clone();
        owner.delete_intent = Some(DeleteIntent {
            generation: "operation-1".into(),
            unsettled: true,
        });
        let mut other_op = owner.clone();
        other_op.delete_intent.as_mut().unwrap().generation = "operation-2".into();
        let live = bytes(&run);
        let [public, private] =
            writes(Change::ArmDelete, &owner, Some(&live), Some(&live)).unwrap();
        let (public, public_ttl) = public.unwrap();
        let (private, private_ttl) = private.unwrap();
        assert_eq!((public_ttl, private_ttl), (0, 0));
        for action in [Change::ArmDelete, Change::UndoDelete, Change::Delete] {
            assert!(writes(action, &other_op, Some(&public), Some(&private)).is_err());
        }
        assert!(writes(Change::ArmDelete, &owner, Some(&live), None).is_err());

        // A poll already in flight can settle genuine evidence. Its update preserves the
        // marker. Only a proven unsent disposition can release its exceptional retention.
        let [public, private] = writes(Change::Final, &run, Some(&public), Some(&private)).unwrap();
        let (public, public_ttl) = public.unwrap();
        let (private, private_ttl) = private.unwrap();
        assert_eq!((public_ttl, private_ttl), (SETTLED_TTL_S, 0));
        for (action, expected_ttl, content) in [
            (Change::Delete, 0, Content::DeletedWithPendingUsage),
            (Change::UndoDelete, SETTLED_TTL_S, Content::Untracked),
        ] {
            let [_, result] = writes(action, &owner, Some(&public), Some(&private)).unwrap();
            let (result, ttl) = result.unwrap();
            assert_eq!(ttl, expected_ttl);
            let row = record(&result).unwrap();
            assert_eq!(
                (row.state.as_str(), row.content, row.delete_intent),
                ("final", content, None)
            );
        }

        let other = make_run("other", 2);
        let [marker, other_private] =
            writes(Change::Bind, &other, Some(&public), Some(&pending(&other))).unwrap();
        let (marker, _) = marker.unwrap();
        let (other_private, _) = other_private.unwrap();
        assert!(writes(Change::ArmDelete, &owner, Some(&marker), Some(&private)).is_err());
        for foreign_public in [
            Some(marker.as_slice()),
            Some(other_private.as_slice()),
            None,
        ] {
            let [index, own] =
                writes(Change::UndoDelete, &owner, foreign_public, Some(&private)).unwrap();
            assert!(index.is_none());
            assert!(record(&own.unwrap().0).unwrap().delete_intent.is_none());
        }
    }

    #[test]
    fn delete_and_final_interleave_without_restoring_the_public_id() {
        let run = make_run("account", 1);
        let live = bytes(&run);
        let [deleted, private] = writes(Change::Delete, &run, Some(&live), Some(&live)).unwrap();
        let deleted = deleted.unwrap().0;
        let (tombstone, ttl) = private.unwrap();
        let saved = record(&tombstone).unwrap();
        assert!(same_bound(&run, &saved));
        assert_eq!(
            (saved.content, saved.state.as_str(), ttl),
            (Content::DeletedWithPendingUsage, "live", 0)
        );
        assert!(
            writes(Change::Delete, &run, Some(&deleted), Some(&tombstone))
                .unwrap()
                .iter()
                .all(Option::is_none)
        );
        let [public, final_row] =
            writes(Change::Final, &run, Some(&deleted), Some(&tombstone)).unwrap();
        assert!(public.is_none());
        let (final_row, ttl) = final_row.unwrap();
        assert_eq!(ttl, 0);
        let saved = record(&final_row).unwrap();
        assert_eq!(saved.state, "final");
        assert_eq!(saved.content, Content::DeletedWithPendingUsage);
        let [final_ix, final_intent] =
            writes(Change::Final, &run, Some(&live), Some(&live)).unwrap();
        let [deleted, private] = writes(
            Change::Delete,
            &run,
            Some(&final_ix.unwrap().0),
            Some(&final_intent.unwrap().0),
        )
        .unwrap();
        assert_eq!(record(&deleted.unwrap().0).unwrap().state, "deleted");
        let (private, ttl) = private.unwrap();
        assert_eq!(record(&private).unwrap().content, Content::Deleted);
        assert_eq!(ttl, SETTLED_TTL_S);
        let other = make_run("other", 2);
        for public in [None, Some(bytes(&other))] {
            let [public, _] = writes(Change::Final, &run, public.as_deref(), Some(&live)).unwrap();
            assert!(public.is_none());
        }
    }

    #[test]
    fn legacy_singletons_keep_their_key_identity_and_malformed_records_never_become_free_claims() {
        let mut legacy = make_run("account", 1);
        legacy.intent.clear();
        let id = std::mem::take(&mut legacy.id);
        let singleton = bytes(&legacy);
        let run = public_record(&singleton, &id).unwrap();
        assert_eq!(run.id, id);
        let [deleted, private] = writes(Change::Delete, &run, Some(&singleton), None).unwrap();
        assert!(private.is_none());
        assert_eq!(record(&deleted.unwrap().0).unwrap().state, "deleted");
        assert!(writes(Change::Final, &run, Some(b"invalid"), None).is_err());
    }
}
