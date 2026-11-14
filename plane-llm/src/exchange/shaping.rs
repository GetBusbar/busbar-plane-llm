//! The plane's shaping tables: what it reads, once per open or refresh, out of the settings the
//! kernel hands it.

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

use std::collections::BTreeMap;

use crate::codec::egress_prep::LaneCaps;
use crate::options::SetOption;

/// The dialect a provider speaks when it names none.
pub(crate) const DEFAULT_PROTOCOL: &str = "anthropic";
/// The global output-token default when `limits` names none.
pub const DEFAULT_MAX_TOKENS: u32 = 4096;
/// The effort → thinking-budget table when `limits` names none (minimal, low, medium, high).
pub const DEFAULT_REASONING_BUDGETS: [u32; 4] = [1024, 4096, 8192, 16384];

/// One configured model as a far end: everything that shapes the request written to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    /// The model's configured name (the key requests and pool members name it by).
    pub model: String,
    /// Its provider's configured name.
    pub provider: String,
    /// The dialect the far end speaks.
    pub dialect: &'static str,
    /// The provider's fixed path, overriding the dialect's own.
    pub path: Option<String>,
    /// The provider's path base, handed to the dialect's own path builder.
    pub path_base: Option<String>,
    /// The provider's static options ([`crate::options`]) this far end takes: the head fields and
    /// query parameters the provider sets under its dialect's own names.
    pub options: Vec<SetOption>,
    /// The name the far end knows the model by, when it differs.
    pub upstream_model: Option<String>,
    /// The model's own output-token default.
    pub default_max_tokens: Option<u32>,
    /// The model's context window, one value across every pool.
    pub context_max: Option<usize>,
    /// Whether the model takes reasoning.
    pub reasoning: bool,
    /// Whether the model takes prompt-cache markers.
    pub prompt_caching: bool,
    /// The request-shape capabilities the far end accepts.
    pub caps: LaneCaps,
    /// The provider's error-code map.
    pub error_map: foldhash::HashMap<String, String>,
    /// The far end's dialect's declared static fields (`ProtocolDecl::static_headers`), written on every
    /// far request of a lane presented under the dialect's own credential scheme; none under an
    /// operator `auth:` override that is not the dialect's scheme (`api-key`, `jwt-bearer`,
    /// `oauth-client-credentials`), whose declaration carries none.
    pub statics: &'static [(&'static str, &'static str)],
    /// The model is served over the invoke envelope ([`super::invoke`]): its dialect is the one the
    /// envelope carries, its target, body edits, stream framing and refusals the envelope's.
    pub invoke: bool,
}

impl Lane {
    /// The model name written to the far end.
    #[must_use]
    pub fn wire_model(&self) -> &str {
        self.upstream_model.as_deref().unwrap_or(&self.model)
    }

    /// What of the lane shapes a request body, borrowed.
    #[must_use]
    pub fn shape(&self) -> FarShape<'_> {
        FarShape {
            dialect: self.dialect,
            wire_model: self.wire_model(),
            default_max_tokens: self.default_max_tokens,
            prompt_caching: self.prompt_caching,
            caps: self.caps,
            path_base: self.path_base.as_deref(),
        }
    }
}

/// What of a far end shapes a request body: its dialect, the model name it is sent, its output-
/// token default, its prompt-cache switch, its capabilities and its path base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FarShape<'a> {
    /// The far end's dialect.
    pub dialect: &'static str,
    /// The model name written to it.
    pub wire_model: &'a str,
    /// Its output-token default.
    pub default_max_tokens: Option<u32>,
    /// Whether it takes prompt-cache markers.
    pub prompt_caching: bool,
    /// The request-shape capabilities it accepts.
    pub caps: LaneCaps,
    /// Its path base.
    pub path_base: Option<&'a str>,
}

/// One pool member as the pool names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// The member's configured name: the model key.
    pub model: String,
    /// The member's own reasoning switch, overriding the model's.
    pub reasoning: Option<bool>,
}

/// THE TABLES, read once per generation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shaping {
    /// Every configured model, by name.
    pub lanes: BTreeMap<String, Lane>,
    /// Every pool's members, in the pool's order, by pool name.
    pub pools: BTreeMap<String, Vec<Member>>,
    /// The session-affinity header a pool's `affinity.header_name` names, by pool name; a pool that
    /// names none reads [`DEFAULT_AFFINITY_HEADER`].
    pub affinity_headers: BTreeMap<String, String>,
    /// The global output-token default.
    pub default_max_tokens: u32,
    /// The effort → thinking-budget table.
    pub reasoning_budgets: [u32; 4],
    /// The translation cap the kernel handed in `limits.request_body_max_bytes`, if it handed one
    /// ([`Self::translate_cap`]).
    pub request_body_max_bytes: Option<usize>,
}

/// The settings sections the tables read: the declaring one and the ones read beside it.
pub mod sections {
    /// The pools: the plane's own section.
    pub const POOLS: &str = "pools";
    /// The providers.
    pub const PROVIDERS: &str = "providers";
    /// The models.
    pub const MODELS: &str = "models";
    /// The limits.
    pub const LIMITS: &str = "limits";
}

/// The header a pool's session affinity reads when its `affinity` names none.
pub(crate) const DEFAULT_AFFINITY_HEADER: &str = "x-session-id";

impl Shaping {
    /// The header the session affinity of the unit routed over `pool` reads: the pool's own
    /// `affinity.header_name`, else [`DEFAULT_AFFINITY_HEADER`].
    #[must_use]
    pub fn affinity_header(&self, pool: &str) -> &str {
        self.affinity_headers
            .get(pool)
            .map_or(DEFAULT_AFFINITY_HEADER, String::as_str)
    }

    /// The translation cap this generation enforces, in bytes: the kernel's `limits.request_body_max_bytes`
    #[must_use]
    pub fn translate_cap(&self) -> usize {
        self.request_body_max_bytes
            .unwrap_or(crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT)
    }

    /// The far end a pool member names.
    #[must_use]
    pub fn lane(&self, member: &str) -> Option<&Lane> {
        self.lanes.get(member)
    }

    /// Whether reasoning reaches the far end for `member` of `pool`: the member's own switch when
    /// the pool gives it one, else the model's.
    #[must_use]
    pub fn reasoning(&self, pool: &str, member: &str) -> Option<bool> {
        let lane = self.lane(member)?;
        let own = self
            .pools
            .get(pool)
            .and_then(|ms| ms.iter().find(|m| m.model == member))
            .and_then(|m| m.reasoning);
        Some(own.unwrap_or(lane.reasoning))
    }

    /// The configured provider serving `model`, for the ad-hoc surface's door check.
    #[must_use]
    pub fn provider_of(&self, model: &str) -> Option<&str> {
        self.lanes.get(model).map(|l| l.provider.as_str())
    }
}

impl super::arrive::Catalogue for Shaping {
    fn provider_of(&self, model: &str) -> Option<&str> {
        Shaping::provider_of(self, model)
    }
}
