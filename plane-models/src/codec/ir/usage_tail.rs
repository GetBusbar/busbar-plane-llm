// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Usage recovery from a response whose transport ended early. The relay retains the original
//! prefix while it is within its cap, so root-member custody is provable even if the root never
//! closes.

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

/// Skip only JSON whitespace.
fn whitespace(buf: &[u8], mut at: usize) -> usize {
    while buf
        .get(at)
        .is_some_and(|b| matches!(*b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        at += 1;
    }
    at
}

/// Locate one complete value lexically. The caller validates that exact span as JSON before
/// advancing, so matching delimiters alone never authenticate a malformed prefix.
fn complete_value_end(buf: &[u8], start: usize) -> Option<usize> {
    let first = *buf.get(start)?;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    let container = matches!(first, b'{' | b'[');
    if !container && first != b'"' {
        let end = buf[start..]
            .iter()
            .position(|b| matches!(*b, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n'))
            .map_or(buf.len(), |n| start + n);
        return (end > start).then_some(end);
    }
    for (i, &c) in buf.iter().enumerate().skip(start) {
        if in_str {
            if escape {
                escape = false;
            } else if c == b'\\' {
                escape = true;
            } else if c == b'"' {
                in_str = false;
                if !container {
                    return Some(i + 1);
                }
            }
        } else {
            match c {
                b'"' => in_str = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Recover a complete object-valued root `key` from the original response prefix. Every earlier
/// root value is structurally located and validated before advancing, so nested tool objects,
/// strings and a headless tail cannot impersonate usage. Such a value may nest to any depth: past
/// `MAX_JSON_DEPTH` it is checked for structure alone, without recursion; the bound itself holds
/// for the `key` member. The member is returned as it lies in
/// `tail`: an object the shared tree's parser accepts (`scan::valid`, that parser's exact
/// acceptance), so a caller still reading a tree reads the one it read before (`legacy::tree`).
/// A repeated `key` is ambiguous: neither report is returned.
pub fn isolate_tail_usage_object<'t>(
    tail: &'t [u8],
    key: &[u8],
) -> Option<crate::codec::wire::Raw<'t>> {
    tail_usage_object(tail, key, false)
}

/// [`isolate_tail_usage_object`] for a dialect whose whole-answer reader takes a repeated member's
/// last value (OpenAI): the last `key` in `tail` is the one returned. A last one that is cut,
/// malformed or no object leaves nothing, never the report it replaced.
pub fn isolate_last_tail_usage_object<'t>(
    tail: &'t [u8],
    key: &[u8],
) -> Option<crate::codec::wire::Raw<'t>> {
    tail_usage_object(tail, key, true)
}

/// The walk both readings share; `last_wins` says what a repeated `key` means.
fn tail_usage_object<'t>(
    tail: &'t [u8],
    key: &[u8],
    last_wins: bool,
) -> Option<crate::codec::wire::Raw<'t>> {
    let expected: String = serde_json::from_slice(key).ok()?;
    let mut at = whitespace(tail, 0);
    if tail.get(at) != Some(&b'{') {
        return None;
    }
    at += 1;
    let mut found = None;
    let mut seen = false;
    loop {
        at = whitespace(tail, at);
        if tail.get(at) != Some(&b'"') {
            return found;
        }
        let Some(end) = complete_value_end(tail, at) else {
            return found;
        };
        let Ok(name) = serde_json::from_slice::<String>(&tail[at..end]) else {
            return found;
        };
        at = whitespace(tail, end);
        if tail.get(at) != Some(&b':') {
            return found;
        }
        at = whitespace(tail, at + 1);
        let Some(end) = complete_value_end(tail, at) else {
            return if name == expected { None } else { found };
        };
        // Nesting past the parser's bound refuses the report itself, never a sibling read past: the
        // answer holding it was delivered, and its usage is owed.
        let span = &tail[at..end];
        if busbar_plugin_sdk::json::parse_foreign::<serde::de::IgnoredAny>(span).is_err()
            && (name == expected || !crate::codec::json::deep_value_reads(span))
        {
            return if name == expected { None } else { found };
        }
        if name == expected {
            if (seen && !last_wins)
                || crate::codec::json::validate_unique_json(&tail[at..end]).is_err()
            {
                return None;
            }
            seen = true;
            found = tail
                .get(at..end)
                .filter(|member| member.first() == Some(&b'{'))
                .filter(|member| crate::codec::wire::scan::valid(member))
                .map(crate::codec::wire::Raw::new);
        }
        at = whitespace(tail, end);
        if tail.get(at) != Some(&b',') {
            return found;
        }
        at += 1;
    }
}

#[cfg(test)]
#[path = "../tests/usage_tail_root_tests.rs"]
mod root_tests;

/// The longest string value [`StopKeyScanner`] reads. A stop-reason token is a short enum member
/// (`ERROR`, `MALFORMED_FUNCTION_CALL`); a longer value is not one, and reading it would cost work
/// proportional to the body.
const MAX_TOKEN_BYTES: usize = 64;

/// The longest stop-reason key (quotes included) [`StopKeyScanner`] looks for; the bound lets it
/// carry its state inline.
pub(crate) const MAX_STOP_KEY_BYTES: usize = 32;

/// The deepest container nesting [`StopKeyScanner`] tracks kinds of. A stop field sits a few levels
/// deep; a deeper body is still scanned but its deeper containers are never the stop field's.
const MAX_TRACKED_DEPTH: u16 = 64;

/// A dialect's non-stream stop-reason field, located structurally: member `key` (quotes included,
/// e.g. `b"\"finish_reason\""`) of an object at container nesting `depth`, counting every `{` and
/// `[` from the root (`1` is top-level; a Gemini candidate's member `{"candidates":[{…}]}` is `3`).
/// The same name deeper, e.g. inside a tool call's `args`, is content, never the stop reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopKey {
    pub key: &'static [u8],
    pub depth: u16,
}

/// Where [`StopKeyScanner`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanState {
    /// Walking the document for a member named `key` at `depth`.
    Seeking,
    /// Just past the `:`: whitespace, then the opening `"`.
    BeforeQuote,
    /// Inside the value, collecting the token.
    InToken,
}

/// What the last such member read so far says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// No such member has been read whole.
    Unread,
    /// The token is complete.
    Token,
    /// The member's value is not a plain token.
    NotAToken,
}

/// The string value of the member [`StopKey`] names in the first object that has one, read
/// incrementally as a body streams through a relay: it walks the JSON lexically (strings, escapes,
/// nesting) without parsing or copying the body. A name repeated in that object is read as its last
/// value, as the whole-answer readers do; the object's end settles the answer, so a sibling object's
/// member never replaces it. State is bounded and inline (no heap): depth, a bit per tracked container, the
/// key match position and at most [`MAX_TOKEN_BYTES`] of token. A same-named member at another depth
/// (a tool's `args` holding `"finishReason":"MALFORMED_FUNCTION_CALL"`) or the name inside a string
/// value never matches.
#[derive(Clone, Debug)]
pub struct StopKeyScanner {
    /// The key's name, quotes stripped.
    name: &'static [u8],
    depth: u16,
    state: ScanState,
    answer: Answer,
    /// The object holding the answer has closed: nothing later can change it.
    settled: bool,
    /// The current container nesting.
    level: u16,
    /// Bit `n` set: the container at nesting `n + 1` is an object.
    objects: u64,
    in_string: bool,
    escaped: bool,
    /// The string being walked is a candidate member name at the key's depth.
    candidate: bool,
    /// How many bytes of `name` the candidate has matched.
    matched: usize,
    /// A candidate that matched `name` whole just closed: the next non-whitespace byte says whether
    /// it was a member name (`:`) or a value.
    closed_match: bool,
    token: [u8; MAX_TOKEN_BYTES],
    token_len: usize,
}

impl StopKeyScanner {
    /// A scanner for `key`. `None` for an empty or unquoted key, one longer than
    /// [`MAX_STOP_KEY_BYTES`], or a depth of `0`.
    pub fn new(key: StopKey) -> Option<Self> {
        let k = key.key;
        let well_formed = k.len() > 2
            && k.len() <= MAX_STOP_KEY_BYTES
            && k[0] == b'"'
            && k[k.len() - 1] == b'"'
            && key.depth > 0;
        well_formed.then(|| Self {
            name: &k[1..k.len() - 1],
            depth: key.depth,
            state: ScanState::Seeking,
            answer: Answer::Unread,
            settled: false,
            level: 0,
            objects: 0,
            in_string: false,
            escaped: false,
            candidate: false,
            matched: 0,
            closed_match: false,
            token: [0; MAX_TOKEN_BYTES],
            token_len: 0,
        })
    }

    /// Whether the innermost open container is an object.
    fn in_object(&self) -> bool {
        self.level > 0
            && self.level <= MAX_TRACKED_DEPTH
            && self.objects & (1u64 << (self.level - 1)) != 0
    }

    /// Feed the next chunk of the body.
    pub fn feed(&mut self, chunk: &[u8]) {
        for &c in chunk {
            if self.settled {
                return;
            }
            match self.state {
                ScanState::Seeking => self.seek(c),
                ScanState::BeforeQuote if c.is_ascii_whitespace() => {}
                ScanState::BeforeQuote if c == b'"' => {
                    self.token_len = 0;
                    self.state = ScanState::InToken;
                }
                ScanState::BeforeQuote => {
                    // Not a string: walked past like any other value.
                    self.answer = Answer::NotAToken;
                    self.state = ScanState::Seeking;
                    self.seek(c);
                }
                ScanState::InToken if c == b'"' => {
                    self.answer = Answer::Token;
                    self.state = ScanState::Seeking;
                }
                ScanState::InToken if c == b'\\' || self.token_len == MAX_TOKEN_BYTES => {
                    // Not a plain token: the rest of the string is walked past.
                    self.answer = Answer::NotAToken;
                    self.state = ScanState::Seeking;
                    self.in_string = true;
                    self.escaped = c == b'\\';
                    self.candidate = false;
                }
                ScanState::InToken => {
                    self.token[self.token_len] = c;
                    self.token_len += 1;
                }
            }
        }
    }

    /// One byte of the document walk while seeking.
    fn seek(&mut self, c: u8) {
        if self.in_string {
            if self.escaped {
                self.escaped = false;
                self.candidate = false;
            } else if c == b'\\' {
                self.escaped = true;
                self.candidate = false;
            } else if c == b'"' {
                self.in_string = false;
                self.closed_match = self.candidate && self.matched == self.name.len();
                self.candidate = false;
            } else if self.candidate {
                if self.name.get(self.matched) == Some(&c) {
                    self.matched += 1;
                } else {
                    self.candidate = false;
                }
            }
            return;
        }
        if self.closed_match {
            if c.is_ascii_whitespace() {
                return;
            }
            self.closed_match = false;
            if c == b':' {
                self.answer = Answer::Unread;
                self.state = ScanState::BeforeQuote;
                return;
            }
        }
        match c {
            b'"' => {
                self.in_string = true;
                self.candidate = self.level == self.depth && self.in_object();
                self.matched = 0;
            }
            b'{' | b'[' => {
                self.level = self.level.saturating_add(1);
                if self.level <= MAX_TRACKED_DEPTH {
                    let bit = 1u64 << (self.level - 1);
                    if c == b'{' {
                        self.objects |= bit;
                    } else {
                        self.objects &= !bit;
                    }
                }
            }
            b'}' | b']' => {
                self.level = self.level.saturating_sub(1);
                self.settled = self.answer != Answer::Unread && self.level < self.depth;
            }
            _ => {}
        }
    }

    /// The token, once the body has supplied all of it; `None` otherwise.
    pub fn token(&self) -> Option<&str> {
        (self.answer == Answer::Token)
            .then(|| std::str::from_utf8(&self.token[..self.token_len]).ok())
            .flatten()
    }
}

#[cfg(test)]
mod utf8_validity_tests {
    use super::isolate_tail_usage_object;

    #[test]
    fn an_earlier_root_value_with_invalid_utf8_inside_a_string_is_not_skipped_over() {
        let mut tail = br#"{"x":""#.to_vec();
        tail.push(0xff);
        tail.extend_from_slice(br#"","usage":{"n":1}}"#);
        assert!(isolate_tail_usage_object(&tail, br#""usage""#).is_none());
        let ok = br#"{"x":"y","usage":{"n":1}}"#;
        assert!(isolate_tail_usage_object(ok, br#""usage""#).is_some());
    }
}

/// DEPTH GOLDEN (REVIEW-A B1, CRIT-06): an earlier root member is checked on its own, by the facade
/// to its bound of 128 (`parse_foreign`) and for structure past it, so its nesting never ends the
/// search; the usage member itself keeps the bound.
#[cfg(test)]
mod depth_golden_tests {
    use super::isolate_tail_usage_object;

    fn nested(depth: usize) -> String {
        format!("{}{}", "[".repeat(depth), "]".repeat(depth))
    }

    #[test]
    fn an_earlier_root_member_is_read_past_at_any_depth() {
        for depth in [127, 128, 129, 150, 10_000] {
            let tail = format!(r#"{{"x":{},"usage":{{"n":1}}}}"#, nested(depth));
            let member = isolate_tail_usage_object(tail.as_bytes(), br#""usage""#);
            assert_eq!(
                member.map(|usage| usage.bytes()),
                Some(br#"{"n":1}"#.as_slice()),
                "{depth}"
            );
        }
    }

    #[test]
    fn a_deep_earlier_member_that_is_malformed_still_ends_the_search() {
        let deep = nested(150);
        for x in [
            format!("[bad,{deep}]"),
            deep.replacen("[]", "[}", 1),
            deep.replacen("[]", "[{]]", 1),
            deep.replacen("[]", "[\"\n\"]", 1),
        ] {
            let tail = format!(r#"{{"x":{x},"usage":{{"n":1}}}}"#);
            assert!(
                isolate_tail_usage_object(tail.as_bytes(), br#""usage""#).is_none(),
                "{x}"
            );
        }
    }

    #[test]
    fn the_usage_member_itself_keeps_the_nesting_bound() {
        // The member is one container, so 127 more reach the bound and 128 pass it.
        for (depth, reads) in [(127, true), (128, false), (150, false)] {
            let tail = format!(r#"{{"usage":{{"n":{}}}}}"#, nested(depth));
            assert_eq!(
                isolate_tail_usage_object(tail.as_bytes(), br#""usage""#).is_some(),
                reads,
                "{depth}"
            );
        }
    }
}
