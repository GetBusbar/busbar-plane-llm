//! Wire options, header governance and upstream credential presentation declared by each dialect.

/// Where an option goes on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// A request head field.
    Header,
    /// A request URL query parameter.
    Query,
}

/// How an option's value is judged at load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// One token: a non-empty string of letters, digits, `-`, `_` and `.`.
    Token,
    /// A non-empty string of visible ASCII and spaces, with no leading or trailing space.
    Text,
    /// One of these words, exactly.
    OneOf(&'static [&'static str]),
    /// A whole number, written as a number.
    Seconds,
    /// One or more tokens: a list of them, or one string of them joined by commas. Sent
    /// comma-joined.
    TokenList,
}

/// Whose value wins when a same-dialect caller sends the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precedence {
    /// The caller's own value wins. The static option is the operator's default.
    CallerWins,
    /// The operator's value always goes out and a caller's never does. This applies to tenant and
    /// billing selectors, which the dialect governs (`crate::codec::ir::provider::Dialect::governed_headers`).
    Forced,
}

/// One option a dialect's far end accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireOption {
    /// The name in the provider's documented spelling.
    pub name: &'static str,
    /// Where it goes.
    pub place: Place,
    /// How its value is judged.
    pub check: Check,
    /// Whose value wins.
    pub precedence: Precedence,
    /// Sent only to a model served over Bedrock's `InvokeModel` envelope (`models.<m>.protocol:
    /// bedrock-invoke`). Converse takes the same settings in its body, and an option never writes a body.
    pub invoke_only: bool,
}

pub(crate) const fn header(name: &'static str, check: Check) -> WireOption {
    WireOption {
        name,
        place: Place::Header,
        check,
        precedence: Precedence::CallerWins,
        invoke_only: false,
    }
}

pub(crate) const fn forced_header(name: &'static str, check: Check) -> WireOption {
    WireOption {
        precedence: Precedence::Forced,
        ..header(name, check)
    }
}

pub(crate) const fn invoke_header(name: &'static str, check: Check) -> WireOption {
    WireOption {
        invoke_only: true,
        ..header(name, check)
    }
}

pub(crate) const fn query(name: &'static str, check: Check) -> WireOption {
    WireOption {
        place: Place::Query,
        ..header(name, check)
    }
}

/// One dialect's egress facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dialect {
    pub options: &'static [WireOption],
    pub presentation: Presentation,
    pub budget_status: u16,
    pub budget_kind: Option<&'static str>,
    pub auth_status: Option<u16>,
    pub cache_lifetimes: bool,
    pub image_array: Option<ImageArray>,
    /// The dialect's registry name, the same string the codec crate answers to.
    pub name: &'static str,
    /// The dialect's request target is exactly the target the plane writes: its far end reads no
    /// query parameter beyond the path (Bedrock's runtime API), so neither a caller's query nor a
    /// provider's query option is added to it.
    pub fixed_target: bool,
    /// The request headers busbar governs for this dialect (lower-case): its credential headers and
    /// tenant selectors (the forced options of `crate::options::catalogue`). A same-dialect route
    /// forwards every other client header unchanged; these never pass, as busbar's upstream credential
    /// and configuration replace them.
    pub governed_headers: &'static [&'static str],
    /// The request URL query parameters busbar GOVERNS for this dialect: its credential parameters.
    /// A same-dialect route forwards every other caller parameter unchanged; these never pass.
    pub governed_query: &'static [&'static str],
    /// The response headers busbar governs for this dialect (lower-case): what the far end derives
    /// from busbar's own credential and tenant (the operator's organization or project id). A
    /// same-dialect answer relays every other upstream header; these never reach the caller.
    pub governed_response_headers: &'static [&'static str],
}

/// Shape of the image array retained by the bounded usage scanner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageArray {
    Data,
    Predictions,
    Images,
}
/// How one dialect's upstream expects a credential. The plane states it to core as the default outbound
/// binding of a keyed provider entry speaking the word (D_PROTOCOL_AUTH: an auth-kind style word and its
/// settings, [`Presentation::binding`]); core binds it opaquely and the plane never sees the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presentation {
    /// The operator's key in a header, with its families. All-empty = bearer.
    Header {
        /// The header the operator's key travels in (`None` = `Authorization: Bearer`).
        key_header: Option<&'static str>,
        /// The header for the operator's own key when it differs.
        own_header: Option<&'static str>,
        /// A passthrough caller's credential (`None` = bearer).
        passthrough_header: Option<&'static str>,
        /// `(key prefix, header, trim_start)`; an empty header is a bearer.
        families: &'static [(&'static str, &'static str, bool)],
    },
    /// A request signature: the signing service, the DNS labels of the upstream host after which the
    /// region label sits, and the region when none does (the signer reads the region from the host).
    Sign {
        /// The signing service name.
        service: &'static str,
        /// The host labels after which the region label sits.
        region_after: &'static [&'static str],
        /// The region when no such label exists.
        region_default: &'static str,
    },
}

/// The style word of a key presented as `Authorization: Bearer` (auth-kind outbound vocabulary).
pub(crate) const STYLE_BEARER: &str = "bearer";
/// The style word of a key presented in a named header.
pub(crate) const STYLE_API_KEY: &str = "api-key";
/// The style word of a SigV4 request signature.
pub(crate) const STYLE_SIGV4: &str = "sigv4";

/// A JSON string literal (RFC 8259 escaping of what a describe TEXT may hold).
fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `{"header":"<h>"}`, or `{}` for none.
fn header_object(out: &mut String, header: Option<&str>) {
    out.push('{');
    if let Some(h) = header {
        out.push_str("\"header\":");
        quote(out, h);
    }
    out.push('}');
}

impl Presentation {
    /// The default outbound binding of a keyed provider entry speaking `protocol`: the style word and its
    /// settings JSON, byte for byte what core derived from the 1.5 typed row (key order as written here).
    /// A header row is `bearer` without a key header, else `api-key`; a signing row is `sigv4` with the
    /// service and the host-label rule the signer applies (`region_after`, `region_default`).
    pub(crate) fn binding(&self, protocol: &str) -> (&'static str, String) {
        let mut s = String::from("{");
        match *self {
            Presentation::Header {
                key_header,
                own_header,
                passthrough_header,
                families,
            } => {
                if let Some(h) = key_header {
                    s.push_str("\"header\":");
                    quote(&mut s, h);
                    s.push(',');
                }
                s.push_str("\"own\":");
                header_object(&mut s, own_header);
                s.push_str(",\"passthrough\":");
                header_object(&mut s, passthrough_header);
                s.push_str(",\"families\":[");
                for (i, &(prefix, header, trim_start)) in families.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    s.push_str("{\"prefix\":");
                    quote(&mut s, prefix);
                    if !header.is_empty() {
                        s.push_str(",\"header\":");
                        quote(&mut s, header);
                    }
                    if trim_start {
                        s.push_str(",\"trim_start\":true");
                    }
                    s.push('}');
                }
                s.push_str("],\"protocol\":");
                quote(&mut s, protocol);
                s.push('}');
                let style = if key_header.is_some() {
                    STYLE_API_KEY
                } else {
                    STYLE_BEARER
                };
                (style, s)
            }
            Presentation::Sign {
                service,
                region_after,
                region_default,
            } => {
                s.push_str("\"service\":");
                quote(&mut s, service);
                s.push_str(",\"region_after\":[");
                for (i, label) in region_after.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    quote(&mut s, label);
                }
                s.push_str("],\"region_default\":");
                quote(&mut s, region_default);
                s.push('}');
                (STYLE_SIGV4, s)
            }
        }
    }
}

/// The bearer presentation: a header row naming nothing.
pub(crate) const BEARER: Presentation = Presentation::Header {
    key_header: None,
    own_header: None,
    passthrough_header: None,
    families: &[],
};

/// What the two dialects of one vendor govern on an answer: the operator's tenant ids it echoes.
pub(crate) const TENANT_GOVERNED_RESPONSE: &[&str] = &["openai-organization", "openai-project"];

/// What the two dialects of one vendor govern: its credential headers (a bearer, and the key header a
/// re-hosted deployment reads) and two tenant selectors, which only the provider's forced options
///  set.
pub(crate) const TENANT_GOVERNED: &[&str] = &[
    "authorization",
    "api-key",
    "openai-organization",
    "openai-project",
];

/// OpenAI Chat Completions and Responses, and Azure OpenAI, which serves both. Docs:
pub(crate) const TENANT_OPTIONS: &[WireOption] = &[
    forced_header("OpenAI-Organization", Check::Token),
    forced_header("OpenAI-Project", Check::Token),
    query("api-version", Check::Token),
];
