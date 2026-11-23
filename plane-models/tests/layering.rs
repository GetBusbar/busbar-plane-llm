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

struct Layer<'a> {
    file: PathBuf,
    dialects: &'a BTreeSet<String>,
    owner: Option<String>,
    violations: &'a mut BTreeSet<String>,
}

impl Layer<'_> {
    fn dependency(&mut self, name: &str) {
        if self.dialects.contains(name) && self.owner.as_deref() != Some(name) {
            self.violations
                .insert(format!("{} reaches dialect {name}", self.file.display()));
        }
    }

    fn import(&mut self, tree: &UseTree) {
        match tree {
            UseTree::Path(p) => {
                self.dependency(&p.ident.to_string());
                self.import(&p.tree);
            }
            UseTree::Name(n) => self.dependency(&n.ident.to_string()),
            UseTree::Rename(r) => self.dependency(&r.ident.to_string()),
            UseTree::Group(g) => g.items.iter().for_each(|i| self.import(i)),
            UseTree::Glob(_) => {}
        }
    }

    // syn leaves macro bodies opaque. Inspect qualified names there too (including $crate paths).
    fn macro_paths(&mut self, tokens: TokenStream) {
        let mut iter = tokens.into_iter().peekable();
        while let Some(token) = iter.next() {
            match token {
                TokenTree::Group(g) => self.macro_paths(g.stream()),
                TokenTree::Ident(id) if matches!(iter.peek(), Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == proc_macro2::Spacing::Joint) =>
                {
                    self.dependency(&id.to_string());
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Layer<'_> {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !test_only(&item.attrs) {
            self.import(&item.tree);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        for segment in path
            .segments
            .iter()
            .take(path.segments.len().saturating_sub(1))
        {
            self.dependency(&segment.ident.to_string());
        }
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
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
        inspect(&file, self.dialects, self.violations);
    }
}

fn inspect(file: &Path, dialects: &BTreeSet<String>, violations: &mut BTreeSet<String>) {
    let source = fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let ast = syn::parse_file(&source).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let owner = file
        .components()
        .filter_map(|p| p.as_os_str().to_str())
        .find(|p| dialects.contains(*p))
        .map(str::to_owned);
    let mut layer = Layer {
        file: file.to_owned(),
        dialects,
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

#[test]
fn only_the_registry_depends_on_concrete_dialects() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let dialects = fs::read_dir(src.join("codec"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|e| e.path().join("map.gen.rs").is_file())
        .map(|e| e.file_name().into_string().unwrap())
        .collect::<BTreeSet<_>>();
    assert!(!dialects.is_empty());
    let mut violations = BTreeSet::new();
    inspect(&src.join("lib.rs"), &dialects, &mut violations);
    assert!(
        violations.is_empty(),
        "{}",
        violations.into_iter().collect::<Vec<_>>().join("\n")
    );
}
