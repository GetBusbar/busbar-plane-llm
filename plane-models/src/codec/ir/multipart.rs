//! Rung 2 of the model ladder: the `model` form field of a multipart arrival, read as a document. The
//! arrival reading is the plane's, and there is one of it.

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

use std::borrow::Cow;

/// The first occurrence of `needle` in `hay`.
fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The longest boundary RFC 2046 section 5.1.1 admits. Every `--` in the body is compared with the
/// boundary, so its length bounds the work a body can ask for.
const MAX_BOUNDARY_LEN: usize = 70;

/// The most named fields a form may hold; one past it is refused.
const MAX_MULTIPART_PARTS: usize = 64;

/// The boundary, off the `Content-Type`: the one thing that says where a part begins. Every
/// delimiter in the body is spelled from it, so a reader without it reads bytes that resemble parts.
/// `None` for one that is absent, malformed or not a boundary ([`ParamValue::is_boundary`]).
fn multipart_boundary(content_type: &str) -> Option<ParamValue<'_>> {
    parameter(content_type, "boundary").filter(|value| value.is_boundary())
}

/// Split a header value on `;`, ignoring separators inside a quoted string (a naive `split(';')` cuts
/// `filename="a;b"` in half and invents a parameter).
fn split_params(value: &str) -> impl Iterator<Item = &str> {
    let (mut quoted, mut escaped) = (false, false);
    value.split(move |c| {
        if escaped {
            escaped = false;
            return false;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => return true,
            _ => {}
        }
        false
    })
}

/// A header parameter's value where it lies: a token, or a quoted string's inner text in which every
/// backslash escapes the character after it (a token holds none). It is read decoded and never
/// copied: [`parameter_value`] has checked it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ParamValue<'a>(&'a str);

impl<'a> ParamValue<'a> {
    /// The decoded bytes: the text with each escaping backslash left out. A backslash byte never
    /// lies inside a multi-byte character, so this is the text decoded character by character.
    fn bytes(self) -> impl Iterator<Item = u8> + 'a {
        let mut escaping = false;
        self.0.bytes().filter(move |&b| {
            if escaping {
                escaping = false;
                true
            } else {
                escaping = b == b'\\';
                !escaping
            }
        })
    }

    /// Whether the decoded value can delimit a body: 1 to [`MAX_BOUNDARY_LEN`] visible ASCII
    /// characters or spaces, the last not a space (a reader that trims the delimiter line would
    /// find other parts than one that does not).
    fn is_boundary(self) -> bool {
        let mut len = 0usize;
        let mut last = b' ';
        for b in self.bytes() {
            len += 1;
            let printable = b == b' ' || b.is_ascii_graphic();
            if !printable || len > MAX_BOUNDARY_LEN {
                return false;
            }
            last = b;
        }
        last != b' '
    }

    /// The decoded value's length in bytes.
    fn len(self) -> usize {
        self.bytes().count()
    }

    /// Whether `hay` begins with the decoded value.
    fn prefixes(self, hay: &[u8]) -> bool {
        let mut hay = hay.iter();
        self.bytes().all(|b| hay.next() == Some(&b))
    }

    /// Whether the decoded value is `text`.
    pub(crate) fn is(self, text: &str) -> bool {
        self.bytes().eq(text.bytes())
    }

    /// The first of `names` the decoded value is.
    pub(crate) fn known(self, names: &[&'static str]) -> Option<&'static str> {
        names.iter().copied().find(|name| self.is(name))
    }
}

/// The decoded value.
impl core::fmt::Display for ParamValue<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        use core::fmt::Write as _;
        let mut chars = self.0.chars();
        while let Some(c) = chars.next() {
            let c = match c {
                '\\' => match chars.next() {
                    Some(escaped) => escaped,
                    None => break,
                },
                c => c,
            };
            f.write_char(c)?;
        }
        Ok(())
    }
}

/// The value of one parameter (`token` or `"quoted string"`), checked: `None` for a malformed one.
fn parameter_value(value: &str) -> Option<ParamValue<'_>> {
    let value = value.trim();
    if !value.starts_with('"') {
        let token = !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&b));
        return token.then_some(ParamValue(value));
    }
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    if !inner.contains('\\') {
        return (!inner.contains('"') && !inner.chars().any(|c| c.is_control() && c != '\t'))
            .then_some(ParamValue(inner));
    }
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        let c = match c {
            '\\' => chars.next()?,
            '"' => return None,
            c => c,
        };
        if c.is_control() && c != '\t' {
            return None;
        }
    }
    Some(ParamValue(inner))
}

fn parameter<'a>(value: &'a str, attribute: &str) -> Option<ParamValue<'a>> {
    let mut found = None;
    for param in split_params(value).skip(1) {
        let Some((key, value)) = param.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case(attribute) {
            if found.is_some() {
                return None;
            }
            found = Some(parameter_value(value)?);
        }
    }
    found
}

/// The value of a Content-Disposition header line; `None` for any other line.
fn disposition(line: &str) -> Option<&str> {
    let (name, value) = line.split_once(':')?;
    name.trim()
        .eq_ignore_ascii_case("content-disposition")
        .then_some(value)
}

/// Whether a part states its Content-Disposition more than once. This reader would name the field
/// by the first and the far end may name it by the last, so such a part is malformed. A bare CR or
/// LF ends a line here: a far end may read one so.
fn repeats_disposition(headers: &str) -> bool {
    headers
        .split(['\r', '\n'])
        .filter_map(disposition)
        .nth(1)
        .is_some()
}

/// Only the whole `name` parameter of Content-Disposition names a field. A filename, quoted
/// semicolon or another header cannot supply it, and a repeated Content-Disposition names nothing.
pub(crate) fn multipart_field_name(headers: &str) -> Option<ParamValue<'_>> {
    if repeats_disposition(headers) {
        return None;
    }
    let value = headers.split("\r\n").find_map(disposition)?;
    parameter(value, "name")
}

/// Borrowed multipart segments, excluding delimiter lines but retaining the CRLF before each
/// delimiter.
pub(crate) struct MultipartSegments<'a, 'b> {
    body: &'a [u8],
    /// The boundary parameter; every delimiter is `--` then this, decoded.
    boundary: ParamValue<'b>,
    /// The decoded boundary's length.
    boundary_len: usize,
    next: Option<usize>,
    closed: bool,
}

impl MultipartSegments<'_, '_> {
    /// The first `--boundary` in `hay`, spelled without building the delimiter string.
    fn find_delimiter(&self, hay: &[u8]) -> Option<usize> {
        let mut from = 0;
        while let Some(at) = find_sub(&hay[from..], b"--") {
            let at = from + at;
            if self.boundary.prefixes(&hay[at + 2..]) {
                return Some(at);
            }
            from = at + 1;
        }
        None
    }

    /// The delimiter `--boundary`'s length.
    fn delimiter_len(&self) -> usize {
        2 + self.boundary_len
    }

    /// Whether `text` begins with the delimiter.
    fn starts_with_delimiter(&self, text: &str) -> bool {
        text.strip_prefix("--")
            .is_some_and(|rest| self.boundary.prefixes(rest.as_bytes()))
    }

    fn delimiter_after(&self, mut at: usize) -> Option<(usize, usize, bool)> {
        while at < self.body.len() {
            let start = at + self.find_delimiter(&self.body[at..])?;
            at = start + self.delimiter_len();
            if start != 0 && !self.body[..start].ends_with(b"\r\n") {
                continue;
            }
            let closing = self.body[at..].starts_with(b"--");
            let mut end = at + if closing { 2 } else { 0 };
            while self
                .body
                .get(end)
                .is_some_and(|b| matches!(b, b' ' | b'\t'))
            {
                end += 1;
            }
            if self.body[end..].starts_with(b"\r\n") {
                return Some((start, end + 2, closing));
            }
            if closing && end == self.body.len() {
                return Some((start, end, true));
            }
        }
        None
    }
}

impl<'a> Iterator for MultipartSegments<'a, '_> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        let start = self.next.take()?;
        let (end, after, closing) = self.delimiter_after(start)?;
        self.closed = closing;
        self.next = (!closing).then_some(after);
        Some(&self.body[start..end])
    }
}

pub(crate) fn multipart_segments<'a, 'b>(
    content_type: &'b str,
    body: &'a [u8],
) -> Option<MultipartSegments<'a, 'b>> {
    let boundary = multipart_boundary(content_type)?;
    let mut parts = MultipartSegments {
        body,
        boundary,
        boundary_len: boundary.len(),
        next: None,
        closed: false,
    };
    let (_, after, closing) = parts.delimiter_after(0)?;
    parts.closed = closing;
    parts.next = (!closing).then_some(after);
    Some(parts)
}

/// Rung 2 of the model ladder: the `model` form field of a multipart arrival, read as a document.
pub fn multipart_model<'a>(content_type: &str, body: &'a [u8]) -> Option<Cow<'a, str>> {
    let value = String::from_utf8_lossy(multipart_field_value(content_type, body, "model", true)?);
    let trimmed = match value {
        Cow::Borrowed(text) => Cow::Borrowed(text.trim()),
        // A lossy decode only owns when the bytes were not UTF-8; trim it in place.
        Cow::Owned(mut text) => {
            text.truncate(text.trim_end().len());
            let lead = text.len() - text.trim_start().len();
            text.drain(..lead);
            Cow::Owned(text)
        }
    };
    Some(trimmed).filter(|m| !m.is_empty())
}

/// The last form field, as the transcription reader resolves repeated format fields, borrowed
/// from the same complete framing admission uses.
pub(crate) fn multipart_field<'a>(
    content_type: &str,
    body: &'a [u8],
    name: &str,
) -> Option<&'a [u8]> {
    let mut found = None;
    let complete = visit_transcription_fields(content_type, body, |field, _, value| {
        if field.is(name) {
            found = Some(value);
        }
    });
    if complete {
        found
    } else {
        None
    }
}

/// Visit the bounded named fields without collecting their names, content types or values.
/// Header text is borrowed for each visit; values borrow the request. On a false return the
/// caller must discard every visited value: the body did not reach its closing delimiter, a part
/// repeats its Content-Disposition, or the form holds more than [`MAX_MULTIPART_PARTS`] named
/// fields.
pub(crate) fn visit_transcription_fields<'a>(
    content_type: &str,
    body: &'a [u8],
    mut each: impl FnMut(ParamValue<'_>, Option<&str>, &'a [u8]),
) -> bool {
    let Some(mut parts) = multipart_segments(content_type, body) else {
        return false;
    };

    let mut fields = 0;
    for segment in parts.by_ref() {
        let segment = segment.strip_prefix(b"\r\n").unwrap_or(segment);
        let Some(hpos) = find_sub(segment, b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&segment[..hpos]);
        if repeats_disposition(&headers) {
            return false;
        }
        let Some(name) = multipart_field_name(&headers) else {
            continue;
        };
        let value = &segment[hpos + 4..];
        let value = value.strip_suffix(b"\r\n").unwrap_or(value);
        let content_type = headers.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-type")
                .then(|| value.trim())
        });
        // A form read in part would drop fields the far end reads: refuse it whole.
        if fields == MAX_MULTIPART_PARTS {
            return false;
        }
        each(name, content_type, value);
        fields += 1;
    }
    // Reject a body truncated before its closing delimiter, consistent with
    // multipart_field_value and rewrite_model.
    parts.closed
}

fn multipart_field_value<'a>(
    content_type: &str,
    body: &'a [u8],
    name: &str,
    unique: bool,
) -> Option<&'a [u8]> {
    let mut parts = multipart_segments(content_type, body)?;
    let mut found: Option<&[u8]> = None;
    for part in parts.by_ref() {
        let hdr_len = find_sub(part, b"\r\n\r\n")?;
        // Use lossy UTF-8 so a non-UTF-8 filename in a file part does not prevent reading
        // the model form field (RFC 7578 permits legacy 8-bit filenames).
        let headers = String::from_utf8_lossy(&part[..hdr_len]);
        if multipart_field_name(&headers)?.is(name) {
            if unique && found.is_some() {
                return None;
            }
            let value = &part[hdr_len + 4..];
            found = Some(value.strip_suffix(b"\r\n").unwrap_or(value));
        }
    }
    if !parts.closed {
        return None;
    }
    found
}

/// Replace the unique routed model without reserializing any other multipart bytes: the rewritten
/// body is appended onto `out`. `None` (the multipart structure does not admit the rewrite) leaves
/// `out` as it was.
pub(crate) fn rewrite_model(
    content_type: &str,
    body: &[u8],
    model: &str,
    out: &mut Vec<u8>,
) -> Option<()> {
    let mut parts = multipart_segments(content_type, body)?;
    if parts.starts_with_delimiter(model)
        || model
            .split('\n')
            .skip(1)
            .any(|line| parts.starts_with_delimiter(line))
    {
        return None;
    }
    let insertion = parts.next?;
    let mut value_range = None;
    for part in parts.by_ref() {
        let header_end = find_sub(part, b"\r\n\r\n")?;
        // Use lossy UTF-8 so a non-UTF-8 filename in a file part does not prevent
        // rewriting the model form field (RFC 7578 permits legacy 8-bit filenames).
        let headers = String::from_utf8_lossy(&part[..header_end]);
        if multipart_field_name(&headers)?.is("model") {
            if value_range.is_some() {
                return None;
            }
            let value = &part[header_end + 4..];
            let value = value.strip_suffix(b"\r\n").unwrap_or(value);
            let start = value.as_ptr() as usize - body.as_ptr() as usize;
            value_range = Some(start..start + value.len());
        }
    }
    if !parts.closed {
        return None;
    }
    if let Some(range) = value_range {
        out.extend_from_slice(&body[..range.start]);
        out.extend_from_slice(model.as_bytes());
        // An empty field may spend its header break on the delimiter: the value needs its own.
        if !body[range.end..].starts_with(b"\r\n") {
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(&body[range.end..]);
    } else {
        out.extend_from_slice(&body[..insertion]);
        out.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
        out.extend_from_slice(model.as_bytes());
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(b"--");
        out.extend(parts.boundary.bytes());
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&body[insertion..]);
    }
    Some(())
}
