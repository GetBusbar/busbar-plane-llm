// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S HOST SEAMS: the codec host its dialect codecs are handed ([`PlaneHost`], the host's CSPRNG
//! and clocks through `HostExt`) and the log bridge every `tracing` line of the plane goes through
//! ([`LogBridge`]: a coded line, `diag = <number>`, becomes `Host::log_error`; every other line
//! `Host::log`). Nothing here holds a credential or touches a socket.

use std::cell::{Cell, RefCell};
use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};

use busbar_plugin_sdk::host::{level, HostExt as _};
use busbar_plugin_sdk::typed::Ctx;

/// Monotonic id assigned to each opened [`crate::Llm`] instance so the thread-local log bridge
/// skips `Dispatch` cloning and global `tracing` atomics on every steady-state plane call.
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
    /// Cold save stack used only if two distinct `Llm` instances nest on the same thread.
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
        $crate::host::with_logs(|| ::tracing::error!($($t)*))
    };
}
pub(crate) use plane_error;

/// `tracing::warn!` routed through the active plane instance's log bridge without per-call atomic
/// dispatcher installation on the hot path.
macro_rules! plane_warn {
    ($($t:tt)*) => {
        $crate::host::with_logs(|| ::tracing::warn!($($t)*))
    };
}
pub(crate) use plane_warn;

/// `tracing::debug!` routed through the active plane instance's log bridge without per-call atomic
/// dispatcher installation on the hot path.
macro_rules! plane_debug {
    ($($t:tt)*) => {
        $crate::host::with_logs(|| ::tracing::debug!($($t)*))
    };
}
pub(crate) use plane_debug;

/// The most bytes one `random_into` call fills (IF §5.1).
const RANDOM_CHUNK: usize = 65_536;

/// The longest log line the bridge hands core; a longer one is cut at a character boundary.
const MAX_LINE: usize = 2_048;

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

/// THE LOG BRIDGE: a `tracing` subscriber over the host the instance was opened with. The plane
/// binds its bridge in a zero-atomic thread-local slot on each call ([`enter`]) and installs it via
/// `tracing::dispatcher::with_default` only inside cold log emission ([`with_logs`]), so a codec
/// warn reaches core's log under the calling instance, and a coded one (`diag = <number>`, a number
/// of [`crate::describe::ERRORS`]) carries that number. Spans are not kept.
pub struct LogBridge {
    cx: Ctx<'static>,
}

impl LogBridge {
    /// The bridge over the instance's context, as a dispatcher.
    #[must_use]
    pub fn dispatch(cx: Ctx<'static>) -> tracing::Dispatch {
        tracing::Dispatch::new(LogBridge { cx })
    }
}

/// The host level of a `tracing` level.
fn level_of(l: &tracing::Level) -> u32 {
    match *l {
        tracing::Level::ERROR => level::ERROR,
        tracing::Level::WARN => level::WARN,
        tracing::Level::INFO => level::INFO,
        tracing::Level::DEBUG => level::DEBUG,
        _ => level::TRACE,
    }
}

/// One event's text and declared number, collected field by field.
#[derive(Default)]
struct Line {
    message: String,
    fields: String,
    diag: Option<u64>,
}

impl Line {
    fn field(&mut self, name: &str, value: fmt::Arguments<'_>) {
        if self.fields.len() >= MAX_LINE {
            return;
        }
        let _ = write!(self.fields, " {name}={value}");
    }
}

impl tracing::field::Visit for Line {
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "diag" {
            self.diag = Some(value);
        } else {
            self.field(field.name(), format_args!("{value}"));
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            self.field(field.name(), format_args!("{value}"));
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            self.field(field.name(), format_args!("{value:?}"));
        }
    }
}

/// `text` cut to at most [`MAX_LINE`] bytes, at a character boundary.
fn bounded(text: &str) -> &str {
    if text.len() <= MAX_LINE {
        return text;
    }
    let mut end = MAX_LINE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl tracing::Subscriber for LogBridge {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        self.cx.services().log_enabled(level_of(metadata.level()))
    }

    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        use tracing::metadata::LevelFilter;
        let services = self.cx.services();
        if services.log_enabled(level::TRACE) {
            Some(LevelFilter::TRACE)
        } else if services.log_enabled(level::DEBUG) {
            Some(LevelFilter::DEBUG)
        } else if services.log_enabled(level::INFO) {
            Some(LevelFilter::INFO)
        } else if services.log_enabled(level::WARN) {
            Some(LevelFilter::WARN)
        } else if services.log_enabled(level::ERROR) {
            Some(LevelFilter::ERROR)
        } else {
            Some(LevelFilter::OFF)
        }
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = Line::default();
        event.record(&mut line);
        line.message.push_str(&line.fields);
        let at = level_of(event.metadata().level());
        let declared = line
            .diag
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| crate::describe::ERRORS.binary_search(n).is_ok());
        match declared {
            Some(number) => self
                .cx
                .services()
                .log_error(at, number, bounded(&line.message)),
            None => self.cx.services().log(at, bounded(&line.message)),
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_line_is_cut_at_a_character_boundary() {
        let text = "é".repeat(MAX_LINE);
        let cut = bounded(&text);
        assert!(cut.len() <= MAX_LINE);
        assert!(text.starts_with(cut));
        assert_eq!(bounded("short"), "short");
    }

    #[test]
    fn every_tracing_level_maps_to_a_host_level() {
        assert_eq!(level_of(&tracing::Level::ERROR), level::ERROR);
        assert_eq!(level_of(&tracing::Level::WARN), level::WARN);
        assert_eq!(level_of(&tracing::Level::INFO), level::INFO);
        assert_eq!(level_of(&tracing::Level::DEBUG), level::DEBUG);
        assert_eq!(level_of(&tracing::Level::TRACE), level::TRACE);
    }
}
