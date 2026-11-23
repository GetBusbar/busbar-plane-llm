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
/// How one dialect's upstream expects a credential, in core vocabulary only (IF §12.18).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presentation {
    /// `PRESENT_HEADER`: the operator's key in a header, with its families. All-empty = bearer.
    Header {
        /// DA_KEY_HEADER: the header the operator's key travels in (`None` = `Authorization: Bearer`).
        key_header: Option<&'static str>,
        /// DA_OWN_HEADER: the header for the operator's own key when it differs.
        own_header: Option<&'static str>,
        /// DA_PASSTHROUGH_HEADER: a passthrough caller's credential (`None` = bearer).
        passthrough_header: Option<&'static str>,
        /// DA_FAMILY: `(key prefix, header, trim_start)`; an empty header is a bearer.
        families: &'static [(&'static str, &'static str, bool)],
    },
    /// `PRESENT_SIGN` (`request-signature`): the signing service, the DNS labels of the upstream host
    /// after which the region label sits, and the region when none does.
    Sign {
        /// DA_SIGN_SERVICE.
        service: &'static str,
        /// DA_REGION_AFTER.
        region_after: &'static [&'static str],
        /// DA_REGION_DEFAULT.
        region_default: &'static str,
    },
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
