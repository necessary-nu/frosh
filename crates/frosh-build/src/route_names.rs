//! The Rust names that the generated module gives to route files and their
//! parameters.

use std::collections::BTreeSet;

use crate::routes::DiscoveredRoute;

fn is_rust_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "abstract"
            | "as"
            | "async"
            | "await"
            | "become"
            | "box"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "do"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "final"
            | "fn"
            | "for"
            | "gen"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "macro"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "override"
            | "priv"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "try"
            | "type"
            | "typeof"
            | "unsafe"
            | "unsized"
            | "use"
            | "virtual"
            | "where"
            | "while"
            | "yield"
    )
}

/// `self`, `super` and `crate` stay reserved even as `r#self`.
pub(crate) fn is_valid_param_name(name: &str) -> bool {
    name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && !matches!(name, "_" | "self" | "Self" | "super" | "crate")
}

pub(crate) fn field_ident(param: &str) -> String {
    let raw = if is_rust_keyword(param) { "r#" } else { "" };
    format!("{raw}{param}")
}

/// How Rust spells the module in a file or directory called `name`, if it can.
pub(crate) fn module_ident(name: &str) -> Option<String> {
    let ident = field_ident(name);
    let parsed: syn::Ident = syn::parse_str(&ident).ok()?;
    (parsed == ident).then_some(ident)
}

fn spell_kind(segment: &str) -> String {
    let inner = |open: &str, close: &str| segment.strip_prefix(open)?.strip_suffix(close);
    if let Some(name) = inner("[[", "]]") {
        format!("{name}_opt")
    } else if let Some(name) = inner("[...", "]") {
        format!("{name}_all")
    } else {
        let name = inner("[", "]").or_else(|| inner("(", ")"));
        name.unwrap_or(segment).to_owned()
    }
}

pub(crate) fn route_mod_ident(rel_path: &str, used: &mut BTreeSet<String>) -> String {
    let without_ext = rel_path.strip_suffix(".rs").unwrap_or(rel_path);
    let mut parts = Vec::new();
    for raw in without_ext.split('/') {
        let piece = spell_kind(raw);
        let sanitized: String = piece
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = if parts.is_empty() {
            sanitized.trim_end_matches('_')
        } else {
            sanitized.trim_matches('_')
        };
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    let joined = parts.join("_");
    let mut base = String::with_capacity(joined.len());
    let mut prev_underscore = false;
    for ch in joined.chars() {
        if ch == '_' {
            if !prev_underscore {
                base.push(ch);
            }
            prev_underscore = true;
        } else {
            base.push(ch);
            prev_underscore = false;
        }
    }
    // A module named `str` would hide the type that `ROUTE_MANIFEST` is made of.
    if base.is_empty()
        || base.starts_with(|c: char| c.is_ascii_digit())
        || is_rust_keyword(&base)
        || base == "str"
    {
        base.insert(0, '_');
    }
    let mut candidate = base.clone();
    let mut suffix = 2usize;
    while !used.insert(candidate.clone()) {
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
    candidate
}

fn camel_case<'a>(segments: impl Iterator<Item = &'a str>) -> String {
    let mut name = String::new();
    for part in segments.flat_map(|segment| segment.split(|c: char| !c.is_ascii_alphanumeric())) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            name.push(first.to_ascii_uppercase());
            name.extend(chars);
        }
    }
    name
}

/// `[slug].rs` and `[...slug].rs` side by side want the same name. The second
/// says what kind of parameter it holds, and a number ends any other collision.
// [spec:frosh:req:routing.generated-names]
pub(crate) fn params_struct_name(route: &DiscoveredRoute, used: &mut BTreeSet<String>) -> String {
    let path = &route.module_path;
    let kinds: Vec<String> = path.split("::").map(spell_kind).collect();
    let by_kind = camel_case(kinds.iter().map(String::as_str));
    let mut name = format!("{}Params", camel_case(path.split("::")));
    let mut next = 1;
    while !used.insert(name.clone()) {
        let number = if next == 1 {
            String::new()
        } else {
            next.to_string()
        };
        name = format!("{by_kind}{number}Params");
        next += 1;
    }
    name
}
