// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S HOST SEAMS: the codec host its dialect codecs are handed ([`PlaneHost`], the host's
//! CSPRNG and clocks through `HostExt`). Nothing here holds a credential or touches a socket.

use busbar_plugin_sdk::host::HostExt as _;
use busbar_plugin_sdk::typed::Ctx;

/// The most bytes one `random_into` call fills (IF §5.1).
const RANDOM_CHUNK: usize = 65_536;

/// THE CODEC HOST: the [`CodecHost`](crate::codec::cells::CodecHost) the plane's codecs are handed
/// for one call, over that call's host. A host that serves no clock answers each clock's failure path
/// (`None`); a failed draw answers no entropy.
#[derive(Clone, Copy)]
pub struct PlaneHost<'a> {
    cx: Ctx<'a>,
}

impl<'a> PlaneHost<'a> {
    /// The codec host over the call's context.
    #[must_use]
    pub fn new(cx: Ctx<'a>) -> Self {
        PlaneHost { cx }
    }
}

impl crate::codec::cells::CodecHost for PlaneHost<'_> {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.chunks_mut(RANDOM_CHUNK)
            .all(|chunk| self.cx.services().random_into(chunk).is_ok())
    }

    fn wall_clock_now(&self) -> Option<u64> {
        let now = self.cx.services().now_ns();
        (now != 0).then_some(now / 1_000_000_000)
    }

    fn monotonic_ns(&self) -> Option<u64> {
        let now = self.cx.services().mono_ns();
        (now != 0).then_some(now)
    }
}

#[cfg(test)]
mod tests {
    use crate::sdk::log::{bounded, MAX_LINE};

    #[test]
    fn a_long_line_is_cut_at_a_character_boundary() {
        let text = "é".repeat(MAX_LINE);
        let cut = bounded(&text);
        assert!(cut.len() <= MAX_LINE);
        assert!(text.starts_with(cut));
        assert_eq!(bounded("short"), "short");
    }
}
