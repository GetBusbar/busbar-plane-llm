// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The partial tool calls in a translated Chat stream. Native relay bypasses this state.

use std::{borrow::Cow, collections::BTreeMap, mem::size_of};

use super::{keys, MAX_OPEN_TOOLS, MAX_TOOL_INDEX};
use crate::codec::ir::{IrBlockMeta, IrDelta, IrStreamEvent};
use crate::codec::wire::{Json as _, Raw};

const INVALID_INDEX: &str = "OpenAI stream tool index must be an integer from 0 through 127";
const INVALID_FRAGMENT: &str = "OpenAI stream tool fragment has an invalid shape";
const CONFLICT: &str = "OpenAI stream tool call has conflicting identity";
const MISSING_NAME: &str = "OpenAI stream finished with an unnamed tool call";
const LIMIT: &str = "OpenAI stream tool call staging limit exceeded";

#[derive(Clone, Debug, Default)]
struct Call {
    id: Option<String>,
    name: Option<String>,
    index: Option<usize>,
    arguments: String,
}

#[derive(Clone, Debug)]
pub(crate) struct StreamTools {
    pub(crate) cap: usize,
    calls: BTreeMap<usize, Call>,
    // Wire indices identify calls, while first observation determines their output order.
    order: Vec<usize>,
    opened: usize,
    bytes: usize,
    scope: Option<u64>,
    pub(crate) failure: Option<&'static str>,
    pub(super) finished: bool,
}

impl Default for StreamTools {
    fn default() -> Self {
        Self {
            cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
            calls: BTreeMap::new(),
            order: Vec::new(),
            opened: 0,
            bytes: 0,
            scope: None,
            failure: None,
            finished: false,
        }
    }
}

pub(super) struct Fragment<'a> {
    pub(super) index: usize,
    id: Option<Cow<'a, str>>,
    name: Option<Cow<'a, str>>,
    pub(super) arguments: Option<Cow<'a, str>>,
}

impl<'a> Fragment<'a> {
    pub(super) fn read(part: Raw<'a>) -> Result<Self, &'static str> {
        let [index_val, id_val, func_val] = part.pick([keys::INDEX, keys::ID, keys::FUNCTION]);
        let index = index_val
            .and_then(Raw::as_u64)
            .filter(|&index| index <= MAX_TOOL_INDEX)
            .ok_or(INVALID_INDEX)? as usize;
        let function = func_val.filter(|value| !value.is_null());
        if function.is_some_and(|value| !value.is_object()) {
            return Err(INVALID_FRAGMENT);
        }
        let string = |value: Option<Raw<'a>>| match value {
            Some(value) if !value.is_null() => value.text().map(Some).ok_or(INVALID_FRAGMENT),
            _ => Ok(None),
        };
        let [name_val, args_val] =
            function.map_or([None, None], |f| f.pick([keys::NAME, keys::ARGUMENTS]));
        Ok(Self {
            index,
            id: string(id_val)?.filter(|value| !value.is_empty()),
            name: string(name_val)?.filter(|value| !value.is_empty()),
            arguments: string(args_val)?,
        })
    }
}

impl StreamTools {
    pub(super) fn observe_response_id(&mut self, response_id: Option<&str>) {
        if self.scope.is_none() {
            self.scope = response_id
                .filter(|id| !id.is_empty())
                .map(crate::codec::tool_call_id::stream_scope);
        }
    }

    pub(crate) fn discard(&mut self) {
        self.calls.clear();
        self.order = Vec::new();
        self.opened = 0;
        self.bytes = 0;
        self.finished = true;
    }

    pub(crate) fn fail(&mut self, detail: &'static str) {
        self.discard();
        self.failure.get_or_insert(detail);
    }

    pub(super) fn len(&self) -> usize {
        self.calls.len()
    }

    pub(super) fn observe(
        &mut self,
        fragment: &Fragment<'_>,
        legacy: bool,
    ) -> Result<(), &'static str> {
        if let Some(id) = fragment.id.as_deref() {
            if self
                .calls
                .iter()
                .any(|(&index, call)| index != fragment.index && call.id.as_deref() == Some(id))
            {
                return Err(CONFLICT);
            }
        }
        let tracked = self.calls.len() + usize::from(legacy);
        let call = match self.calls.entry(fragment.index) {
            std::collections::btree_map::Entry::Occupied(call) => call.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => {
                if tracked >= MAX_OPEN_TOOLS {
                    return Err(LIMIT);
                }
                charge(
                    &mut self.bytes,
                    self.cap,
                    size_of::<(usize, Call)>() + size_of::<usize>(),
                )?;
                self.order.try_reserve_exact(1).map_err(|_| LIMIT)?;
                self.order.push(fragment.index);
                slot.insert(Call::default())
            }
        };
        set_identity(
            &mut self.bytes,
            self.cap,
            &mut call.id,
            fragment.id.as_deref(),
        )?;
        set_identity(
            &mut self.bytes,
            self.cap,
            &mut call.name,
            fragment.name.as_deref(),
        )
    }

    pub(super) fn next_pending(&self) -> Option<usize> {
        self.order.get(self.opened).copied()
    }

    pub(super) fn next_ready(&self) -> Option<usize> {
        self.next_pending().filter(|key| {
            self.calls
                .get(key)
                .is_some_and(|call| call.id.is_some() && call.name.is_some())
        })
    }

    pub(super) fn push_arguments(
        &mut self,
        key: usize,
        args: &str,
        out: &mut Vec<IrStreamEvent>,
    ) -> Result<(), &'static str> {
        let call = self.calls.get_mut(&key).expect("observed tool call");
        if let Some(index) = call.index {
            emit_arguments(out, index, String::from(args));
            return Ok(());
        }
        let capacity = call.arguments.capacity();
        let length = call.arguments.len();
        let needed = length.checked_add(args.len()).ok_or(LIMIT)?;
        if needed > capacity {
            let available = self.cap.saturating_sub(self.bytes);
            let max = capacity.saturating_add(available);
            if needed > max {
                return Err(LIMIT);
            }
            let target = needed.max(capacity.saturating_mul(2)).min(max);
            call.arguments
                .try_reserve_exact(target - length)
                .map_err(|_| LIMIT)?;
            charge(
                &mut self.bytes,
                self.cap,
                call.arguments.capacity() - capacity,
            )?;
        }
        call.arguments.push_str(args);
        Ok(())
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.opened < self.order.len()
    }

    pub(super) fn validate_pending_names(&self) -> Result<(), &'static str> {
        if self.order[self.opened..]
            .iter()
            .any(|key| self.calls[key].name.is_none())
        {
            return Err(MISSING_NAME);
        }
        Ok(())
    }

    pub(super) fn wire_order(&self) -> impl Iterator<Item = usize> + '_ {
        self.order.iter().copied()
    }

    pub(super) fn open(&mut self, key: usize, index: usize, out: &mut Vec<IrStreamEvent>) {
        debug_assert_eq!(self.next_pending(), Some(key));
        self.opened += 1;
        let call = self.calls.get(&key).expect("observed tool call");
        let name = call.name.as_ref().expect("tool name before start");
        let id = call.id.clone().unwrap_or_else(|| {
            // The index separates generated IDs. A suffix also avoids a provider ID
            // equal to one of the generated candidates.
            (0..=self.calls.len())
                .map(|suffix| {
                    crate::codec::tool_call_id::stream_response(key, name, self.scope, suffix)
                })
                .find(|id| self.calls.values().all(|call| call.id.as_ref() != Some(id)))
                .expect("one candidate per possible collision, plus one")
        });
        let call = self.calls.get_mut(&key).expect("observed tool call");
        call.index = Some(index);
        out.push(IrStreamEvent::BlockStart {
            index,
            block: IrBlockMeta::ToolUse {
                id,
                name: call.name.clone().expect("tool name before start"),
            },
            refusal: false,
        });
        self.bytes -= call.arguments.capacity();
        let arguments = std::mem::take(&mut call.arguments);
        if !arguments.is_empty() {
            emit_arguments(out, index, arguments);
        }
    }
}

fn emit_arguments(out: &mut Vec<IrStreamEvent>, index: usize, arguments: String) {
    out.push(IrStreamEvent::BlockDelta {
        index,
        delta: IrDelta::InputJsonDelta(arguments),
    });
}

fn set_identity(
    bytes: &mut usize,
    cap: usize,
    stored: &mut Option<String>,
    new: Option<&str>,
) -> Result<(), &'static str> {
    let Some(new) = new else { return Ok(()) };
    if let Some(stored) = stored {
        return if stored.as_str() == new {
            Ok(())
        } else {
            Err(CONFLICT)
        };
    }
    charge(bytes, cap, new.len())?;
    *stored = Some(String::from(new));
    Ok(())
}

fn charge(bytes: &mut usize, cap: usize, extra: usize) -> Result<(), &'static str> {
    *bytes = bytes
        .checked_add(extra)
        .filter(|&total| total <= cap)
        .ok_or(LIMIT)?;
    Ok(())
}
