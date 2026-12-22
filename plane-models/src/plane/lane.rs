// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! ONE ATTEMPT'S FAR END, read off the `Target` core chose (IF §8.6, provider keys): the member's dialect
//! (`Target.protocol`, its entry's `protocol`: a model naming `provider:` states none), the model name it
//! is sent (`Target.member`), the plane-owned keys of its `providers:` entry (`Target.provider`, validated
//! by core against [`crate::describe::provider_schema`]; its `path` and `path_base` compose the request
//! path here, core composes none) and the route's configured parameters (`Target.params`). Nothing here reads a pool, a provider host or a credential:
//! those are core's.

use std::cell::RefCell;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::Map;

use crate::codec::ir::provider_settings::ProviderKeys;
#[cfg(test)]
use crate::codec::{egress_prep::LaneCaps, ir::provider_settings::glob_match};
#[cfg(test)]
use std::collections::BTreeMap;

use crate::exchange::shaping::Lane;
#[cfg(test)]
use crate::exchange::shaping::Shaping;
use crate::options::{self, Place, SetOption};
#[cfg(test)]
use crate::settings::Settings;

impl ProviderKeys {
    /// The static options a lane of `dialect` takes (`invoke`: served over the InvokeModel envelope): each
    /// key the dialect's list names, judged for it. A key the dialect does not name is another dialect's
    /// option (the provider may serve several), not sent here; an invalid value of a named one refuses the
    /// attempt.
    pub fn options(
        &self,
        member: &str,
        dialect: &str,
        invoke: bool,
    ) -> Result<Vec<SetOption>, String> {
        let options_dialect = if invoke {
            crate::codec::registry::INVOKE_SIGNER
        } else {
            dialect
        };
        let list = options::catalogue(options_dialect);
        let mut named = Map::new();
        for (key, value) in &self.rest {
            let known = list.iter().any(|o| match o.place {
                Place::Header => o.name.eq_ignore_ascii_case(key),
                Place::Query => o.name == key,
            });
            if known {
                named.insert(key.clone(), value.clone());
            }
        }
        let set = options::read(member, options_dialect, &named)?;
        Ok(set
            .into_iter()
            .filter(|o| invoke || !o.invoke_only)
            .collect())
    }
}

/// The route parameters (`Target.params`) this plane reads: the model's own request-shaping switches,
/// where core states them (`default_max_tokens`, `reasoning`, `prompt_caching`, `context_max`), and
/// the validated full static request path (`path`, raw UTF-8 including any query).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Params<'a> {
    /// The configured static path, before wire encoding and caller/provider query precedence.
    pub path: Option<&'a str>,
    /// The model's own output-token default.
    pub default_max_tokens: Option<u32>,
    /// Whether the model takes reasoning.
    pub reasoning: bool,
    /// Whether the model takes prompt-cache markers.
    pub prompt_caching: bool,
    /// The model's context window.
    pub context_max: Option<usize>,
}

impl<'a> Params<'a> {
    /// Read the pairs core handed; an unknown name is another plane's or core's and is ignored, a value
    /// that does not read is ignored (core validated the route's configuration).
    pub fn read(pairs: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Params<'a> {
        let mut params = Params::default();
        for (name, value) in pairs {
            let Ok(value) = std::str::from_utf8(value) else {
                continue;
            };
            if name == "path" {
                // Keep the configured bytes: whitespace in a path is encoded by the existing writer.
                params.path = Some(value);
                continue;
            }
            let value = value.trim();
            match name {
                "default_max_tokens" => params.default_max_tokens = value.parse().ok(),
                "reasoning" => params.reasoning = value == "true",
                "prompt_caching" => params.prompt_caching = value == "true",
                "context_max" => params.context_max = value.parse().ok(),
                _ => {}
            }
        }
        params
    }
}

/// The far end of one attempt, as core states it.
pub struct TargetView<'a> {
    /// `Target.protocol` (empty = the caller's own dialect).
    pub protocol: &'a str,
    /// `Target.member` (empty = the model the caller named).
    pub member: &'a str,
    /// `Target.base_path`.
    pub base_path: &'a str,
    /// `Target.upstream`: the configured member name.
    pub upstream: &'a str,
    /// `Target.provider`.
    pub provider: &'a str,
    /// `Target.params`, read.
    pub params: Params<'a>,
}

/// Why an attempt's far end cannot be served by this plane: the member is declined, never dialled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unservable(pub String);

/// THE LANE of one attempt: the far end `target` names, for a caller who asked for `asked` in the
/// `ingress` dialect.
pub fn of_target(
    target: &TargetView<'_>,
    ingress: &'static str,
    asked: &str,
) -> Result<Lane, Unservable> {
    let invoke = target.protocol == crate::exchange::invoke::PROTOCOL;
    let word = if invoke {
        crate::codec::registry::INVOKE_BODY
    } else if target.protocol.is_empty() {
        ingress
    } else {
        target.protocol
    };
    let decl = crate::codec::DECLS
        .iter()
        .find(|d| d.name == word && d.codec.is_some())
        .ok_or_else(|| {
            Unservable(format!(
                "the member speaks `{}`, a dialect this plane does not encode",
                target.protocol
            ))
        })?;
    let keys = ProviderKeys::read(target.provider).map_err(Unservable)?;
    let wire = if target.member.is_empty() {
        asked
    } else {
        target.member
    };
    let caps = keys.caps(wire);
    if caps.requires_cache_partitions() && !decl.provider.cache_lifetimes {
        return Err(Unservable(
            crate::codec::ir::prompt_cache::UNSUPPORTED_LIFETIMES.into(),
        ));
    }
    let options = keys
        .options(target.upstream, decl.name, invoke)
        .map_err(Unservable)?;
    // The request path is this plane's to compose (DESIGN-REFINE PROVIDERS flag 8): the entry's `path` and
    // `path_base`, read off its projection. A core that still states them itself (the route's `path`
    // parameter, `Target.base_path`) states the same entry's values, read only where the projection has
    // none. Each is appended to the destination verbatim, so one not beginning with `/` is never dialled.
    let path = keys
        .path
        .as_deref()
        .or(target.params.path)
        .map(str::to_owned);
    let base = keys
        .path_base
        .as_deref()
        .unwrap_or(target.base_path)
        .trim_end_matches('/');
    for (key, value) in [("path", path.as_deref()), ("path_base", Some(base))] {
        if value.is_some_and(|v| {
            !v.is_empty()
                && (!v.starts_with('/')
                    || v.starts_with("//")
                    || v.bytes().any(|b| b <= 0x1f || b == 0x7f))
        }) {
            return Err(Unservable(format!(
                "the member's `{key}` does not begin with a safe single `/`; it is appended to \
                 the destination verbatim, so it is never dialled"
            )));
        }
    }
    Ok(Lane {
        model: asked.to_owned(),
        provider: target.upstream.to_owned(),
        dialect: decl.name,
        path,
        path_base: (!base.is_empty()).then(|| base.to_owned()),
        options,
        upstream_model: (wire != asked).then(|| wire.to_owned()),
        default_max_tokens: target.params.default_max_tokens,
        context_max: target.params.context_max,
        reasoning: target.params.reasoning,
        prompt_caching: target.params.prompt_caching,
        caps,
        error_map: keys.error_map,
        statics: if invoke { &[] } else { decl.static_headers },
        invoke,
    })
}

/// Maximum entries retained in a per-instance [`LaneCache`].
const LANE_CACHE_CAP: usize = 256;

struct LaneKey {
    protocol: String,
    member: String,
    base_path: String,
    upstream: String,
    provider: String,
    params_path: Option<String>,
    default_max_tokens: Option<u32>,
    reasoning: bool,
    prompt_caching: bool,
    context_max: Option<usize>,
    ingress: &'static str,
    asked: String,
}

impl LaneKey {
    fn from_view(target: &TargetView<'_>, ingress: &'static str, asked: &str) -> Self {
        Self {
            protocol: target.protocol.to_owned(),
            member: target.member.to_owned(),
            base_path: target.base_path.to_owned(),
            upstream: target.upstream.to_owned(),
            provider: target.provider.to_owned(),
            params_path: target.params.path.map(str::to_owned),
            default_max_tokens: target.params.default_max_tokens,
            reasoning: target.params.reasoning,
            prompt_caching: target.params.prompt_caching,
            context_max: target.params.context_max,
            ingress,
            asked: asked.to_owned(),
        }
    }

    fn matches(&self, target: &TargetView<'_>, ingress: &'static str, asked: &str) -> bool {
        self.ingress == ingress
            && self.default_max_tokens == target.params.default_max_tokens
            && self.reasoning == target.params.reasoning
            && self.prompt_caching == target.params.prompt_caching
            && self.context_max == target.params.context_max
            && self.asked == asked
            && self.member == target.member
            && self.upstream == target.upstream
            && self.protocol == target.protocol
            && self.base_path == target.base_path
            && self.params_path.as_deref() == target.params.path
            && self.provider == target.provider
    }
}

fn lane_key_hash(target: &TargetView<'_>, ingress: &'static str, asked: &str) -> u64 {
    foldhash::fast::FixedState::default().hash_one((
        target.protocol,
        target.member,
        target.base_path,
        target.upstream,
        target.provider,
        target.params.path,
        target.params.default_max_tokens,
        target.params.reasoning,
        target.params.prompt_caching,
        target.params.context_max,
        ingress,
        asked,
    ))
}

const THREAD_LANE_CACHE_CAP: usize = 16;

static NEXT_LANE_CACHE_ID: AtomicU64 = AtomicU64::new(1);

struct ThreadLaneEntry {
    cache_id: u64,
    hash: u64,
    key: LaneKey,
    lane: Arc<Lane>,
}

struct ThreadLaneCache {
    entries: Vec<ThreadLaneEntry>,
    next_evict: usize,
}

impl ThreadLaneCache {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            next_evict: 0,
        }
    }

    fn get(
        &self,
        cache_id: u64,
        hash: u64,
        target: &TargetView<'_>,
        ingress: &'static str,
        asked: &str,
    ) -> Option<Arc<Lane>> {
        for entry in &self.entries {
            if entry.cache_id == cache_id
                && entry.hash == hash
                && entry.key.matches(target, ingress, asked)
            {
                return Some(Arc::clone(&entry.lane));
            }
        }
        None
    }

    fn insert(&mut self, cache_id: u64, hash: u64, key: LaneKey, lane: Arc<Lane>) {
        let entry = ThreadLaneEntry {
            cache_id,
            hash,
            key,
            lane,
        };
        if self.entries.len() < THREAD_LANE_CACHE_CAP {
            self.entries.push(entry);
        } else {
            let slot = self.next_evict % THREAD_LANE_CACHE_CAP;
            self.entries[slot] = entry;
            self.next_evict = self.next_evict.wrapping_add(1);
        }
    }
}

thread_local! {
    static THREAD_LANE_CACHE: RefCell<ThreadLaneCache> = const { RefCell::new(ThreadLaneCache::new()) };
}

#[derive(Default)]
struct LaneCacheInner {
    buckets: foldhash::HashMap<u64, Vec<(LaneKey, Arc<Lane>)>>,
    len: usize,
}

/// Per-instance bounded cache of parsed [`Lane`] configurations keyed by the full target inputs.
/// Uses a bounded 16-entry worker-local front cache with thread-private `Arc<Lane>` clones to
/// eliminate global `RwLock` acquisition and cross-core refcount bouncing on hot requests.
/// Compares every key field byte-for-byte on lookup so one member can never read another's lane,
/// and drops with the owning [`crate::Llm`] instance.
pub struct LaneCache {
    id: u64,
    inner: RwLock<LaneCacheInner>,
}

impl Default for LaneCache {
    fn default() -> Self {
        Self {
            id: NEXT_LANE_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            inner: RwLock::new(LaneCacheInner::default()),
        }
    }
}

impl LaneCache {
    /// Return a cached `Arc<Lane>` for `(target, ingress, asked)` or parse and cache it on a miss.
    ///
    /// # Errors
    /// Propagates [`Unservable`] from [`of_target`]; failures are never cached.
    pub fn get_or_build(
        &self,
        target: &TargetView<'_>,
        ingress: &'static str,
        asked: &str,
    ) -> Result<Arc<Lane>, Unservable> {
        let hash = lane_key_hash(target, ingress, asked);
        if let Ok(Some(hit)) =
            THREAD_LANE_CACHE.try_with(|c| c.borrow().get(self.id, hash, target, ingress, asked))
        {
            return Ok(hit);
        }
        let global = self.get_or_build_global(hash, target, ingress, asked)?;
        // Clone into a thread-private `Arc<Lane>` so worker hits never bounce a shared refcount
        // cacheline across cores while still keeping `Session: Send`.
        let local = Arc::new((*global).clone());
        let _ = THREAD_LANE_CACHE.try_with(|c| {
            c.borrow_mut().insert(
                self.id,
                hash,
                LaneKey::from_view(target, ingress, asked),
                Arc::clone(&local),
            );
        });
        Ok(local)
    }

    fn get_or_build_global(
        &self,
        hash: u64,
        target: &TargetView<'_>,
        ingress: &'static str,
        asked: &str,
    ) -> Result<Arc<Lane>, Unservable> {
        {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(bucket) = guard.buckets.get(&hash) {
                for (key, lane) in bucket {
                    if key.matches(target, ingress, asked) {
                        return Ok(Arc::clone(lane));
                    }
                }
            }
        }
        let built = Arc::new(of_target(target, ingress, asked)?);
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(bucket) = guard.buckets.get(&hash) {
            for (key, lane) in bucket {
                if key.matches(target, ingress, asked) {
                    return Ok(Arc::clone(lane));
                }
            }
        }
        if guard.len >= LANE_CACHE_CAP {
            guard.buckets.clear();
            guard.len = 0;
        }
        guard.buckets.entry(hash).or_default().push((
            LaneKey::from_view(target, ingress, asked),
            Arc::clone(&built),
        ));
        guard.len += 1;
        Ok(built)
    }
}

/// The one-lane tables an attempt is written from: the lane keyed by its member, and the instance's
/// request-shaping defaults.
#[must_use]
#[cfg(test)]
pub fn shaping_of(lane: Lane, settings: &Settings) -> Shaping {
    let mut lanes = BTreeMap::new();
    lanes.insert(lane.provider.clone(), lane);
    Shaping {
        lanes,
        pools: BTreeMap::new(),
        default_max_tokens: settings.default_max_tokens,
        reasoning_budgets: settings.reasoning_budgets,
        request_body_max_bytes: settings.request_body_max_bytes,
    }
}

#[cfg(test)]
#[path = "../tests/lane_tests.rs"]
mod tests;
