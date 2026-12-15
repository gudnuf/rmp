//! Reads the top-level fields of `pub struct AppState` from `crates/core/src/state.rs` (M1-SPEC 7.4).
//! Names drive the derived files; types are copied as written.

use crate::config::swift_field_name;
use crate::error::{CliError, Result};
use quote::ToTokens;
use serde::Serialize;
use std::path::Path;

/// Names that collide with `CoreStore`/`StateStore` members or the patch plumbing.
pub const RESERVED: &[&str] = &["state", "fault", "rev", "info", "value"];

/// Swift names of `StateStore` members. `@dynamicMemberLookup` is only used when no real member has the
/// name, so a field whose Swift name matches one of these would not compile (or read the wrong thing).
pub const RESERVED_SWIFT: &[&str] = &[
    "current",
    "registrar",
    "keys",
    "apply",
    "replace",
    "description",
];

const SWIFT_KEYWORDS: &[&str] = &[
    "associatedtype",
    "class",
    "deinit",
    "enum",
    "extension",
    "fileprivate",
    "func",
    "import",
    "init",
    "inout",
    "internal",
    "let",
    "open",
    "operator",
    "private",
    "protocol",
    "public",
    "rethrows",
    "static",
    "struct",
    "subscript",
    "typealias",
    "var",
    "break",
    "case",
    "continue",
    "default",
    "defer",
    "do",
    "else",
    "fallthrough",
    "for",
    "guard",
    "if",
    "in",
    "repeat",
    "return",
    "switch",
    "where",
    "while",
    "as",
    "catch",
    "false",
    "is",
    "nil",
    "super",
    "self",
    "Self",
    "throw",
    "throws",
    "true",
    "try",
    "Type",
    "Protocol",
];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Field {
    /// Rust name, as written.
    pub name: String,
    /// Rust type, as written (whitespace normalized).
    pub ty: String,
    /// lowerCamel Swift name (UniFFI's conversion).
    pub swift: String,
    /// The Swift name as an expression (backticked if a keyword).
    pub swift_ref: String,
    /// The Swift name as an argument label.
    pub swift_label: String,
    pub line: usize,
}

fn invalid(file: &str, line: usize, msg: impl Into<String>) -> CliError {
    CliError::new("E_CONFIG_INVALID", msg)
        .detail("file", file)
        .detail("line", line)
        .hint("rmp gen")
}

/// `Vec < Item >` → `Vec<Item>`.
pub fn normalize_type(tokens: &str) -> String {
    let mut s = tokens.to_owned();
    for (a, b) in [
        (" < ", "<"),
        ("< ", "<"),
        (" <", "<"),
        (" >", ">"),
        (" :: ", "::"),
        (":: ", "::"),
        (" ,", ","),
        ("& ", "&"),
        ("[ ", "["),
        (" ]", "]"),
        (" ;", ";"),
        ("( ", "("),
        (" )", ")"),
    ] {
        while s.contains(a) {
            s = s.replace(a, b);
        }
    }
    s
}

pub fn read(root: &Path) -> Result<Vec<Field>> {
    let rel = "crates/core/src/state.rs";
    let text = std::fs::read_to_string(root.join(rel))
        .map_err(|e| invalid(rel, 0, format!("cannot read {rel}: {e}")))?;
    parse(&text, rel)
}

pub fn parse(text: &str, rel: &str) -> Result<Vec<Field>> {
    let file = syn::parse_file(text).map_err(|e| {
        let line = e.span().start().line;
        invalid(rel, line, format!("{rel}:{line}: does not parse: {e}"))
    })?;
    let item = file
        .items
        .iter()
        .find_map(|i| match i {
            syn::Item::Struct(s) if s.ident == "AppState" => Some(s),
            _ => None,
        })
        .ok_or_else(|| invalid(rel, 0, format!("{rel}: no `pub struct AppState`")))?;
    let line0 = item.ident.span().start().line;
    if !matches!(item.vis, syn::Visibility::Public(_)) {
        return Err(invalid(
            rel,
            line0,
            format!("{rel}:{line0}: AppState must be `pub`"),
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(invalid(
            rel,
            line0,
            format!("{rel}:{line0}: AppState must not be generic"),
        ));
    }
    let syn::Fields::Named(named) = &item.fields else {
        return Err(invalid(
            rel,
            line0,
            format!("{rel}:{line0}: AppState must be a struct with named fields"),
        ));
    };
    if named.named.is_empty() {
        return Err(invalid(
            rel,
            line0,
            format!("{rel}:{line0}: AppState has no fields"),
        ));
    }
    let mut out = Vec::new();
    for f in &named.named {
        let ident = f.ident.as_ref().expect("named");
        let name = ident.to_string();
        let name = name.strip_prefix("r#").unwrap_or(&name).to_owned();
        let line = ident.span().start().line;
        if !matches!(f.vis, syn::Visibility::Public(_)) {
            return Err(invalid(
                rel,
                line,
                format!("{rel}:{line}: AppState.{name} must be `pub`"),
            ));
        }
        if RESERVED.contains(&name.as_str()) {
            return Err(invalid(
                rel,
                line,
                format!(
                    "{rel}:{line}: AppState field `{name}` is reserved (reserved: {})",
                    RESERVED.join(", ")
                ),
            ));
        }
        let swift = swift_field_name(&name);
        if RESERVED_SWIFT.contains(&swift.as_str()) {
            return Err(invalid(
                rel,
                line,
                format!(
                    "{rel}:{line}: AppState field `{name}` is `{swift}` in Swift, which the generated store \
                     uses itself (reserved in Swift: {})",
                    RESERVED_SWIFT.join(", ")
                ),
            ));
        }
        let swift_ref = if SWIFT_KEYWORDS.contains(&swift.as_str()) {
            format!("`{swift}`")
        } else {
            swift.clone()
        };
        let swift_label = if ["inout", "var", "let"].contains(&swift.as_str()) {
            swift_ref.clone()
        } else {
            swift.clone()
        };
        out.push(Field {
            ty: normalize_type(&f.ty.to_token_stream().to_string()),
            name,
            swift,
            swift_ref,
            swift_label,
            line,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_template_fields() {
        let src = "use x::Y;\n#[derive(Clone)]\npub struct AppState {\n    pub route: Route,\n    pub items: Vec<Item>,\n    pub item_total: u32,\n    pub map: std::collections::BTreeMap<String, Vec<u8>>,\n}\n";
        let f = parse(src, "state.rs").unwrap();
        assert_eq!(
            f.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["route", "items", "item_total", "map"]
        );
        assert_eq!(f[1].ty, "Vec<Item>");
        assert_eq!(f[2].swift, "itemTotal");
        assert_eq!(f[3].ty, "std::collections::BTreeMap<String, Vec<u8>>");
        assert_eq!(f[0].line, 4);
    }

    #[test]
    fn rejects_bad_shapes() {
        for (src, needle) in [
            ("pub struct AppState(u32);", "named fields"),
            (
                "pub struct Other { pub a: u32 }",
                "no `pub struct AppState`",
            ),
            ("pub struct AppState {\n pub rev: u64 }", "reserved"),
            (
                "pub struct AppState { pub current: u64 }",
                "reserved in Swift",
            ),
            (
                "pub struct AppState { pub keys: Vec<u8> }",
                "reserved in Swift",
            ),
            ("pub struct AppState { a: u64 }", "must be `pub`"),
            ("pub struct AppState { pub a: }", "does not parse"),
        ] {
            let e = parse(src, "state.rs").unwrap_err();
            assert_eq!(e.code, "E_CONFIG_INVALID");
            assert!(e.message.contains(needle), "{src}: {}", e.message);
        }
        let e = parse("pub struct AppState {\n pub rev: u64 }", "state.rs").unwrap_err();
        assert_eq!(e.details["line"], 2);
    }

    #[test]
    fn keyword_fields_are_backticked() {
        let f = parse(
            "pub struct AppState { pub default: u32, pub r#in: u8 }",
            "s.rs",
        )
        .unwrap();
        assert_eq!(f[0].swift_ref, "`default`");
        assert_eq!(f[0].swift_label, "default");
        assert_eq!(f[1].name, "in");
    }
}
