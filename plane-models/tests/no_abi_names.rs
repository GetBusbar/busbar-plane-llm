// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! LR-185 abi-names, path-based (PM ruling: SDK-rooted wire paths only, never a plugin's own names): the plugin's
//! source reaches nothing of the SDK's wire. Every `busbar_plugin_sdk::` path and use tree (comments left out;
//! `tests` directories and `*tests.rs` files skipped) is read up to its end, and none may name a wire module
//! (`__wire`, `records`, `ffi`, `types`, `call`, `wire`, `bridge`, `host_side`, a kind's `tag`), a wire item (`Call`,
//! `RawOut`, `Status`, `HostFns`, `Host`, `ChainBytes`, `Reply`, `Out`, `Records`, `Writer`) or a legacy kind trait
//! (`Open`, `Plane`) outside `typed`.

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
        let src = code(&std::fs::read_to_string(&path).expect("a source file"));
        for (line, p) in paths(&src) {
            let typed = p.starts_with("busbar_plugin_sdk::typed");
            let bad = words(&p).find(|w| {
                MODULES.contains(w)
                    || (ITEMS.contains(w) && !(typed && matches!(*w, "Plane" | "Out")))
            });
            if let Some(w) = bad {
                found.push(format!("{}:{line}: `{p}` names `{w}`", path.display()));
            }
        }
    }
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
