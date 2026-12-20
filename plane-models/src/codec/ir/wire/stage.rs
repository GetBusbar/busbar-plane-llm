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
/// prompt and answer bytes never outlive a scratch borrow or survive into a freed allocation.
pub(crate) fn wipe_bytes(bytes: &mut [u8]) {
    bytes.fill(0);
    zeroize::optimization_barrier(&*bytes);
}

/// Wipe the used bytes of `buf`, clear it, and drop its allocation when capacity exceeds
/// [`SCRATCH_KEEP_BYTES`].
pub(crate) fn release_scratch_vec(buf: &mut Vec<u8>) {
    wipe_bytes(buf.as_mut_slice());
    buf.clear();
    if buf.capacity() > SCRATCH_KEEP_BYTES {
        *buf = Vec::new();
    }
}

/// Wipe the used UTF-8 bytes of `buf`, clear it, and drop its allocation when capacity exceeds
/// [`SCRATCH_KEEP_BYTES`]. Keeps the allocation without copying when within the cap.
pub(crate) fn release_scratch_string(buf: &mut String) {
    let mut bytes = std::mem::take(buf).into_bytes();
    wipe_bytes(bytes.as_mut_slice());
    bytes.clear();
    if bytes.capacity() <= SCRATCH_KEEP_BYTES {
        *buf = String::from_utf8(bytes).unwrap_or_default();
    }
}

/// Wipe the used UTF-8 bytes of `buf` in place and drop its allocation.
pub(crate) fn wipe_string(buf: &mut String) {
    let mut bytes = std::mem::take(buf).into_bytes();
    wipe_bytes(bytes.as_mut_slice());
}

thread_local! {
    /// Taken out for one write and put back after it, so a nested write finds an empty stage, never
    /// a lent one.
    static STAGE: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

/// RAII borrow of [`STAGE`]: wipes used bytes, drops oversized buffers (`> SCRATCH_KEEP_BYTES`),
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

/// A request body `write` puts on the stage, as the bytes the seam owns.
pub fn request_bytes(write: impl FnOnce(&mut Vec<u8>)) -> bytes::Bytes {
    with_stage(|out| {
        write(out);
        bytes::Bytes::copy_from_slice(out)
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
