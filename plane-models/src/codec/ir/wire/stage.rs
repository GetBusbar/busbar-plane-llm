// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! This thread's body stage: the one buffer a leaf writer (an embeddings, image, speech or
//! transcription body) or a joining reader writes into, reused by every body the thread writes and
//! cleared per use. A body is written here once, then copied once into the exactly-sized handle the
//! seam owns, so a body grows no fresh buffer once the stage has grown.

/// The most the stage keeps between bodies: one an outsized body grew past it is let go rather
/// than held by the thread.
const STAGE_KEEP: usize = 1 << 20;

thread_local! {
    /// Taken out for one write and put back after it, so a nested write finds an empty stage, never
    /// a lent one.
    static STAGE: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

/// `write` run on this thread's stage, cleared: what it returns (the bytes it copied out, or why it
/// wrote none) is the answer.
pub fn with_stage<R>(write: impl FnOnce(&mut Vec<u8>) -> R) -> R {
    let mut stage = STAGE.take();
    stage.clear();
    let answer = write(&mut stage);
    if stage.capacity() <= STAGE_KEEP {
        STAGE.set(stage);
    }
    answer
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
