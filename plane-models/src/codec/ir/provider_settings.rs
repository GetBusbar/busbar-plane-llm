//! Configured wire capabilities and their stable operator-facing spellings.

use crate::codec::egress_prep::{LaneCaps, MaxOutputKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `max_output_key`'s two spellings.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MaxOutputKeyCfg {
    MaxTokens,
    MaxCompletionTokens,
}

impl MaxOutputKeyCfg {
    fn key(self) -> MaxOutputKey {
        match self {
            MaxOutputKeyCfg::MaxTokens => MaxOutputKey::MaxTokens,
            MaxOutputKeyCfg::MaxCompletionTokens => MaxOutputKey::MaxCompletionTokens,
        }
    }
}

/// One `model_capabilities` row: the wire models it applies to (a `*` glob each) and the switches it sets.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelCapabilities {
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub max_output_key: Option<MaxOutputKeyCfg>,
    #[serde(default)]
    pub anthropic_adaptive_thinking: Option<bool>,
    #[serde(default)]
    pub native_structured_output: Option<bool>,
    #[serde(default)]
    pub reasoning_none: Option<bool>,
    #[serde(default)]
    pub thinking_always_on: Option<bool>,
    #[serde(default)]
    pub responses_cache_ttl: Option<bool>,
}

/// The plane-owned keys of one provider entry (`Target.provider`): the error map, the capability switches,
/// and every other key, each a static option of some dialect ([`crate::options`]).
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ProviderKeys {
    /// The entry's full static request path (`path`), this plane's key (core composes no path).
    #[serde(default)]
    pub path: Option<String>,
    /// The entry's replacement for the dialect's version prefix (`path_base`), this plane's key.
    #[serde(default)]
    pub path_base: Option<String>,
    #[serde(default)]
    pub error_map: foldhash::HashMap<String, String>,
    #[serde(default)]
    pub max_output_key: Option<MaxOutputKeyCfg>,
    #[serde(default)]
    pub anthropic_adaptive_thinking: Option<bool>,
    #[serde(default)]
    pub native_structured_output: Option<bool>,
    #[serde(default)]
    pub model_capabilities: Vec<ModelCapabilities>,
    /// Every other key: the provider's static options.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// A `*` glob over a model name: the only wildcard `model_capabilities` takes.
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

impl ProviderKeys {
    /// Read `Target.provider` (`{}` or empty when the entry has none).
    pub fn read(provider: &str) -> Result<ProviderKeys, String> {
        if provider.trim().is_empty() {
            return Ok(ProviderKeys::default());
        }
        serde_json::from_str::<ProviderKeys>(provider)
            .map_err(|_| "the provider's plane keys do not read".to_owned())
    }

    /// The capabilities a far end accepts for `wire_model`: the provider's switches, then the first
    /// `model_capabilities` row whose glob matches the wire model.
    #[must_use]
    pub fn caps(&self, wire_model: &str) -> LaneCaps {
        let mut caps = LaneCaps::default();
        if let Some(k) = self.max_output_key {
            caps.max_output_key = k.key();
        }
        if let Some(b) = self.anthropic_adaptive_thinking {
            caps.anthropic_adaptive_thinking = b;
        }
        if let Some(b) = self.native_structured_output {
            caps.native_structured_output = b;
        }
        if let Some(rule) = self
            .model_capabilities
            .iter()
            .find(|r| r.models.iter().any(|g| glob_match(g, wire_model)))
        {
            if let Some(k) = rule.max_output_key {
                caps.max_output_key = k.key();
            }
            if let Some(b) = rule.anthropic_adaptive_thinking {
                caps.anthropic_adaptive_thinking = b;
            }
            if let Some(b) = rule.native_structured_output {
                caps.native_structured_output = b;
            }
            if let Some(b) = rule.reasoning_none {
                caps.reasoning_none = b;
            }
            if let Some(b) = rule.thinking_always_on {
                caps.thinking_always_on = b;
            }
            if let Some(b) = rule.responses_cache_ttl {
                caps.responses_cache_ttl = b;
            }
        }
        caps
    }
}
/// This plane's own provider keys (the dialect, the request path, the error map, the lane capabilities).
/// Core's connection fields never reach the plane: core hands each entry's projection on the keys this
/// plane's D_PROVIDER_SCHEMA names.
pub(crate) const PLANE_KEYS: &[&str] = &[
    "protocol",
    "error_map",
    "path",
    "path_base",
    "max_output_key",
    "anthropic_adaptive_thinking",
    "native_structured_output",
    "model_capabilities",
];

pub(crate) const PROVIDER_KEYS_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "path": {"type": "string", "pattern": "^/"},
    "path_base": {"type": "string", "pattern": "^/"},
    "error_map": {"type": "object", "additionalProperties": {"type": "string"}},
    "max_output_key": {"enum": ["max_tokens", "max_completion_tokens"]},
    "anthropic_adaptive_thinking": {"type": "boolean"},
    "native_structured_output": {"type": "boolean"},
    "model_capabilities": {"type": "array", "items": {
      "type": "object",
      "additionalProperties": false,
      "required": ["models"],
      "properties": {
        "models": {"type": "array", "items": {"type": "string"}},
        "max_output_key": {"enum": ["max_tokens", "max_completion_tokens"]},
        "anthropic_adaptive_thinking": {"type": "boolean"},
        "native_structured_output": {"type": "boolean"},
        "reasoning_none": {"type": "boolean"},
        "thinking_always_on": {"type": "boolean"},
        "responses_cache_ttl": {"type": "boolean"}
      }
    }}
  }
}"#;

/// The `default_models` member of the block: for each operation whose OpenAI specification makes the
/// body's `model` optional (`POST /v1/moderations`, `POST /v1/images/generations`, `POST
/// /v1/responses`), the model or pool of this block a request whose JSON body has no `model` member is
/// routed to, exactly as if the body had named it (core's grant, admission, walk and pricing all judge
/// that name). An operation left unset keeps the refusal `Missing required parameter: 'model'.`: the
/// plane never chooses a model the operator did not name, and no other operation takes a default.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DefaultModels {
    /// `POST /v1/moderations`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderations: Option<String>,
    /// `POST /v1/images/generations`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images_generations: Option<String>,
    /// `POST /v1/responses`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responses: Option<String>,
}

impl DefaultModels {
    /// The default for the plane route `route` (a [`crate::codec::ir::surface::id`]), when the operator
    /// configured one for it.
    #[must_use]
    pub fn for_route(&self, route: u32) -> Option<&str> {
        use crate::codec::ir::surface::id;
        match route {
            id::MODERATIONS => self.moderations.as_deref(),
            id::IMAGES => self.images_generations.as_deref(),
            id::RESPONSES => self.responses.as_deref(),
            _ => None,
        }
    }

    /// Every configured default, as `(operation key, name)`.
    pub(crate) fn named(&self) -> impl Iterator<Item = (&'static str, &str)> + '_ {
        [
            ("moderations", &self.moderations),
            ("images_generations", &self.images_generations),
            ("responses", &self.responses),
        ]
        .into_iter()
        .filter_map(|(operation, name)| name.as_deref().map(|name| (operation, name)))
    }
}
