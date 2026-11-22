// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! PLANE-RENAME-NOUNS: this plane was renamed `llm` -> `models` (identity `busbar-plane-llm` ->
//! `busbar-plane-models`). A 1.6-dev `plugins:` row whose `module` names the old alias or the old
//! identity still loads: the image keeps both as `former_names` words beside its alias, and the
//! registry resolves every one of them to this image (the `"sqlite,busbar-store-sqlite-plugin"`
//! pattern of the plugin ABI). A word the plane never had is still refused.
//!
//! Driven through the SDK's safe test host. No `unsafe`.

use busbar_plugin_test::suites::harness::Harness;
use busbar_plugin_test::FakeNeeds;

/// A settings bag the plane opens as it is.
const BAG: &[u8] = br#"{"format":3,"discovery":{"codex":{"version":1,"profiles":[{"alias":"gemini","context_window":65536}]}}}"#;

fn harness() -> Harness {
    Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("former_names: the image was refused: {refusal:?}"))
}

#[test]
fn a_row_naming_the_alias_the_old_alias_or_the_old_identity_opens_this_plane() {
    let harness = harness();
    assert_eq!(harness.identity(), "busbar-plane-models");
    for module in ["busbar-plane-models", "models", "llm", "busbar-plane-llm"] {
        if let Err(error) = harness.open_spec(&harness.spec_for(module, "models", BAG)) {
            panic!("a plugins: row with module: {module} must open the models plane: {error:?}");
        }
    }
}

#[test]
fn a_word_the_plane_never_had_is_refused() {
    let harness = harness();
    assert!(
        harness
            .open_spec(&harness.spec_for("busbar-plane-models-never", "models", BAG))
            .is_err(),
        "only the identity and the former_names words resolve to this image"
    );
}

/// The section-key hazard of the rename: core keys a plane instance's section by the root term the
/// image states (`D_ROOT_TERM`), and falls back to the instance name only when that term is a core
/// section's key (busbar-kernel `config::recognizer::section_key`). An instance named `models`, the
/// plane's new alias, would then take core's own `models:` catalog. The image states `pools`, which is
/// no core key (ROOT-TERM-CUT), so its section is `pools:` whatever the instance is called, and no
/// word the plane answers to is its root term.
#[test]
fn the_section_is_keyed_by_pools_never_by_the_models_alias() {
    use busbar_plugin_abi::plane::tag::D_ROOT_TERM;
    let harness = harness();
    let described = harness
        .registry()
        .described(harness.identity())
        .expect("the admitted image has a describe");
    let terms: Vec<&str> = described
        .items
        .iter()
        .filter(|(tag, _)| *tag == D_ROOT_TERM)
        .map(|(_, bytes)| std::str::from_utf8(bytes).expect("a root term is text"))
        .collect();
    assert_eq!(terms, ["pools"], "the llm plane's one root term");
    for word in ["busbar-plane-models", "models", "llm", "busbar-plane-llm"] {
        assert_ne!(
            terms[0], word,
            "a name the plane answers to is never its section key"
        );
    }
}
