//! The codec hosts the integration suites hand the exchange and the codecs.

/// The OS CSPRNG and the system clock in whole seconds, read the way the kernel's host reads them.
pub struct TestHost;

impl crate::codec::cells::CodecHost for TestHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        getrandom::fill(out).is_ok()
    }

    fn wall_clock_now(&self) -> Option<u64> {
        Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        )
    }
}

/// Constant entropy (a minted id renders the same twice) and no clock.
pub struct SevensHost;

impl crate::codec::cells::CodecHost for SevensHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }

    fn wall_clock_now(&self) -> Option<u64> {
        None
    }
}

/// THE FAR-END FAULT READING the reply engine's fault carries (1.5.5's breaker reading, which the deleted
/// door handed the kernel's breaker): what the reply judged about the far end, apart from the walk's
/// verdict. Under MIN-3 the plane states it to core as ATTEMPT ([`crate::plane::attempt_of`]); these
/// constants keep the reply engine's own classification under test.
pub mod breaker {
    use crate::exchange::reply::Fault;
    use busbar_contract::upstream::{Disposition, StatusClass};

    /// No fault of the far end.
    pub const FAULT_NONE: u8 = 0;
    /// A transient fault: another attempt may succeed.
    pub const FAULT_TRANSIENT: u8 = 1;
    /// The far end is down for this credential or account.
    pub const FAULT_HARD: u8 = 2;
    /// The far end throttled the request.
    pub const FAULT_RATE_LIMIT: u8 = 3;
    /// The caller's own fault.
    pub const FAULT_CALLER: u8 = 4;

    /// The reading of `fault`.
    #[must_use]
    pub fn breaker_fault(fault: Option<&Fault>) -> u8 {
        match fault {
            None => FAULT_NONE,
            Some(Fault::Transient(_)) => FAULT_TRANSIENT,
            Some(Fault::Judged {
                disposition: Disposition::TransientUpstream,
                class: Some(StatusClass::RateLimit),
            }) => FAULT_RATE_LIMIT,
            Some(Fault::Judged { disposition, .. }) => match disposition {
                Disposition::ClientFault => FAULT_CALLER,
                Disposition::TransientUpstream => FAULT_TRANSIENT,
                Disposition::HardDown => FAULT_HARD,
                Disposition::ContextLength => FAULT_NONE,
            },
        }
    }
}
