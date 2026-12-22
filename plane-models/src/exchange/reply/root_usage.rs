// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A bounded, validating projection of billing members from the original JSON root.
//!
//! Every byte is walked from the opening root object, including discarded payloads. A fixed stack
//! and bounded scalar/capture buffers make memory independent of response size. The nesting limit
//! refuses a member that is captured or counted; one that is only read past may nest to any depth,
//! and past the limit it is checked for strings and bracket balance alone, by one counter.

use crate::codec::registry::{stream_field, StreamField};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

// The longest recognized ASCII names (including cachedContentTokenCount, toolUsePromptTokenCount
// and candidatesTokensDetails) occupy 23 UTF-16 units, each possibly written as a six-byte escape.
const MAX_QUOTED_KEY_BYTES: usize = 2 + 6 * "cachedContentTokenCount".len();

#[derive(Clone, Copy, PartialEq)]
enum Frame {
    ObjectKey(bool),
    Colon,
    ObjectValue,
    ObjectEnd,
    ArrayValue(bool),
    ArrayEnd,
}

#[derive(Clone, Copy, PartialEq)]
enum Projection {
    General,
    OpenAi,
    ToolItem,
    GeminiFrame,
    GeminiCandidate,
    GeminiMetadata,
}

impl Projection {
    fn keeps(self, name: &str) -> bool {
        match self {
            Self::General => matches!(
                name,
                "usage"
                    | "usageMetadata"
                    | "meta"
                    | "trace"
                    | "status"
                    | "error"
                    | "metrics"
                    | "inputTextTokenCount"
                    | "tool_usage"
            ),
            Self::OpenAi => matches!(name, "usage" | "status" | "error"),
            Self::ToolItem => matches!(
                name,
                "id" | "type" | "status" | "container_id" | "environment"
            ),
            Self::GeminiFrame => matches!(
                name,
                "usageMetadata" | "createTime" | "error" | "promptFeedback"
            ),
            Self::GeminiCandidate => name == "finishReason",
            Self::GeminiMetadata => stream_field(name).is_some(),
        }
    }

    fn gemini(self) -> bool {
        matches!(
            self,
            Self::GeminiFrame | Self::GeminiCandidate | Self::GeminiMetadata
        )
    }
}

/// JSON number grammar for the projected stream. Skipped values can contain any
/// number of digits, including an exponent; validating them takes constant space.
#[derive(Clone, Copy)]
enum Number {
    Minus,
    Zero,
    Integer,
    Point,
    Fraction,
    Exponent,
    Sign,
    Power,
}

impl Number {
    fn next(self, b: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, b) {
            (Minus, b'0') => Zero,
            (Minus, b'1'..=b'9') | (Integer, b'0'..=b'9') => Integer,
            (Zero | Integer, b'.') => Point,
            (Point | Fraction, b'0'..=b'9') => Fraction,
            (Zero | Integer | Fraction, b'e' | b'E') => Exponent,
            (Exponent, b'+' | b'-') => Sign,
            (Exponent | Sign | Power, b'0'..=b'9') => Power,
            _ => return None,
        })
    }

    fn complete(self) -> bool {
        matches!(
            self,
            Self::Zero | Self::Integer | Self::Fraction | Self::Power
        )
    }
}

/// The containers whose grammar is tracked, one [`Frame`] each: the plane's nesting bound.
const MAX_FRAMES: usize = crate::codec::json::MAX_JSON_DEPTH;

/// Incremental root-member custody with bounded usage fields and slim tool-call metadata.
pub(super) struct RootUsage {
    cap: usize,
    projection: Projection,
    seen: std::collections::BTreeSet<String>,
    ambiguous: std::collections::BTreeSet<String>,
    output_active: bool,
    output_bad: bool,
    output_bytes: usize,
    output_items: Vec<Value>,
    output_item: Option<Box<RootUsage>>,
    stack: Vec<Frame>,
    // Containers open past MAX_FRAMES inside a member that is only read past.
    deep: usize,
    started: bool,
    done: bool,
    bad: bool,
    string: bool,
    key: bool,
    key_bytes: Vec<u8>,
    scalar: Vec<u8>,
    number: Option<Number>,
    // Projection limits and ambiguity are independent of the original JSON grammar.
    refusals: BTreeMap<String, &'static str>,
    character: Vec<u8>,
    name: Option<String>,
    capture: Vec<u8>,
    capturing: bool,
    oversized: bool,
    error_oversized: bool,
    values: Map<String, Value>,
    // Counts come from validated original arrays, never from a synthetic wire member.
    array_key: Option<usize>,
    arrays: [Option<(u32, bool)>; 3],
    // A root `usage` member was seen (an OpenAI image answer's token report), even when the
    // projection could not keep it.
    usage_seen: bool,
    // A root `usage` member was named again: only the last can count (OpenAI), or none.
    usage_replaced: bool,
    // A root `usageMetadata` member was seen, even oversized or `null`: never a billing basis on an
    // Imagen answer, only noted.
    usage_metadata_seen: bool,
    item_object: bool,
    item_string: bool,
    item_fields: [bool; 3],
    item_key: Option<usize>,
}

impl RootUsage {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap,
            projection: Projection::General,
            seen: Default::default(),
            ambiguous: Default::default(),
            output_active: false,
            output_bad: false,
            output_bytes: 0,
            output_items: Vec::new(),
            output_item: None,
            stack: Vec::new(),
            deep: 0,
            started: false,
            done: false,
            bad: false,
            string: false,
            key: false,
            key_bytes: Vec::new(),
            scalar: Vec::new(),
            number: None,
            refusals: BTreeMap::new(),
            character: Vec::new(),
            name: None,
            capture: Vec::new(),
            capturing: false,
            oversized: false,
            error_oversized: false,
            values: Map::new(),
            array_key: None,
            arrays: [None; 3],
            usage_seen: false,
            usage_replaced: false,
            usage_metadata_seen: false,
            item_object: false,
            item_string: false,
            item_fields: [false; 3],
            item_key: None,
        }
    }

    pub(super) fn openai(cap: usize) -> Self {
        Self {
            projection: Projection::OpenAi,
            ..Self::new(cap)
        }
    }

    pub(super) fn gemini_frame(cap: usize) -> Self {
        Self {
            projection: Projection::GeminiFrame,
            ..Self::new(cap)
        }
    }

    /// Consume exactly one array element across feeds, leaving its delimiter to the array reader.
    pub(super) fn feed_element(&mut self, bytes: &[u8]) -> usize {
        for (i, &byte) in bytes.iter().enumerate() {
            self.byte(byte);
            if self.done || self.bad {
                return i + 1;
            }
        }
        bytes.len()
    }

    pub(super) fn take_refusals(&mut self) -> BTreeMap<String, &'static str> {
        std::mem::take(&mut self.refusals)
    }

    pub(super) fn take_element(&mut self) -> Option<Value> {
        (self.done && !self.bad).then(|| Value::Object(std::mem::take(&mut self.values)))
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.bad {
                return;
            }
            self.byte(byte);
        }
    }

    fn record(&mut self, byte: u8) {
        if let Some(item) = &mut self.output_item {
            item.feed(&[byte]);
        }
        if self.capturing && !self.oversized {
            // finishReason is a bounded enum, including JSON escapes. Reading this
            // discriminator never requires retaining candidate content.
            let cap = if self.projection == Projection::GeminiCandidate {
                256
            } else {
                self.cap
            };
            if self.capture.len() == cap {
                self.oversized = true;
                if self
                    .name
                    .as_deref()
                    .is_some_and(|n| matches!(n, "status" | "error"))
                {
                    self.error_oversized = true;
                    self.bad = true;
                }
                self.capture.clear();
            } else {
                self.capture.push(byte);
            }
        }
    }

    fn byte(&mut self, byte: u8) {
        if self.string {
            self.record(byte);
            self.string_byte(byte);
            return;
        }
        if self.deep > 0 {
            self.record(byte);
            self.deep_byte(byte);
            return;
        }
        if let Some(number) = self.number {
            if matches!(byte, b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t') {
                if !number.complete() {
                    self.bad = true;
                    return;
                }
                self.number = None;
                self.finished_value();
            } else {
                self.number = number.next(byte);
                if self.number.is_none() {
                    self.bad = true;
                }
                self.record(byte);
                return;
            }
        }
        if !self.scalar.is_empty() {
            if matches!(byte, b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t') {
                if busbar_plugin_sdk::json::parse_foreign::<serde::de::IgnoredAny>(&self.scalar)
                    .is_err()
                {
                    self.bad = true;
                    return;
                }
                self.scalar.clear();
                self.finished_value();
            } else {
                if self.scalar.len() == 128 {
                    self.bad = true;
                    return;
                }
                self.scalar.push(byte);
                self.record(byte);
                return;
            }
        }
        if matches!(byte, b' ' | b'\n' | b'\r' | b'\t') {
            self.record(byte);
            return;
        }
        if self.done {
            self.bad = true;
            return;
        }
        if !self.started {
            self.started = true;
            if byte != b'{' {
                self.bad = true;
                return;
            }
            self.stack.push(Frame::ObjectKey(true));
            return;
        }
        let Some(frame) = self.stack.last().copied() else {
            self.bad = true;
            return;
        };
        match frame {
            Frame::ObjectKey(empty) => {
                self.record(byte);
                if byte == b'}' && empty {
                    self.close();
                } else if byte == b'"' {
                    self.string = true;
                    self.key = true;
                    self.key_bytes.clear();
                    self.key_bytes.push(byte);
                } else {
                    self.bad = true;
                }
            }
            Frame::Colon => {
                self.record(byte);
                if byte == b':' {
                    *self.stack.last_mut().unwrap() = Frame::ObjectValue;
                } else {
                    self.bad = true;
                }
            }
            Frame::ObjectEnd | Frame::ArrayEnd => {
                self.record(byte);
                match (frame, byte) {
                    (Frame::ObjectEnd, b',') => {
                        *self.stack.last_mut().unwrap() = Frame::ObjectKey(false)
                    }
                    (Frame::ArrayEnd, b',') => {
                        *self.stack.last_mut().unwrap() = Frame::ArrayValue(false)
                    }
                    (Frame::ObjectEnd, b'}') | (Frame::ArrayEnd, b']') => self.close(),
                    _ => self.bad = true,
                }
            }
            Frame::ObjectValue | Frame::ArrayValue(_) => {
                if frame == Frame::ArrayValue(true) && byte == b']' {
                    self.record(byte);
                    self.close();
                    return;
                }
                if self.stack.len() == 1 {
                    if self.output_active {
                        self.output_bad |= byte != b'[';
                    }
                    // A Gemini stream's error object is sufficient to signal a provider refund.
                    // Do not retain its diagnostic text.
                    if self.projection == Projection::GeminiFrame
                        && self.name.as_deref() == Some("error")
                    {
                        if byte == b'{' {
                            self.values
                                .insert("error".into(), Value::Object(Map::new()));
                        }
                        self.name = None;
                    }
                    // Project the metadata object member by member: unrelated extensions and
                    // the sum of several small counts do not consume a single shared field cap.
                    if self.projection == Projection::GeminiFrame
                        && self.name.as_deref() == Some("usageMetadata")
                        && byte == b'{'
                    {
                        let mut report = Self::new(self.cap);
                        report.projection = Projection::GeminiMetadata;
                        self.output_item = Some(Box::new(report));
                    }
                    self.capturing = self.name.is_some() && self.output_item.is_none();
                    self.oversized = false;
                    self.capture.clear();
                    if let Some(index) = self.array_key {
                        self.arrays[index] = (byte == b'[').then_some((0, true));
                    }
                } else if self.stack.len() == 2 && matches!(frame, Frame::ArrayValue(_)) {
                    if self.output_active
                        && (self.projection != Projection::GeminiFrame
                            || self.output_items.is_empty())
                    {
                        if byte == b'{' && !self.output_bad {
                            let mut child = Self::new(self.cap);
                            child.projection = if self.projection == Projection::GeminiFrame {
                                Projection::GeminiCandidate
                            } else {
                                Projection::ToolItem
                            };
                            self.output_item = Some(Box::new(child));
                        } else {
                            self.output_bad = true;
                        }
                    }
                    self.item_object = byte == b'{';
                    self.item_string = byte == b'"';
                    self.item_fields = [false; 3];
                    self.item_key = None;
                } else if self.stack.len() == 3 && frame == Frame::ObjectValue {
                    if let Some(index) = self.item_key {
                        self.item_fields[index] = byte == b'"';
                    }
                }
                self.record(byte);
                match byte {
                    b'{' | b'[' => {
                        if self.stack.len() == MAX_FRAMES {
                            // A captured or counted member keeps the bound; any other is only
                            // read past, and its nesting must not lose the usage beside it.
                            if self.name.is_none() && self.array_key.is_none() {
                                self.deep = 1;
                            } else {
                                self.bad = true;
                            }
                            return;
                        }
                        self.stack.push(if byte == b'{' {
                            Frame::ObjectKey(true)
                        } else {
                            Frame::ArrayValue(true)
                        });
                    }
                    b'"' => {
                        self.string = true;
                        self.key = false;
                    }
                    b'-' | b'0'..=b'9' if self.projection.gemini() => {
                        self.number = Some(match byte {
                            b'-' => Number::Minus,
                            b'0' => Number::Zero,
                            _ => Number::Integer,
                        });
                    }
                    b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => self.scalar.push(byte),
                    _ => self.bad = true,
                }
            }
        }
    }

    // One byte outside a string, past MAX_FRAMES: the containers are counted, not kept, and the
    // tracked walk resumes when the outermost of them closes. Strings are validated as anywhere.
    fn deep_byte(&mut self, byte: u8) {
        match byte {
            b'"' => {
                self.string = true;
                self.key = false;
            }
            b'{' | b'[' => self.deep += 1,
            b'}' | b']' => {
                self.deep -= 1;
                if self.deep == 0 {
                    self.finished_value();
                }
            }
            // Whitespace, separators, and the bytes of numbers, `true`, `false` and `null`.
            b' ' | b'\n' | b'\r' | b'\t' | b',' | b':' | b'-' | b'+' | b'.' | b'E' => {}
            b'0'..=b'9' | b'a'..=b'z' => {}
            _ => self.bad = true,
        }
    }

    // Validate one raw UTF-8 scalar or JSON escape at a time; even a huge discarded string has
    // a constant-size validator. Surrogate pairs remain together for serde's validation.
    fn string_byte(&mut self, byte: u8) {
        if self.key
            && (self.stack.len() == 1 || (self.stack.len() == 3 && self.array_key.is_some()))
            && self.key_bytes.len() < MAX_QUOTED_KEY_BYTES
        {
            self.key_bytes.push(byte);
        }
        if self.character.is_empty() {
            match byte {
                b'"' => {
                    self.string = false;
                    if self.key {
                        if self.stack.len() == 1 {
                            let name = key_name(&self.key_bytes);
                            self.array_key = match name.as_deref() {
                                Some("data") => Some(0),
                                Some("predictions") => Some(1),
                                Some("images") => Some(2),
                                _ => None,
                            };
                            if let Some(index) = self.array_key {
                                self.arrays[index] = None;
                            }
                            let repeated_usage =
                                name.as_deref() == Some("usage") && self.usage_seen;
                            self.usage_replaced |= repeated_usage;
                            match name.as_deref() {
                                Some("usage") => self.usage_seen = true,
                                Some("usageMetadata") => self.usage_metadata_seen = true,
                                _ => {}
                            }
                            self.output_active = matches!(
                                (self.projection, name.as_deref()),
                                (Projection::General, Some("output"))
                                    | (Projection::GeminiFrame, Some("candidates"))
                            );
                            if self.output_active {
                                self.output_items.clear();
                                self.output_bytes = 0;
                                self.output_bad =
                                    !self.seen.insert(name.as_deref().unwrap_or_default().into());
                            }
                            self.name = name
                                .filter(|name| self.projection.keeps(name))
                                .map(std::borrow::Cow::into_owned);
                            if let Some(name) = &self.name {
                                // `Projection::OpenAi` reads a repeated member as its last value,
                                // as the whole-answer reader does: the earlier value is dropped
                                // here, so it needs no heap-allocated `BTreeSet<String>` tracking.
                                if self.projection != Projection::OpenAi
                                    && !self.seen.insert(name.clone())
                                {
                                    self.ambiguous.insert(name.clone());
                                }
                                self.values.remove(name);
                            }
                            if repeated_usage && self.projection != Projection::OpenAi {
                                self.name = None;
                            }
                        }
                        if self.stack.len() == 3 {
                            // Only an item of `data` or `predictions` names a field it counts.
                            let name = matches!(self.array_key, Some(0 | 1))
                                .then(|| key_name(&self.key_bytes))
                                .flatten();
                            self.item_key = match (self.array_key, name.as_deref()) {
                                (Some(0), Some("b64_json"))
                                | (Some(1), Some("bytesBase64Encoded")) => Some(0),
                                (Some(0), Some("url")) | (Some(1), Some("gcsUri")) => Some(1),
                                (Some(1), Some("raiFilteredReason")) => Some(2),
                                _ => None,
                            };
                        }
                        *self.stack.last_mut().unwrap() = Frame::Colon;
                    } else if self.deep == 0 {
                        self.finished_value();
                    }
                }
                0..=31 => self.bad = true,
                b'\\' | 128..=255 => self.character.push(byte),
                _ => {}
            }
            return;
        }
        self.character.push(byte);
        if self.character[0] == b'\\' {
            let needed = if self.character.get(1) == Some(&b'u') {
                6
            } else {
                2
            };
            if self.character.len() < needed {
                return;
            }
            if needed == 6 && self.character.len() == 6 {
                let high = std::str::from_utf8(&self.character[2..])
                    .ok()
                    .and_then(|s| u16::from_str_radix(s, 16).ok())
                    .is_some_and(|n| (0xd800..=0xdbff).contains(&n));
                if high {
                    return;
                }
            }
            if self.character.len() > 6 && self.character.len() < 12 {
                return;
            }
            if !escape_reads(&self.character) {
                self.bad = true;
            }
            self.character.clear();
        } else {
            match std::str::from_utf8(&self.character) {
                Ok(_) => self.character.clear(),
                Err(e) if e.error_len().is_some() || self.character.len() == 4 => self.bad = true,
                Err(_) => {}
            }
        }
    }

    fn close(&mut self) {
        self.stack.pop();
        if self.stack.is_empty() {
            self.done = true;
        } else {
            self.finished_value();
        }
    }

    fn finished_value(&mut self) {
        if self.stack.len() == 2 {
            if self.output_active {
                if let Some(mut child) = self.output_item.take() {
                    if child.projection == Projection::GeminiCandidate {
                        if let Some(candidate) = child.take_element() {
                            self.output_items.push(candidate);
                        } else {
                            self.output_bad = true;
                        }
                    } else if let Some(bytes) = child.finish() {
                        self.output_bytes = self.output_bytes.saturating_add(bytes.len());
                        if self.output_bytes <= self.cap && self.output_items.len() < 4096 {
                            match crate::codec::json::legacy::parse::<Value>(&bytes) {
                                Ok(value) => self.output_items.push(value),
                                Err(_) => self.output_bad = true,
                            }
                        } else {
                            self.output_bad = true;
                        }
                    } else {
                        self.output_bad = true;
                    }
                }
            }
            if let Some(index) = self.array_key {
                if let Some((count, valid)) = self.arrays[index].as_mut() {
                    let payload = self.item_object && (self.item_fields[0] || self.item_fields[1]);
                    let filtered =
                        index == 1 && self.item_object && self.item_fields[2] && !payload;
                    *valid &= if index == 2 {
                        self.item_string
                    } else {
                        payload || filtered
                    };
                    if !filtered {
                        *count = count.saturating_add(1);
                    }
                }
            }
        }
        if self.stack.len() == 1 {
            self.array_key = None;
            if self.projection == Projection::GeminiFrame
                && self.name.as_deref() == Some("usageMetadata")
            {
                if let Some(mut child) = self.output_item.take() {
                    if self.ambiguous.contains("usageMetadata") {
                        self.refusals.clear();
                        self.refusals.insert(
                            "usageMetadata".into(),
                            "duplicate member; cumulative report unresolved",
                        );
                        self.values.remove("usageMetadata");
                    } else if let Some(report) = child.take_element() {
                        self.refusals.append(&mut child.refusals);
                        self.values.insert("usageMetadata".into(), report);
                    }
                    self.name = None;
                }
            }
            if self.output_active {
                let value = if self.output_bad {
                    Value::Bool(false)
                } else {
                    Value::Array(std::mem::take(&mut self.output_items))
                };
                let key = if self.projection == Projection::GeminiFrame {
                    "candidates"
                } else {
                    "output"
                };

                self.values.insert(key.into(), value);
                self.output_active = false;
            }
        }
        if self.stack.len() == 1 && self.capturing {
            if self.projection.gemini() {
                self.finish_gemini_member();
            } else if !self.oversized {
                let unique = crate::codec::json::validate_unique_json(&self.capture).is_ok();
                if self.name.as_deref() == Some("usageMetadata") && !unique {
                    self.ambiguous.insert("usageMetadata".into());
                }
                if self.name.as_deref() == Some("usage") && !unique {
                    self.bad = true;
                    return;
                }
                let ambiguous = (self.projection == Projection::ToolItem
                    || self.name.as_deref() == Some("tool_usage"))
                    && (self
                        .name
                        .as_ref()
                        .is_some_and(|name| self.ambiguous.contains(name))
                        || !unique);
                match crate::codec::json::legacy::parse::<Value>(&self.capture) {
                    Ok(value) => {
                        // A `null` that replaces an earlier `usage` withdraws it: no report is
                        // left, which is not a report of zero.
                        let withdrawn = self.usage_replaced
                            && value.is_null()
                            && self.name.as_deref() == Some("usage");
                        if let Some(name) = self.name.take().filter(|_| !withdrawn) {
                            self.values
                                .insert(name, if ambiguous { Value::Bool(false) } else { value });
                        }
                    }
                    Err(_) => self.bad = true,
                }
            } else if self.projection == Projection::ToolItem
                || self.name.as_deref() == Some("tool_usage")
            {
                if let Some(name) = self.name.take() {
                    self.values.insert(name, Value::Bool(false));
                }
            }
            self.capturing = false;
        }
        if let Some(frame) = self.stack.last_mut() {
            *frame = match *frame {
                Frame::ObjectValue => Frame::ObjectEnd,
                Frame::ArrayValue(_) => Frame::ArrayEnd,
                _ => {
                    self.bad = true;
                    return;
                }
            };
        }
    }

    fn finish_gemini_member(&mut self) {
        let name = self
            .name
            .take()
            .expect("capturing a selected Gemini member");
        let cause = if self.ambiguous.contains(&name) {
            "duplicate Gemini report member"
        } else if self.oversized {
            "Gemini report member exceeds the retained byte limit"
        } else if matches!(self.capture.first(), Some(b'{' | b'['))
            && crate::codec::json::validate_unique_json(&self.capture).is_err()
        {
            "ambiguous Gemini report member"
        } else {
            match crate::codec::json::legacy::parse::<Value>(&self.capture) {
                Ok(value) => {
                    self.values.insert(name, value);
                    return;
                }
                Err(_) => "unreadable Gemini report member",
            }
        };
        if self.projection == Projection::GeminiMetadata {
            match stream_field(&name) {
                Some(StreamField::Count) => {
                    // This raw dependency remains explicitly unreadable until the actual
                    // Gemini cumulative reader observes a correction to this counter.
                    self.values.insert(name, Value::String(cause.into()));
                }
                Some(StreamField::Modality) => {
                    self.refusals.insert(name, cause);
                }
                _ => {}
            }
        } else if name == "usageMetadata" {
            self.refusals.clear();
            self.refusals.insert(name, cause);
        }
    }

    /// Count only shape-valid provider image entries; filtered Imagen entries are not images.
    /// A captured OpenAI `usage` is judged by the image reader; only an uncaptured (oversized or
    /// ambiguous) one suppresses per-image billing. Imagen `usageMetadata` never does.
    pub(super) fn image_count(&self, protocol: &str) -> Option<u32> {
        if self.bad || !self.done || self.string || !self.scalar.is_empty() {
            return None;
        }
        use crate::codec::ir::provider::ImageArray;
        let index = match crate::codec::decl_of(protocol)?.provider.image_array? {
            ImageArray::Data if self.usage_seen && !self.values.contains_key("usage") => {
                return None
            }
            ImageArray::Data => 0,
            ImageArray::Predictions => 1,
            ImageArray::Images => 2,
        };
        let (count, valid) = self.arrays[index]?;
        valid.then_some(count)
    }

    pub(super) fn stopped(&self) -> bool {
        self.bad
    }

    /// The provider repeated its usage object or a key inside that object.
    pub(super) fn ambiguous_gemini_usage(&self) -> bool {
        self.ambiguous.contains("usageMetadata")
    }

    /// A root `usageMetadata` member was seen, whatever its value or size.
    pub(super) fn usage_metadata_seen(&self) -> bool {
        self.usage_metadata_seen
    }

    /// Only a completely validated document can bill through this projection. Error/status fields
    /// are retained as well, so omitting large content cannot turn a provider failure into success.
    pub(super) fn finish(&self) -> Option<Vec<u8>> {
        if self.bad || !self.done || self.string || !self.scalar.is_empty() {
            return None;
        }
        // A missing/oversized failure discriminator cannot be safely interpreted as success,
        // even if a later top-level member (such as `usage`) resets per-member `self.oversized`.
        if self.error_oversized {
            return None;
        }
        serde_json::to_vec(&self.values).ok()
    }
}

/// A quoted member name as read (`"…"`, bounded by MAX_QUOTED_KEY_BYTES): borrowed when it
/// holds no escape, decoded otherwise; `None` where serde_json would not read it as a string.
fn key_name(quoted: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    if quoted.contains(&b'\\') {
        serde_json::from_slice::<String>(quoted)
            .ok()
            .map(std::borrow::Cow::Owned)
    } else {
        serde_json::from_slice::<&str>(quoted)
            .ok()
            .map(std::borrow::Cow::Borrowed)
    }
}

/// Whether one escape the scanner gathered (`\x`, `\uXXXX`, or a leading surrogate's
/// `\uXXXX\uXXXX`) reads as serde_json reads it inside a UTF-8 string: a known short escape, or
/// four hex digits naming a scalar value, a leading surrogate only with its trailing one. (The
/// scanner gathers twelve bytes only after a leading surrogate.)
fn escape_reads(escape: &[u8]) -> bool {
    fn hex4(digits: &[u8]) -> Option<u16> {
        digits.iter().try_fold(0u16, |n, d| {
            Some(n * 16 + u16::try_from((*d as char).to_digit(16)?).ok()?)
        })
    }
    match escape {
        [b'\\', b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't'] => true,
        [b'\\', b'u', unit @ ..] if unit.len() == 4 => {
            hex4(unit).is_some_and(|n| !(0xD800..=0xDFFF).contains(&n))
        }
        [b'\\', b'u', lead @ .., b'\\', b'u', _, _, _, _] if lead.len() == 4 => {
            let trail = &escape[8..];
            hex4(lead).is_some_and(|n| (0xD800..=0xDBFF).contains(&n))
                && hex4(trail).is_some_and(|n| (0xDC00..=0xDFFF).contains(&n))
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "root_usage_tests.rs"]
mod tests;

/// CRIT-06: the nesting of a member that is only read past never loses the usage beside it.
#[cfg(test)]
mod deep_sibling_tests {
    use super::{RootUsage, MAX_FRAMES};
    use serde_json::{json, Value};

    fn nested(depth: usize, inside: &str) -> String {
        format!("{}{inside}{}", "[".repeat(depth), "]".repeat(depth))
    }

    /// The projection of `body`, the same at every chunk size, with the stack within its bound.
    fn project(scan: fn(usize) -> RootUsage, body: &str) -> Option<Value> {
        let read = |chunk: usize| {
            let mut scan = scan(4096);
            for piece in body.as_bytes().chunks(chunk) {
                scan.feed(piece);
                assert!(scan.stack.len() <= MAX_FRAMES);
            }
            scan.finish()
                .map(|bytes| serde_json::from_slice::<Value>(&bytes).expect("a projection"))
        };
        let whole = read(body.len());
        for chunk in [1, 7, 64] {
            assert_eq!(read(chunk), whole, "{chunk}-byte chunks");
        }
        whole
    }

    #[test]
    fn a_skipped_member_nests_to_any_depth_on_either_side_of_usage() {
        let usage = json!({"usage": {"input_tokens": 123, "output_tokens": 456}});
        for depth in [MAX_FRAMES - 1, MAX_FRAMES, 150, 10_000] {
            let deep = nested(
                depth,
                r#"{"usage":{"input_tokens":9},"t":"]}\"\u00e9","n":[-1.5E+3,true,null]}"#,
            );
            for body in [
                format!(
                    r#"{{"content":{deep},"usage":{{"input_tokens":123,"output_tokens":456}}}}"#
                ),
                format!(
                    r#"{{"usage":{{"input_tokens":123,"output_tokens":456}},"content":{deep}}}"#
                ),
            ] {
                assert_eq!(
                    project(RootUsage::new, &body),
                    Some(usage.clone()),
                    "{depth}"
                );
                assert_eq!(
                    project(RootUsage::openai, &body),
                    Some(usage.clone()),
                    "{depth}"
                );
            }
        }
    }

    #[test]
    fn a_deep_member_left_open_or_malformed_reports_nothing() {
        let usage = r#""usage":{"input_tokens":1}"#;
        for body in [
            format!(r#"{{{usage},"content":{}"#, "[".repeat(150)),
            format!(r#"{{{usage},"content":{}}}"#, nested(150, "\"open")),
            format!(r#"{{{usage},"content":{}}}"#, nested(150, "\"\\x\"")),
            format!(r#"{{{usage},"content":{}}}"#, nested(150, "\"\n\"")),
            format!(r#"{{{usage},"content":{}}}"#, nested(150, "#")),
            format!(r#"{{{usage},"content":{}}}"#, nested(150, "]")),
        ] {
            assert_eq!(project(RootUsage::new, &body), None, "{body}");
        }
    }

    #[test]
    fn a_captured_member_keeps_the_nesting_bound() {
        let deep = nested(150, "");
        let body = format!(r#"{{"usage":{{"input_tokens":1,"x":{deep}}}}}"#);
        assert_eq!(project(RootUsage::new, &body), None);
    }
}
