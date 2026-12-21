// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! JSON read and written where it lies (design `DESIGN-plane-llm.md` section 1.3, step W0).
//!
//! A body is checked once ([`document`]); after that every value is a borrowed span of it ([`Raw`]),
//! read in place with its numbers and strings as the caller spelled them. A writer fills a typed
//! record and writes it once, members in key order, into the `Vec<u8>` the plane hands the kernel
//! ([`Obj`], [`Arr`], the `put_*` functions). Pass-through JSON is carried as text in the plane's own
//! spelling ([`Canon`], [`respell`]), never as a tree.
//!
//! Two properties are deliberate: a number's
//! lexeme is written verbatim (the defect of busbar-plane-llm#13 is a tree that rewrites `1e2` to
//! `1e+2`), and the buffers a re-spelling uses are a [`Scratch`] the caller holds for one exchange,
//! allocated when the work starts and released when it ends (owner ruling 2026-11-18: no pool and no
//! table made at boot).

// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

// The types a reader only meets as a return value ([`canon::Members`], [`read::Elems`],
// [`read::Num`], [`read::Unescaped`], [`read::Refused`]) are named by their path, not re-exported.
pub(crate) mod canon;
pub(crate) mod read;
pub mod scan;
pub mod stage;
mod write;

pub use canon::{respell, Canon, Scratch};
pub use read::{document, with_path, DynJson, Json, Kind, Raw, Str};
pub use write::{
    put_bool, put_null, put_num, put_str, put_str_iter, put_str_parts, put_u64, Arr, Clash, NumOut,
    Obj,
};
#[cfg(test)]
pub use write::{put_embedded, put_f64, put_i64, put_lexeme, put_text};

/// The document `text` holds, for a test: panics when it is refused.
///
/// # Panics
/// When `text` is not one JSON document within the plane's bounds.
#[cfg(test)]
#[must_use]
pub fn doc(text: &str) -> Raw<'_> {
    document(text.as_bytes()).expect("the test document is one JSON document")
}
