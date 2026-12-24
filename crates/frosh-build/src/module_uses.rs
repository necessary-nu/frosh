//! Finds the modules that a module uses, as far as its text tells.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, Ident, TokenStream, TokenTree};
use syn::{Item, UseTree, Visibility};

use crate::routes::GENERATED_ROUTES_HEADER;

/// A crate that Cargo builds from disk, and not from a registry or a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalCrate {
    /// The folder of its manifest. A module may be outside that of `root`.
    pub dir: PathBuf,
    /// Its `lib.rs`, whatever that is called.
    pub root: PathBuf,
    /// The roots of the others that it uses, by the names its code has for them.
    pub dependencies: BTreeMap<String, PathBuf>,
}

/// `files` and the modules that they name, directly or not, in their own crate
/// and in `crates`, whose paths have to be canonical. Tokens are enough to find a
/// path, and unlike items they include what is in a macro such as `rsx!`. The
/// root of the files' crate is left out: every module is below it, so an edit to
/// it says nothing about any of them.
// [spec:frosh:req:cli.stale-assets-warning+2]
pub fn modules_used_by(
    project_root: &Path,
    files: Vec<PathBuf>,
    crates: &[LocalCrate],
) -> BTreeSet<PathBuf> {
    let modules = Modules {
        project_root,
        crates,
    };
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
        // It names all modules of its crate, and only some of them were wanted.
        if modules.is_root(&file) {
            continue;
        }
        let mut paths = Vec::new();
        collect_paths(source.parse().unwrap_or_default(), &[], &mut paths);
        pending.extend(paths.iter().flat_map(|path| modules.find(&file, path)));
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

struct Modules<'a> {
    project_root: &'a Path,
    crates: &'a [LocalCrate],
}

impl Modules<'_> {
    fn is_root(&self, file: &Path) -> bool {
        self.crates.iter().any(|local| local.root == file)
    }

    fn crate_of(&self, file: &Path) -> Option<&LocalCrate> {
        let crates = self.crates.iter();
        let crates = crates.filter(|local| file.starts_with(&local.dir));
        crates.max_by_key(|local| local.dir.iter().count())
    }

    /// The modules that `path` leads to from the module in `file`.
    fn find(&self, file: &Path, path: &[String]) -> Vec<PathBuf> {
        let Some((first, rest)) = path.split_first() else {
            return Vec::new();
        };
        let dir = file.parent().unwrap_or(file);
        let is_dir_module = ["mod.rs", "lib.rs", "main.rs"]
            .iter()
            .any(|name| file.ends_with(name));
        let children = match is_dir_module || self.is_root(file) {
            true => dir.to_path_buf(),
            false => file.with_extension(""),
        };
        let module = match first.as_str() {
            "crate" => {
                let root = self.crate_of(file).and_then(|local| local.root.parent());
                let roots = match root {
                    Some(root) => vec![root.to_path_buf()],
                    None => vec![
                        self.project_root.join("src"),
                        self.project_root.to_path_buf(),
                    ],
                };
                roots.iter().find_map(|root| deepest_module(root, rest))
            }
            "self" => deepest_module(&children, rest),
            "super" => {
                let levels = path.iter().take_while(|name| *name == "super").count();
                children.ancestors().nth(levels).and_then(|parent| {
                    deepest_module(parent, &path[levels..]).or_else(|| module_file(parent))
                })
            }
            _ => deepest_module(&children, path),
        };
        if let Some(module) = module {
            return vec![module];
        }
        let dependencies = self.crate_of(file).map(|local| &local.dependencies);
        match dependencies.and_then(|roots| roots.get(first)) {
            Some(root) => self.find_exported(root, rest),
            None => Vec::new(),
        }
    }

    /// The modules that another crate has `path` from, or its root, where it may
    /// be an item.
    fn find_exported(&self, root: &Path, path: &[String]) -> Vec<PathBuf> {
        if let Some(module) = root.parent().and_then(|dir| deepest_module(dir, path)) {
            return vec![module];
        }
        let exports = exports_of(root);
        let modules_of = |is_wanted: &dyn Fn(&Export) -> bool| -> Vec<PathBuf> {
            let exports = exports.iter().filter(|export| is_wanted(export));
            exports
                .flat_map(|export| self.find(root, &export.path))
                .collect()
        };
        let Some(wanted) = path.first() else {
            let mut modules = modules_of(&|_| true);
            modules.push(root.to_path_buf());
            return modules;
        };
        let named = modules_of(&|export| export.name.as_ref() == Some(wanted));
        if !named.is_empty() {
            return named;
        }
        let mut modules = modules_of(&|export| export.name.is_none());
        modules.push(root.to_path_buf());
        modules
    }
}

/// What a `pub use` in the root of a crate makes public.
struct Export {
    /// `None` for all that is at `path`.
    name: Option<String>,
    path: Vec<String>,
}

fn exports_of(root: &Path) -> Vec<Export> {
    let source = fs::read_to_string(root).unwrap_or_default();
    let mut exports = Vec::new();
    for item in syn::parse_file(&source).map_or_else(|_| Vec::new(), |file| file.items) {
        if let Item::Use(item) = item
            && matches!(item.vis, Visibility::Public(_))
        {
            collect_exports(&item.tree, &[], &mut exports);
        }
    }
    exports
}

fn collect_exports(tree: &UseTree, prefix: &[String], exports: &mut Vec<Export>) {
    let plain = |name: &Ident| name.to_string().trim_start_matches("r#").to_owned();
    let below = |name: &Ident| match plain(name) {
        name if name == "self" && !prefix.is_empty() => prefix.to_vec(),
        name => [prefix, &[name]].concat(),
    };
    let (name, path) = match tree {
        UseTree::Path(tree) => return collect_exports(&tree.tree, &below(&tree.ident), exports),
        UseTree::Group(group) => {
            return group
                .items
                .iter()
                .for_each(|tree| collect_exports(tree, prefix, exports));
        }
        UseTree::Name(tree) => {
            let path = below(&tree.ident);
            (path.last().cloned(), path)
        }
        UseTree::Rename(tree) => (Some(plain(&tree.rename)), below(&tree.ident)),
        UseTree::Glob(_) => (None, prefix.to_vec()),
    };
    exports.push(Export { name, path });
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

    use super::{LocalCrate, modules_used_by};

    // [spec:frosh:req:cli.stale-assets-warning+2/test]
    #[test]
    fn modules_of_other_crates_are_found() -> Result<(), String> {
        const FILES: [(&str, &str); 17] = [
            (
                "app/src/islands/counter.rs",
                "use shared::{labels::TITLE, HEADING, Button as B};\n\
                 fn f() { rsx! { {shared::format(1)} {ui::theme::dark()} } } use serde::X;",
            ),
            (
                "app/src/islands/form.rs",
                "use fields::*; use shared::unknown;",
            ),
            ("app/src/lib.rs", ""),
            (
                "shared/src/lib.rs",
                "pub mod labels; mod text; mod server; pub mod db; mod button;\n\
                 pub use text::{TITLE as HEADING, Unused}; pub use crate::button::Button;\n\
                 pub use server::Pool; pub use ::kit::{self as ui}; mod kit;",
            ),
            ("shared/src/labels.rs", "use crate::text::Text;"),
            ("shared/src/text.rs", "use super::wide::Wide;"),
            ("shared/src/wide.rs", ""),
            ("shared/src/button.rs", ""),
            ("shared/src/server.rs", ""),
            ("shared/src/db.rs", ""),
            ("shared/src/kit.rs", ""),
            ("ui-kit/lib.rs", "pub mod theme; pub mod other;"),
            ("ui-kit/theme.rs", "use shared::db::Row;"),
            ("ui-kit/other.rs", ""),
            (
                "fields/src/lib.rs",
                "mod input; mod secret; pub use input::*; use secret::S;",
            ),
            ("fields/src/input.rs", ""),
            ("fields/src/secret.rs", ""),
        ];

        struct Report {
            by_counter: Vec<String>,
            by_form: Vec<String>,
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-uses-far-{}", std::process::id()));
            for (file, text) in FILES {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let root = fs::canonicalize(root).unwrap();
            let local = |lib: &str, dependencies: &[(&str, &str)]| LocalCrate {
                dir: root.join(lib.split('/').next().unwrap()),
                root: root.join(lib),
                dependencies: dependencies
                    .iter()
                    .map(|(name, lib)| ((*name).to_owned(), root.join(lib)))
                    .collect(),
            };
            let [shared, ui, fields] = ["shared/src/lib.rs", "ui-kit/lib.rs", "fields/src/lib.rs"];
            let crates = [
                local(
                    "app/src/lib.rs",
                    &[("shared", shared), ("ui", ui), ("fields", fields)],
                ),
                local(shared, &[]),
                local(ui, &[("shared", shared)]),
                local(fields, &[]),
            ];
            let used_by = |island: &str| {
                let app = root.join("app");
                let used = modules_used_by(&app, vec![app.join(island)], &crates);
                let used = used.iter().map(|file| file.strip_prefix(&root).unwrap());
                used.map(|file| file.display().to_string()).collect()
            };
            let report = Report {
                by_counter: used_by("src/islands/counter.rs"),
                by_form: used_by("src/islands/form.rs"),
            };
            let _ = fs::remove_dir_all(&root);
            report
        }

        fn assert_report(
            Report {
                by_counter,
                by_form,
            }: Report,
        ) -> Result<(), String> {
            let expected = [
                "app/src/islands/counter.rs",
                "shared/src/button.rs",
                "shared/src/db.rs",
                "shared/src/labels.rs",
                // Where `format` must be.
                "shared/src/lib.rs",
                "shared/src/text.rs",
                "shared/src/wide.rs",
                "ui-kit/theme.rs",
            ];
            if by_counter != expected {
                return Err(format!("the counter uses {by_counter:?}"));
            }
            let expected = [
                "app/src/islands/form.rs",
                "fields/src/input.rs",
                "fields/src/lib.rs",
                "shared/src/lib.rs",
            ];
            if by_form != expected {
                return Err(format!("the form uses {by_form:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.stale-assets-warning+2/test]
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
            let used = modules_used_by(&root, vec![root.join("src/islands/counter.rs")], &[]);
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
