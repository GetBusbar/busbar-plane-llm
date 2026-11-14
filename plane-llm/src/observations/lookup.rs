//! Read-only authenticated stored-object lookup through the plane SDK's record services.
//!
//! The host owns caller-reference continuity across signing-key rotation. A miss stays
//! unattributed; the plugin never scans other principals or migrates ownership itself.

use super::inline::Inline;
use super::interactions::MAX_ID;
use super::lifecycle::{
    intent_key, provider_lookup_prefix, IntentIndex, ProviderIndex, Run, MAX_PARTITION,
};
use busbar_contract::abi::host::service::ItemSpan;
use busbar_contract::abi::mechanism::ticket::{CompletionHandle, Ticket};
use busbar_contract::abi::sdk::Services;
use busbar_contract::plugin::markers::PlaneKind;
use std::ops::Range;
use std::task::Poll;

/// The plugin's declared conditional record kind; no work/owner state is held only in memory.
pub const RECORD_KIND: &str = "interaction_runs";
/// Position in this plugin's record-kind declaration.
pub const RECORD_INDEX: u32 = 0;
const MAX_RECORD_BYTES: usize = 32 * 1024;

/// Lookup failure, deliberately without record content, IDs or principal details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// No index exists under this current principal reference; never an import authorization.
    Unattributed,
    /// An ID names multiple provider accounts. Native URLs do not disambiguate those accounts.
    Ambiguous,
    /// Stored data does not match the authenticated lookup or its frozen run.
    Invalid,
    /// The host did not supply a successful bounded record read.
    Unavailable,
}

/// Original protected run and its exact bytes for subsequent conditional updates.
pub struct Found {
    /// Original route, model, price mode and host scope. Original-event operations must attach
    /// this scope; an owned continuation creates a new scope under its newly admitted route.
    pub run: Run,
    /// Exact original bytes, never reconstructed from caller input.
    pub record: Vec<u8>,
}

/// Where a read the host answered into `buffer` (as the address and length of what it wrote)
/// lies in it.
fn read_span(buffer: &[u8], (address, len): (usize, usize)) -> Option<Range<usize>> {
    let start = address.checked_sub(buffer.as_ptr() as usize)?;
    let end = start.checked_add(len)?;
    (end <= buffer.len()).then_some(start..end)
}

/// The read buffer, cut down to the record the host answered into it at `span`: the record's
/// own bytes, kept without a copy.
fn into_record(mut buffer: Vec<u8>, span: Range<usize>) -> Vec<u8> {
    let len = span.len();
    buffer.copy_within(span, 0);
    buffer.truncate(len);
    buffer
}

/// Recovery resolves the pre-dispatch intent rather than requiring a provider ID at registration.
pub struct IntentLookup {
    caller: Inline<MAX_PARTITION>,
    intent: Inline<MAX_ID>,
    ticket: Ticket,
    index: Option<IntentIndex>,
    /// The bounded read buffer, kept across this lookup's polls; the run read becomes the record.
    buffer: Vec<u8>,
}
impl IntentLookup {
    /// Bind to this authenticated callback only.
    pub fn new(caller: &str, intent: &str, ticket: Ticket) -> Result<Self, Failure> {
        intent_key(caller, intent).map_err(|_| Failure::Invalid)?;
        if ticket.is_none() {
            return Err(Failure::Invalid);
        }
        // A valid intent key bounds both.
        Ok(Self {
            caller: Inline::new(caller).ok_or(Failure::Invalid)?,
            intent: Inline::new(intent).ok_or(Failure::Invalid)?,
            ticket,
            index: None,
            buffer: Vec::new(),
        })
    }
    /// Read two protected rows and validate their immutable original binding.
    pub fn poll(
        &mut self,
        services: &Services<PlaneKind>,
        ticket: Ticket,
        caller: &str,
    ) -> Poll<Result<Found, Failure>> {
        if self.ticket != ticket || self.caller != caller {
            return Poll::Ready(Err(Failure::Invalid));
        }
        self.buffer.resize(MAX_RECORD_BYTES, 0);
        if self.index.is_none() {
            let key = intent_key(caller, &self.intent).map_err(|_| Failure::Invalid)?;
            let handle = CompletionHandle {
                ticket,
                seq: 4,
                ..CompletionHandle::ZERO
            };
            let bytes = match services.records_get(handle, RECORD_KIND, &key, &mut self.buffer) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(Some(bytes))) => bytes,
                Poll::Ready(Ok(None)) => return Poll::Ready(Err(Failure::Unattributed)),
                Poll::Ready(Err(_)) => return Poll::Ready(Err(Failure::Unavailable)),
            };
            self.index = Some(
                IntentIndex::decode(bytes, caller, &self.intent).map_err(|_| Failure::Invalid)?,
            );
        }
        let index = self.index.as_ref().unwrap();
        let handle = CompletionHandle {
            ticket,
            seq: 5,
            ..CompletionHandle::ZERO
        };
        let read =
            match services.records_get(handle, RECORD_KIND, index.run_key(), &mut self.buffer) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(Some(bytes))) => (bytes.as_ptr() as usize, bytes.len()),
                _ => return Poll::Ready(Err(Failure::Unavailable)),
            };
        let span = read_span(&self.buffer, read).ok_or(Failure::Unavailable)?;
        let record = into_record(std::mem::take(&mut self.buffer), span);
        let run = Run::decode(&record, index.partition()).map_err(|_| Failure::Invalid)?;
        if run.intent() != &*self.intent || !run.is_key(index.run_key()) {
            return Poll::Ready(Err(Failure::Invalid));
        }
        Poll::Ready(Ok(Found { run, record }))
    }
}

/// One lookup invocation, retaining only completed reads and an immutable principal/ID binding.
pub struct Lookup {
    caller_ref: Inline<MAX_PARTITION>,
    id: Inline<MAX_ID>,
    ticket: Ticket,
    index: Option<ProviderIndex>,
    /// The bounded read buffer, kept across this lookup's polls; the run read becomes the record.
    buffer: Vec<u8>,
}
impl Lookup {
    /// Start with the host's authenticated reference and the retained native request's ID.
    pub fn new(caller_ref: &str, id: &str, ticket: Ticket) -> Result<Self, Failure> {
        provider_lookup_prefix(caller_ref, id).map_err(|_| Failure::Invalid)?;
        if ticket.is_none() {
            return Err(Failure::Invalid);
        }
        // A valid lookup prefix bounds both.
        Ok(Self {
            caller_ref: Inline::new(caller_ref).ok_or(Failure::Invalid)?,
            id: Inline::new(id).ok_or(Failure::Invalid)?,
            ticket,
            index: None,
            buffer: Vec::new(),
        })
    }

    /// Poll only on the same authenticated callback ticket. Pending service handles are reused;
    /// a completed index read advances to a distinct handle for the immutable run read.
    pub fn poll(
        &mut self,
        services: &Services<PlaneKind>,
        ticket: Ticket,
        caller_ref: &str,
    ) -> Poll<Result<Found, Failure>> {
        if ticket != self.ticket || self.caller_ref != caller_ref {
            return Poll::Ready(Err(Failure::Invalid));
        }
        self.buffer.resize(MAX_RECORD_BYTES, 0);
        if self.index.is_none() {
            let prefix = match provider_lookup_prefix(&self.caller_ref, &self.id) {
                Ok(p) => p,
                Err(_) => return Poll::Ready(Err(Failure::Invalid)),
            };
            let mut spans = [ItemSpan::ZERO; 2];
            let handle = CompletionHandle {
                ticket,
                seq: 0,
                ..CompletionHandle::ZERO
            };
            let rows = match services.records_list(
                handle,
                RECORD_KIND,
                &prefix,
                None,
                2,
                (&mut self.buffer, &mut spans),
            ) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(_)) => return Poll::Ready(Err(Failure::Unavailable)),
                Poll::Ready(Ok(rows)) => rows,
            };
            match unique_index(&self.caller_ref, &self.id, rows.records()) {
                Ok(index) => self.index = Some(index),
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
        let index = self.index.as_ref().expect("completed index read");
        let handle = CompletionHandle {
            ticket,
            seq: 1,
            ..CompletionHandle::ZERO
        };
        let read =
            match services.records_get(handle, RECORD_KIND, index.run_key(), &mut self.buffer) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(_)) => return Poll::Ready(Err(Failure::Unavailable)),
                Poll::Ready(Ok(None)) => return Poll::Ready(Err(Failure::Invalid)),
                Poll::Ready(Ok(Some(record))) => (record.as_ptr() as usize, record.len()),
            };
        let span = read_span(&self.buffer, read).ok_or(Failure::Unavailable)?;
        let record = into_record(std::mem::take(&mut self.buffer), span);
        Poll::Ready(read_run(index, &self.id, record))
    }
}

/// The one index row an ID lists under this principal: none is unattributed, two ambiguous.
fn unique_index<'r>(
    caller_ref: &str,
    id: &str,
    mut rows: impl Iterator<Item = (&'r [u8], &'r [u8])>,
) -> Result<ProviderIndex, Failure> {
    let (key, value) = match (rows.next(), rows.next()) {
        (Some(row), None) => row,
        (None, _) => return Err(Failure::Unattributed),
        (Some(_), Some(_)) => return Err(Failure::Ambiguous),
    };
    let index = ProviderIndex::decode(value, caller_ref, id).map_err(|_| Failure::Invalid)?;
    if *index
        .partition()
        .provider_key(id)
        .map_err(|_| Failure::Invalid)?
        != *key
    {
        return Err(Failure::Invalid);
    }
    Ok(index)
}
fn read_run(index: &ProviderIndex, id: &str, record: Vec<u8>) -> Result<Found, Failure> {
    let run = Run::decode(&record, index.partition()).map_err(|_| Failure::Invalid)?;
    if run.provider_id() != Some(id) || !run.is_key(index.run_key()) {
        return Err(Failure::Invalid);
    }
    Ok(Found { run, record })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observations::{
        interactions::Binding,
        lifecycle::{prepare_create, Partition},
    };
    use busbar_contract::{
        abi::sdk::plane::conditional::{ConditionalResult, RecordMutation},
        host_records::Decision,
    };
    type StoredRows = Vec<(Vec<u8>, Vec<u8>)>;
    fn fixture() -> (StoredRows, Vec<u8>) {
        let partition = Partition::new(&"a".repeat(64), "account").unwrap();
        let binding = Binding {
            scope: [7; 32],
            account_namespace: "account".into(),
            route_entry: "original-member".into(),
            model: "wire-model".into(),
            pricing_mode: "standard".into(),
            usage_schema: "gemini-interactions-2026-11-10".into(),
            input_class: 0,
            cache_read_class: 2,
            output_class: 1,
            tool_use_class: None,
            priced_classes: vec![0, 1, 2].into(),
        };
        let applied = |correlation| ConditionalResult {
            correlation,
            decision: Ok(Decision::Applied),
        };
        let run = prepare_create(RECORD_INDEX, 1, partition, "intent", binding)
            .unwrap()
            .committed(&applied(1))
            .unwrap()
            .into_run();
        let checkpoint = run
            .bind_provider(RECORD_INDEX, 2, &mut run.encode().unwrap(), "provider-id")
            .unwrap();
        let RecordMutation::Put { key, value, .. } = &checkpoint.candidate.mutations[1] else {
            panic!("index")
        };
        let rows = vec![(key.clone(), value.clone())];
        let run = checkpoint.committed(&applied(2)).unwrap();
        (rows, run.encode().unwrap())
    }
    #[test]
    fn lookup_returns_original_entry_and_scope_only_after_both_protected_reads() {
        let (rows, record) = fixture();
        let index = unique_index(
            &"a".repeat(64),
            "provider-id",
            rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice())),
        )
        .unwrap();
        let found = read_run(&index, "provider-id", record).unwrap();
        assert_eq!(&*found.run.binding().route_entry, "original-member");
        assert_eq!(found.run.binding().scope, [7; 32]);
    }
    #[test]
    fn rotation_unknown_id_and_multiple_accounts_never_adopt_ownership() {
        let (mut rows, _) = fixture();
        assert!(matches!(
            unique_index(&"b".repeat(64), "provider-id", std::iter::empty()),
            Err(Failure::Unattributed)
        ));
        assert!(matches!(
            unique_index(
                &"b".repeat(64),
                "provider-id",
                rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice()))
            ),
            Err(Failure::Invalid)
        ));
        assert!(matches!(
            unique_index(
                &"a".repeat(64),
                "unknown-id",
                rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice()))
            ),
            Err(Failure::Invalid)
        ));
        rows.push(rows[0].clone());
        assert!(matches!(
            unique_index(
                &"a".repeat(64),
                "provider-id",
                rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice()))
            ),
            Err(Failure::Ambiguous)
        ));
    }
    #[test]
    fn index_cannot_redirect_to_another_run() {
        let (rows, mut record) = fixture();
        let index = unique_index(
            &"a".repeat(64),
            "provider-id",
            rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice())),
        )
        .unwrap();
        let mut parsed: serde_json::Value = serde_json::from_slice(&record).unwrap();
        parsed["intent"] = serde_json::json!("other-intent");
        record = serde_json::to_vec(&parsed).unwrap();
        assert!(matches!(
            read_run(&index, "provider-id", record),
            Err(Failure::Invalid)
        ));
    }
}
