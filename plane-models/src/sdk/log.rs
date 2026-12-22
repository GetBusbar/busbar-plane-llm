// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Zero-atomic thread-local host logger for the LLM plane.
//!
//! Each plane entry point binds its [`Ctx`] and declared error-code table in a thread-local cell
//! ([`enter`]), incurring one non-atomic TLS write on entry and one restore on drop. Log macros
//! pre-check [`enabled`] before formatting any arguments and dispatch through a single `#[cold]`
//! non-inlined sink ([`emit`]).

use std::cell::Cell;
use std::fmt::{self, Write as _};

use busbar_plugin_sdk::host::{level, HostExt as _};
use busbar_plugin_sdk::typed::Ctx;

/// The longest log line handed to the host; a longer line is cut at a UTF-8 character boundary.
pub(crate) const MAX_LINE: usize = 2_048;

/// Host error log level.
pub const LEVEL_ERROR: u32 = level::ERROR;
/// Host warning log level.
pub const LEVEL_WARN: u32 = level::WARN;
/// Host debug log level.
pub const LEVEL_DEBUG: u32 = level::DEBUG;

#[derive(Clone, Copy)]
struct Active {
    cx: Ctx<'static>,
    errors: &'static [u16],
}

thread_local! {
    static ACTIVE: Cell<Option<Active>> = const { Cell::new(None) };
}

/// Scoped guard returned by [`enter`]; restores the thread's previous active host context on drop.
pub struct LogGuard {
    prev: Option<Active>,
}

impl Drop for LogGuard {
    #[inline]
    fn drop(&mut self) {
        ACTIVE.set(self.prev);
    }
}

/// Bind `cx` and its sorted declared error-code table `errors` to the current thread for the
/// lifetime of the returned guard.
#[inline]
#[must_use]
pub fn enter(cx: Ctx<'static>, errors: &'static [u16]) -> LogGuard {
    let prev = ACTIVE.replace(Some(Active { cx, errors }));
    LogGuard { prev }
}

/// `text` cut to at most [`MAX_LINE`] bytes at a UTF-8 character boundary.
#[must_use]
pub(crate) fn bounded(text: &str) -> &str {
    if text.len() <= MAX_LINE {
        return text;
    }
    let mut end = MAX_LINE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Whether `c` could end a log line or drive the terminal it is read on: a control character, or one
/// of Unicode's own line and paragraph separators.
fn breaks_line(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Text on its way into a log line: a caller's or a far end's words may be in it, so every character
/// that [`breaks_line`] is written as its escape and the event stays the one line it is.
struct OneLine<'a>(&'a mut String);

impl fmt::Write for OneLine<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut rest = text;
        while let Some(at) = rest.find(breaks_line) {
            self.0.push_str(&rest[..at]);
            let mut after = rest[at..].chars();
            if let Some(c) = after.next() {
                self.0.extend(c.escape_default());
            }
            rest = after.as_str();
        }
        self.0.push_str(rest);
        Ok(())
    }
}

#[cfg(test)]
/// A structured log event captured during unit tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedEvent {
    /// Host log level (`LEVEL_ERROR`, `LEVEL_WARN`, `LEVEL_DEBUG`, etc.).
    pub level: u32,
    /// Rust module path of the emitting macro call site.
    pub target: &'static str,
    /// Formatted event message (without structured fields).
    pub message: String,
    /// Optional diagnostic code carried by the event.
    pub diag: Option<u16>,
    /// Structured `(name, value)` fields in emission order.
    pub fields: Vec<(String, String)>,
}

#[cfg(test)]
/// Callback hook invoked on each captured test log event.
pub type TestHook = std::sync::Arc<dyn Fn(&CapturedEvent) + Send + Sync>;

#[cfg(test)]
#[derive(Clone)]
struct ActiveTestHook {
    max_level: u32,
    hook: TestHook,
}

#[cfg(test)]
thread_local! {
    static TEST_HOOK: std::cell::RefCell<Option<ActiveTestHook>> = const { std::cell::RefCell::new(None) };
    static TEST_ACTIVE: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
/// Scoped guard returned by [`enter_test_hook`]; restores the previous test hook on drop.
pub struct TestGuard {
    prev: Option<ActiveTestHook>,
}

#[cfg(test)]
impl Drop for TestGuard {
    fn drop(&mut self) {
        let has_prev = self.prev.is_some();
        TEST_HOOK.with(|slot| *slot.borrow_mut() = self.prev.take());
        TEST_ACTIVE.set(has_prev);
    }
}

#[cfg(test)]
/// Bind a test capture hook on the current thread for the lifetime of the returned guard.
#[must_use]
pub fn enter_test_hook(max_level: u32, hook: TestHook) -> TestGuard {
    let prev = TEST_HOOK.with(|slot| {
        slot.borrow_mut()
            .replace(ActiveTestHook { max_level, hook })
    });
    TEST_ACTIVE.set(true);
    TestGuard { prev }
}

#[cfg(test)]
/// Run `f` with `hook` installed on the current thread, capturing events at or above `max_level`.
pub fn with_test_hook<T>(max_level: u32, hook: TestHook, f: impl FnOnce() -> T) -> T {
    let _guard = enter_test_hook(max_level, hook);
    f()
}

/// Whether a log event at `lvl` has an active listener on this thread.
#[inline]
#[must_use]
pub fn enabled(lvl: u32) -> bool {
    if let Some(active) = ACTIVE.get() {
        return active.cx.services().log_enabled(lvl);
    }
    #[cfg(test)]
    if TEST_ACTIVE.get() {
        return TEST_HOOK.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|active| lvl <= active.max_level)
        });
    }
    false
}

/// Cold log emission sink called only after [`enabled`] returns `true`.
#[cold]
#[inline(never)]
pub fn emit(
    lvl: u32,
    target: &'static str,
    diag: Option<u16>,
    msg: fmt::Arguments<'_>,
    fields: &[(&'static str, fmt::Arguments<'_>)],
) {
    if let Some(active) = ACTIVE.get() {
        let mut line = String::new();
        let _ = OneLine(&mut line).write_fmt(msg);
        for (name, value) in fields {
            if line.len() >= MAX_LINE {
                break;
            }
            let _ = write!(line, " {name}=");
            let _ = OneLine(&mut line).write_fmt(*value);
        }
        let declared = diag.filter(|n| active.errors.binary_search(n).is_ok());
        match declared {
            Some(number) => active.cx.services().log_error(lvl, number, bounded(&line)),
            None => active.cx.services().log(lvl, bounded(&line)),
        }
        return;
    }

    #[cfg(test)]
    {
        // Clone the hook Arc before dropping the RefCell borrow so synchronous re-entrant
        // logging inside a test hook never panics on a nested borrow.
        let hook = TEST_HOOK.with(|slot| {
            let borrow = slot.borrow();
            borrow
                .as_ref()
                .filter(|active| lvl <= active.max_level)
                .map(|active| std::sync::Arc::clone(&active.hook))
        });
        if let Some(hook) = hook {
            let mut message = String::new();
            let _ = OneLine(&mut message).write_fmt(msg);
            let mut captured_fields =
                Vec::with_capacity(fields.len() + usize::from(diag.is_some()));
            if let Some(code) = diag {
                captured_fields.push(("diag".to_owned(), code.to_string()));
            }
            for (name, value) in fields {
                let mut rendered = String::new();
                let _ = OneLine(&mut rendered).write_fmt(*value);
                captured_fields.push(((*name).to_owned(), rendered));
            }
            let event = CapturedEvent {
                level: lvl,
                target,
                message,
                diag,
                fields: captured_fields,
            };
            hook(&event);
        }
    }
    #[cfg(not(test))]
    let _ = target;
}

/// Internal field/message parser shared by [`plane_error!`], [`plane_warn!`], and [`plane_debug!`].
macro_rules! __plane_log_munch {
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; diag = $v:expr, $($rest:tt)+) => {
        $crate::sdk::log::__plane_log_munch!(
            $level,
            $target,
            u16::try_from($v).ok(),
            [ $($fields)* ] ;
            $($rest)+
        )
    };
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; $k:ident = %$v:expr, $($rest:tt)+) => {
        $crate::sdk::log::__plane_log_munch!(
            $level,
            $target,
            $diag,
            [ $($fields)* (stringify!($k), format_args!("{}", $v)), ] ;
            $($rest)+
        )
    };
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; $k:ident = ?$v:expr, $($rest:tt)+) => {
        $crate::sdk::log::__plane_log_munch!(
            $level,
            $target,
            $diag,
            [ $($fields)* (stringify!($k), format_args!("{:?}", $v)), ] ;
            $($rest)+
        )
    };
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; $k:ident = $v:expr, $($rest:tt)+) => {
        $crate::sdk::log::__plane_log_munch!(
            $level,
            $target,
            $diag,
            [ $($fields)* (stringify!($k), format_args!("{}", $v)), ] ;
            $($rest)+
        )
    };
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; %$k:ident, $($rest:tt)+) => {
        $crate::sdk::log::__plane_log_munch!(
            $level,
            $target,
            $diag,
            [ $($fields)* (stringify!($k), format_args!("{}", $k)), ] ;
            $($rest)+
        )
    };
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; ?$k:ident, $($rest:tt)+) => {
        $crate::sdk::log::__plane_log_munch!(
            $level,
            $target,
            $diag,
            [ $($fields)* (stringify!($k), format_args!("{:?}", $k)), ] ;
            $($rest)+
        )
    };
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; $k:ident, $($rest:tt)+) => {
        $crate::sdk::log::__plane_log_munch!(
            $level,
            $target,
            $diag,
            [ $($fields)* (stringify!($k), format_args!("{}", $k)), ] ;
            $($rest)+
        )
    };
    ($level:expr, $target:expr, $diag:expr, [ $($fields:tt)* ] ; $fmt:literal $(, $($args:tt)*)?) => {
        $crate::sdk::log::emit(
            $level,
            $target,
            $diag,
            format_args!($fmt $(, $($args)*)?),
            &[ $($fields)* ],
        )
    };
}
pub(crate) use __plane_log_munch;

/// Emit an error-level event through the active plane host context.
macro_rules! plane_error {
    ($($t:tt)*) => {{
        if $crate::sdk::log::enabled($crate::sdk::log::LEVEL_ERROR) {
            $crate::sdk::log::__plane_log_munch!(
                $crate::sdk::log::LEVEL_ERROR,
                module_path!(),
                None::<u16>,
                [] ;
                $($t)*
            );
        }
    }};
}
pub(crate) use plane_error;

/// Emit a warn-level event through the active plane host context.
macro_rules! plane_warn {
    ($($t:tt)*) => {{
        if $crate::sdk::log::enabled($crate::sdk::log::LEVEL_WARN) {
            $crate::sdk::log::__plane_log_munch!(
                $crate::sdk::log::LEVEL_WARN,
                module_path!(),
                None::<u16>,
                [] ;
                $($t)*
            );
        }
    }};
}
pub(crate) use plane_warn;

/// Emit a debug-level event through the active plane host context.
macro_rules! plane_debug {
    ($($t:tt)*) => {{
        if $crate::sdk::log::enabled($crate::sdk::log::LEVEL_DEBUG) {
            $crate::sdk::log::__plane_log_munch!(
                $crate::sdk::log::LEVEL_DEBUG,
                module_path!(),
                None::<u16>,
                [] ;
                $($t)*
            );
        }
    }};
}
pub(crate) use plane_debug;
