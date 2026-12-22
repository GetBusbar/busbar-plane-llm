// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! LR-185 abi-names, path-based (PM ruling: SDK-rooted wire paths only, never a plugin's own names): the plugin's
//! source reaches nothing of the SDK's wire. Every `busbar_plugin_sdk::` path and use tree (comments left out;
//! `tests` directories and `*tests.rs` files skipped) is read up to its end, and none may name a wire module
//! (`__wire`, `records`, `ffi`, `types`, `call`, `wire`, `bridge`, `host_side`, a kind's `tag`), a wire item (`Call`,
//! `RawOut`, `Status`, `HostFns`, `Host`, `ChainBytes`, `Reply`, `Out`, `Records`, `Writer`) or a legacy kind trait
//! (`Open`, `Plane`) outside `typed`. The SDK's root may not be renamed (`busbar_plugin_sdk as ..`,
//! `busbar_plugin_sdk::{self as ..}`): a path spelled through another name would not be read.

const MODULES: &[&str] = &[
    "__wire",
    "records",
    "ffi",
    "types",
    "call",
    "wire",
    "bridge",
    "host_side",
    "tag",
];
const ITEMS: &[&str] = &[
    "Call",
    "RawOut",
    "Status",
    "HostFns",
    "Host",
    "ChainBytes",
    "Reply",
    "Out",
    "Records",
    "Writer",
    "Open",
    "Plane",
];

/// `src` with comments blanked (strings kept: a path never sits in one).
fn code(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let cut = line.find("//").unwrap_or(line.len());
        out.push_str(&line[..cut]);
        out.push('\n');
    }
    out
}

/// Each SDK path in `code`, from `busbar_plugin_sdk::` to the end of its path or use tree.
fn paths(code: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(start) = code[at..].find("busbar_plugin_sdk::") {
        let start = at + start;
        let mut depth = 0i32;
        let mut end = start;
        for (i, c) in code[start..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth > 0 => depth -= 1,
                c if depth == 0 && !(c.is_alphanumeric() || c == '_' || c == ':') => {
                    end = start + i;
                    break;
                }
                _ => {}
            }
            end = start + i + c.len_utf8();
        }
        let line = code[..start].matches('\n').count() + 1;
        found.push((line, code[start..end].to_owned()));
        at = end.max(start + 1);
    }
    found
}

fn words(path: &str) -> impl Iterator<Item = &str> {
    path.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
}

/// Whether the text after a name goes on ` as ..`, giving it another one.
fn renamed(rest: &str) -> bool {
    rest.starts_with(char::is_whitespace)
        && rest
            .trim_start()
            .strip_prefix("as")
            .is_some_and(|after| after.starts_with(char::is_whitespace))
}

/// Whether the use tree `path` renames the SDK's root itself (`busbar_plugin_sdk::{self as ..}`). A `self`
/// deeper in the tree renames a module, whose path is read like any other.
fn renames_root_self(path: &str) -> bool {
    let Some(tree) = path.strip_prefix("busbar_plugin_sdk::{") else {
        return false;
    };
    let mut depth = 0i32;
    tree.split_inclusive(['{', '}', ',']).any(|part| {
        let at_root = depth == 0;
        if part.ends_with('{') {
            depth += 1;
        } else if part.ends_with('}') {
            depth -= 1;
        }
        at_root && part.trim_start().strip_prefix("self").is_some_and(renamed)
    })
}

/// Each SDK path in the source text `src` that names the wire, and each rename of the SDK's root, with its line.
fn violations(src: &str) -> Vec<String> {
    const ROOT: &str = "busbar_plugin_sdk";
    let text = code(src);
    let mut found = Vec::new();
    for (at, _) in text.match_indices(ROOT) {
        if renamed(&text[at + ROOT.len()..]) {
            let line = text[..at].matches('\n').count() + 1;
            found.push(format!("{line}: `{ROOT}` is renamed"));
        }
    }
    for (line, p) in paths(&text) {
        if renames_root_self(&p) {
            found.push(format!("{line}: `{p}` renames the SDK's root"));
        }
        let typed = p.starts_with("busbar_plugin_sdk::typed");
        let bad = words(&p).find(|w| {
            MODULES.contains(w) || (ITEMS.contains(w) && !(typed && matches!(*w, "Plane" | "Out")))
        });
        if let Some(w) = bad {
            found.push(format!("{line}: `{p}` names `{w}`"));
        }
    }
    found
}

fn scan(dir: &std::path::Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("src is readable") {
        let path = entry.expect("an entry").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        if path.is_dir() {
            if name != "tests" {
                scan(&path, found);
            }
            continue;
        }
        if !name.ends_with(".rs") || name.ends_with("tests.rs") {
            continue;
        }
        for v in violations(&std::fs::read_to_string(&path).expect("a source file")) {
            found.push(format!("{}:{v}", path.display()));
        }
    }
}

#[test]
fn a_wire_path_spelled_from_the_sdk_root_is_flagged() {
    assert_eq!(
        violations("use busbar_plugin_sdk::records::tag;\n").len(),
        1
    );
    assert!(violations("use busbar_plugin_sdk::json::json;\n").is_empty());
}

/// Renaming the SDK's root hides every path spelled through the new name, so the rename itself is
/// what the gate must refuse.
#[test]
fn renaming_the_sdk_root_is_flagged() {
    let missed: Vec<&str> = [
        "use busbar_plugin_sdk as sdk;\nuse sdk::records::tag;\n",
        "extern crate busbar_plugin_sdk as sdk;\nuse sdk::records::tag;\n",
        "use busbar_plugin_sdk::{self as sdk};\nuse sdk::records::tag;\n",
    ]
    .into_iter()
    .filter(|src| violations(src).is_empty())
    .collect();
    assert!(
        missed.is_empty(),
        "an SDK root alias passes the gate unseen: {missed:?}"
    );
}

#[test]
fn the_source_names_no_sdk_wire_path() {
    let mut found = Vec::new();
    for krate in [
        env!("CARGO_MANIFEST_DIR"),
        concat!(env!("CARGO_MANIFEST_DIR"), "-plugin"),
    ] {
        scan(&std::path::Path::new(krate).join("src"), &mut found);
    }
    assert!(
        found.is_empty(),
        "the typed interface hides the wire:\n{}",
        found.join("\n")
    );
}
