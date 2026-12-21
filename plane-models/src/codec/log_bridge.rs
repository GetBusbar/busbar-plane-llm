// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Thread-local log bridge shared by the plane core and dialect codecs so hot-path calls never
//! touch `tracing`'s global scoped-dispatcher atomics.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic id assigned to each opened plane instance so the thread-local log bridge skips
/// `Dispatch` cloning and global `tracing` atomics on every steady-state plane call.
/// Starts at 1 so `0` unambiguously means "not inside a `Plane` entry point".
static NEXT_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a fresh non-zero bridge id for an opened plane instance.
#[must_use]
pub(crate) fn next_bridge_id() -> u64 {
    NEXT_BRIDGE_ID.fetch_add(1, Ordering::Relaxed)
}

thread_local! {
    /// Active instance id on this thread (`0` outside any `Plane` entry point).
    static ACTIVE_ID: Cell<u64> = const { Cell::new(0) };
    /// Instance id whose `Dispatch` is currently cached in `CACHED_LOGS`.
    static CACHED_ID: Cell<u64> = const { Cell::new(0) };
    /// Cached `Dispatch` for `CACHED_ID`, cloned at most once per thread per instance.
    static CACHED_LOGS: RefCell<Option<tracing::Dispatch>> = const { RefCell::new(None) };
    /// Cold save stack used only if two distinct plane instances nest on the same thread.
    static NESTED_STACK: RefCell<Vec<(u64, tracing::Dispatch)>> = const { RefCell::new(Vec::new()) };
}

/// Scoped guard returned by [`enter`]; clears or restores the thread's active instance id on drop
/// with zero atomics on the steady-state path.
pub(crate) struct BridgeGuard {
    prev: u64,
}

impl Drop for BridgeGuard {
    #[inline]
    fn drop(&mut self) {
        ACTIVE_ID.set(self.prev);
        if self.prev != 0 && CACHED_ID.get() != self.prev {
            restore_slow(self.prev);
        }
    }
}

/// Bind this thread's log bridge to `(id, logs)` for one `Plane` call without touching `tracing`'s
/// global scoped-dispatcher atomics.
#[inline]
pub(crate) fn enter(id: u64, logs: &tracing::Dispatch) -> BridgeGuard {
    let prev = ACTIVE_ID.replace(id);
    if CACHED_ID.get() != id {
        bind_slow(id, prev, logs);
    }
    BridgeGuard { prev }
}

#[cold]
#[inline(never)]
fn bind_slow(id: u64, prev: u64, logs: &tracing::Dispatch) {
    let prev_cached = CACHED_ID.get();
    CACHED_LOGS.with(|slot| {
        let old = slot.borrow_mut().replace(logs.clone());
        if prev != 0 && prev_cached == prev {
            if let Some(old_dispatch) = old {
                NESTED_STACK.with(|stack| stack.borrow_mut().push((prev, old_dispatch)));
            }
        }
    });
    CACHED_ID.set(id);
}

#[cold]
#[inline(never)]
fn restore_slow(prev: u64) {
    NESTED_STACK.with(|stack| {
        if let Some((saved_id, saved_dispatch)) = stack.borrow_mut().pop() {
            debug_assert_eq!(saved_id, prev);
            CACHED_LOGS.with(|slot| {
                *slot.borrow_mut() = Some(saved_dispatch);
            });
            CACHED_ID.set(saved_id);
        }
    });
}

/// Run `f` under the active `Plane` instance's log bridge when inside a `Plane` entry point, or
/// directly under the caller's ambient subscriber otherwise (unit tests).
#[cold]
pub(crate) fn with_logs(f: impl FnOnce()) {
    if ACTIVE_ID.get() == 0 {
        f();
        return;
    }
    CACHED_LOGS.with(|slot| match &*slot.borrow() {
        Some(dispatch) => tracing::dispatcher::with_default(dispatch, f),
        None => f(),
    });
}

/// `tracing::error!` routed through the active plane instance's log bridge without per-call atomic
/// dispatcher installation on the hot path.
macro_rules! plane_error {
    ($($t:tt)*) => {
        $crate::codec::log_bridge::with_logs(|| ::tracing::error!($($t)*))
    };
}
pub(crate) use plane_error;

/// `tracing::warn!` routed through the active plane instance's log bridge without per-call atomic
/// dispatcher installation on the hot path.
macro_rules! plane_warn {
    ($($t:tt)*) => {
        $crate::codec::log_bridge::with_logs(|| ::tracing::warn!($($t)*))
    };
}
pub(crate) use plane_warn;

/// `tracing::debug!` routed through the active plane instance's log bridge without per-call atomic
/// dispatcher installation on the hot path.
macro_rules! plane_debug {
    ($($t:tt)*) => {
        $crate::codec::log_bridge::with_logs(|| ::tracing::debug!($($t)*))
    };
}
pub(crate) use plane_debug;
