// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Opt-in Codex projection of core's caller-visible inventory. Profiles declare a qualified common
//! capability floor for every route behind an alias; they never authorize names or select targets.

use std::borrow::Cow;

use busbar_plugin_sdk::fail::{refused, Fail};
use foldhash::HashMap;
use serde::{Deserialize, Serialize};

use crate::exchange::catalog;
use crate::settings::config_refusal;

const MAX_PROFILES: usize = 1024;
const MAX_LABEL_BYTES: usize = 256;
const MAX_CATALOG_BYTES: usize = 1_048_576;
const INSTRUCTIONS: &str = "You are a coding assistant working in the user's workspace. Follow the user's instructions and the applicable workspace instructions. Inspect relevant files before editing. Use only tools provided by the client, within its permissions and sandbox. Make focused changes and check them when authorized. Do not claim a command ran, a test passed, or a task completed without evidence. Clearly report results and any remaining limitations.";
const _: () = assert!(INSTRUCTIONS.len() <= 4096);

/// Plane-owned discovery declarations, empty by default.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Discovery {
    /// The conservative Codex baseline, enabled only by explicitly configured profiles.
    #[serde(default)]
    pub codex: Codex,
}

/// An admitted baseline profile set. The lookup is derived after duplicate validation.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Codex {
    version: u32,
    profiles: Vec<Profile>,
    #[serde(skip)]
    lookup: HashMap<String, usize>,
}

impl Default for Codex {
    fn default() -> Self {
        Self {
            version: 1,
            profiles: Vec::new(),
            lookup: HashMap::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    alias: String,
    #[serde(
        default,
        deserialize_with = "display_name",
        skip_serializing_if = "Option::is_none"
    )]
    display_name: Option<String>,
    context_window: u32,
}

fn display_name<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && !name.chars().any(char::is_control)
}

fn valid_profile_label(label: &str) -> bool {
    label.len() <= MAX_LABEL_BYTES && valid_name(label)
}

impl Codex {
    /// Validate a whole generation before serving any subset. Unsupported versions never become v1.
    pub fn admit(&mut self) -> Result<(), Fail> {
        if self.version != 1 {
            return Err(Fail::refused_because(
                refused::R_VERSION,
                if self.version > 1 {
                    "NEWER: the llm plane does not read this Codex discovery version"
                } else {
                    "the llm plane does not read this Codex discovery version"
                },
            ));
        }
        if self.profiles.len() > MAX_PROFILES {
            return Err(config_refusal("Codex discovery exceeds 1024 profiles"));
        }
        let mut lookup = HashMap::default();
        for (index, profile) in self.profiles.iter().enumerate() {
            if !valid_profile_label(&profile.alias)
                || profile
                    .display_name
                    .as_deref()
                    .is_some_and(|name| !valid_profile_label(name))
            {
                return Err(config_refusal("Codex profile labels require 1–256 UTF-8 bytes, no controls or surrounding whitespace"));
            }
            if !(1..=2_147_483_647).contains(&profile.context_window) {
                return Err(config_refusal(
                    "Codex context_window must be between 1 and 2147483647",
                ));
            }
            if lookup.insert(profile.alias.clone(), index).is_some() {
                return Err(config_refusal("Codex profile aliases must be unique"));
            }
        }
        // All entries use the widest possible priority; any authorized subset is no larger.
        let models = self
            .profiles
            .iter()
            .map(|profile| Descriptor::of(profile, MAX_PROFILES - 1))
            .collect();
        let body =
            crate::codec::json::legacy::to_vec(&Catalog { models }).map_err(config_refusal)?;
        if body.len() > MAX_CATALOG_BYTES {
            return Err(config_refusal(
                "Codex discovery exceeds the 1048576-byte catalog bound",
            ));
        }
        self.lookup = lookup;
        Ok(())
    }

    /// Render only exact authorized matches, in core order, with the first occurrence winning.
    pub fn render(&self, names: &[String]) -> Result<Vec<u8>, &'static str> {
        let mut emitted = vec![false; self.profiles.len()];
        let mut models = Vec::new();
        for name in names {
            if !valid_name(name) {
                return Err("the authorized model inventory contains an invalid catalog name");
            }
            if let Some(&index) = self.lookup.get(name) {
                if !emitted[index] {
                    models.push(Descriptor::of(&self.profiles[index], models.len()));
                    emitted[index] = true;
                }
            }
        }
        crate::codec::json::legacy::to_vec(&Catalog { models })
            .map_err(|_| "the Codex catalog could not be encoded")
    }
}

/// Explicit negotiation only on the shared list route. Unmarked queries retain their old semantics.
pub(crate) fn selected(
    path: &str,
    query: &str,
    fields: &[(&[u8], &[u8])],
) -> Result<bool, &'static str> {
    if path != catalog::PATH
        || !query.split('&').any(|pair| {
            let key = pair.split_once('=').map_or(pair, |(key, _)| key);
            key.len() <= 3 * "catalog".len() && decode(key).is_ok_and(|key| key == "catalog")
        })
    {
        return Ok(false);
    }
    let mut selector = false;
    let mut version = false;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key)?;
        match key.as_ref() {
            "catalog" => {
                if selector || value.len() > 3 * "codex".len() || decode(value)? != "codex" {
                    return Err("catalog must be exactly one codex selector");
                }
                selector = true;
            }
            "client_version" => {
                if version || value.len() > 3 * 32 {
                    return Err("client_version must occur once and fit 32 decoded bytes");
                }
                let value = decode(value)?;
                if value.len() > 32 {
                    return Err("client_version must fit 32 decoded bytes");
                }
                let mut parts = value.split('.');
                let mut parsed = [0u32; 3];
                for component in &mut parsed {
                    let part = parts
                        .next()
                        .ok_or("client_version requires three unsigned integers")?;
                    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                        return Err("client_version requires three unsigned integers");
                    }
                    *component = part
                        .parse()
                        .map_err(|_| "client_version component exceeds u32")?;
                }
                if parts.next().is_some() || parsed < [0, 159, 0] {
                    return Err("Codex catalog requires client_version 0.159.0 or newer");
                }
                version = true;
            }
            _ => {
                decode(value)?;
            }
        }
    }
    if !version {
        return Err("Codex catalog requires exactly one client_version");
    }
    if catalog::dialect(path, fields).is_some_and(|dialect| !dialect.residual_default) {
        return Err("Codex catalog conflicts with the requested native model-list dialect");
    }
    Ok(true)
}

/// Fallible form decoding: percent_encoding alone intentionally preserves malformed escapes.
fn decode(value: &str) -> Result<Cow<'_, str>, &'static str> {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if bytes.get(index + 1).is_none_or(|b| !b.is_ascii_hexdigit())
                || bytes.get(index + 2).is_none_or(|b| !b.is_ascii_hexdigit())
            {
                return Err("catalog query contains malformed percent encoding");
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    if value.contains('+') {
        let replaced = value.replace('+', " ");
        percent_encoding::percent_decode_str(&replaced)
            .decode_utf8()
            .map(|value| Cow::Owned(value.into_owned()))
            .map_err(|_| "catalog query contains invalid UTF-8")
    } else {
        percent_encoding::percent_decode_str(value)
            .decode_utf8()
            .map_err(|_| "catalog query contains invalid UTF-8")
    }
}

#[derive(Serialize)]
struct Catalog<'a> {
    models: Vec<Descriptor<'a>>,
}

#[derive(Serialize)]
struct Descriptor<'a> {
    slug: &'a str,
    display_name: &'a str,
    context_window: u32,
    max_context_window: u32,
    priority: usize,
    #[serde(flatten)]
    baseline: &'static Baseline,
}

impl<'a> Descriptor<'a> {
    fn of(profile: &'a Profile, priority: usize) -> Self {
        Self {
            slug: &profile.alias,
            display_name: profile.display_name.as_deref().unwrap_or(&profile.alias),
            context_window: profile.context_window,
            max_context_window: profile.context_window,
            priority,
            baseline: &BASELINE,
        }
    }
}

#[derive(Serialize)]
struct Baseline {
    description: Option<&'static str>,
    default_reasoning_level: Option<&'static str>,
    supported_reasoning_levels: [&'static str; 0],
    shell_type: &'static str,
    visibility: &'static str,
    supported_in_api: bool,
    additional_speed_tiers: [&'static str; 0],
    service_tiers: [&'static str; 0],
    default_service_tier: Option<&'static str>,
    availability_nux: Option<&'static str>,
    upgrade: Option<&'static str>,
    base_instructions: &'static str,
    include_skills_usage_instructions: bool,
    include_plugin_usage_instructions: bool,
    include_apps_usage_instructions: bool,
    supports_reasoning_summary_parameter: bool,
    default_reasoning_summary: &'static str,
    support_verbosity: bool,
    default_verbosity: Option<&'static str>,
    apply_patch_tool_type: Option<&'static str>,
    web_search_tool_type: &'static str,
    truncation_policy: Truncation,
    supports_image_detail_original: bool,
    auto_compact_token_limit: Option<u32>,
    effective_context_window_percent: u32,
    experimental_supported_tools: [&'static str; 0],
    input_modalities: [&'static str; 1],
    supports_search_tool: bool,
    supports_experimental_context: bool,
    use_responses_lite: bool,
    supports_reasoning_effort_updates: bool,
    node_repl_disabled: bool,
}

#[derive(Serialize)]
struct Truncation {
    mode: &'static str,
    limit: u32,
}

const BASELINE: Baseline = Baseline {
    description: None,
    default_reasoning_level: None,
    supported_reasoning_levels: [],
    shell_type: "unified_exec",
    visibility: "list",
    supported_in_api: true,
    additional_speed_tiers: [],
    service_tiers: [],
    default_service_tier: None,
    availability_nux: None,
    upgrade: None,
    base_instructions: INSTRUCTIONS,
    include_skills_usage_instructions: false,
    include_plugin_usage_instructions: false,
    include_apps_usage_instructions: false,
    supports_reasoning_summary_parameter: false,
    default_reasoning_summary: "none",
    support_verbosity: false,
    default_verbosity: None,
    apply_patch_tool_type: None,
    web_search_tool_type: "text",
    truncation_policy: Truncation {
        mode: "bytes",
        limit: 10000,
    },
    supports_image_detail_original: false,
    auto_compact_token_limit: None,
    effective_context_window_percent: 95,
    experimental_supported_tools: [],
    input_modalities: ["text"],
    supports_search_tool: false,
    supports_experimental_context: false,
    use_responses_lite: false,
    supports_reasoning_effort_updates: false,
    node_repl_disabled: true,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_admission_accepts_exactly_one_mib_and_refuses_one_byte_more() {
        let size = |profiles: &[Profile]| {
            let models = profiles
                .iter()
                .map(|profile| Descriptor::of(profile, MAX_PROFILES - 1))
                .collect();
            crate::codec::json::legacy::to_vec(&Catalog { models })
                .unwrap()
                .len()
        };
        let mut codex = Codex::default();
        loop {
            codex.profiles.push(Profile {
                alias: format!("model-{}", codex.profiles.len()),
                display_name: Some("x".to_owned()),
                context_window: 8192,
            });
            if size(&codex.profiles) > MAX_CATALOG_BYTES {
                codex.profiles.pop();
                break;
            }
        }
        let mut remaining = MAX_CATALOG_BYTES - size(&codex.profiles);
        for profile in &mut codex.profiles {
            let added = remaining.min(MAX_LABEL_BYTES - 1);
            profile
                .display_name
                .as_mut()
                .unwrap()
                .push_str(&"x".repeat(added));
            remaining -= added;
            if remaining == 0 {
                break;
            }
        }
        assert_eq!(remaining, 0);
        assert_eq!(size(&codex.profiles), MAX_CATALOG_BYTES);
        codex
            .admit()
            .expect("the exact whole-catalog byte bound is admissible");
        let label = codex
            .profiles
            .iter_mut()
            .find_map(|profile| {
                profile
                    .display_name
                    .as_mut()
                    .filter(|name| name.len() < MAX_LABEL_BYTES)
            })
            .unwrap();
        label.push('x');
        assert_eq!(size(&codex.profiles), MAX_CATALOG_BYTES + 1);
        let error = codex.admit().unwrap_err();
        assert_eq!(error.code(), refused::R_CONFIG);
        assert!(error.text().contains("1048576-byte"));
    }

    /// Every descriptor carries the baseline instructions, so 1024 profiles already exceed the byte
    /// bound: the count is judged first and names only a catalog past 1024 profiles.
    #[test]
    fn catalog_admission_names_the_profile_count_only_past_1024() {
        let codex = |count: usize| Codex {
            version: 1,
            profiles: (0..count)
                .map(|n| Profile {
                    alias: format!("m{n}"),
                    display_name: None,
                    context_window: 1,
                })
                .collect(),
            ..Codex::default()
        };
        let at = codex(MAX_PROFILES).admit().unwrap_err();
        assert!(at.text().contains("1048576-byte"), "{}", at.text());
        let over = codex(MAX_PROFILES + 1).admit().unwrap_err();
        assert_eq!(over.code(), refused::R_CONFIG);
        assert!(
            over.text().contains("exceeds 1024 profiles"),
            "{}",
            over.text()
        );
    }
}
