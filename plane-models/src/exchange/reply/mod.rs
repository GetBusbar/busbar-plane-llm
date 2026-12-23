//! The far end's answer, sans I/O: the status, head fields and body the far end answered an attempt
//! with, the units it reported, and what the answer means for the walk.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::codec::cells::UsageTapFault;
use crate::codec::protocol::HeadFields;
use crate::codec::wire::stage::wipe_vec;
use busbar_plugin_sdk::billing::TokenUsage;
use busbar_plugin_sdk::secure::SecureVec;
use busbar_plugin_sdk::upstream::{Disposition, StatusClass};

use super::arrive::Arrived;
use super::attempt::StreamIntent;
use super::invoke;
use super::refuse::Rendered;
use super::shaping::Lane;

pub mod failure;
pub mod output;
pub mod relay;
pub mod whole;
pub mod wire;

/// What of the exchange an attempt's answer is written for; handed in with every piece, so the
/// reply holds only its own state.
#[derive(Clone, Copy, Debug)]
pub struct ReplyCtx<'a> {
    /// The caller's arrival.
    pub arrived: &'a Arrived,
    /// The far end the attempt reached.
    pub lane: &'a Lane,
    /// The caller's stream intent.
    pub intent: StreamIntent,
    /// The member is the caller's own (core's fact on the Target: it reached the member on the caller's
    /// behalf, not the deployment's): its 401 and 403 are the caller's own, relayed unjudged, and never
    /// mark the member down for everyone.
    pub caller_owned: bool,
    /// The translation cap the plane enforces ([`super::shaping::Shaping::translate_cap`]): a whole
    /// answer past it is refused, a same-dialect copy kept for usage keeps its tail within it, and a
    /// writer bounds what it accumulates there.
    pub translate_cap: usize,
}

/// The time-like inputs of a piece.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct At {
    /// Wall-clock seconds, for a translated answer's creation stamp.
    pub now_s: u64,
    /// Milliseconds from the attempt's start, for a dialect whose answer reports its latency.
    pub elapsed_ms: Option<u64>,
}

/// The caller's head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// The status.
    pub status: u16,
    /// The head fields, in order.
    pub fields: Vec<(String, Vec<u8>)>,
}

/// Append `bytes` to a buffer that holds an answer: when it must grow, the allocation it leaves is wiped
/// whole before it is freed (a plain `Vec` growth frees the old copy as it is).
pub(crate) fn extend_wiped(buf: &mut Vec<u8>, bytes: &[u8]) {
    let need = buf.len().saturating_add(bytes.len());
    if need > buf.capacity() {
        let mut grown = Vec::with_capacity(need.max(buf.capacity().saturating_mul(2)));
        grown.extend_from_slice(buf);
        wipe_vec(buf);
        *buf = grown;
    }
    buf.extend_from_slice(bytes);
}

/// Wipe a piece's bytes once they are written, copied on or refused. Bytes lent by core are core's and
/// stay as they are.
pub(crate) fn wipe_owned(bytes: &mut Cow<'_, [u8]>) {
    if let Cow::Owned(owned) = bytes {
        wipe_vec(owned);
    }
}

const COMPACT_HEAD_BYTES: usize = 184;
const COMPACT_HEAD_PAIRS: usize = 6;

struct CompactHeadOverflow {
    buf: SecureVec,
    pairs: Vec<(usize, usize)>,
}

/// Filtered same-dialect response head stored inline for common heads (<= 6 pairs, <= 184 bytes)
/// so the fast non-stream reply path allocates neither `Vec<(String, Vec<u8>)>` nor per-field
/// `String`/`Vec<u8>`. Wipes its stored header bytes on drop.
pub(crate) struct CompactHead {
    status: u16,
    inline_buf: [u8; COMPACT_HEAD_BYTES],
    inline_len: u16,
    inline_pairs: [(u16, u16); COMPACT_HEAD_PAIRS],
    inline_count: u8,
    overflow: Option<Box<CompactHeadOverflow>>,
}

impl CompactHead {
    fn new(status: u16) -> Self {
        Self {
            status,
            inline_buf: [0u8; COMPACT_HEAD_BYTES],
            inline_len: 0,
            inline_pairs: [(0, 0); COMPACT_HEAD_PAIRS],
            inline_count: 0,
            overflow: None,
        }
    }

    /// The caller's head of a same-dialect relay: its content type, the request id field `rid`, then
    /// what of the far end's `head` relays. An incremental body (`streams`) states no length: framing,
    /// edits such as Chat usage opt-out, and in-band errors on a cut can all change it after its head
    /// has been sent.
    fn from_same_dialect(
        ingress: &'static str,
        status: u16,
        content_type: Option<&[u8]>,
        rid: Option<(&'static str, Cow<'_, [u8]>)>,
        head: HeadFields<'_>,
        streams: bool,
    ) -> Self {
        let mut compact = Self::new(status);
        let mut own_names: [&str; 2] = [""; 2];
        let mut own_count = 0usize;
        if let Some(ct) = content_type {
            compact.push_pair("content-type", ct);
            own_names[own_count] = "content-type";
            own_count += 1;
        }
        if let Some((name, val)) = rid {
            compact.push_pair(name, &val);
            own_names[own_count] = name;
            own_count += 1;
        }
        wire::for_each_relayed_far_head(ingress, &own_names[..own_count], head, |name, val| {
            if !(streams && name.eq_ignore_ascii_case("content-length")) {
                compact.push_pair(name, val);
            }
        });
        compact
    }

    fn push_pair(&mut self, name: &str, value: &[u8]) {
        if self.overflow.is_none() {
            let start = usize::from(self.inline_len);
            let count = usize::from(self.inline_count);
            if count < COMPACT_HEAD_PAIRS {
                if let Some(val_end) = start
                    .checked_add(name.len())
                    .and_then(|n| n.checked_add(value.len()))
                {
                    if val_end <= COMPACT_HEAD_BYTES {
                        let name_end = start + name.len();
                        for (dst, src) in self.inline_buf[start..name_end]
                            .iter_mut()
                            .zip(name.bytes())
                        {
                            *dst = src.to_ascii_lowercase();
                        }
                        self.inline_buf[name_end..val_end].copy_from_slice(value);
                        self.inline_pairs[count] = (name_end as u16, val_end as u16);
                        self.inline_len = val_end as u16;
                        self.inline_count = (count + 1) as u8;
                        return;
                    }
                }
            }
            let cur_len = usize::from(self.inline_len);
            let cur_count = usize::from(self.inline_count);
            let mut buf = SecureVec::with_capacity(
                cur_len
                    .saturating_add(name.len())
                    .saturating_add(value.len()),
            )
            .unwrap_or_default();
            buf.extend_from_slice(&self.inline_buf[..cur_len]);
            let mut pairs = Vec::with_capacity(cur_count + 1);
            for &(ne, ve) in &self.inline_pairs[..cur_count] {
                pairs.push((usize::from(ne), usize::from(ve)));
            }
            crate::codec::wire::stage::wipe_bytes(&mut self.inline_buf[..cur_len]);
            self.inline_len = 0;
            self.inline_count = 0;
            self.overflow = Some(Box::new(CompactHeadOverflow { buf, pairs }));
        }
        if let Some(boxed) = &mut self.overflow {
            let start = boxed.buf.len();
            boxed.buf.extend_from_slice(name.as_bytes());
            boxed.buf[start..].make_ascii_lowercase();
            let name_end = boxed.buf.len();
            boxed.buf.extend_from_slice(value);
            boxed.pairs.push((name_end, boxed.buf.len()));
        }
    }

    pub(crate) fn status(&self) -> u16 {
        self.status
    }

    pub(crate) fn for_each_pair<E>(
        &self,
        mut f: impl FnMut(&str, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if let Some(boxed) = &self.overflow {
            let mut start = 0usize;
            for &(name_end, val_end) in &boxed.pairs {
                let name = std::str::from_utf8(&boxed.buf[start..name_end]).unwrap_or("");
                f(name, &boxed.buf[name_end..val_end])?;
                start = val_end;
            }
            return Ok(());
        }
        let count = usize::from(self.inline_count);
        let mut start = 0usize;
        for &(name_end, val_end) in &self.inline_pairs[..count] {
            let name_end = usize::from(name_end);
            let val_end = usize::from(val_end);
            let name = std::str::from_utf8(&self.inline_buf[start..name_end]).unwrap_or("");
            f(name, &self.inline_buf[name_end..val_end])?;
            start = val_end;
        }
        Ok(())
    }

    fn into_head(self) -> Head {
        let status = self.status;
        let len = match &self.overflow {
            Some(boxed) => boxed.pairs.len(),
            None => usize::from(self.inline_count),
        };
        let mut fields = Vec::with_capacity(len);
        let _ = self.for_each_pair::<std::convert::Infallible>(|name, val| {
            fields.push((name.to_owned(), val.to_vec()));
            Ok(())
        });
        Head { status, fields }
    }
}

/// The overflow buffer wipes itself.
impl Drop for CompactHead {
    fn drop(&mut self) {
        let len = usize::from(self.inline_len);
        if len > 0 {
            crate::codec::wire::stage::wipe_bytes(&mut self.inline_buf[..len]);
            self.inline_len = 0;
        }
    }
}

/// Response head handed to `plane.rs`: either a compact inline head (zero heap allocations for the
/// common head of a same-dialect relay) or an owned [`Head`].
pub(crate) enum PlaneHead {
    Owned(Head),
    Compact(CompactHead),
}

impl PlaneHead {
    /// The head as a [`Piece`] carries it; a compact one is set aside in `compact` instead.
    fn onto_piece(self, compact: &mut Option<CompactHead>) -> Option<Head> {
        match self {
            Self::Owned(head) => Some(head),
            Self::Compact(head) => {
                *compact = Some(head);
                None
            }
        }
    }

    pub(crate) fn status(&self) -> u16 {
        match self {
            Self::Owned(h) => h.status,
            Self::Compact(h) => h.status(),
        }
    }

    pub(crate) fn for_each_pair<E>(
        &self,
        mut f: impl FnMut(&str, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::Owned(h) => {
                for (name, val) in &h.fields {
                    f(name.as_str(), val.as_slice())?;
                }
                Ok(())
            }
            Self::Compact(h) => h.for_each_pair(f),
        }
    }

    pub(crate) fn into_fields(self) -> Vec<(String, Vec<u8>)> {
        match self {
            Self::Owned(h) => h.fields,
            Self::Compact(h) => h.into_head().fields,
        }
    }
}

/// What the answer means for the walk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verdict {
    /// Not known yet.
    #[default]
    None,
    /// A success.
    Ok,
    /// A failure another member may not share: the walk may go on, and if it ends here the caller
    /// reads this piece's answer.
    Retry,
    /// The first deliverable bytes of the stream and its terminal fault share one callback.
    /// Commit the stream exactly as if the bytes arrived before the terminal callback.
    Committed,
    /// A failure no other member would change, or one after the caller's head: the caller reads
    /// this piece's answer.
    Hard,
}

/// What the far end's standing records for a failed answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// A far-end error, judged: its disposition and, unless it was the caller's own credential,
    /// its class.
    Judged {
        /// The disposition.
        disposition: Disposition,
        /// The class.
        class: Option<StatusClass>,
    },
    /// A success answer that failed after its head: a transient fault under this reason.
    Transient(&'static str),
}

/// The far end's cumulative reported units, by meter class.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Units {
    /// Explicit usage refusals carried to the live door.
    pub refused_counts: Vec<String>,
    /// Authoritative exact billed counts; None preserves legacy whole-unit producers.
    /// Shared, so the cumulative units every relayed piece carries are handed on without copying
    /// the map.
    pub exact_counts: Option<std::sync::Arc<BTreeMap<String, busbar_plugin_sdk::count::Count>>>,
    /// Inline plain whole-integer exact counts for the zero-alloc OpenAI fast path.
    pub(crate) fast_exact: Option<crate::codec::chat_handle::FastExactTokens>,
    /// Uncached input tokens.
    pub tokens_in: u64,
    /// Output tokens.
    pub tokens_out: u64,
    /// Input tokens read from the far end's cache.
    pub cache_read: u64,
    /// Input tokens written to the far end's cache.
    pub cache_write: u64,
    /// Every open class the answer counted beside its tokens, verbatim.
    pub open: BTreeMap<String, u64>,
    /// The token counts are stated even at zero (a far end that reported zero tokens).
    pub stated: bool,
}

impl Units {
    /// The units of a token usage: its four token tiers, and every open class it counted (a turn's
    /// billed searches) beside the open classes the answer's billing named.
    #[must_use]
    pub fn of(usage: Option<&TokenUsage>, open: BTreeMap<String, u64>) -> Self {
        Self::of_owned(usage.cloned(), open)
    }

    /// [`Self::of`] over a usage the caller hands over, not copied.
    #[must_use]
    fn of_owned(usage: Option<TokenUsage>, mut open: BTreeMap<String, u64>) -> Self {
        let mut u = usage.unwrap_or_default();
        if let Some(exact) = &mut u.exact_counts {
            // These are separately derived operation counts, not the legacy usage projections.
            for (class, amount) in &open {
                let count = busbar_plugin_sdk::count::Count::from_integer(i128::from(*amount))
                    .expect("u64 count fits Count");
                if count.fits_a_64_bit_column() {
                    exact.entry(class.clone()).or_insert(count);
                } else {
                    // TODO(cold): failure text naming the count; build it in the central cold module.
                    u.refused_counts
                        .push(format!("count {class} exceeds the store range"));
                }
            }
        }
        for (class, n) in u.open_units.into_iter().filter(|(_, n)| *n != 0) {
            open.entry(class).or_insert(n);
        }
        Units {
            exact_counts: u.exact_counts.map(std::sync::Arc::new),
            fast_exact: None,
            refused_counts: u.refused_counts,
            tokens_in: u.input,
            tokens_out: u.output,
            cache_read: u.cache_read.unwrap_or(0),
            cache_write: u.cache_creation.unwrap_or(0),
            open,
            stated: false,
        }
    }

    /// Build exact units inline without allocating `Arc<BTreeMap<String, Count>>`.
    #[must_use]
    pub(crate) fn of_fast(fast: crate::codec::chat_handle::FastExactTokens) -> Self {
        Units {
            refused_counts: Vec::new(),
            exact_counts: None,
            fast_exact: Some(fast),
            tokens_in: fast.input.unwrap_or(0),
            tokens_out: fast.output.unwrap_or(0),
            cache_read: fast.cache_read.unwrap_or(0),
            cache_write: 0,
            open: BTreeMap::new(),
            stated: false,
        }
    }

    /// Build units from a relay `End`, staying allocation-free when `fast_usage` is present and no
    /// open units need merging.
    #[must_use]
    fn of_end(
        fast_usage: Option<crate::codec::chat_handle::FastExactTokens>,
        usage: Option<TokenUsage>,
        open: BTreeMap<String, u64>,
    ) -> Self {
        if let Some(fast) = fast_usage {
            if open.is_empty() && usage.is_none() {
                return Self::of_fast(fast);
            }
            return Self::of_owned(usage.or_else(|| Some(fast.into_token_usage())), open);
        }
        Self::of_owned(usage, open)
    }

    /// Whether exact billed counts are present (either inline or map-backed).
    #[must_use]
    pub(crate) fn has_exact(&self) -> bool {
        self.fast_exact.is_some() || self.exact_counts.is_some()
    }
}

/// Whether this piece can replace an earlier billable class that it no longer states.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsageUpdate {
    /// No change to classes omitted by this piece.
    #[default]
    Retain,
    /// A new accepted cumulative exact snapshot, authoritative for omissions.
    Snapshot,
    /// Terminal refund of the usage published for this response.
    Refund,
}

/// One piece of the caller's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Piece<'a> {
    /// The caller's head, on the first piece that carries anything for the caller.
    pub head: Option<Head>,
    /// The caller's bytes (the far end's own, borrowed, when relayed untouched).
    pub bytes: Cow<'a, [u8]>,
    /// The far end's cumulative reported units.
    pub units: Units,
    /// Whether previous classes can be cleared at the ABI boundary.
    pub usage_update: UsageUpdate,
    /// What the answer means for the walk.
    pub verdict: Verdict,
    /// What the far end's standing records, when the answer failed.
    pub fault: Option<Fault>,
    /// The caller's answer is complete.
    pub done: bool,
    /// Wire paths of a delivered TRANSLATE answer that did not cross to the caller's dialect, already
    /// warned: the door reports one `egress.control_unrepresentable` audit row per path
    /// (`<path> from <dialect>`). Empty on a same-dialect relay and on every end that delivers nothing.
    pub dropped: Vec<String>,
    /// The caller asked for a stream and the far end answered whole: the stream the caller reads
    /// was synthesised from that one body (busbar answers in the caller's dialect and mode). The door audits it; the units are the far end's real body's.
    pub synthesized: bool,
    /// Why the usage tap could not read a same-dialect whole body, on the end that read it: the
    /// door carries it out beside its units, and the kernel counts it.
    pub tap_fault: Option<UsageTapFault>,
    /// Why none of the answer's usage could be read, on the end that found it so (owner rule UNREADABLE
    /// USAGE): the units state no usage class for it, never an estimate, and the door marks the unit
    /// with this reason once.
    pub unread: Option<Unread>,
}

/// WHY A DELIVERED ANSWER'S USAGE COULD NOT BE READ (owner rule UNREADABLE USAGE: usage that cannot
/// be read is never estimated). The door states no usage class for such a unit (the request fee
/// stays), states one LEDGER_UNREAD record (INTERFACE-MOVE row 11: [`Unread::wire_reason`]) and warns
/// once per (dialect, reason). Every reason is a fixed word: no byte of the body ever reaches the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// The dialect's reader refused the body (`decode`).
    Decode,
    /// The body is not JSON (`bad_json`).
    BadJson,
    /// The caller's dialect is not one the tap reads (`unknown_protocol`).
    UnknownProtocol,
    /// The body ran past the usage tap's cap and no usage was readable in what it kept
    /// (`truncated`).
    Truncated,
    /// The body read, and carried no usage block (`absent`).
    Absent,
}

impl Unread {
    /// The fixed word the log names the reason by.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Unread::Decode => "decode",
            Unread::BadJson => "bad_json",
            Unread::UnknownProtocol => "unknown_protocol",
            Unread::Truncated => "truncated",
            Unread::Absent => "absent",
        }
    }

    /// The LEDGER_UNREAD reason byte (the wire set is closed): `LU_TRUNCATED` when the answer ran past
    /// the tap's cap before its usage could be read, `LU_UNREADABLE` for every other reason.
    #[must_use]
    pub const fn wire_reason(self) -> u8 {
        match self {
            Unread::Truncated => crate::ledger::LU_TRUNCATED,
            Unread::Decode | Unread::BadJson | Unread::UnknownProtocol | Unread::Absent => {
                crate::ledger::LU_UNREADABLE
            }
        }
    }
}

impl From<UsageTapFault> for Unread {
    fn from(fault: UsageTapFault) -> Self {
        match fault {
            UsageTapFault::Decode => Unread::Decode,
            UsageTapFault::BadJson => Unread::BadJson,
            UsageTapFault::UnknownProtocol => Unread::UnknownProtocol,
        }
    }
}

/// WHAT AN ANSWER THAT DELIVERED NOTHING STILL OWES: the far end finished (and bills) a generation the
/// caller cannot read, because it ran past the translation cap or does not translate. Its piece states no
/// units, for nothing was delivered; the door takes these beside it ([`Reply::take_owed`]) and states them
/// on the unit.
#[derive(Debug, Default)]
pub(crate) struct Owed {
    /// What the far end reported.
    pub(crate) units: Units,
    /// Why its usage could not be read, or not all of it.
    pub(crate) unread: Option<Unread>,
}

/// The usage reader of a body past the translation cap keeps at most this much of its front, and of each
/// billing member (or the cap itself, when smaller): a usage block is far smaller.
const OVER_CAP_METER_BYTES: usize = 64 * 1024;

enum State {
    Error {
        status: u16,
        head: Vec<(Vec<u8>, Vec<u8>)>,
        body: SecureVec,
        /// The invoke envelope's error body re-stated in the carried dialect, written when judged.
        restated: Vec<u8>,
    },
    Whole {
        /// The native Gemini caller is already reading whitespace under an array response head.
        committed_array: bool,
        status: u16,
        body: SecureVec,
        /// The far end's head, kept for a same-dialect answer to relay (empty across dialects).
        head: Vec<(Vec<u8>, Vec<u8>)>,
    },
    /// A whole answer past the translation cap. Nothing of it is kept or delivered; the rest of the
    /// transfer is read only for the usage it reports, which sits at the end of the body.
    OverCap {
        committed_array: bool,
        /// `None` when the far end's dialect reads no usage off this operation's answer.
        meter: Option<Box<relay::Relay>>,
    },
    GeminiArrayProbe {
        committed_array: bool,
        status: u16,
        leading: Vec<u8>,
        head: Vec<(Vec<u8>, Vec<u8>)>,
    },
    FastSameDialect {
        head: CompactHead,
        op: &'static dyn crate::codec::cells::OperationHandler,
    },
    Relay {
        relay: Box<relay::Relay>,
        /// The caller's head until it is sent: compact on a same-dialect relay.
        head: Option<PlaneHead>,
        units: Units,
        /// Once the reply has refunded, later usage frames cannot make it payable again.
        refunded: bool,
    },
    Done,
}

/// ONE ATTEMPT'S ANSWER.
pub struct Reply {
    state: State,
    /// A streamed answer over the invoke envelope, re-framed into its carried dialect's events
    /// before it is read ([`invoke::Transcoder`]).
    invoke: Option<invoke::Transcoder>,
    /// OUTPUT-GATE: what this answer keeps for core's output gate (RQ_OUTPUT), set by [`Reply::keep_output`].
    output: Output,
    /// What an answer that delivered nothing still owes, until the door takes it.
    owed: Option<Box<Owed>>,
    /// The head of the piece just read, when it is a compact one: [`Reply::feed`] and
    /// [`Reply::feed_for_plane`] take it before they hand the piece on.
    compact: Option<CompactHead>,
}

/// The OUTPUT document an answer keeps: nothing unless its unit asked (RQ_OUTPUT), so every other unit
/// builds nothing.
#[derive(Debug, Default)]
enum Output {
    /// No output gate screens this unit.
    #[default]
    Off,
    /// An output gate screens this unit; the answer has not been read whole yet.
    Wanted,
    /// The answer's document ([`output::document`]), until the plane states it with END.
    Stated(SecureVec),
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shape = match &self.state {
            State::Error { .. } => "error",
            State::Whole { .. } => "whole",
            State::OverCap { .. } => "over cap",
            State::GeminiArrayProbe { .. } => "gemini array probe",
            State::FastSameDialect { .. } => "fast same-dialect",
            State::Relay { .. } => "relay",
            State::Done => "done",
        };
        f.debug_struct("Reply").field("shape", &shape).finish()
    }
}

fn json_array(ctx: &ReplyCtx<'_>) -> bool {
    ctx.arrived
        .path_model
        .as_ref()
        .is_some_and(|p| p.json_array)
}

/// A WHOLE answer, rendered here in full (a translated answer, a judged failure, a refusal): its head
/// states its length, so the caller is sent it under that length; a relayed answer states none and is sent as it is relayed.
fn answered<'a>(r: Rendered, units: Units, verdict: Verdict, fault: Option<Fault>) -> Piece<'a> {
    let mut fields = r.fields;
    remove_content_length(&mut fields);
    fields.push((
        "content-length".to_string(),
        r.body.len().to_string().into_bytes(),
    ));
    Piece {
        head: Some(Head {
            status: r.status,
            fields,
        }),
        bytes: Cow::Owned(r.body),
        units,
        usage_update: UsageUpdate::Retain,
        verdict,
        fault,
        done: true,
        dropped: Vec::new(),
        synthesized: false,
        tap_fault: None,
        unread: None,
    }
}

fn remove_content_length(fields: &mut Vec<(String, Vec<u8>)>) {
    fields.retain(|(name, _)| !name.eq_ignore_ascii_case("content-length"));
}

fn json_padding(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(bytes.len())
}

fn prepend_bytes(mut prefix: Vec<u8>, bytes: &[u8]) -> Cow<'_, [u8]> {
    if prefix.is_empty() {
        Cow::Borrowed(bytes)
    } else {
        prefix.extend_from_slice(bytes);
        Cow::Owned(prefix)
    }
}

/// Once whitespace reached the caller, the HTTP status is fixed. A successful whole has
/// already become an array; any terminal failure becomes its single Gemini error element.
fn after_array_head(mut piece: Piece<'_>, committed: bool) -> Piece<'_> {
    if committed {
        piece.head = None;
        if !piece.synthesized {
            let mut body = Vec::with_capacity(piece.bytes.len().saturating_add(2));
            body.push(b'[');
            body.extend_from_slice(&piece.bytes);
            body.push(b']');
            wipe_owned(&mut piece.bytes);
            piece.bytes = Cow::Owned(body);
            piece.verdict = Verdict::Committed;
        }
    }
    piece
}

/// The transient reason a far end's reported generation failure is recorded under.
pub(crate) const FAILED_GENERATION: &str = "upstream-generation-failed";

/// The transient reason a stream the far end cut after its first byte is recorded under, when it
/// ends on the generic in-band failure bytes (no terminal error was relayed before the cut).
pub(crate) const MID_STREAM: &str = "mid-stream";

fn pending<'a>() -> Piece<'a> {
    Piece::default()
}

impl Reply {
    /// OPEN the answer on the far end's `status` and head.
    #[must_use]
    pub fn new(
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        status: u16,
        head: HeadFields<'_>,
    ) -> Self {
        if !(200..300).contains(&status) {
            return Reply {
                state: State::Error {
                    status,
                    head: head.iter().map(|(n, v)| (n.to_vec(), v.to_vec())).collect(),
                    body: SecureVec::new(),
                    restated: Vec::new(),
                },
                invoke: None,
                output: Output::Off,
                owed: None,
                compact: None,
            };
        }
        let far_ct = wire::head_value(head, "content-type");

        let invoke_stream = ctx.lane.invoke
            && far_ct.and_then(wire::head_text).is_some_and(|ct| {
                crate::codec::ir::media_type_essence(ct).eq_ignore_ascii_case(invoke::EVENTSTREAM)
            });
        let far_ct = if invoke_stream {
            Some(crate::codec::protocol::TEXT_EVENT_STREAM.as_bytes())
        } else {
            far_ct
        };
        let far_is_stream = far_ct
            .and_then(wire::head_text)
            .is_some_and(wire::is_stream_content_type);
        let ingress = ctx.arrived.dialect;
        let egress = ctx.lane.dialect;
        let Some(op) = super::handler_of(ctx.arrived) else {
            return Reply {
                state: State::Whole {
                    committed_array: false,
                    status,
                    body: SecureVec::new(),
                    head: Vec::new(),
                },
                invoke: None,
                output: Output::Off,
                owed: None,
                compact: None,
            };
        };

        if !far_is_stream
            && ingress == crate::codec::proto_codec::PROTO_GEMINI
            && egress == ingress
            && ctx.intent.wants_stream
            && json_array(ctx)
            && ctx.arrived.operation == crate::sdk::operation::OpVerb::CHAT
        {
            return Reply {
                state: State::GeminiArrayProbe {
                    committed_array: false,
                    status,
                    leading: Vec::new(),
                    head: head.iter().map(|(n, v)| (n.to_vec(), v.to_vec())).collect(),
                },
                invoke: None,
                output: Output::Off,
                owed: None,
                compact: None,
            };
        }

        if relay::takes_whole(ingress, egress, far_is_stream, ctx.intent.wants_stream) {
            return Reply {
                state: State::Whole {
                    committed_array: false,
                    status,
                    body: SecureVec::new(),
                    head: if ingress == egress {
                        head.iter().map(|(n, v)| (n.to_vec(), v.to_vec())).collect()
                    } else {
                        Vec::new()
                    },
                },
                invoke: None,
                output: Output::Off,
                owed: None,
                compact: None,
            };
        }
        if !invoke_stream
            && !far_is_stream
            && ingress == egress
            && !json_array(ctx)
            && op.taps_usage()
        {
            let rid = failure::request_id_pair(host, ingress, head);
            let head =
                CompactHead::from_same_dialect(ingress, status, far_ct, rid, head, far_is_stream);
            return Reply {
                state: State::FastSameDialect { head, op },
                invoke: None,
                output: Output::Off,
                owed: None,
                compact: None,
            };
        }
        let framing = relay::content_type(ingress, egress, far_is_stream, json_array(ctx));
        let content_type = match framing {
            relay::ContentType::Json => Some(crate::codec::protocol::APPLICATION_JSON.as_bytes()),
            relay::ContentType::Ingress(ct) => Some(ct.as_bytes()),
            relay::ContentType::Far => far_ct,
        };
        let rid = failure::request_id_pair(host, ingress, head);
        let mut relay = relay::Relay::new_for_operation(
            relay::RelayCtx {
                ingress,
                egress,
                far_is_stream,
                json_array: json_array(ctx),
                client_include_usage: ctx.intent.client_include_usage,
                // SR5: a same-dialect relay re-emits the far end's bytes; only a writer that echoes
                // request members into frames it writes itself (Responses) reads the caller's tree.
                request: if ingress != egress || ingress == crate::codec::registry::PROTO_RESPONSES
                {
                    ctx.arrived.doc()
                } else {
                    None
                },
                handler: op,
                meter: true,
                translate_cap: ctx.translate_cap,
                reported_model: if ingress == egress {
                    ""
                } else {
                    &ctx.arrived.model
                },
            },
            ctx.arrived.operation,
        );
        if let Some(id) = rid.as_ref().and_then(|(_, v)| std::str::from_utf8(v).ok()) {
            relay.set_stream_request_id(id);
        }
        relay.defer_nonstream();
        let caller_head = if ingress == egress {
            PlaneHead::Compact(CompactHead::from_same_dialect(
                ingress,
                status,
                content_type,
                rid,
                head,
                far_is_stream,
            ))
        } else {
            let mut fields = Vec::with_capacity(4);
            if let Some(ct) = content_type {
                fields.push(("content-type".to_string(), ct.to_vec()));
            }
            if matches!(framing, relay::ContentType::Ingress(_)) {
                fields.extend(wire::stream_headers(ingress));
            }
            if let Some((name, val)) = rid {
                fields.push((name.to_owned(), val.into_owned()));
            }
            PlaneHead::Owned(Head { status, fields })
        };
        Reply {
            state: State::Relay {
                relay: Box::new(relay),
                head: Some(caller_head),
                units: Units::default(),
                refunded: false,
            },
            invoke: invoke_stream.then(invoke::Transcoder::new),
            output: Output::Off,
            owed: None,
            compact: None,
        }
    }

    /// FEED one far-end piece for the plane door, returning a [`PlaneHead`]: every same-dialect relay
    /// emits its headers without allocating `Vec<(String, Vec<u8>)>`, and a single-chunk non-stream
    /// one allocates no `Box<relay::Relay>` either.
    pub(crate) fn feed_for_plane<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        bytes: &'a [u8],
        last: bool,
        at: At,
    ) -> (Option<PlaneHead>, Piece<'a>) {
        if self.invoke.is_none()
            && last
            && bytes.len() <= ctx.translate_cap
            && matches!(self.state, State::FastSameDialect { .. })
        {
            let State::FastSameDialect { head, op } =
                std::mem::replace(&mut self.state, State::Done)
            else {
                unreachable!("checked FastSameDialect")
            };
            let mut piece = self.finish_fast_same_dialect(host, ctx, op, None, bytes);
            super::cache::enforce_usage(ctx, &mut piece);
            speech_characters(ctx, &mut piece);
            return (Some(PlaneHead::Compact(head)), piece);
        }
        let mut piece = self.feed_compact(host, ctx, bytes, last, at);
        let owned = piece.head.take().map(PlaneHead::Owned);
        let head = self.compact.take().map(PlaneHead::Compact).or(owned);
        (head, piece)
    }

    fn finish_fast_same_dialect<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        op: &'static dyn crate::codec::cells::OperationHandler,
        head: Option<Head>,
        bytes: &'a [u8],
    ) -> Piece<'a> {
        let keeps_output = matches!(self.output, Output::Wanted);
        let (fed, end) = relay::inspect_single_whole(
            host,
            ctx.arrived.dialect,
            op,
            ctx.arrived.operation,
            ctx.translate_cap,
            keeps_output,
            bytes,
        );
        let out: Cow<'a, [u8]> = match fed {
            relay::Fed::Bytes(b) => b,
            relay::Fed::Nothing => Cow::Borrowed(&[]),
        };
        if let Some(document) = end.output {
            self.output = Output::Stated(SecureVec::from(document));
        }
        let fault = end
            .generation_failed
            .then_some(Fault::Transient(FAILED_GENERATION));
        let units = Units::of_end(end.fast_usage, end.usage, end.open_units);
        let usage_update = if units.has_exact() {
            UsageUpdate::Snapshot
        } else {
            UsageUpdate::Retain
        };
        Piece {
            head,
            bytes: out,
            units,
            usage_update,
            verdict: if fault.is_some() {
                Verdict::Hard
            } else {
                Verdict::Ok
            },
            fault,
            done: true,
            dropped: end.dropped,
            synthesized: false,
            tap_fault: end.tap_fault,
            unread: end.unread,
        }
    }

    fn promote_fast_to_relay(&mut self, ctx: &ReplyCtx<'_>) {
        let State::FastSameDialect { head, op } = std::mem::replace(&mut self.state, State::Done)
        else {
            return;
        };
        let ingress = ctx.arrived.dialect;
        let mut relay = relay::Relay::new_for_operation(
            relay::RelayCtx {
                ingress,
                egress: ingress,
                far_is_stream: false,
                json_array: false,
                client_include_usage: ctx.intent.client_include_usage,
                request: if ingress == crate::codec::registry::PROTO_RESPONSES {
                    ctx.arrived.doc()
                } else {
                    None
                },
                handler: op,
                meter: true,
                translate_cap: ctx.translate_cap,
                reported_model: "",
            },
            ctx.arrived.operation,
        );
        relay.defer_nonstream();
        if matches!(self.output, Output::Wanted) {
            relay.keep_output();
        }
        self.state = State::Relay {
            relay: Box::new(relay),
            head: Some(PlaneHead::Compact(head)),
            units: Units::default(),
            refunded: false,
        };
    }

    /// FEED one far-end piece; `last` says no piece follows.
    pub fn feed<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        bytes: &'a [u8],
        last: bool,
        at: At,
    ) -> Piece<'a> {
        let mut piece = self.feed_compact(host, ctx, bytes, last, at);
        if let Some(head) = self.compact.take() {
            piece.head = Some(head.into_head());
        }
        piece
    }

    /// [`Self::feed`], a same-dialect head left in [`Self::compact`] instead of on the piece.
    fn feed_compact<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        bytes: &'a [u8],
        last: bool,
        at: At,
    ) -> Piece<'a> {
        let Some(transcoder) = self.invoke.as_mut() else {
            let mut piece = self.read(host, ctx, bytes, last, at);
            super::cache::enforce_usage(ctx, &mut piece);
            speech_characters(ctx, &mut piece);
            return piece;
        };
        let framed = transcoder.feed(bytes, last);
        if transcoder.truncated_at_eof() && matches!(self.state, State::Relay { head: Some(_), .. })
        {
            self.state = State::Done;
            return incomplete_invoke(host, ctx, "stream-terminal-error");
        }
        if framed.is_empty() && !last {
            transcoder.reuse(framed);
            return pending();
        }
        let piece = {
            let mut p = self.read(host, ctx, &framed, last, at);
            super::cache::enforce_usage(ctx, &mut p);
            Piece {
                head: p.head,
                bytes: Cow::Owned(p.bytes.into_owned()),
                units: p.units,
                usage_update: p.usage_update,
                verdict: p.verdict,
                fault: p.fault,
                done: p.done,
                dropped: p.dropped,
                synthesized: p.synthesized,
                tap_fault: p.tap_fault,
                unread: p.unread,
            }
        };
        if let Some(transcoder) = self.invoke.as_mut() {
            transcoder.reuse(framed);
        }
        piece
    }

    /// READ one piece in the answer's own framing.
    fn read<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        bytes: &'a [u8],
        last: bool,
        at: At,
    ) -> Piece<'a> {
        match &mut self.state {
            State::Done => pending(),
            State::Error { body, .. } => {
                // Keep the upstream status and normal error judgment, even when its diagnostic
                // body exceeds the buffer budget. Continue draining without retaining the tail.
                let keep = bytes
                    .len()
                    .min(ctx.translate_cap.saturating_sub(body.len()));
                body.extend_from_slice(&bytes[..keep]);
                if last {
                    self.judge(host, ctx)
                } else {
                    pending()
                }
            }
            State::GeminiArrayProbe { .. } => self.gemini_front(host, ctx, bytes, last, at),
            State::Whole {
                status,
                body,
                head,
                committed_array,
            } => {
                let committed = *committed_array;
                if bytes.len() > ctx.translate_cap.saturating_sub(body.len()) {
                    let mut meter = over_cap_meter(ctx);
                    if let Some(meter) = meter.as_deref_mut() {
                        meter_over_cap(host, meter, body);
                    }
                    // Drops (and wipes) what was held of the body.
                    self.state = State::OverCap {
                        committed_array: committed,
                        meter,
                    };
                    return self.read(host, ctx, bytes, last, at);
                }
                // An answer that came in one piece is read where it lies; only one in parts is gathered.
                let in_one_piece = last && body.is_empty();
                if !in_one_piece {
                    body.extend_from_slice(bytes);
                }
                if !last {
                    return pending();
                }
                let (status, held, head) = (*status, std::mem::take(body), std::mem::take(head));
                let body: &[u8] = if in_one_piece { bytes } else { &held };
                self.state = State::Done;
                let far_head: Vec<(&[u8], &[u8])> = head
                    .iter()
                    .map(|(n, v)| (n.as_slice(), v.as_slice()))
                    .collect();
                let keeps_output = matches!(self.output, Output::Wanted);
                let (piece, output, owed) =
                    whole_piece(host, ctx, status, body, &far_head, at, keeps_output);
                if let Some(document) = output {
                    self.output = Output::Stated(SecureVec::from(document));
                }
                if let Some(owed) = owed {
                    self.owe(ctx, owed);
                }
                after_array_head(piece, committed)
            }
            State::OverCap {
                committed_array,
                meter,
            } => {
                if let Some(meter) = meter.as_deref_mut() {
                    meter_over_cap(host, meter, bytes);
                }
                if !last {
                    return pending();
                }
                let (committed, meter) = (*committed_array, meter.take());
                self.state = State::Done;
                self.owe(ctx, over_cap_owed(host, ctx, meter, true));
                over_cap_piece(host, ctx, committed)
            }
            State::FastSameDialect { .. } => {
                if last && bytes.len() <= ctx.translate_cap {
                    let State::FastSameDialect { head, op } =
                        std::mem::replace(&mut self.state, State::Done)
                    else {
                        unreachable!("checked FastSameDialect")
                    };
                    return self.finish_fast_same_dialect(
                        host,
                        ctx,
                        op,
                        Some(head.into_head()),
                        bytes,
                    );
                }
                self.promote_fast_to_relay(ctx);
                self.read(host, ctx, bytes, last, at)
            }
            State::Relay {
                relay,
                head,
                units,
                refunded,
            } => {
                if !last {
                    // The feed's second answer (the usage tap's copy ran past its cap) is the relay's own
                    // flag: its end reads it and names the reason `truncated` when nothing was readable.
                    let (fed, _) = relay.feed(host, bytes);
                    let out: Cow<'a, [u8]> = match fed {
                        relay::Fed::Bytes(b) => b,
                        relay::Fed::Nothing => Cow::Borrowed(&[]),
                    };
                    let head = if !relay.defers_head() {
                        head.take()
                    } else {
                        None
                    };
                    let newly_refunded = !*refunded && relay.provider_refunds_usage();
                    *refunded |= newly_refunded;
                    let mut usage_update = UsageUpdate::Retain;
                    if newly_refunded {
                        *units = Units::default();
                        usage_update = UsageUpdate::Refund;
                    } else if !*refunded {
                        if let Some(u) = relay.streamed_usage_update(host) {
                            *units = Units::of_owned(Some(u), BTreeMap::new());
                            if units.exact_counts.is_some() {
                                usage_update = UsageUpdate::Snapshot;
                            }
                        }
                    }
                    let mut reported = units.clone();
                    relay.append_array_refusals(&mut reported.refused_counts);
                    return Piece {
                        verdict: if head.is_some() {
                            Verdict::Ok
                        } else {
                            Verdict::None
                        },
                        head: head.and_then(|head| head.onto_piece(&mut self.compact)),
                        bytes: out,
                        units: reported,
                        usage_update,
                        fault: None,
                        done: false,
                        dropped: Vec::new(),
                        synthesized: false,
                        tap_fault: None,
                        unread: None,
                    };
                }
                let (fed, mut end) = relay.feed_end(host, bytes);
                let mut out: Cow<'a, [u8]> = match fed {
                    relay::Fed::Bytes(b) => b,
                    relay::Fed::Nothing => Cow::Borrowed(&[]),
                };
                let head = head.take();
                let newly_refunded = !*refunded && relay.provider_refunds_usage();
                *refunded |= newly_refunded;
                let failed_generation = relay.failed_generation();
                if let Some(document) = end.output {
                    self.output = Output::Stated(SecureVec::from(document));
                }
                if !end.bytes.is_empty() {
                    if out.is_empty() {
                        out = Cow::Owned(end.bytes);
                    } else {
                        extend_wiped(out.to_mut(), &end.bytes);
                        wipe_vec(&mut end.bytes);
                    }
                }
                let fault = end.stream_fault.map(Fault::Transient).or_else(|| {
                    end.generation_failed
                        .then_some(Fault::Transient(FAILED_GENERATION))
                });

                // A local translation abort or an interrupted native array can still have
                // complete, independently measured work.
                let interrupted = relay::interrupted(end.stream_fault);
                let bills =
                    !*refunded && (end.stream_fault.is_none() || failed_generation || interrupted);
                let mut units = if bills {
                    Units::of_end(end.fast_usage, end.usage, end.open_units)
                } else {
                    Units::default()
                };
                let usage_update = if !bills {
                    UsageUpdate::Refund
                } else if units.has_exact() {
                    // Incurred work can remain payable on a local translation abort.
                    // Its accepted exact evidence is still the cumulative snapshot.
                    UsageUpdate::Snapshot
                } else {
                    UsageUpdate::Retain
                };
                relay.append_array_refusals(&mut units.refused_counts);
                // A provider failed generation is delivered in-band and keeps its measured work.
                // Core must see that stream even when the first body callback also ends it.
                let commit_stream = head.is_some()
                    && !out.is_empty()
                    && (relay.native_gemini_array() || (failed_generation && bills));
                self.state = State::Done;
                Piece {
                    head: head.and_then(|head| head.onto_piece(&mut self.compact)),
                    bytes: out,
                    units,
                    usage_update,
                    verdict: if fault.is_some() && commit_stream {
                        Verdict::Committed
                    } else if fault.is_some() {
                        Verdict::Hard
                    } else {
                        Verdict::Ok
                    },
                    fault,
                    done: true,
                    dropped: end.dropped,
                    synthesized: false,
                    tap_fault: end.tap_fault,
                    // Only an answer that bills carries the mark: a failed stream states no units at all.
                    unread: if bills { end.unread } else { None },
                }
            }
        }
    }

    /// A boundary at which the plugin can write a borrowed padding slice directly to core.
    /// Release any small saved prefix first, then forward arbitrarily large padding and
    /// a potentially transformed object separately. At most three subpieces are needed.
    pub(crate) fn gemini_padding_split(
        &self,
        bytes: &[u8],
        cap: usize,
        last: bool,
    ) -> Option<usize> {
        let State::GeminiArrayProbe {
            committed_array,
            leading,
            ..
        } = &self.state
        else {
            return None;
        };
        let pad = json_padding(bytes);
        let room = cap.saturating_sub(leading.len());
        let split = if !*committed_array && !leading.is_empty() && pad > room {
            room + 1
        } else if *committed_array || pad > room {
            pad
        } else if !leading.is_empty() && bytes.get(pad) == Some(&b'[') {
            pad + 1
        } else {
            return None;
        };
        // A final padding-only callback needs an empty EOF subpiece to write its error
        // element without copying an arbitrary caller-provided slice to append that error.
        (split != 0 && (split < bytes.len() || (last && pad == bytes.len()))).then_some(split)
    }

    /// Leading JSON whitespace is valid before either representation. Once it exceeds the
    /// cap, forward it under a length-free JSON head and keep looking for the first token.
    /// The preserved prefix then consumes no space in the bounded whole-object decoder.
    fn gemini_front<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        bytes: &'a [u8],
        last: bool,
        at: At,
    ) -> Piece<'a> {
        let State::GeminiArrayProbe {
            status,
            leading,
            head,
            committed_array,
        } = &mut self.state
        else {
            unreachable!("the Gemini framing probe owns this callback")
        };
        let status = *status;
        let pad = json_padding(bytes);
        let token = bytes.get(pad).copied();
        let committed = *committed_array || pad > ctx.translate_cap.saturating_sub(leading.len());
        if !committed && token.is_none() && !last {
            leading.extend_from_slice(bytes);
            return pending();
        }
        let first_head = (committed && !*committed_array).then(|| {
            let far: Vec<_> = head
                .iter()
                .map(|(n, v)| (n.as_slice(), v.as_slice()))
                .collect();
            let mut fields = vec![(
                "content-type".into(),
                crate::codec::protocol::APPLICATION_JSON.as_bytes().to_vec(),
            )];
            fields.extend(failure::request_id_field(host, ctx.arrived.dialect, &far));
            wire::relay_far_head(ctx.arrived.dialect, &mut fields, &far);
            // The representation may be wrapped or replaced by an in-band error. Keep
            // the provider's request id and other metadata, removing byte-specific headers.
            fields.retain(|(name, _)| {
                !matches!(
                    name.as_str(),
                    "content-length"
                        | "content-range"
                        | "content-encoding"
                        | "content-md5"
                        | "digest"
                        | "content-digest"
                        | "repr-digest"
                        | "etag"
                        | "transfer-encoding"
                        | "trailer"
                )
            });
            Head { status, fields }
        });
        let mut held = std::mem::take(leading);
        if committed && token.is_none() && !last {
            *committed_array = true;
            return Piece {
                head: first_head,
                bytes: prepend_bytes(held, bytes),
                verdict: Verdict::Ok,
                ..Piece::default()
            };
        }
        let far_head = std::mem::take(head);
        // Native arrays keep their original bytes and live metering. Only the object path
        // performs synthesis; it can still fail before any object bytes reach the caller.
        let mut result = if token == Some(b'[') {
            let far: Vec<_> = far_head
                .iter()
                .map(|(n, v)| (n.as_slice(), v.as_slice()))
                .collect();
            let passthrough = ReplyCtx {
                intent: StreamIntent {
                    wants_stream: false,
                    ..ctx.intent
                },
                ..*ctx
            };
            let mut native = Self::new(host, &passthrough, status, &far);
            if let State::Relay { relay, head, .. } = &mut native.state {
                if wire::head_value(&far, "content-type")
                    .and_then(wire::head_text)
                    .is_some_and(|ct| {
                        crate::codec::ir::media_type_essence(ct)
                            .eq_ignore_ascii_case(crate::codec::protocol::APPLICATION_JSON)
                    })
                {
                    relay.probe_native_gemini_array();
                }
                if committed {
                    *head = None;
                }
            }
            if !committed && !held.is_empty() {
                let prefix = native.read(host, &passthrough, &held, false, at);
                debug_assert!(prefix.head.is_none() && prefix.bytes.is_empty());
                held.clear();
            }
            self.state = native.state;
            // Pass this callback's whitespace directly to the native relay. A large already
            // framed array or padding-only chunk need not be copied to strip and rejoin it.
            let mut piece = self.read(host, ctx, bytes, last, at);
            if !held.is_empty() {
                held.extend_from_slice(&piece.bytes);
                wipe_owned(&mut piece.bytes);
                piece.bytes = Cow::Owned(held);
            }
            piece
        } else if !committed {
            self.state = State::Whole {
                status,
                body: SecureVec::from(held),
                head: far_head,
                committed_array: false,
            };
            return self.read(host, ctx, bytes, last, at);
        } else {
            let mut piece = if token == Some(b'{') {
                self.state = State::Whole {
                    status,
                    body: SecureVec::new(),
                    head: Vec::new(),
                    committed_array: true,
                };
                self.read(host, ctx, &bytes[pad..], last, at)
            } else {
                self.state = State::Done;
                self.owe(
                    ctx,
                    Owed {
                        units: Units::default(),
                        unread: Some(Unread::Decode),
                    },
                );
                // No valid element began. Return the same dialect error as the bounded
                // decoder would for a malformed whole body without forwarding malformed bytes.
                after_array_head(
                    answered(
                        whole::internal(host, ctx.arrived.dialect, 500),
                        Units::default(),
                        Verdict::Hard,
                        Some(Fault::Transient("untranslatable-2xx")),
                    ),
                    true,
                )
            };
            if !held.is_empty() || pad != 0 {
                if piece.bytes.is_empty() {
                    piece.bytes = prepend_bytes(held, &bytes[..pad]);
                } else {
                    held.extend_from_slice(&bytes[..pad]);
                    held.extend_from_slice(&piece.bytes);
                    wipe_owned(&mut piece.bytes);
                    piece.bytes = Cow::Owned(held);
                }
            }
            piece
        };
        if first_head.is_some() {
            result.head = first_head;
            result.verdict = if result.fault.is_some()
                || matches!(result.verdict, Verdict::Hard | Verdict::Committed)
            {
                Verdict::Committed
            } else {
                Verdict::Ok
            };
        }
        result
    }

    /// The piece fed next reads its [`At`]: only the last piece of an answer taken whole (its
    /// creation stamp and elapsed milliseconds).
    #[must_use]
    pub fn takes_time(&self, last: bool) -> bool {
        last && matches!(
            self.state,
            State::Whole { .. } | State::GeminiArrayProbe { .. }
        )
    }

    /// OUTPUT-GATE: an output gate screens this unit (core set RQ_OUTPUT): keep the answer's OUTPUT
    /// document, built from its IR when it is read whole or relayed. Called once, before the first piece.
    pub fn keep_output(&mut self) {
        self.output = Output::Wanted;
        if let State::Relay { relay, .. } = &mut self.state {
            relay.keep_output();
        }
    }

    /// OUTPUT-GATE: the answer's OUTPUT document, once, for the plane to state with the to-client END.
    /// `None` when no output gate screens the unit, or the answer stated none (a stream, an operation
    /// with no models IR): core's gate then refuses it (fail closed). The caller wipes what it is handed.
    pub fn take_output(&mut self) -> Option<Vec<u8>> {
        match std::mem::take(&mut self.output) {
            Output::Stated(document) => Some(document.into_vec()),
            _ => None,
        }
    }

    /// What an answer that delivered nothing still owes, once, for the door to state with the piece that
    /// ended it. `None` for every answer whose own piece states its units.
    pub(crate) fn take_owed(&mut self) -> Option<Box<Owed>> {
        self.owed.take()
    }

    /// Keep `owed` for the door, under the lane's accounting contract as any piece's units are.
    fn owe(&mut self, ctx: &ReplyCtx<'_>, owed: Owed) {
        let mut piece = Piece {
            units: owed.units,
            ..pending()
        };
        super::cache::enforce_usage(ctx, &mut piece);
        self.owed = Some(Box::new(Owed {
            units: piece.units,
            unread: owed.unread,
        }));
    }

    /// THE CALLER IS GONE (`P_CLIENT_GONE`): settle what this answer owes and write nothing for anyone.
    /// The piece carries units, how they replace the earlier ones and why usage went unread; its head and
    /// bytes are always empty. The reply is done after it: every later piece of it is pending.
    ///
    /// An answer whose own end is already in hand (its stream's terminal, a complete whole body) settles
    /// exactly as if the transfer had ended there. Any other success answer settles what was read of it and
    /// is `Truncated`: its final report never came. A failed answer owes nothing.
    pub(crate) fn client_gone(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
    ) -> Piece<'static> {
        let complete = match &self.state {
            State::Relay { relay, .. } => relay.answer_complete(),
            State::Whole { body, .. } => crate::codec::wire::scan::valid_span(body).is_some(),
            State::Error { .. }
            | State::OverCap { .. }
            | State::GeminiArrayProbe { .. }
            | State::FastSameDialect { .. }
            | State::Done => false,
        };
        let mut piece = if complete {
            // What the re-framer still holds follows the answer's own end: it reports nothing.
            self.invoke = None;
            self.feed(host, ctx, &[], true, At::default())
        } else {
            self.settle_interrupted(host, ctx)
        };
        self.output = Output::Off;
        // A complete answer that does not translate: its piece states nothing, and it is owed.
        if let Some(owed) = self.owed.take() {
            piece.units = owed.units;
            piece.unread = owed.unread;
        }
        piece.head = None;
        wipe_owned(&mut piece.bytes);
        piece.bytes = Cow::Borrowed(&[]);
        piece
    }

    /// [`Self::client_gone`] for an answer that had not reached its own end.
    fn settle_interrupted(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
    ) -> Piece<'static> {
        let (mut relay, refunded) = match std::mem::replace(&mut self.state, State::Done) {
            State::Done | State::Error { .. } => return pending(),
            State::OverCap { meter, .. } => {
                let owed = over_cap_owed(host, ctx, meter, false);
                let mut piece = Piece {
                    units: owed.units,
                    unread: owed.unread,
                    ..pending()
                };
                super::cache::enforce_usage(ctx, &mut piece);
                return piece;
            }
            // A success answer none of whose usage was read yet.
            State::Whole { .. }
            | State::GeminiArrayProbe { .. }
            | State::FastSameDialect { .. } => {
                return Piece {
                    unread: Some(Unread::Truncated),
                    ..pending()
                };
            }
            State::Relay {
                relay, refunded, ..
            } => (relay, refunded),
        };
        let mut cut = relay.cut(host, true);
        if let Some(bytes) = &mut cut.bytes {
            wipe_vec(bytes);
        }
        let refund = refunded || cut.refund_usage;
        let mut piece = Piece::default();
        if refund {
            piece.usage_update = UsageUpdate::Refund;
        } else {
            piece.units = Units::of_owned(cut.usage, cut.open_units);
            piece.unread = cut.unread;
        }
        relay.append_array_refusals(&mut piece.units.refused_counts);
        super::cache::enforce_usage(ctx, &mut piece);
        if !refund && !relay.is_stream() {
            // A speech answer relayed as bare audio is metered by the request, not by its bytes: the
            // characters are owed in full however much of the audio was relayed, and nothing is unread.
            piece.verdict = Verdict::Ok;
            piece.done = true;
            let counted = !piece.units.open.is_empty();
            speech_characters(ctx, &mut piece);
            if !counted && !piece.units.open.is_empty() {
                piece.unread = None;
            }
            piece.verdict = Verdict::None;
            piece.done = false;
        }
        piece
    }

    /// CUT the answer: the far end's transfer failed (`transport`) or the kernel's ceiling for it
    /// expired, before its last piece.
    pub fn cut(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
        transport: bool,
    ) -> Piece<'static> {
        if matches!(self.state, State::Relay { head: Some(_), .. })
            && self
                .invoke
                .as_ref()
                .is_some_and(invoke::Transcoder::has_pending_frame)
        {
            self.state = State::Done;
            return incomplete_invoke(host, ctx, "pre-first-byte-transport");
        }
        if matches!(&self.state, State::Relay { relay, .. } if relay.responses_source_ended()) {
            // An accepted Responses terminal is enough to finalize the relay and settle usage.
            // Only whole replies consume At.
            return self.feed(host, ctx, &[], true, At::default());
        }

        if matches!(self.state, State::FastSameDialect { .. }) {
            self.promote_fast_to_relay(ctx);
        }
        let mut piece = match std::mem::replace(&mut self.state, State::Done) {
            State::Done | State::FastSameDialect { .. } => pending(),
            state @ State::Error { .. } => {
                self.state = state;
                self.judge(host, ctx)
            }
            // Our cap had already refused the answer; the cut only ends what its usage is read from.
            State::OverCap {
                committed_array,
                meter,
            } => {
                self.owe(ctx, over_cap_owed(host, ctx, meter, false));
                over_cap_piece(host, ctx, committed_array)
            }
            State::Whole {
                committed_array, ..
            }
            | State::GeminiArrayProbe {
                committed_array, ..
            } => {
                let w = whole::cut(host, ctx.arrived.dialect);
                after_array_head(
                    answered(
                        w.answer,
                        Units::default(),
                        Verdict::Hard,
                        Some(Fault::Transient("transport")),
                    ),
                    committed_array,
                )
            }
            State::Relay {
                mut relay,
                head,
                refunded,
                ..
            } => {
                let mut cut = relay.cut(host, transport);
                let refund = refunded || cut.refund_usage;
                // A cut that bills and read none of its usage carries LU_TRUNCATED; a refund bills nothing.
                let unread = if refund { None } else { cut.unread };
                let (units, usage_update) = if refund {
                    (Units::default(), UsageUpdate::Refund)
                } else {
                    (
                        Units::of_owned(cut.usage, cut.open_units),
                        UsageUpdate::Retain,
                    )
                };
                let fault = Some(Fault::Transient(cut.reason));
                let ended = if head.is_some() {
                    // Nothing has reached the caller: it reads the failure, never the far end's success
                    // head over the part of its body that came.
                    if let Some(held) = &mut cut.bytes {
                        wipe_vec(held);
                    }
                    let w = whole::cut(host, ctx.arrived.dialect);
                    answered(w.answer, units, Verdict::Hard, fault)
                } else {
                    Piece {
                        bytes: Cow::Owned(cut.bytes.unwrap_or_default()),
                        units,
                        verdict: Verdict::Hard,
                        fault,
                        done: true,
                        ..pending()
                    }
                };
                Piece {
                    usage_update,
                    unread,
                    ..ended
                }
            }
        };
        super::cache::enforce_usage(ctx, &mut piece);
        piece
    }

    fn judge<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ctx: &ReplyCtx<'_>,
    ) -> Piece<'a> {
        let State::Error {
            status,
            head,
            body,
            mut restated,
        } = std::mem::replace(&mut self.state, State::Done)
        else {
            return pending();
        };
        let pairs: Vec<(&[u8], &[u8])> = head
            .iter()
            .map(|(n, v)| (n.as_slice(), v.as_slice()))
            .collect();

        let body = if ctx.lane.invoke && invoke::restate_error(&pairs, &body, &mut restated) {
            SecureVec::from(restated)
        } else {
            wipe_vec(&mut restated);
            body
        };
        let far = failure::FarError {
            status,
            head: &pairs,
            body: &body,
        };
        let j = failure::judge(
            host,
            ctx.arrived.dialect,
            ctx.lane.dialect,
            ctx.arrived.operation,
            &ctx.lane.error_map,
            ctx.caller_owned,
            &far,
        );
        let verdict = match j.disposition {
            Disposition::ClientFault => Verdict::Hard,
            Disposition::HardDown
                if j.signal.as_ref().map(|s| s.class) == Some(StatusClass::Auth) =>
            {
                Verdict::Hard
            }
            Disposition::HardDown | Disposition::TransientUpstream | Disposition::ContextLength => {
                Verdict::Retry
            }
        };
        answered(
            j.answer,
            Units::default(),
            verdict,
            Some(Fault::Judged {
                disposition: j.disposition,
                class: j.signal.map(|s| s.class),
            }),
        )
    }
}

fn incomplete_invoke<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    ctx: &ReplyCtx<'_>,
    reason: &'static str,
) -> Piece<'a> {
    answered(
        whole::cut(host, ctx.arrived.dialect).answer,
        Units::default(),
        Verdict::Hard,
        Some(Fault::Transient(reason)),
    )
}

/// THE SPEECH REQUEST-SEAM METER (v1.5.5 `SpeechReq` billing, `Billing::Characters`): a speech answer
/// delivered whole and counting nothing itself (tts-1 answers bare audio) bills the characters of the
/// caller's `input`, read from the arrival by its own dialect's speech reader. An answer that counts
/// its own units (a token-metered voice) keeps them; a failed or unfinished answer bills nothing here.
fn speech_characters(ctx: &ReplyCtx<'_>, piece: &mut Piece<'_>) {
    use crate::sdk::operation::OpVerb;
    let u = &piece.units;
    let counted = u.tokens_in != 0
        || u.tokens_out != 0
        || u.cache_read != 0
        || u.cache_write != 0
        || !u.open.is_empty()
        || u.fast_exact.is_some_and(|f| !f.is_empty())
        || u.exact_counts.as_ref().is_some_and(|e| !e.is_empty());
    if ctx.arrived.operation != OpVerb::SPEECH
        || !piece.done
        || piece.verdict != Verdict::Ok
        || piece.fault.is_some()
        || counted
    {
        return;
    }
    let Some(request) = super::decl(ctx.arrived.dialect)
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(OpVerb::SPEECH))
        .and_then(|h| {
            h.read_request(&ctx.arrived.body, &ctx.arrived.content_type)
                .ok()
        })
    else {
        return;
    };
    let open = wire::open_units_of(&request.billing());
    if !open.is_empty() {
        piece.units.exact_counts = None;
        piece.units.fast_exact = None;
        piece.units.open = open;
    }
}

/// The caller's 500 for a whole answer past the translation cap: our limit, no fault of the far end.
fn over_cap_piece<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    ctx: &ReplyCtx<'_>,
    committed_array: bool,
) -> Piece<'a> {
    let w = whole::over_cap(host, ctx.arrived.dialect);
    after_array_head(
        answered(w.answer, Units::default(), Verdict::Hard, None),
        committed_array,
    )
}

/// The reader of the usage a body past the translation cap reports: the far end's own dialect's relay,
/// which reads a body of any length in bounded memory. Its bytes go to no one.
fn over_cap_meter(ctx: &ReplyCtx<'_>) -> Option<Box<relay::Relay>> {
    let (egress, operation) = (ctx.lane.dialect, ctx.arrived.operation);
    let handler = whole::handler(egress, operation).filter(|h| h.taps_usage())?;
    Some(Box::new(relay::Relay::new_for_operation(
        relay::RelayCtx {
            ingress: egress,
            egress,
            far_is_stream: false,
            json_array: false,
            client_include_usage: false,
            request: None,
            handler,
            meter: true,
            translate_cap: ctx.translate_cap.min(OVER_CAP_METER_BYTES),
            reported_model: "",
        },
        operation,
    )))
}

/// Read `bytes` of a body past the translation cap for its usage alone.
fn meter_over_cap(
    host: &dyn crate::codec::cells::CodecHost,
    meter: &mut relay::Relay,
    bytes: &[u8],
) {
    if let (relay::Fed::Bytes(mut relayed), _) = meter.feed(host, bytes) {
        wipe_owned(&mut relayed);
    }
}

/// What an answer past the translation cap owes: the usage its body reported, else `Truncated`, never a
/// silent zero. `ended` says the far end's transfer reached its end.
fn over_cap_owed(
    host: &dyn crate::codec::cells::CodecHost,
    ctx: &ReplyCtx<'_>,
    meter: Option<Box<relay::Relay>>,
    ended: bool,
) -> Owed {
    let (units, unread) = match meter {
        None => (Units::default(), Some(Unread::Truncated)),
        Some(mut meter) if ended || meter.answer_complete() => {
            let mut end = meter.end(host);
            wipe_vec(&mut end.bytes);
            (Units::of_owned(end.usage, end.open_units), end.unread)
        }
        Some(mut meter) => {
            let mut cut = meter.cut(host, true);
            if let Some(bytes) = &mut cut.bytes {
                wipe_vec(bytes);
            }
            (Units::of_owned(cut.usage, cut.open_units), cut.unread)
        }
    };
    // A speech answer that counts nothing itself is metered by the request: its characters are owed in
    // full, and nothing is unread.
    let mut piece = Piece {
        units,
        unread,
        verdict: Verdict::Ok,
        done: true,
        ..pending()
    };
    let counted = !piece.units.open.is_empty();
    speech_characters(ctx, &mut piece);
    if !counted && !piece.units.open.is_empty() {
        piece.unread = None;
    }
    Owed {
        units: piece.units,
        unread: piece.unread,
    }
}

/// What a finished answer the caller's dialect could not be written from owes: the usage its dialect's
/// reader read or recovered; else the usage block the body itself reports; else `Decode`, never a silent
/// zero. A body that repeats a member name states no one usage, and none is picked for it.
fn untranslated_owed(ctx: &ReplyCtx<'_>, w: &whole::Whole, body: &[u8]) -> Owed {
    use busbar_plugin_sdk::billing::Billing;

    let units = if w.usage.is_some() {
        Units::of(
            wire::token_usage_of(&w.usage).as_ref(),
            wire::open_units_of(&w.usage),
        )
    } else {
        let reported = crate::codec::json::validate_unique_json(body)
            .is_ok()
            .then(|| wire::reported_usage(ctx.lane.dialect, body))
            .flatten();
        Units::of_owned(reported, BTreeMap::new())
    };
    // Usage billed by the request itself (`Flat`) has no count to read; any other that reads none is unread.
    let counts = units.tokens_in != 0
        || units.tokens_out != 0
        || units.cache_read != 0
        || units.cache_write != 0
        || !units.open.is_empty()
        || units.exact_counts.as_ref().is_some_and(|e| !e.is_empty());
    let unread =
        (!counts && matches!(w.usage, None | Some(Billing::Tokens(_)))).then_some(Unread::Decode);
    Owed { units, unread }
}

fn whole_piece<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    ctx: &ReplyCtx<'_>,
    status: u16,
    body: &[u8],
    far_head: HeadFields<'_>,
    at: At,
    keeps_output: bool,
) -> (Piece<'a>, Option<Vec<u8>>, Option<Owed>) {
    let multipart_echo = (ctx.arrived.operation == crate::sdk::operation::OpVerb::TRANSCRIPTION)
        .then(|| {
            super::multipart::multipart_field(
                &ctx.arrived.content_type,
                &ctx.arrived.body,
                "response_format",
            )
        })
        .flatten()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .map(|format| {
            let mut echo = br#"{"response_format":"#.to_vec();
            crate::codec::wire::put_str(&mut echo, format.trim());
            echo.push(b'}');
            crate::codec::proto_codec::DocBuf::new(echo)
        });
    let mut w = whole::translate(
        host,
        &whole::WholeCtx {
            ingress: ctx.arrived.dialect,
            egress: ctx.lane.dialect,
            operation: ctx.arrived.operation,
            model: if ctx.arrived.dialect == ctx.lane.dialect {
                ""
            } else {
                &ctx.arrived.model
            },
            wants_stream: ctx.intent.wants_stream,
            json_array: json_array(ctx),
            request: ctx.arrived.doc().or_else(|| {
                multipart_echo
                    .as_ref()
                    .and_then(crate::codec::proto_codec::DocBuf::doc)
            }),
            now_s: at.now_s,
            elapsed_ms: at.elapsed_ms,
            translate_cap: ctx.translate_cap,
            keeps_output,
        },
        status,
        body,
    );

    let native_id = wire::ingress_relayed_response_header_names(ctx.arrived.dialect)
        .first()
        .and_then(|name| wire::head_value(far_head, name))
        .and_then(wire::head_text);
    if native_id.is_some() {
        if let Some((name, value)) = failure::request_id_field(host, ctx.arrived.dialect, far_head)
        {
            w.answer
                .fields
                .retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
            w.answer.fields.push((name, value));
        }
    }

    wire::relay_far_head(ctx.arrived.dialect, &mut w.answer.fields, far_head);
    // An answer that does not translate delivers nothing, so its piece states no units. The far end
    // finished (and bills) the generation all the same: what it reported is owed beside the piece.
    let owed =
        (w.end == whole::WholeEnd::NotTranslatable).then(|| untranslated_owed(ctx, &w, body));
    let units = if w.end == whole::WholeEnd::NotTranslatable {
        Units::default()
    } else {
        Units::of(
            wire::token_usage_of(&w.usage).as_ref(),
            wire::open_units_of(&w.usage),
        )
    };
    let dropped = match w.end {
        whole::WholeEnd::Delivered => std::mem::take(&mut w.dropped),
        _ => Vec::new(),
    };
    let (verdict, fault) = match w.end {
        whole::WholeEnd::Delivered => (Verdict::Ok, None),
        whole::WholeEnd::FailedGeneration => {
            (Verdict::Hard, Some(Fault::Transient(FAILED_GENERATION)))
        }
        whole::WholeEnd::NotTranslatable => {
            (Verdict::Hard, Some(Fault::Transient("untranslatable-2xx")))
        }
        whole::WholeEnd::Cut => (Verdict::Hard, Some(Fault::Transient("transport"))),
        whole::WholeEnd::IngressUnsupported | whole::WholeEnd::OverCap => (Verdict::Hard, None),
    };
    let synthesized = w.end == whole::WholeEnd::Delivered && w.synthesized;
    // OUTPUT-GATE: only a delivered answer states its output; any other end is the caller's failure.
    let output = match w.end {
        whole::WholeEnd::Delivered => w.output.take(),
        _ => None,
    };
    let piece = Piece {
        dropped,
        synthesized,
        ..answered(w.answer, units, verdict, fault)
    };
    (piece, output, owed)
}
