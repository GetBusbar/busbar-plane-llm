//! Wire evidence and settlement classes for the native Interactions API.
pub(crate) mod interactions;
pub(crate) mod native_stream;
pub(crate) mod profiles;
mod snapshot;
pub(crate) use snapshot::final_text_profile;

pub(crate) const INVALID_LANE: &str = "native interactions require an unmodified Gemini lane";
