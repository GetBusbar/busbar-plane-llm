//! Durable request-driven observation lifecycle plans over the existing conditional-record SDK.
//!
//! The owner submits each candidate through `Out::conditional_request`, waits for its exact
//! applied receipt, and reads rows through `Services::records_get`/`records_list`. Nothing here
//! substitutes an in-memory ownership table. The native door must declare a guarded record kind
//! and require durable conditional/observation capabilities before enabling paid create.
//! A recovered dispatch intent without a provider ID is unresolved: it never grants another send.

use super::inline::Inline;
use super::interactions::{valid_id, Binding};
use super::json_view::Node;
use busbar_contract::abi::sdk::plane::{
    conditional::{ConditionalCandidate, ConditionalResult, RecordMutation, RecordPredicate},
    observation::{Observation, ObservationResult, ScopeRequest, State},
};
use busbar_contract::host_records::{Decision, Expected};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;
use std::io::Write as _;

const MAX_RECORD: usize = 32 * 1024;
/// The longest principal reference or account namespace a partition holds.
pub const MAX_PARTITION: usize = 128;
/// The longest record key this plane writes: a run key (`runs/`, principal, hex account, intent)
/// with its evidence suffix, an ID index key, or an intent index key.
pub const MAX_KEY: usize = 640;
/// The longest component identity: the event key's length, then both bounded keys.
const MAX_IDENTITY: usize = 4 + 256 + 256;
const HEX: &[u8; 16] = b"0123456789abcdef";

/// One record key, written in place.
#[derive(Clone, Copy)]
pub struct Key {
    len: usize,
    bytes: [u8; MAX_KEY],
}

impl Key {
    fn new() -> Self {
        Self {
            len: 0,
            bytes: [0; MAX_KEY],
        }
    }

    fn push(&mut self, part: &[u8]) -> Result<(), &'static str> {
        let end = self.len + part.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or("record key exceeds its bound")?
            .copy_from_slice(part);
        self.len = end;
        Ok(())
    }

    fn push_hex(&mut self, part: &[u8]) -> Result<(), &'static str> {
        for byte in part {
            self.push(&[HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]])?;
        }
        Ok(())
    }
}

impl std::ops::Deref for Key {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl std::io::Write for Key {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.push(buf).map_err(std::io::Error::other)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl PartialEq<Key> for Vec<u8> {
    fn eq(&self, other: &Key) -> bool {
        self.as_slice() == &**other
    }
}

/// `key` past the lowercase hex spelling of `bytes`, when it starts with it.
fn strip_hex<'k>(key: &'k [u8], bytes: &[u8]) -> Option<&'k [u8]> {
    let mut rest = key;
    for byte in bytes {
        rest =
            rest.strip_prefix(&[HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]][..])?;
    }
    Some(rest)
}

/// A host principal reference and provider account namespace a partition can hold.
fn check_partition(caller_ref: &str, account_namespace: &str) -> Result<(), &'static str> {
    if caller_ref.len() < 32
        || caller_ref.len() > MAX_PARTITION
        || !caller_ref
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        || account_namespace.is_empty()
        || account_namespace.len() > MAX_PARTITION
    {
        return Err("missing or invalid host principal/account partition");
    }
    Ok(())
}

/// Host-issued principal reference plus frozen provider account partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Partition {
    caller: Inline<MAX_PARTITION>,
    account: Inline<MAX_PARTITION>,
}
impl Partition {
    /// Build only from `OnPieceIn.caller_ref` and admitted configuration, never caller headers.
    pub fn new(caller_ref: &str, account_namespace: &str) -> Result<Self, &'static str> {
        check_partition(caller_ref, account_namespace)?;
        match (Inline::new(caller_ref), Inline::new(account_namespace)) {
            (Some(caller), Some(account)) => Ok(Self { caller, account }),
            _ => Err("missing or invalid host principal/account partition"),
        }
    }
    /// Principal/account prefix for bounded request-driven reconciliation listing.
    fn write_run_prefix(&self, key: &mut Key) -> Result<(), &'static str> {
        key.push(b"runs/")?;
        key.push(self.caller.as_bytes())?;
        key.push(b"/")?;
        key.push_hex(self.account.as_bytes())?;
        key.push(b"/")
    }
    /// What of `key` follows this partition's run prefix, when it has the prefix.
    fn after_run_prefix<'k>(&self, key: &'k [u8]) -> Option<&'k [u8]> {
        let rest = key
            .strip_prefix(b"runs/")?
            .strip_prefix(self.caller.as_bytes())?
            .strip_prefix(b"/")?;
        strip_hex(rest, self.account.as_bytes())?.strip_prefix(b"/")
    }
    /// Exact provider-ID lookup key. A miss is unattributed and grants no new scope.
    pub fn provider_key(&self, id: &str) -> Result<Key, &'static str> {
        let mut key = provider_lookup_prefix(&self.caller, id)?;
        key.push_hex(self.account.as_bytes())?;
        Ok(key)
    }
}

/// Authenticated pre-route lookup prefix. List at most two rows: zero is unattributed, two is
/// ambiguous across provider accounts, and only exactly one may resolve a stored object's route.
pub fn provider_lookup_prefix(caller_ref: &str, id: &str) -> Result<Key, &'static str> {
    check_partition(caller_ref, "validation")?;
    if !valid_id(id) {
        return Err("invalid provider ID");
    }
    let mut key = Key::new();
    key.push(b"ids/")?;
    key.push(caller_ref.as_bytes())?;
    key.push(b"/")?;
    key.push(id.as_bytes())?;
    key.push(b"/")?;
    Ok(key)
}

/// Principal-bound lookup for the host-random intent used by autonomous polling.
pub fn intent_key(caller_ref: &str, intent: &str) -> Result<Key, &'static str> {
    check_partition(caller_ref, "validation")?;
    if !valid_id(intent) {
        return Err("invalid create intent");
    }
    let mut key = Key::new();
    key.push(b"intents/")?;
    key.push(caller_ref.as_bytes())?;
    key.push(b"/")?;
    key.push(intent.as_bytes())?;
    Ok(key)
}

/// A predicate on `key`, the key's bytes written into the candidate's own.
fn predicate(kind: u32, key: &[u8], expected: Expected) -> RecordPredicate {
    let mut predicate = RecordPredicate {
        kind,
        key: Vec::with_capacity(key.len()),
        expected,
    };
    predicate.key.extend_from_slice(key);
    predicate
}

/// A put of `key`, the key's bytes and the value `write` encodes written into the mutation's own.
fn put(
    kind: u32,
    key: &[u8],
    write: impl FnOnce(&mut Vec<u8>) -> Result<(), &'static str>,
) -> Result<RecordMutation, &'static str> {
    let mut mutation = RecordMutation::Put {
        kind,
        key: Vec::with_capacity(key.len()),
        value: Vec::new(),
    };
    if let RecordMutation::Put {
        key: owned, value, ..
    } = &mut mutation
    {
        owned.extend_from_slice(key);
        write(value)?;
    }
    Ok(mutation)
}

/// Protected original intent lookup, published atomically with the create intent before work
/// registration and before any paid dispatch. It never authorizes recreating a lost request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentIndex {
    partition: Partition,
    intent: String,
    run_key: Vec<u8>,
}

/// An [`IntentIndex`] as it is published, over the run it names.
#[derive(Serialize)]
struct IntentIndexOf<'a> {
    partition: &'a Partition,
    intent: &'a str,
    run_key: &'a [u8],
}

impl IntentIndex {
    /// Validate the original principal and exact run key before reading the run.
    pub fn decode(bytes: &[u8], caller: &str, intent: &str) -> Result<Self, &'static str> {
        if bytes.len() > MAX_RECORD {
            return Err("oversized intent index");
        }
        intent_key(caller, intent)?;
        let index: Self = serde_json::from_slice(bytes).map_err(|_| "invalid intent index")?;
        check_partition(&index.partition.caller, &index.partition.account)?;
        if index.partition.caller != caller || index.intent != intent {
            return Err("intent ownership mismatch");
        }
        if index.partition.after_run_prefix(&index.run_key) != Some(intent.as_bytes()) {
            return Err("intent run key mismatch");
        }
        Ok(index)
    }
    /// Exact protected run key.
    pub fn run_key(&self) -> &[u8] {
        &self.run_key
    }
    /// Frozen original partition.
    pub fn partition(&self) -> &Partition {
        &self.partition
    }
}

/// Protected provider-ID index. Its route is read from the immutable original run record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderIndex {
    partition: Partition,
    provider_id: String,
    run_key: Vec<u8>,
}

/// A [`ProviderIndex`] as it is published, over the run it names.
#[derive(Serialize)]
struct ProviderIndexOf<'a> {
    partition: &'a Partition,
    provider_id: &'a str,
    run_key: &'a [u8],
}

impl ProviderIndex {
    /// Decode only the unique lookup row under this authenticated principal and exact opaque ID.
    pub fn decode(bytes: &[u8], caller_ref: &str, id: &str) -> Result<Self, &'static str> {
        if bytes.len() > MAX_RECORD {
            return Err("oversized provider index");
        }
        provider_lookup_prefix(caller_ref, id)?;
        let index: Self = serde_json::from_slice(bytes).map_err(|_| "invalid provider index")?;
        check_partition(&index.partition.caller, &index.partition.account)?;
        if index.partition.caller != caller_ref
            || index.provider_id != id
            || index.partition.after_run_prefix(&index.run_key).is_none()
        {
            return Err("provider index ownership mismatch");
        }
        Ok(index)
    }
    /// Exact original record key to read before returning its concrete admitted route entry.
    pub fn run_key(&self) -> &[u8] {
        &self.run_key
    }
    /// Original account partition against which the run decoder validates custody.
    pub fn partition(&self) -> &Partition {
        &self.partition
    }
}

/// Durable state only; original model, scope and ownership are private and immutable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    version: u32,
    partition: Partition,
    intent: String,
    binding: Binding,
    provider_id: Option<String>,
    components: Option<Vec<Observation>>,
    accepted: BTreeSet<Vec<u8>>,
    content_deleted: bool,
    closed: bool,
    /// Protected identity and raw usage facts, published atomically with the final manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    final_evidence: Option<FinalEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    evidence_history: Vec<FinalEvidence>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    quarantined: BTreeSet<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FinalEvidence {
    http_status: u16,
    body: Vec<u8>,
    #[serde(default, skip_serializing_if = "no_profile")]
    profile: Cow<'static, [u8]>,
}

fn no_profile(profile: &[u8]) -> bool {
    profile.is_empty()
}

/// Safe next step after a restart or retry. There is intentionally no create action.
#[derive(Debug, PartialEq, Eq)]
pub enum Recovery<'a> {
    /// The create may have reached the provider. Retain reservation and reconcile externally.
    LostCreate,
    /// Reattach this original scope, then retrieve the known provider ID under the original route.
    Poll {
        /// Original provider ID.
        id: &'a str,
        /// Reattach request; the host verifies original principal and rates.
        attach: ScopeRequest,
    },
    /// Persisted final observations can be replayed safely before reading provider content.
    Submit {
        /// Original scope attach, authorized by the host.
        attach: ScopeRequest,
        /// Final components still lacking a definitive accepted receipt.
        observations: Unsettled<'a>,
    },
    /// Content was removed before all economic components settled. Keep the unresolved record.
    DeletedUnresolved,
    /// All final components have receipts; explicit host close is now allowed.
    Close(ScopeRequest),
    /// Retain the tombstone through the provider replay horizon.
    Tombstone,
    /// Conflicting authoritative totals were durably quarantined; never close or invent ordering.
    Quarantined,
}

/// A run's final components still lacking a definitive receipt, in manifest order, read where the
/// run keeps them.
#[derive(Clone, Copy)]
pub struct Unsettled<'a> {
    run: &'a Run,
}

impl<'a> Unsettled<'a> {
    /// The components, in manifest order.
    pub fn iter(self) -> impl Iterator<Item = &'a Observation> {
        let run = self.run;
        let components = run.components.iter().flatten();
        components.filter(move |o| run.unsettled(o))
    }
    /// How many there are.
    #[cfg(test)]
    pub fn len(self) -> usize {
        self.iter().count()
    }
    /// Whether there are none.
    pub fn is_empty(self) -> bool {
        self.first().is_none()
    }
    /// The first, the next to submit.
    pub fn first(self) -> Option<&'a Observation> {
        self.iter().next()
    }
}

impl PartialEq for Unsettled<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for Unsettled<'_> {}

impl fmt::Debug for Unsettled<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// One create-intent publication. This value is consumed before it can grant one dispatch.
pub struct CreatePlan {
    candidate: ConditionalCandidate,
    run: Run,
}

/// A single paid-create authorization following a definitive durable receipt.
/// This is not cloneable or reconstructible from persisted rows.
pub struct CreatePermit {
    run: Run,
}
impl CreatePermit {
    /// Consume the permit immediately before sending; retain the returned run for ID binding.
    pub fn into_run(self) -> Run {
        self.run
    }
}

impl CreatePlan {
    /// Exact immutable candidate to publish before any external paid effect.
    pub fn candidate(&self) -> &ConditionalCandidate {
        &self.candidate
    }
    /// Authorize one send only after this exact candidate applied. Failure never grants retry.
    pub fn committed(self, result: &ConditionalResult) -> Result<CreatePermit, &'static str> {
        if result.correlation != self.candidate.correlation
            || result.decision != Ok(Decision::Applied)
        {
            return Err("create intent has no definitive applied receipt");
        }
        Ok(CreatePermit { run: self.run })
    }
}

/// Prepare an absent-only durable create intent after the host issued the original scope.
/// `intent` must be a fresh server-generated operation identity retained across request retries.
pub fn prepare_create(
    kind: u32,
    correlation: u64,
    partition: Partition,
    intent: &str,
    binding: Binding,
) -> Result<CreatePlan, &'static str> {
    if correlation == 0
        || !valid_id(intent)
        || binding.scope == [0; 32]
        || binding.account_namespace != partition.account
        || binding.model.is_empty()
        || binding.route_entry.is_empty()
    {
        return Err("invalid create binding");
    }
    let run = Run {
        version: 1,
        partition,
        intent: intent.into(),
        binding,
        provider_id: None,
        components: None,
        accepted: BTreeSet::new(),
        content_deleted: false,
        closed: false,
        final_evidence: None,
        evidence_history: Vec::new(),
        quarantined: BTreeSet::new(),
    };
    let key = run.record_key()?;
    let mut candidate = ConditionalCandidate {
        correlation,
        predicates: vec![predicate(kind, &key, Expected::Absent)],
        mutations: vec![put(kind, &key, |value| run.encode_into(value))?],
        chains: Vec::new(),
    };
    let index_key = intent_key(&run.partition.caller, intent)?;
    candidate
        .predicates
        .push(predicate(kind, &index_key, Expected::Absent));
    candidate.mutations.push(put(kind, &index_key, |value| {
        serde_json::to_writer(
            value,
            &IntentIndexOf {
                partition: &run.partition,
                intent,
                run_key: &key,
            },
        )
        .map_err(|_| "invalid intent index")
    })?);
    Ok(CreatePlan { candidate, run })
}

/// Atomic checkpoint and optional provider-ID index. Adopt `next` only after the applied receipt.
pub struct Checkpoint {
    /// Immutable exact-byte CAS to publish.
    pub candidate: ConditionalCandidate,
    next: Run,
}
impl Checkpoint {
    /// Consume a successful exact publication, keeping failed or uncertain records unchanged.
    pub fn committed(self, result: &ConditionalResult) -> Result<Run, &'static str> {
        if result.correlation != self.candidate.correlation
            || result.decision != Ok(Decision::Applied)
        {
            return Err("checkpoint has no definitive applied receipt");
        }
        Ok(self.next)
    }
}

/// A sink that only checks the bytes written into it are exactly `rest`, counting them.
struct Same<'a> {
    rest: &'a [u8],
    same: bool,
    written: usize,
}

impl std::io::Write for Same<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.written += buf.len();
        if self.same {
            match self.rest.strip_prefix(buf) {
                Some(rest) => self.rest = rest,
                None => self.same = false,
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Run {
    /// Host-random local create intent, never a provider operation identifier.
    pub fn intent(&self) -> &str {
        &self.intent
    }
    /// Frozen provider normalization binding; host attach still validates authority.
    pub fn binding(&self) -> &Binding {
        &self.binding
    }
    /// Known provider ID, if its index was durably published.
    pub fn provider_id(&self) -> Option<&str> {
        self.provider_id.as_deref()
    }
    /// Logical record key inside the declared plugin instance record kind.
    fn record_key(&self) -> Result<Key, &'static str> {
        let mut key = Key::new();
        self.partition.write_run_prefix(&mut key)?;
        key.push(self.intent.as_bytes())?;
        Ok(key)
    }
    /// Whether `key` is this run's logical record key.
    pub fn is_key(&self, key: &[u8]) -> bool {
        self.partition.after_run_prefix(key) == Some(self.intent.as_bytes())
    }
    /// Logical record key inside the declared plugin instance record kind.
    #[cfg(test)]
    pub fn key(&self) -> Vec<u8> {
        self.record_key().unwrap().to_vec()
    }
    /// Bounded durable encoding, written into `out` in place of what it held. Retain exact read
    /// bytes for subsequent CAS.
    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), &'static str> {
        out.clear();
        serde_json::to_writer(&mut *out, self).map_err(|_| "invalid run record")?;
        if out.len() > MAX_RECORD {
            return Err("oversized run record");
        }
        Ok(())
    }
    /// Bounded durable encoding. Retain exact read bytes for subsequent CAS.
    #[cfg(test)]
    pub fn encode(&self) -> Result<Vec<u8>, &'static str> {
        let mut bytes = Vec::new();
        self.encode_into(&mut bytes)?;
        Ok(bytes)
    }
    /// Whether the bounded durable encoding is exactly `bytes`, read off as it is produced.
    fn encodes_to(&self, bytes: &[u8]) -> Result<bool, &'static str> {
        let mut same = Same {
            rest: bytes,
            same: true,
            written: 0,
        };
        serde_json::to_writer(&mut same, self).map_err(|_| "invalid run record")?;
        if same.written > MAX_RECORD {
            return Err("oversized run record");
        }
        Ok(same.same && same.rest.is_empty())
    }
    /// Read only under the admitted principal/account partition; never adopt unknown ownership.
    pub fn decode(bytes: &[u8], partition: &Partition) -> Result<Self, &'static str> {
        if bytes.len() > MAX_RECORD {
            return Err("oversized run record");
        }
        let run: Self = serde_json::from_slice(bytes).map_err(|_| "invalid run record")?;
        let identified =
            |framed: &[u8], v: &[Observation]| v.iter().any(|o| identity_is(o, framed));
        if run.version != 1
            || run.partition != *partition
            || run.binding.account_namespace != partition.account
            || run.binding.scope == [0; 32]
            || run.binding.route_entry.is_empty()
            || !valid_id(&run.intent)
            || run.provider_id.as_deref().is_some_and(|id| !valid_id(id))
            || run.accepted.len() > 64
            || run.quarantined.len() > 64
            || run.evidence_history.len() > 8
            || run.evidence_history.iter().any(|e| {
                e.body.len() > 16 * 1024
                    || e.profile.len() > 4096
                    || !(200..300).contains(&e.http_status)
            })
            || run.components.as_ref().is_some_and(|v| {
                v.is_empty()
                    || v.len() > 64
                    || v.iter()
                        .enumerate()
                        .any(|(i, a)| v[..i].iter().any(|b| same_identity(a, b)))
                    || v.iter().any(|o| {
                        o.scope != run.binding.scope
                            || o.state != State::Final
                            || o.validate().is_err()
                    })
                    || !run.accepted.iter().all(|a| identified(a.as_slice(), v.as_slice()))
                    || !run.quarantined.iter().all(|q| identified(q.as_slice(), v.as_slice()))
                    || !run.accepted.is_disjoint(&run.quarantined)
                    // Every accepted identity is one of the distinct components here, so the two
                    // are the same set exactly when they are the same size.
                    || (run.closed && run.accepted.len() != v.len())
            })
            || (run.components.is_none()
                && (!run.accepted.is_empty() || !run.quarantined.is_empty()))
            || (run.closed && !run.quarantined.is_empty())
            || (run.closed && (run.components.is_none() || run.provider_id.is_none()))
            || run.final_evidence.as_ref().is_some_and(|e| {
                e.body.len() > 16 * 1024
                    || e.profile.len() > 4096
                    || run.components.is_none()
                    || !(200..300).contains(&e.http_status)
            })
        {
            return Err("run ownership or schema mismatch");
        }
        Ok(run)
    }
    /// Whether `observation` has neither an accepted nor a quarantined receipt.
    fn unsettled(&self, observation: &Observation) -> bool {
        Identity::of(observation).is_none_or(|id| {
            !self.accepted.contains(id.as_bytes()) && !self.quarantined.contains(id.as_bytes())
        })
    }
    /// Whether the run is closed: its [`Run::recovery`] is [`Recovery::Tombstone`].
    pub fn is_tombstone(&self) -> bool {
        self.closed
    }
    /// On restore, never recreate a possibly paid operation. Poll only after host scope attach.
    pub fn recovery(&self) -> Recovery<'_> {
        if self.closed {
            return Recovery::Tombstone;
        }
        if self.components.is_some() {
            let observations = Unsettled { run: self };
            if observations.is_empty() {
                if !self.quarantined.is_empty() {
                    return Recovery::Quarantined;
                }
                return Recovery::Close(ScopeRequest::close(self.binding.scope));
            }
            return Recovery::Submit {
                attach: ScopeRequest::attach(self.binding.scope),
                observations,
            };
        }
        if self.content_deleted {
            return Recovery::DeletedUnresolved;
        }
        match self.provider_id.as_deref() {
            None => Recovery::LostCreate,
            Some(id) => Recovery::Poll {
                id,
                attach: ScopeRequest::attach(self.binding.scope),
            },
        }
    }
    /// The CAS from `original` (this run's exact bytes, moved into the candidate's predicate) to
    /// `next`. A refused change leaves `original` where it was.
    fn change(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        next: Self,
    ) -> Result<Checkpoint, &'static str> {
        if correlation == 0 || !self.encodes_to(original)? {
            return Err("checkpoint requires exact original record");
        }
        let key = self.record_key()?;
        let mutation = put(kind, &key, |value| next.encode_into(value))?;
        Ok(Checkpoint {
            candidate: ConditionalCandidate {
                correlation,
                predicates: vec![predicate(
                    kind,
                    &key,
                    Expected::Bytes(std::mem::take(original)),
                )],
                mutations: vec![mutation],
                chains: Vec::new(),
            },
            next,
        })
    }
    /// Atomically associate one returned ID with the original scope; never overwrite another ID.
    pub fn bind_provider(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        id: &str,
    ) -> Result<Checkpoint, &'static str> {
        if self.provider_id.is_some() || self.closed || !valid_id(id) {
            return Err("run cannot bind this provider ID");
        }
        // Both keys are read before the change takes the original, so a refusal keeps it.
        let key = self.partition.provider_key(id)?;
        let run_key = self.record_key()?;
        let mut next = self.clone();
        next.provider_id = Some(id.into());
        let mut checkpoint = self.change(kind, correlation, original, next)?;
        checkpoint
            .candidate
            .predicates
            .push(predicate(kind, &key, Expected::Absent));
        checkpoint
            .candidate
            .mutations
            .push(put(kind, &key, |value| {
                serde_json::to_writer(
                    value,
                    &ProviderIndexOf {
                        partition: &self.partition,
                        provider_id: id,
                        run_key: &run_key,
                    },
                )
                .map_err(|_| "invalid provider index")
            })?);
        Ok(checkpoint)
    }
    /// This run with `observations` as its complete component manifest, once each is a valid,
    /// distinct final component of the original scope.
    fn with_manifest(&self, observations: Vec<Observation>) -> Result<Self, &'static str> {
        if self.provider_id.is_none()
            || self.components.is_some()
            || self.closed
            || observations.is_empty()
            || observations.len() > 64
        {
            return Err("cannot finalize component manifest");
        }
        for (i, observation) in observations.iter().enumerate() {
            observation.validate().map_err(|_| "invalid observation")?;
            if observation.scope != self.binding.scope
                || observation.state != State::Final
                || observations[..i]
                    .iter()
                    .any(|seen| same_identity(seen, observation))
            {
                return Err("unrelated or duplicate component");
            }
        }
        let mut next = self.clone();
        next.components = Some(observations);
        Ok(next)
    }
    /// Freeze the complete component manifest from an authoritative terminal response.
    /// Include hosted leaf components; absence of final usage must not call this method.
    #[cfg(test)]
    pub fn final_components(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        observations: Vec<Observation>,
    ) -> Result<Checkpoint, &'static str> {
        let next = self.with_manifest(observations)?;
        self.change(kind, correlation, original, next)
    }

    /// Freeze authenticated buffered provider usage and its exact independent component manifest
    /// in one transaction. Generated text and caller data are not retained in the evidence row.
    /// The native owner must separately establish the supported text-only economic profile before
    /// calling this method; unknown hosted/modality evidence must remain unresolved.
    #[cfg(test)]
    pub fn final_response(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        http_status: u16,
        body: &[u8],
    ) -> Result<Checkpoint, &'static str> {
        self.final_response_with_profile(
            kind,
            correlation,
            original,
            http_status,
            body,
            Cow::Borrowed(b"gemini-text-full-steps/v1"),
        )
    }
    /// Retain the bounded type-only proof for a complete observed stream or full-step snapshot.
    /// This metadata attests the adapter's validation; it never supplies missing provider counts.
    pub fn final_response_with_profile(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        http_status: u16,
        body: &[u8],
        profile: Cow<'static, [u8]>,
    ) -> Result<Checkpoint, &'static str> {
        if profile.is_empty() || profile.len() > 4096 {
            return Err("invalid economic profile evidence");
        }
        use super::interactions::{normalize, Evidence, Normalized};
        let id = self.provider_id().ok_or("unbound provider response")?;
        let mut reference = self.record_key()?;
        if self.components.is_some() {
            if self.evidence_history.len() >= 8 {
                return Err("conflict evidence bound reached");
            }
            write!(reference, "#evidence/{}", self.evidence_history.len())
                .map_err(|_| "record key exceeds its bound")?;
        } else {
            reference.push(b"#final-evidence")?;
        }
        let Normalized::Final { observations, .. } = normalize(
            &self.binding,
            Evidence {
                known_id: Some(id),
                http_status,
                body,
                evidence_ref: &reference,
            },
        ) else {
            return Err("provider response has no complete authoritative usage");
        };
        let root = Node::parse(body).ok_or("invalid evidence")?;
        if !root.is_object() {
            return Err("invalid buffered evidence");
        }
        if root.get("event_type").is_some() {
            return Err("buffered evidence cannot be an event envelope");
        }
        let mut evidence = FinalEvidence {
            http_status,
            body: Vec::new(),
            profile,
        };
        write_retained(root, &mut evidence.body).ok_or("invalid evidence")?;
        if evidence.body.len() > 16 * 1024 {
            return Err("oversized usage evidence");
        }
        // The raw facts join the run before its one CAS value is encoded.
        let next = if let Some(previous) = &self.components {
            if same_economics(previous, &observations) {
                return Err("unchanged final evidence");
            }
            // Both manifests are of distinct components, so they are the same set exactly when
            // they are the same size and each of one is in the other.
            if previous.len() != observations.len()
                || observations
                    .iter()
                    .any(|o| !previous.iter().any(|p| same_identity(p, o)))
            {
                return Err("changed economic component set");
            }
            let mut next = self.clone();
            next.components = Some(observations);
            next.accepted.clear();
            next.quarantined.clear();
            next.closed = false;
            next.evidence_history.push(evidence);
            next
        } else {
            let mut next = self.with_manifest(observations)?;
            next.final_evidence = Some(evidence);
            next
        };
        self.change(kind, correlation, original, next)
    }
    /// Compare incoming final quantities with the durable manifest without inventing a revision.
    pub fn same_final_response(&self, http_status: u16, body: &[u8]) -> bool {
        let Some(previous) = &self.components else {
            return false;
        };
        let super::interactions::Normalized::Final { observations, .. } =
            super::interactions::normalize(
                &self.binding,
                super::interactions::Evidence {
                    known_id: self.provider_id(),
                    http_status,
                    body,
                    evidence_ref: b"comparison-only",
                },
            )
        else {
            return false;
        };
        same_economics(previous, &observations)
    }
    /// Retain a definitive quarantine receipt as unresolved state, never accepted closure.
    pub fn quarantined_receipt(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        observation: &Observation,
        result: &ObservationResult,
    ) -> Result<Checkpoint, &'static str> {
        if self.closed
            || !self
                .components
                .as_ref()
                .is_some_and(|c| c.contains(observation))
            || !matches!(result,ObservationResult::Accepted(r) if r.quarantined)
        {
            return Err("component has no quarantine receipt");
        }
        let mut next = self.clone();
        if let Some(id) = Identity::of(observation) {
            next.accepted.remove(id.as_bytes());
        }
        next.quarantined.insert(component_identity(observation));
        self.change(kind, correlation, original, next)
    }
    /// Persist one non-quarantined final host receipt. Pending or refused results remain pending.
    pub fn accepted(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        observation: &Observation,
        result: &ObservationResult,
    ) -> Result<Checkpoint, &'static str> {
        if self.closed
            || !self
                .components
                .as_ref()
                .is_some_and(|c| c.contains(observation))
            || !matches!(result,ObservationResult::Accepted(receipt) if !receipt.quarantined)
        {
            return Err("component has no accepted final receipt");
        }
        let mut next = self.clone();
        next.accepted.insert(component_identity(observation));
        self.change(kind, correlation, original, next)
    }
    /// Preserve a tombstone when provider content is deleted; this does not close accounting.
    pub fn deleted(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
    ) -> Result<Checkpoint, &'static str> {
        let mut next = self.clone();
        next.content_deleted = true;
        self.change(kind, correlation, original, next)
    }
    /// Persist explicit host close only after every final component has an accepted receipt.
    pub fn closed(
        &self,
        kind: u32,
        correlation: u64,
        original: &mut Vec<u8>,
        result: &ObservationResult,
    ) -> Result<Checkpoint, &'static str> {
        if !matches!(self.recovery(), Recovery::Close(_))
            || !matches!(result,ObservationResult::ScopeReady{scope,closed:true} if *scope==self.binding.scope)
        {
            return Err("scope is not definitively closed");
        }
        let mut next = self.clone();
        next.closed = true;
        self.change(kind, correlation, original, next)
    }
}

/// The retained usage evidence of a buffered snapshot: its `id`, `model`, `service_tier`,
/// `status` and `usage` members, as `serde_json` writes the object of those it parses to.
fn write_retained(root: Node<'_>, out: &mut Vec<u8>) -> Option<()> {
    out.push(b'{');
    let mut first = true;
    for key in ["id", "model", "service_tier", "status", "usage"] {
        let Some(value) = root.get(key) else {
            continue;
        };
        if !first {
            out.push(b',');
        }
        first = false;
        out.push(b'"');
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(b"\":");
        value.write_canonical(out)?;
    }
    out.push(b'}');
    Some(())
}

fn same_economics(left: &[Observation], right: &[Observation]) -> bool {
    left.len() == right.len()
        && left.iter().all(|a| {
            right.iter().any(|b| {
                a.scope == b.scope
                    && a.event_key == b.event_key
                    && a.component_key == b.component_key
                    && a.revision == b.revision
                    && a.state == b.state
                    && a.counts == b.counts
                    && a.rated_subject == b.rated_subject
            })
        })
}

/// Whether two components have one identity ([`component_identity`]).
fn same_identity(a: &Observation, b: &Observation) -> bool {
    a.event_key == b.event_key && a.component_key == b.component_key
}

/// Whether `framed` is the component's identity ([`component_identity`]).
fn identity_is(observation: &Observation, framed: &[u8]) -> bool {
    framed
        .strip_prefix(&(observation.event_key.len() as u32).to_be_bytes()[..])
        .and_then(|rest| rest.strip_prefix(observation.event_key.as_slice()))
        == Some(observation.component_key.as_slice())
}

/// A component's identity ([`component_identity`]), written in place.
struct Identity {
    len: usize,
    bytes: [u8; MAX_IDENTITY],
}

impl Identity {
    /// The identity, when the component's keys are within their bounds (every valid one's are).
    fn of(observation: &Observation) -> Option<Self> {
        let event = observation.event_key.as_slice();
        let component = observation.component_key.as_slice();
        let len = 4 + event.len() + component.len();
        let mut bytes = [0; MAX_IDENTITY];
        let framed = bytes.get_mut(..len)?;
        framed[..4].copy_from_slice(&(event.len() as u32).to_be_bytes());
        framed[4..4 + event.len()].copy_from_slice(event);
        framed[4 + event.len()..].copy_from_slice(component);
        Some(Self { len, bytes })
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn component_identity(observation: &Observation) -> Vec<u8> {
    // Prefix framing is unambiguous even for arbitrary component bytes.
    let mut key = (observation.event_key.len() as u32).to_be_bytes().to_vec();
    key.extend(&observation.event_key);
    key.extend(&observation.component_key);
    key
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
