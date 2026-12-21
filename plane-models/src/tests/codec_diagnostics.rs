// SPDX-License-Identifier: Apache-2.0
//! Codec diagnostic events observed while a concrete codec operation runs on this thread.
use std::sync::{Arc, Mutex};

use crate::sdk::log::{with_test_hook, CapturedEvent, TestHook, LEVEL_DEBUG, LEVEL_WARN};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodecDiagnostic {
    pub message: String,
    pub path: Option<String>,
    pub diag: Option<String>,
    pub media_kind: Option<String>,
    // Keep field order and values: existing per-event equalities include more than these labels.
    pub fields: Vec<(String, String)>,
}

impl CodecDiagnostic {
    pub fn text(&self) -> String {
        let fields = self
            .fields
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!("{} {}", self.message, fields)
    }

    fn from_captured(event: &CapturedEvent) -> Self {
        let mut out = Self {
            message: event.message.clone(),
            ..Self::default()
        };
        for (name, value) in &event.fields {
            match name.as_str() {
                "path" => out.path = Some(value.clone()),
                "diag" => out.diag = Some(value.clone()),
                "media_kind" => out.media_kind = Some(value.clone()),
                _ => {}
            }
            out.fields.push((name.clone(), value.clone()));
        }
        out
    }
}

pub type DiagnosticEvents = Arc<Mutex<Vec<CodecDiagnostic>>>;

#[derive(Clone)]
pub struct CaptureHandle {
    max_level: u32,
    hook: TestHook,
}

pub fn with_default<T>(handle: &CaptureHandle, f: impl FnOnce() -> T) -> T {
    with_test_hook(handle.max_level, Arc::clone(&handle.hook), f)
}

pub fn warnings() -> (DiagnosticEvents, CaptureHandle) {
    diagnostics(LEVEL_WARN)
}

pub fn debug_diagnostics() -> (DiagnosticEvents, CaptureHandle) {
    diagnostics(LEVEL_DEBUG)
}

fn diagnostics(max_level: u32) -> (DiagnosticEvents, CaptureHandle) {
    let events = DiagnosticEvents::default();
    let sink = Arc::clone(&events);
    let hook: TestHook = Arc::new(move |event: &CapturedEvent| {
        sink.lock()
            .expect("codec diagnostics")
            .push(CodecDiagnostic::from_captured(event));
    });
    (events, CaptureHandle { max_level, hook })
}

pub fn diagnostic_texts(events: &DiagnosticEvents) -> Vec<String> {
    events
        .lock()
        .expect("codec diagnostics")
        .iter()
        .map(CodecDiagnostic::text)
        .collect()
}
