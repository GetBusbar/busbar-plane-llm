// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The `OpVerb` axis — this plane's semantic operation vocabulary. It moved here from
//! `busbar-contract` (PL-I-22): the named verbs are this plane's endpoints, never a core type; the
//! plane states its verbs to core as text.
//!
//! ```text
//! OpVerb::Verb { name: &'static str }
//!                ^^^^^^^^^^^^^^^^^^
//!                THE WORD ON THE WIRE — data a protocol supplies about itself
//! ```
//!
//! **EVERY VERB THIS PLANE SERVES IS ONE EXCHANGE**: name a model, hand it arguments, get content
//! or an error back. A chat completion, an embedding, a moderation, an image, a transcription, a
//! speech synthesis, a rerank and a token count differ only in what is ALREADY an
//! `OperationHandler` fact — does it stream, does it report usage, is the body multipart, is the
//! response bytes rather than JSON — so the verb carries no capability booleans and no shape tag:
//! only the word.
//!
//! **STREAMING IS NOT AN OPERATION**: `wants_stream()` is an `OperationHandler` fact.
//!
//! ## `name` IS A METRIC LABEL, SO ITS VALUES ARE CLOSED
//!
//! [`OpVerb::name`] is the tracing/metrics `op` field and the `paths:` config key. An unbounded
//! caller-supplied string reaching it is a cardinality explosion. Nothing constructs an `OpVerb`
//! from the wire: the entire set of values that exist is `proto::registry::declared_verbs()` (the
//! verbs the registered protocols declare, folded at boot from plane operation declarations).
//! Every one of them is an associated `const` — here for the shared model-inference verbs that
//! `ir::variant` constructs, in a dialect's own module for a verb only it serves — and a protocol's
//! `resolve_operation` RETURNS one of these constants after matching the wire word; it never builds
//! one out of the wire word. The constants are the constructors.

/// ONE SEMANTIC OPERATION — the word the wire calls it.
///
/// Spelled `OpVerb` (it was `Operation` while it lived in `busbar-api`) because the transport
/// surface's per-binding record is `transport::Operation`, and one crate names one thing once.
///
/// The `Verb` variant is the only variant: the word is carried through untouched. A protocol that
/// adds a method adds a `const` in ITS OWN module; it does not touch this enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpVerb {
    Verb {
        /// The operator-visible word. BOUNDED: see the module header — every value is one of the
        /// constants below or a dialect's own, and none is built from a request.
        name: &'static str,
    },
}

impl OpVerb {
    pub const CHAT: OpVerb = OpVerb::named("chat");
    pub const EMBEDDINGS: OpVerb = OpVerb::named("embeddings");
    pub const MODERATION: OpVerb = OpVerb::named("moderation");
    pub const IMAGE: OpVerb = OpVerb::named("image");
    pub const TRANSCRIPTION: OpVerb = OpVerb::named("transcription");
    pub const SPEECH: OpVerb = OpVerb::named("speech");
    pub const RERANK: OpVerb = OpVerb::named("rerank");

    /// A verb with an explicit wire word. Private and `const`: the constants above are the only
    /// values this module makes.
    const fn named(name: &'static str) -> OpVerb {
        OpVerb::Verb { name }
    }

    /// Stable identifier — the metrics label and the `paths:` config key.
    pub const fn name(self) -> &'static str {
        match self {
            OpVerb::Verb { name } => name,
        }
    }
}
