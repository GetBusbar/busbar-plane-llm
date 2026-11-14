//! Durable work is registered after the create intent and before paid dispatch. A host poll
//! restores authority and resolves the local intent, never resubmitting the paid creation.

use super::*;
use busbar_contract::abi::host::service::{ItemSpan, WORK_LIVE, WORK_SETTLED};
use busbar_contract::abi::sdk::recovery::{poll_record, poll_target};

pub(super) const PREFIX: &str = "/_busbar/llm/interactions/";
const WORK_HEADER: &[u8] = b"x-busbar-recovery-work";

pub(super) fn intent(method: &str, target: &str) -> Result<Option<String>, &'static str> {
    let Some(intent) = target.strip_prefix(PREFIX) else {
        return Ok(None);
    };
    if method != "GET"
        || intent.len() != 64
        || !intent
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("invalid native recovery target");
    }
    Ok(Some(intent.into()))
}
/// The longest intent a run carries (`interactions::valid_id`).
const MAX_INTENT: usize = 192;

/// A recovery poll target, `PREFIX` then the intent, held inline.
struct Target {
    len: usize,
    bytes: [u8; PREFIX.len() + MAX_INTENT],
}
impl Target {
    fn new(intent: &str) -> Self {
        let mut target = Self {
            len: 0,
            bytes: [0; PREFIX.len() + MAX_INTENT],
        };
        // An intent no run can carry leaves the target empty, which no work record names.
        if intent.len() <= MAX_INTENT {
            target.bytes[..PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
            target.bytes[PREFIX.len()..PREFIX.len() + intent.len()]
                .copy_from_slice(intent.as_bytes());
            target.len = PREFIX.len() + intent.len();
        }
        target
    }
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

pub(super) struct Work {
    target: Target,
    reference: Option<String>,
    handle: Option<u64>,
    settled: bool,
}
impl Work {
    pub(super) fn new(intent: &str) -> Self {
        Self {
            target: Target::new(intent),
            reference: None,
            handle: None,
            settled: false,
        }
    }
    pub(super) fn restore<'a>(
        intent: &str,
        fields: impl IntoIterator<Item = (&'a [u8], &'a [u8])>,
    ) -> Result<Self, &'static str> {
        let mut values = fields
            .into_iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(WORK_HEADER));
        let (_, value) = values.next().ok_or("recovery work reference required")?;
        if values.next().is_some() || value.is_empty() || value.len() > 128 {
            return Err("invalid recovery work reference");
        }
        let reference =
            std::str::from_utf8(value).map_err(|_| "invalid recovery work reference")?;
        Ok(Self {
            reference: Some(reference.into()),
            ..Self::new(intent)
        })
    }
    pub(super) fn attach(
        &mut self,
        services: &Services,
        ticket: Ticket,
    ) -> Poll<Result<(), &'static str>> {
        if self.handle.is_some() || self.settled {
            return Poll::Ready(Ok(()));
        }
        let mut bytes = [0; 512];
        let mut spans = [ItemSpan::ZERO; 2];
        let handle = CompletionHandle {
            ticket,
            seq: 91,
            ..CompletionHandle::ZERO
        };
        if let Some(reference) = &self.reference {
            let found = match services.work_find(handle, reference, &mut bytes, &mut spans) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(Some(found))) => found,
                _ => return Poll::Ready(Err("original recovery work unavailable")),
            };
            if poll_target(found.record)? != Some(self.target.as_str()) {
                return Poll::Ready(Err("recovery work target differs from original intent"));
            }
            if !matches!(found.state, WORK_LIVE | WORK_SETTLED) {
                return Poll::Ready(Err("invalid recovery work state"));
            }
            self.handle = Some(found.handle);
            self.settled = found.state == WORK_SETTLED;
        } else {
            let record = poll_record(self.target.as_str())?;
            let opened = match services.work_open(
                handle,
                crate::observations::lookup::RECORD_KIND,
                &record,
                &mut bytes,
                &mut spans,
            ) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(opened)) => opened,
                Poll::Ready(Err(_)) => {
                    return Poll::Ready(Err("durable recovery work registration failed"))
                }
            };
            self.handle = Some(opened.handle);
            self.reference = Some(opened.reference.into());
        }
        Poll::Ready(Ok(()))
    }
    pub(super) fn settle(
        &mut self,
        services: &Services,
        ticket: Ticket,
    ) -> Poll<Result<(), &'static str>> {
        if self.settled {
            return Poll::Ready(Ok(()));
        }
        let work = self.handle.ok_or("recovery work is not attached")?;
        let record = poll_record(self.target.as_str())?;
        let handle = CompletionHandle {
            ticket,
            seq: 92,
            ..CompletionHandle::ZERO
        };
        match services.work_settle(handle, work, &record) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(())) => {
                self.settled = true;
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Err("recovery work settlement failed")),
        }
    }
}

/// Recovery headers are host-local hints. They are never forwarded to a provider, even if the
/// operator enables broad caller-header forwarding: whether the caller field `name` may be.
pub(super) fn forwards(name: &[u8]) -> bool {
    !name.eq_ignore_ascii_case(WORK_HEADER)
}

/// The recovery poll target an intent names.
#[cfg(test)]
pub(super) fn target(intent: &str) -> String {
    Target::new(intent).as_str().to_owned()
}

#[cfg(test)]
#[allow(unsafe_code)]
#[path = "../../../tests/support/native_recovery_work.rs"]
mod tests;
