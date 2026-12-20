// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The IR's pass-through JSON fields, staged (busbar-plane-llm#13, F4 Stage A2).
//!
//! A field of the IR that holds caller JSON verbatim (a tool's hosted object, a citation's source
//! object, a response-format schema, the request members a reader parks) is one of these instead of
//! a serde tree, so codec code in a request-path module can hold, move and write it without naming
//! the tree type. Each has two arms:
//!
//! - **`Raw`, the native arm:** the value as the IR's canonical text ([`RawJson`]), captured where it
//!   is read (`RawJson::capture(..).map(IrJson::from)`). A writer copies it ([`IrJson::put`],
//!   [`IrJson::canon`]); nothing is parsed.
//! - **`Tree`, the bridge arm:** what an unmigrated reader built. Stage C deletes it.
//!
//! An unmigrated reader of a field reads it through the bridge accessors ([`IrJson::tree`], and for
//! [`IrMembers`] the map-shaped `get`/`insert`/`remove`/`iter`): a `Tree` is lent as it is; a `Raw`
//! is read into a tree at most once (kept beside the text, so several bridged readers share one
//! read), with the parser the field's readers used before the flip ([`legacy`]). Two values compare
//! equal when they hold the same document, whichever arm holds it.

use std::sync::OnceLock;

use serde_json::{Map, Value};

use crate::codec::json::{legacy, RawJson};
use crate::codec::wire::{Canon, Json, Raw, Scratch};

/// Captured text and the tree a bridged reader reads of it (built on first use, at most once).
/// Boxed in the arm, so a field holding it is no larger than the tree it replaces (the IR's memory
/// budgets weigh these structs by size).
#[derive(Clone)]
pub struct Captured<T> {
    raw: RawJson,
    tree: OnceLock<T>,
}

impl<T> Captured<T> {
    /// `raw`, its tree not yet read.
    fn boxed(raw: RawJson) -> Box<Self> {
        Box::new(Self {
            raw,
            tree: OnceLock::new(),
        })
    }
}

/// One pass-through JSON value the IR owns.
#[derive(Clone)]
pub enum IrJson {
    /// Bridge: the tree an unmigrated reader built.
    Tree(Value),
    /// Native: the value as captured text, with the tree a bridged reader read of it.
    Raw(Box<Captured<Value>>),
}

/// Iteratively wipe every owned string (values and object keys) inside `root` before dropping it,
/// avoiding recursion so deeply nested JSON cannot overflow the stack.
pub(crate) fn wipe_json_value(root: Value) {
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::String(mut s) => crate::codec::wire::stage::wipe_string(&mut s),
            Value::Array(arr) => stack.extend(arr),
            Value::Object(map) => {
                for (mut k, v) in map {
                    crate::codec::wire::stage::wipe_string(&mut k);
                    stack.push(v);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}

/// The tree of captured text (the pre-flip parser), read once.
#[cold]
#[inline(never)]
fn bridge_tree(captured: &Captured<Value>) -> &Value {
    captured.tree.get_or_init(|| captured.raw.to_serde())
}

/// The members of `raw` as a tree (the pre-flip parser); empty when the text is not an object.
#[cold]
#[inline(never)]
fn members_of(raw: &RawJson) -> Map<String, Value> {
    match raw.to_serde() {
        Value::Object(members) => members,
        _ => Map::new(),
    }
}

impl IrJson {
    /// Bridge: a tree an unmigrated reader built.
    #[must_use]
    pub fn from_tree(value: Value) -> Self {
        Self::Tree(value)
    }

    /// Native: captured text.
    #[must_use]
    pub fn from_raw(raw: RawJson) -> Self {
        Self::Raw(Captured::boxed(raw))
    }

    /// Bridge: `bytes` read by the pre-flip parser ([`legacy::parse`]), with its refusals; `None`
    /// when it refuses them.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        legacy::parse::<Value>(bytes).ok().map(Self::Tree)
    }

    /// The captured text, when the value is held natively.
    #[must_use]
    pub fn raw(&self) -> Option<&RawJson> {
        match self {
            Self::Raw(captured) => Some(&captured.raw),
            Self::Tree(_) => None,
        }
    }

    /// The captured text as a value a writer copies (`obj.canon(K, c)`), when held natively.
    #[must_use]
    pub fn canon(&self) -> Option<Canon<'_>> {
        self.raw().map(RawJson::canon)
    }

    /// Wipe any captured JSON bytes and cached bridge tree in place before dropping.
    pub(crate) fn wipe(&mut self) {
        match self {
            Self::Tree(value) => wipe_json_value(std::mem::take(value)),
            Self::Raw(captured) => {
                captured.raw.wipe();
                if let Some(tree) = captured.tree.take() {
                    wipe_json_value(tree);
                }
            }
        }
    }

    /// Write the value onto the end of `out`: captured text is copied; a tree is written as it was
    /// before the flip ([`legacy::write_into`]).
    pub fn write_into(&self, out: &mut Vec<u8>) {
        match (self.canon(), self) {
            (Some(canon), _) => out.extend_from_slice(canon.bytes()),
            (None, Self::Tree(value)) => legacy::write_into(out, value),
            (None, Self::Raw(..)) => {}
        }
    }

    /// Write the value into the buffer a member was begun in (`value.put(obj.key(K))`); nothing
    /// when the member's name was won by a pass-through member.
    pub fn put(&self, out: Option<&mut Vec<u8>>) {
        if let Some(out) = out {
            self.write_into(out);
        }
    }

    /// The value as captured text: the text itself, or a tree written and captured
    /// ([`legacy::raw`]).
    #[must_use]
    pub fn to_raw(&self, scratch: &mut Scratch) -> RawJson {
        match self {
            Self::Raw(captured) => captured.raw.clone(),
            Self::Tree(value) => legacy::raw(value, scratch),
        }
    }

    /// Bridge for an unmigrated reader: the value as a tree (lent; captured text is read once).
    #[must_use]
    pub fn tree(&self) -> &Value {
        match self {
            Self::Tree(value) => value,
            Self::Raw(captured) => bridge_tree(captured),
        }
    }

    /// Bridge for an unmigrated reader that takes the tree by value.
    #[must_use]
    pub fn into_tree(self) -> Value {
        match self {
            Self::Tree(value) => value,
            Self::Raw(captured) => {
                let Captured { raw, tree } = *captured;
                tree.into_inner().unwrap_or_else(|| raw.to_serde())
            }
        }
    }
}

impl Default for IrJson {
    /// `null`, as a tree's default.
    fn default() -> Self {
        Self::Tree(Value::Null)
    }
}

impl From<Value> for IrJson {
    fn from(value: Value) -> Self {
        Self::from_tree(value)
    }
}

impl From<RawJson> for IrJson {
    fn from(raw: RawJson) -> Self {
        Self::from_raw(raw)
    }
}

/// Equal when the documents are: the same text, or the same tree.
impl PartialEq for IrJson {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Tree(a), Self::Tree(b)) => a == b,
            (Self::Raw(a), Self::Raw(b)) if a.raw == b.raw => true,
            _ => self.tree() == other.tree(),
        }
    }
}

/// Tests and unmigrated readers: a value compares with a tree by its document.
impl PartialEq<Value> for IrJson {
    fn eq(&self, other: &Value) -> bool {
        self.tree() == other
    }
}

/// Tests and unmigrated readers: a tree compares with a value by its document.
impl PartialEq<IrJson> for Value {
    fn eq(&self, other: &IrJson) -> bool {
        self == other.tree()
    }
}

/// The document, as its tree prints (so a test's failure text reads as it did before the flip).
impl std::fmt::Debug for IrJson {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.tree(), f)
    }
}

/// An object's members the IR owns (the request members a reader parks, `IrRequest::extra`).
#[derive(Clone)]
pub enum IrMembers {
    /// Bridge: the members an unmigrated reader built.
    Tree(Map<String, Value>),
    /// Native: the object as captured text, with the members a bridged reader read of it.
    Raw(Box<Captured<Map<String, Value>>>),
}

impl IrMembers {
    /// Bridge: members an unmigrated reader built.
    #[must_use]
    pub fn from_tree(members: Map<String, Value>) -> Self {
        Self::Tree(members)
    }

    /// Native: an object's captured text (`RawJson::capture` of a value of kind object).
    #[must_use]
    pub fn from_raw(raw: RawJson) -> Self {
        Self::Raw(Captured::boxed(raw))
    }

    /// The captured text, when the members are held natively.
    #[must_use]
    pub fn raw(&self) -> Option<&RawJson> {
        match self {
            Self::Raw(captured) => Some(&captured.raw),
            Self::Tree(_) => None,
        }
    }

    /// The captured object as a value a writer copies (`Obj::open_over`), when held natively.
    #[must_use]
    pub fn canon(&self) -> Option<Canon<'_>> {
        self.raw().map(RawJson::canon)
    }

    /// Bridge for an unmigrated reader: the members as a tree map (lent; captured text is read
    /// once).
    #[must_use]
    pub fn tree(&self) -> &Map<String, Value> {
        match self {
            Self::Tree(members) => members,
            Self::Raw(captured) => captured.tree.get_or_init(|| members_of(&captured.raw)),
        }
    }

    /// Bridge for an unmigrated editor: the members as a tree map it may change (captured text
    /// becomes a tree first).
    fn tree_mut(&mut self) -> &mut Map<String, Value> {
        if let Self::Raw(captured) = self {
            let members = captured
                .tree
                .take()
                .unwrap_or_else(|| members_of(&captured.raw));
            *self = Self::Tree(members);
        }
        match self {
            Self::Tree(members) => members,
            Self::Raw(..) => unreachable!("the members were made a tree above"),
        }
    }

    /// Bridge: the member `key` ([`Map::get`]).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.tree().get(key)
    }

    /// Whether the member `key` is held ([`Map::contains_key`]).
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.tree().contains_key(key)
    }

    /// Bridge: set member `key` ([`Map::insert`]); the member it replaced.
    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        self.tree_mut().insert(key, value)
    }

    /// Bridge: take member `key` out ([`Map::remove`]).
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.tree_mut().remove(key)
    }

    /// Drop every member.
    pub fn clear(&mut self) {
        *self = Self::Tree(Map::new());
    }

    /// Whether no member is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self.canon() {
            Some(canon) => canon.bytes() == b"{}",
            None => self.tree().is_empty(),
        }
    }

    /// Bridge: the member names, in the map's order ([`Map::keys`]).
    pub fn keys(&self) -> serde_json::map::Keys<'_> {
        self.tree().keys()
    }

    /// Bridge: the members, in the map's order ([`Map::iter`]).
    pub fn iter(&self) -> serde_json::map::Iter<'_> {
        self.tree().iter()
    }
}

impl<'a> IntoIterator for &'a IrMembers {
    type Item = (&'a String, &'a Value);
    type IntoIter = serde_json::map::Iter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Default for IrMembers {
    /// No members.
    fn default() -> Self {
        Self::Tree(Map::new())
    }
}

impl From<Map<String, Value>> for IrMembers {
    fn from(members: Map<String, Value>) -> Self {
        Self::from_tree(members)
    }
}

impl From<RawJson> for IrMembers {
    fn from(raw: RawJson) -> Self {
        Self::from_raw(raw)
    }
}

/// Equal when the objects are: the same text, or the same members.
impl PartialEq for IrMembers {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Tree(a), Self::Tree(b)) => a == b,
            (Self::Raw(a), Self::Raw(b)) if a.raw == b.raw => true,
            _ => self.tree() == other.tree(),
        }
    }
}

/// Tests: members compare with a tree map by content.
impl PartialEq<Map<String, Value>> for IrMembers {
    fn eq(&self, other: &Map<String, Value>) -> bool {
        self.tree() == other
    }
}

/// The members, as their map prints.
impl std::fmt::Debug for IrMembers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.tree(), f)
    }
}

/// One value of a document a reader holds, in either reading (a span of the body, or a node of the
/// shared serde tree), with the two things a reader written once over both still needs from the
/// unmigrated side: the value captured as the IR's text, and the value as a serde tree.
pub trait JsonBridge<'a>: Json<'a> {
    /// The value as the IR's captured text; `None` when a span could not be read.
    fn capture_json(self, scratch: &mut Scratch) -> Option<RawJson>;
}

impl<'a> JsonBridge<'a> for Raw<'a> {
    fn capture_json(self, scratch: &mut Scratch) -> Option<RawJson> {
        RawJson::capture(self, scratch)
    }
}

impl<'a> JsonBridge<'a> for &'a Value {
    fn capture_json(self, _scratch: &mut Scratch) -> Option<RawJson> {
        Some(RawJson::written(|out| {
            crate::codec::json::write_into(out, self)
        }))
    }
}
