// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Follow production Rust modules, including generated mapping rows. Test fixtures may use any
//! dialect to exercise a translation. Only the registry may wire concrete dialects together.

use proc_macro2::{TokenStream, TokenTree};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};
use syn::{Attribute, ItemMod, UseTree};

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|id| id == "test")
    })
}

struct Rules {
    src: PathBuf,
    dialects: BTreeSet<String>,
    wire_names: BTreeSet<String>,
}

struct Layer<'a> {
    file: PathBuf,
    rules: &'a Rules,
    core: bool,
    owner: Option<String>,
    violations: &'a mut BTreeSet<String>,
}

impl Layer<'_> {
    fn dependency(&mut self, name: &str) {
        if (self.rules.dialects.contains(name) && self.owner.as_deref() != Some(name))
            || (self.owner.is_some()
                && matches!(name, "registry" | "DIALECTS" | "DECLS" | "decl_of"))
        {
            self.violations
                .insert(format!("{} imports {name}", self.file.display()));
        }
    }

    fn crate_child(&mut self, name: &str) {
        if !self.core && !matches!(name, "codec" | "sdk" | "self") {
            self.violations.insert(format!(
                "{} imports plane core module {name}",
                self.file.display()
            ));
        }
    }

    fn literal(&mut self, literal: &syn::LitStr) {
        if self.core && self.rules.wire_names.contains(&literal.value()) {
            self.violations.insert(format!(
                "{} names dialect {}",
                self.file.display(),
                literal.value()
            ));
        }
    }

    fn import(&mut self, tree: &UseTree, at_crate: bool) {
        if at_crate {
            match tree {
                UseTree::Path(p) => self.crate_child(&p.ident.to_string()),
                UseTree::Name(n) => self.crate_child(&n.ident.to_string()),
                UseTree::Rename(r) => self.crate_child(&r.ident.to_string()),
                _ => {}
            }
        }
        match tree {
            UseTree::Path(p) => {
                self.dependency(&p.ident.to_string());
                self.import(&p.tree, p.ident == "crate");
            }
            UseTree::Name(n) => self.dependency(&n.ident.to_string()),
            UseTree::Rename(r) => self.dependency(&r.ident.to_string()),
            UseTree::Group(g) => g.items.iter().for_each(|i| self.import(i, at_crate)),
            UseTree::Glob(_) => {}
        }
    }

    // syn leaves macro bodies opaque. Inspect qualified names there too (including $crate paths).
    fn macro_paths(&mut self, tokens: TokenStream) {
        let mut iter = tokens.into_iter().peekable();
        while let Some(token) = iter.next() {
            match token {
                TokenTree::Literal(lit) if self.core => {
                    if let Ok(text) =
                        syn::parse2::<syn::LitStr>(TokenStream::from(TokenTree::Literal(lit)))
                    {
                        self.literal(&text);
                    }
                }
                TokenTree::Group(g) => self.macro_paths(g.stream()),
                TokenTree::Ident(id) if matches!(iter.peek(), Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == proc_macro2::Spacing::Joint) =>
                {
                    self.dependency(&id.to_string());
                    if id == "crate" {
                        // Past the two colons: the crate child, as `visit_path` reads it.
                        if let Some(TokenTree::Ident(child)) = iter.clone().nth(2) {
                            self.crate_child(&child.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Layer<'_> {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !test_only(&item.attrs) {
            self.import(&item.tree, false);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut segments = path.segments.iter();
        if segments.next().is_some_and(|s| s.ident == "crate") {
            if let Some(child) = segments.next() {
                self.crate_child(&child.ident.to_string());
            }
        }
        for segment in path
            .segments
            .iter()
            .take(path.segments.len().saturating_sub(1))
        {
            self.dependency(&segment.ident.to_string());
        }
        visit::visit_path(self, path);
    }

    fn visit_lit_str(&mut self, literal: &'ast syn::LitStr) {
        self.literal(literal);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_item_fn(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if !test_only(&item.attrs) {
            visit::visit_item_macro(self, item);
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac.path.is_ident("include") {
            let path = mac
                .parse_body::<syn::LitStr>()
                .expect("Rust source include path");
            inspect(
                &self.file.parent().unwrap().join(path.value()),
                self.rules,
                self.violations,
            );
            return;
        }
        self.visit_path(&mac.path);
        self.macro_paths(mac.tokens.clone());
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if test_only(&item.attrs) {
            return;
        }
        if let Some((_, items)) = &item.content {
            for i in items {
                self.visit_item(i);
            }
            return;
        }
        let parent = self.file.parent().unwrap();
        let name = item.ident.to_string();
        let file = if let Some(attr) = item.attrs.iter().find(|a| a.path().is_ident("path")) {
            let syn::Meta::NameValue(value) = &attr.meta else {
                panic!("module path")
            };
            let syn::Expr::Lit(lit) = &value.value else {
                panic!("module path literal")
            };
            let syn::Lit::Str(path) = &lit.lit else {
                panic!("module path string")
            };
            parent.join(path.value())
        } else {
            let stem = self.file.file_stem().unwrap();
            let dir = if stem == "lib" || stem == "mod" {
                parent.to_owned()
            } else {
                parent.join(stem)
            };
            let flat = dir.join(format!("{name}.rs"));
            if flat.is_file() {
                flat
            } else {
                dir.join(&name).join("mod.rs")
            }
        };
        inspect(&file, self.rules, self.violations);
    }
}

fn inspect(file: &Path, rules: &Rules, violations: &mut BTreeSet<String>) {
    let source = fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let ast = syn::parse_file(&source).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let relative = file.strip_prefix(&rules.src).unwrap();
    let owner = relative
        .components()
        .filter_map(|p| p.as_os_str().to_str())
        .find(|p| rules.dialects.contains(*p))
        .map(str::to_owned);
    let mut layer = Layer {
        file: file.to_owned(),
        rules,
        core: !relative.starts_with("codec") && !relative.starts_with("sdk"),
        owner,
        violations,
    };
    if file.ends_with("codec/registry.rs") {
        // Its entries are the sole wiring site. Still follow the modules it declares.
        for item in &ast.items {
            if let syn::Item::Mod(m) = item {
                layer.visit_item_mod(m);
            }
        }
    } else {
        layer.visit_file(&ast);
    }
}

fn file_stems(dir: &Path, suffix: &str) -> BTreeSet<String> {
    let names: BTreeSet<_> = fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_suffix(suffix)
                .map(str::to_owned)
        })
        .collect();
    assert!(
        !names.is_empty(),
        "missing {suffix} inventory in {}",
        dir.display()
    );
    names
}

/// What the walk records for `source` as a codec module no dialect owns.
fn codec_violations(source: &str) -> BTreeSet<String> {
    let rules = Rules {
        src: PathBuf::from("src"),
        dialects: BTreeSet::new(),
        wire_names: BTreeSet::new(),
    };
    let ast = syn::parse_file(source).expect("the source parses");
    let mut violations = BTreeSet::new();
    let mut layer = Layer {
        file: PathBuf::from("src/codec/probe.rs"),
        rules: &rules,
        core: false,
        owner: None,
        violations: &mut violations,
    };
    layer.visit_file(&ast);
    violations
}

#[test]
fn a_codec_module_reaching_the_plane_core_is_flagged() {
    let found = codec_violations("fn f() { let _ = crate::exchange::x(); }");
    assert!(!found.is_empty(), "a plain path into the plane core");
}

/// The same path inside a macro body is the same dependency.
#[test]
fn a_codec_macro_body_reaching_the_plane_core_is_flagged() {
    let found = codec_violations("fn f() { let _ = vec![crate::exchange::x()]; }");
    assert!(!found.is_empty(), "a macro body hides a plane core path");
}

#[test]
fn only_the_registry_depends_on_concrete_dialects() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let root = src.parent().unwrap();
    let mut dialects = file_stems(&root.join("dialects"), ".toml");
    let mut wire_names = file_stems(&root.join("tests/fixtures/wire-locks"), ".wire.json");
    // Ingress-only codecs have no provider mapping tables or upstream wire locks.
    for (module, word) in [
        ("ag_ui", "ag-ui"),
        ("ui_message_stream", "ui-message-stream"),
    ] {
        dialects.insert(module.into());
        wire_names.insert(word.into());
    }
    let rules = Rules {
        src,
        dialects,
        wire_names,
    };
    let mut violations = BTreeSet::new();
    inspect(&rules.src.join("lib.rs"), &rules, &mut violations);
    assert!(
        violations.is_empty(),
        "{}",
        violations.into_iter().collect::<Vec<_>>().join("\n")
    );
}
