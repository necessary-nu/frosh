//! Finds the modules that a module uses, as far as its text tells.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::routes::GENERATED_ROUTES_HEADER;

/// `files` and the modules of the same crate that they name, directly or not.
/// Tokens are enough to find a path, and unlike items they include what is in a
/// macro such as `rsx!`. The crate's root is left out: every module is below it,
/// so an edit to it says nothing about any of them.
// [spec:frosh:req:cli.stale-assets-warning+1]
pub fn modules_used_by(project_root: &Path, files: Vec<PathBuf>) -> BTreeSet<PathBuf> {
    let mut pending = files;
    let mut used = BTreeSet::new();
    while let Some(file) = pending.pop() {
        let Ok(file) = fs::canonicalize(file) else {
            continue;
        };
        let source = fs::read_to_string(&file).unwrap_or_default();
        if source.starts_with(GENERATED_ROUTES_HEADER) || !used.insert(file.clone()) {
            continue;
        }
        let mut paths = Vec::new();
        collect_paths(source.parse().unwrap_or_default(), &[], &mut paths);
        let modules = paths
            .iter()
            .filter_map(|path| find(project_root, &file, path));
        pending.extend(modules);
    }
    used
}

/// Collects every `a::b`, and from `a::{b, c::d}` both that it stands for.
fn collect_paths(tokens: TokenStream, prefix: &[String], paths: &mut Vec<Vec<String>>) {
    let mut path = prefix.to_vec();
    let mut colons = 0;
    let mut end = |path: &mut Vec<String>, colons| {
        let found = std::mem::replace(path, prefix.to_vec());
        // A name on its own, as in `mod name;`, uses nothing. `name::*` does.
        if found.len() > 1 || colons == 2 {
            paths.push(found);
        }
    };
    let mut groups = Vec::new();
    for token in tokens {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == ':' => {
                colons += 1;
                continue;
            }
            TokenTree::Ident(name) => {
                if colons != 2 {
                    end(&mut path, colons);
                }
                path.push(name.to_string().trim_start_matches("r#").to_owned());
            }
            TokenTree::Group(group) => {
                let is_nested = colons == 2 && group.delimiter() == Delimiter::Brace;
                let prefix = if is_nested { path.clone() } else { Vec::new() };
                groups.push((group.stream(), prefix));
            }
            _ => end(&mut path, colons),
        }
        colons = 0;
    }
    end(&mut path, colons);
    for (tokens, prefix) in groups {
        collect_paths(tokens, &prefix, paths);
    }
}

fn find(project_root: &Path, file: &Path, path: &[String]) -> Option<PathBuf> {
    let (first, rest) = path.split_first()?;
    let children = match file.file_name()?.to_str()? {
        "mod.rs" | "lib.rs" | "main.rs" => file.parent()?.to_path_buf(),
        _ => file.with_extension(""),
    };
    match first.as_str() {
        "crate" => [project_root.join("src"), project_root.to_path_buf()]
            .iter()
            .find_map(|root| deepest_module(root, rest)),
        "self" => deepest_module(&children, rest),
        "super" => {
            let levels = path.iter().take_while(|name| *name == "super").count();
            let parent = children.ancestors().nth(levels)?;
            deepest_module(parent, &path[levels..]).or_else(|| module_file(parent))
        }
        _ => deepest_module(&children, path),
    }
}

/// `path` may go on into the items of a module, whose names are no files.
fn deepest_module(dir: &Path, path: &[String]) -> Option<PathBuf> {
    let modules = path.iter().scan(dir.to_path_buf(), |dir, name| {
        dir.push(name);
        module_file(dir)
    });
    modules.last()
}

fn module_file(children_dir: &Path) -> Option<PathBuf> {
    let files = [
        children_dir.with_extension("rs"),
        children_dir.join("mod.rs"),
    ];
    files.into_iter().find(|file| file.is_file())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::modules_used_by;

    // [spec:frosh:req:cli.stale-assets-warning+1/test]
    #[test]
    fn modules_are_found_through_every_kind_of_path() -> Result<(), String> {
        struct Report {
            used: Vec<String>,
        }

        const FILES: [(&str, &str); 15] = [
            (
                "src/islands/counter.rs",
                "use crate::models::{User, cart::{self, Item as It}};\n\
                 use super::shared_style; use serde::Serialize;\n\
                 fn f() { rsx! { p { {crate::labels::title()} } } let x: a = b; }\n\
                 use crate::gone::X; use crate::AppConfig; use crate::routes::Home;",
            ),
            (
                "src/islands/mod.rs",
                "pub mod counter; pub fn shared_style() {}",
            ),
            (
                "src/models/mod.rs",
                "mod user; pub use user::*; pub mod cart; pub mod admin;",
            ),
            ("src/models/user.rs", "use super::super::units::Metre;"),
            ("src/models/cart.rs", "use self::price::Price; mod price;"),
            ("src/models/cart/price.rs", "use crate::models::cart::Item;"),
            ("src/models/admin.rs", ""),
            ("src/labels.rs", "fn broken( {"),
            ("src/units.rs", "pub struct Metre; // crate::state"),
            ("src/state.rs", ""),
            ("src/lib.rs", "pub struct AppConfig;"),
            ("src/title.rs", ""),
            ("src/serde.rs", ""),
            ("src/routes/index.rs", ""),
            ("src/routes/mod.rs", "// @generated by frosh-build"),
        ];

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-uses-{}", std::process::id()));
            for (file, text) in FILES {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let used = modules_used_by(&root, vec![root.join("src/islands/counter.rs")]);
            let src = fs::canonicalize(root.join("src")).unwrap();
            let used = used.iter().map(|file| file.strip_prefix(&src).unwrap());
            let used = used.map(|file| file.display().to_string()).collect();
            let _ = fs::remove_dir_all(&root);
            Report { used }
        }

        fn assert_report(Report { used }: Report) -> Result<(), String> {
            let expected = [
                "islands/counter.rs",
                "islands/mod.rs",
                "labels.rs",
                "models/cart/price.rs",
                "models/cart.rs",
                "models/mod.rs",
                "models/user.rs",
                "units.rs",
            ];
            if used != expected {
                return Err(format!("the modules are {used:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
