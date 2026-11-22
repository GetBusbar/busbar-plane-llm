// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Signature-provenance envelope for the intermediate representation.

use super::IrSignatureOrigin;

/// The envelope's version prefix. A vendor-minted signature never starts with it.
pub const ENVELOPE_PREFIX: &str = "bbsig1:";

impl IrSignatureOrigin {
    /// The envelope's origin word.
    pub(crate) fn as_envelope_word(self) -> &'static str {
        match self {
            IrSignatureOrigin::Anthropic => "anthropic",
            IrSignatureOrigin::Gemini => "gemini",
            IrSignatureOrigin::OpenAi => "openai",
            IrSignatureOrigin::BedrockOther => "bedrock",
        }
    }

    /// Inverse of [`Self::as_envelope_word`]; an unknown word is `None`.
    pub(crate) fn from_envelope_word(word: &str) -> Option<Self> {
        match word {
            "anthropic" => Some(IrSignatureOrigin::Anthropic),
            "gemini" => Some(IrSignatureOrigin::Gemini),
            "openai" => Some(IrSignatureOrigin::OpenAi),
            "bedrock" => Some(IrSignatureOrigin::BedrockOther),
            _ => None,
        }
    }
}

/// Wrap `signature` (minted by `origin`) for a carrier with no provenance field. Idempotent: an
/// existing envelope is returned unchanged, so a pass that runs twice (buffered prep, then
/// buffered-to-stream synthesis) never nests envelopes.
pub fn wrap(origin: IrSignatureOrigin, signature: &str) -> String {
    if unwrap(signature).is_some() {
        return signature.to_string();
    }
    format!(
        "{ENVELOPE_PREFIX}{}:{}",
        origin.as_envelope_word(),
        b64url_encode(signature.as_bytes())
    )
}

/// Unwrap an envelope: `Some((origin, original signature))`, or `None` when `carried` is not a
/// well-formed envelope (then it is the carrier dialect's own blob, read as before).
pub fn unwrap(carried: &str) -> Option<(IrSignatureOrigin, String)> {
    let rest = carried.strip_prefix(ENVELOPE_PREFIX)?;
    let (word, payload) = rest.split_once(':')?;
    let origin = IrSignatureOrigin::from_envelope_word(word)?;
    let bytes = b64url_decode(payload)?;
    String::from_utf8(bytes).ok().map(|s| (origin, s))
}

/// READER helper: a signature read off a carrier whose own family is `own`. An envelope yields the
/// original bytes and the origin it recorded; anything else is the carrier family's own blob.
pub fn read_carried(
    carried: String,
    own: Option<IrSignatureOrigin>,
) -> (String, Option<IrSignatureOrigin>) {
    match unwrap(&carried) {
        Some((origin, sig)) => (sig, Some(origin)),
        None => (carried, own),
    }
}

/// [`read_carried`] for an optional carrier: `(None, None)` when no signature was carried.
pub fn read_carried_opt(
    carried: Option<String>,
    own: Option<IrSignatureOrigin>,
) -> (Option<String>, Option<IrSignatureOrigin>) {
    match carried {
        Some(c) => {
            let (sig, origin) = read_carried(c, own);
            (Some(sig), origin)
        }
        None => (None, None),
    }
}

/// Client-writer helper: the string for a client carrier for a signature minted by `origin`, where
/// `accepts` says which origins the carrier's family reads as its own.
pub fn for_client(
    signature: &str,
    origin: Option<IrSignatureOrigin>,
    accepts: impl Fn(IrSignatureOrigin) -> bool,
) -> String {
    match origin {
        Some(o) if !accepts(o) => wrap(o, signature),
        _ => signature.to_string(),
    }
}

/// RFC 4648 §5 base64url, no padding.
fn b64url_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The inverse of [`b64url_encode`]: padding, the standard alphabet and non-zero trailing bits
/// are refused.
fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()
}
