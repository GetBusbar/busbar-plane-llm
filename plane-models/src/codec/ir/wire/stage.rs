// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! This thread's body stage: the one buffer a leaf writer (an embeddings, image, speech or
//! transcription body) or a joining reader writes into, reused by every body the thread writes and
//! cleared per use. A body is written here once, then copied once into the exactly-sized handle the
//! seam owns, so a body grows no fresh buffer once the stage has grown.

/// The most a reused thread-local scratch buffer keeps between calls (`64 KiB`): one an outsized
/// body grew past it is wiped and dropped rather than held by the thread.
pub(crate) const SCRATCH_KEEP_BYTES: usize = 64 * 1024;

/// Zero `bytes` using the fleet block-store wipe (`fill(0)` + `zeroize::optimization_barrier`) so
/// prompt and answer bytes never outlive a scratch borrow. Only the allocation held at the wipe is
/// covered: the stage is reserved to [`SCRATCH_KEEP_BYTES`] before a write, so a body within that
/// cap leaves no other copy, while one past it can still leave copies in allocations its growth
/// freed.
pub(crate) fn wipe_bytes(bytes: &mut [u8]) {
    bytes.fill(0);
    zeroize::optimization_barrier(&*bytes);
}

/// Wipe the whole allocation of `buf` (`0..capacity`, so bytes a `clear`, `truncate` or `drain`
/// left past its length go too) and leave it empty, its allocation kept.
pub(crate) fn wipe_vec(buf: &mut Vec<u8>) {
    // Emptied first, then grown to exactly its capacity: every byte is written, none is copied and
    // nothing is allocated.
    buf.clear();
    buf.resize(buf.capacity(), 0);
    wipe_bytes(buf.as_mut_slice());
    buf.clear();
}

/// Wipe the whole allocation of `buf`, clear it, and drop its allocation when capacity exceeds
/// [`SCRATCH_KEEP_BYTES`].
pub(crate) fn release_scratch_vec(buf: &mut Vec<u8>) {
    wipe_vec(buf);
    if buf.capacity() > SCRATCH_KEEP_BYTES {
        *buf = Vec::new();
    }
}

/// Wipe the whole allocation of `buf`, clear it, and drop its allocation when capacity exceeds
/// [`SCRATCH_KEEP_BYTES`]. Keeps the allocation without copying when within the cap.
pub(crate) fn release_scratch_string(buf: &mut String) {
    let mut bytes = std::mem::take(buf).into_bytes();
    wipe_vec(&mut bytes);
    if bytes.capacity() <= SCRATCH_KEEP_BYTES {
        *buf = String::from_utf8(bytes).unwrap_or_default();
    }
}

/// Wipe the whole allocation of `buf` in place and drop it.
pub(crate) fn wipe_string(buf: &mut String) {
    let mut bytes = std::mem::take(buf).into_bytes();
    wipe_vec(&mut bytes);
}

thread_local! {
    /// Taken out for one write and put back after it, so a nested write finds an empty stage, never
    /// a lent one.
    static STAGE: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

/// RAII borrow of [`STAGE`]: wipes the whole allocation, drops oversized buffers (`> SCRATCH_KEEP_BYTES`),
/// and returns the stage to TLS on normal completion, early return, or unwind.
struct StageGuard(Vec<u8>);

impl Drop for StageGuard {
    fn drop(&mut self) {
        release_scratch_vec(&mut self.0);
        let buf = std::mem::take(&mut self.0);
        let _ = STAGE.try_with(|slot| slot.set(buf));
    }
}

/// `write` run on this thread's stage, cleared: what it returns (the bytes it copied out, or why it
/// wrote none) is the answer.
pub fn with_stage<R>(write: impl FnOnce(&mut Vec<u8>) -> R) -> R {
    let mut stage = StageGuard(STAGE.take());
    stage.0.clear();
    if stage.0.capacity() < SCRATCH_KEEP_BYTES {
        // Reserved up front: a body within the cap never regrows, so no unwiped copy is freed.
        stage.0.reserve_exact(SCRATCH_KEEP_BYTES);
    }
    write(&mut stage.0)
}

#[cfg(test)]
pub(crate) fn stage_capacity() -> usize {
    STAGE.with(|slot| {
        let buf = slot.take();
        let cap = buf.capacity();
        slot.set(buf);
        cap
    })
}

/// A request body `write` puts on the stage, as the bytes the seam owns: wiped when its last handle
/// drops.
pub fn request_bytes(write: impl FnOnce(&mut Vec<u8>)) -> bytes::Bytes {
    with_stage(|out| {
        write(out);
        bytes::Bytes::from_owner(busbar_plugin_sdk::secure::SecureVec::from(out.as_slice()))
    })
}

/// An answer body `write` puts on the stage, as the slab the seam owns; empty when `write` wrote no
/// answer (returned `false`).
pub fn answer_slab(
    write: impl FnOnce(&mut Vec<u8>) -> bool,
) -> busbar_plugin_sdk::bounded::SlabBytes {
    with_stage(|out| {
        if write(out) {
            busbar_plugin_sdk::bounded::SlabBytes::from(out.as_slice())
        } else {
            busbar_plugin_sdk::bounded::SlabBytes::default()
        }
    })
}

#[cfg(test)]
mod wipe_tests {
    use super::{
        release_scratch_string, release_scratch_vec, request_bytes, stage_capacity, wipe_string,
        wipe_vec, with_stage, SCRATCH_KEEP_BYTES,
    };

    #[test]
    fn wipe_vec_empties_the_buffer_and_keeps_its_allocation() {
        let mut buf = Vec::with_capacity(512);
        buf.extend_from_slice(&[0xAA; 300]);
        buf.truncate(10);
        let (capacity, at) = (buf.capacity(), buf.as_ptr());
        wipe_vec(&mut buf);
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), capacity, "wiped in place, never regrown");
        assert_eq!(buf.as_ptr(), at, "the same allocation");
        let mut none = Vec::new();
        wipe_vec(&mut none);
        assert_eq!(none.capacity(), 0, "nothing was allocated");
    }

    #[test]
    fn released_scratch_is_kept_within_the_cap_and_dropped_past_it() {
        let mut small = Vec::with_capacity(1024);
        small.extend_from_slice(b"prompt text");
        let kept = small.capacity();
        release_scratch_vec(&mut small);
        assert!(small.is_empty());
        assert_eq!(small.capacity(), kept);

        let mut large = vec![7u8; SCRATCH_KEEP_BYTES + 1];
        large.truncate(1);
        release_scratch_vec(&mut large);
        assert_eq!(large.capacity(), 0);

        let mut text = String::with_capacity(1024);
        text.push_str("an answer: \u{e9}");
        let kept = text.capacity();
        release_scratch_string(&mut text);
        assert!(text.is_empty());
        assert_eq!(text.capacity(), kept);

        let mut long = "x".repeat(SCRATCH_KEEP_BYTES + 1);
        release_scratch_string(&mut long);
        assert_eq!(long.capacity(), 0);

        let mut gone = String::from("secret");
        wipe_string(&mut gone);
        assert_eq!(gone.capacity(), 0);
    }

    #[test]
    fn a_request_body_is_its_own_copy_and_the_stage_comes_back_empty() {
        let body = request_bytes(|out| out.extend_from_slice(b"{\"input\":\"hi\"}"));
        assert_eq!(&body[..], b"{\"input\":\"hi\"}");
        assert!(!body.is_unique(), "owned by the wiping buffer");
        assert!(stage_capacity() <= SCRATCH_KEEP_BYTES);
        with_stage(|out| assert!(out.is_empty()));
        assert_eq!(&body[..], b"{\"input\":\"hi\"}", "unchanged by reuse");
        assert!(request_bytes(|_| {}).is_empty());
    }
}
