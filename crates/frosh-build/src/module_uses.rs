//! Finds the modules that a module uses, as far as its text tells.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::Item;

use crate::root_names::{behind, has_any};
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
/// root of the project is left out: every module is below it, so an edit to it
/// says nothing about any of them.
// [spec:frosh:req:cli.stale-assets-warning+3]
pub fn modules_used_by(
    project_root: &Path,
    files: Vec<PathBuf>,
    crates: &[LocalCrate],
) -> BTreeSet<PathBuf> {
    let modules = Modules {
        project_root,
        crates,
        parsed: RefCell::default(),
        asked: RefCell::default(),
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
pub(crate) fn collect_paths(tokens: TokenStream, prefix: &[String], paths: &mut Vec<Vec<String>>) {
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
    parsed: RefCell<BTreeMap<PathBuf, Rc<Vec<Item>>>>,
    /// The questions to `find_from_root` that wait for an answer.
    asked: RefCell<BTreeSet<(PathBuf, Vec<String>)>>,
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

    fn root_of(&self, file: &Path) -> PathBuf {
        let in_src = self.project_root.join("src/lib.rs");
        match self.crate_of(file) {
            Some(local) => local.root.clone(),
            None if in_src.parent().is_some_and(Path::is_dir) => in_src,
            None => self.project_root.join("lib.rs"),
        }
    }

    fn items_of(&self, file: &Path) -> Rc<Vec<Item>> {
        if let Some(items) = self.parsed.borrow().get(file) {
            return Rc::clone(items);
        }
        let source = fs::read_to_string(file).unwrap_or_default();
        let items = syn::parse_file(&source).map(|file| file.items);
        let items = Rc::new(items.unwrap_or_default());
        let mut parsed = self.parsed.borrow_mut();
        parsed.insert(file.to_path_buf(), Rc::clone(&items));
        items
    }

    /// The modules that `path` leads to from the module in `file`.
    fn find(&self, file: &Path, path: &[String]) -> Vec<PathBuf> {
        let Some(first) = path.first() else {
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
        let root = self.root_of(file);
        let root_dir = root.parent().unwrap_or(&root);
        match first.as_str() {
            "crate" => self.find_from_root(&root, &path[1..]),
            "self" => deepest_module(&children, &path[1..]).into_iter().collect(),
            "super" => {
                let levels = path.iter().take_while(|name| *name == "super").count();
                let Some(parent) = children.ancestors().nth(levels) else {
                    return Vec::new();
                };
                if parent == root_dir {
                    return self.find_from_root(&root, &path[levels..]);
                }
                let module = deepest_module(parent, &path[levels..]);
                module.or_else(|| module_file(parent)).into_iter().collect()
            }
            _ => match deepest_module(&children, path) {
                Some(module) => vec![module],
                None => self.find_in_dependency(&root, path),
            },
        }
    }

    fn find_in_dependency(&self, root: &Path, path: &[String]) -> Vec<PathBuf> {
        let dependencies = self.crate_of(root).map(|local| &local.dependencies);
        let Some((first, rest)) = path.split_first() else {
            return Vec::new();
        };
        match dependencies.and_then(|roots| roots.get(first)) {
            Some(root) => self.find_from_root(root, rest),
            None => Vec::new(),
        }
    }

    /// The modules that a crate has `path` from. They are those behind a name in
    /// its root, if it is no module, and the root, where it is an item.
    fn find_from_root(&self, root: &Path, path: &[String]) -> Vec<PathBuf> {
        let dir = root.parent().unwrap_or(root);
        if let Some(module) = deepest_module(dir, path) {
            return vec![module];
        }
        // Crates cannot use each other, but the names of two versions can say so.
        let question = (root.to_path_buf(), path.to_vec());
        if !self.asked.borrow_mut().insert(question.clone()) {
            return Vec::new();
        }
        let behind = behind(&self.items_of(root), path);
        let follow = |path: &Vec<String>| match deepest_module(dir, path) {
            Some(module) => vec![module],
            None => self.find_in_dependency(root, path),
        };
        let mut found: Vec<PathBuf> = behind.paths.iter().flat_map(follow).collect();
        let wanted: BTreeSet<String> = behind.wanted.into_iter().collect();
        let mut is_known = !wanted.is_empty() && wanted.is_disjoint(&behind.unbound);
        for module in behind.globs.iter().flat_map(follow) {
            let items = self.items_of(&module);
            is_known |= has_any(&items, &wanted);
            if has_any(&items, &behind.unbound) {
                found.push(module);
            }
        }
        // All names are wanted, or a macro makes this one.
        if !is_known {
            found.extend(behind.public_globs.iter().flat_map(follow));
        }
        let is_project = |local: &LocalCrate| local.dir == self.project_root;
        let is_elsewhere = self.crate_of(root).is_some_and(|local| !is_project(local));
        if is_elsewhere && (behind.has_item || !is_known) {
            found.push(root.to_path_buf());
        }
        self.asked.borrow_mut().remove(&question);
        found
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
    // Not every disk tells a type `State` from the module in `state.rs`.
    let is_named_so = |path: &Path| {
        let siblings = path.parent().and_then(|dir| fs::read_dir(dir).ok());
        let mut siblings = siblings.into_iter().flatten().flatten();
        siblings.any(|entry| path.file_name() == Some(&entry.file_name()))
    };
    let file = children_dir.with_extension("rs");
    if file.is_file() && is_named_so(&file) {
        return Some(file);
    }
    let file = children_dir.join("mod.rs");
    (file.is_file() && is_named_so(children_dir)).then_some(file)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{LocalCrate, modules_used_by};

    // [spec:frosh:req:cli.stale-assets-warning+3/test]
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

    // [spec:frosh:req:cli.stale-assets-warning+3/test]
    #[test]
    fn names_in_a_root_lead_to_modules() -> Result<(), String> {
        const APP_ROOT: &str = "pub mod islands; pub mod state; mod style; pub mod unused;\n\
            use state::Mode; pub use style::Colour as Tint; use crate::Tint as Again;\n\
            pub fn heading() -> Heading { Heading::new(state_name!()) }\n\
            pub struct Heading { text: words::Text }\n\
            impl Heading { fn new(it: Mode) -> Self { sizes::pick(it) } }\n\
            pub fn idle() -> unused::Thing { todo!() } pub struct Unused;\n\
            pub fn round() { round(); again() } fn again() { round() }";
        const KIT_ROOT: &str = "mod paint; mod ink; mod frames; mod far; mod names; mod spare;\n\
            pub use frames::*; use ink::*; pub use spare::*;\n\
            pub fn draw(ink: Dark) { paint::fill(ink) }\n\
            pub fn other() { far::go() }\n\
            pub mod prelude { pub use super::{names::Name, far::Far}; pub fn hi() { super::draw() } }\n\
            pub mod all { pub use super::frames::*; use super::far::*; pub use kit::all::*; }\n\
            #[macro_export] macro_rules! line { () => { $crate::names::line() } }";
        const FILES: [(&str, &str); 17] = [
            ("app/src/lib.rs", APP_ROOT),
            ("app/src/state.rs", "pub enum Mode { On }"),
            ("app/src/style.rs", "pub struct Colour;"),
            ("app/src/words.rs", "pub struct Text;"),
            ("app/src/sizes.rs", "pub fn pick() {}"),
            ("app/src/unused.rs", "pub struct Thing;"),
            (
                "app/src/islands/title.rs",
                "use crate::heading; use crate::{round, Unused};",
            ),
            ("app/src/islands/tint.rs", "use super::super::Again;"),
            ("app/src/islands/drawn.rs", "use kit::draw; use kit::Frame;"),
            (
                "app/src/islands/named.rs",
                "use kit::prelude::Name; fn f() { kit::line!() }",
            ),
            ("app/src/islands/all.rs", "use kit::all::*;"),
            ("kit/src/lib.rs", KIT_ROOT),
            ("kit/src/paint.rs", "pub fn fill() {}"),
            ("kit/src/ink.rs", "pub struct Dark;"),
            ("kit/src/frames.rs", "pub struct Frame;"),
            ("kit/src/names.rs", "pub struct Name; pub fn line() {}"),
            ("kit/src/spare.rs", "pub struct Spare; pub struct Far;"),
        ];

        struct Report {
            used: [Vec<String>; 5],
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-uses-root-{}", std::process::id()));
            for (file, text) in FILES.into_iter().chain([("kit/src/far.rs", "")]) {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let root = fs::canonicalize(root).unwrap();
            let kit = root.join("kit/src/lib.rs");
            let crates = [
                LocalCrate {
                    dir: root.join("app"),
                    root: root.join("app/src/lib.rs"),
                    dependencies: [("kit".to_owned(), kit.clone())].into(),
                },
                LocalCrate {
                    dir: root.join("kit"),
                    root: kit.clone(),
                    // As if it used an older version of itself.
                    dependencies: [("kit".to_owned(), kit)].into(),
                },
            ];
            let used = ["title", "tint", "drawn", "named", "all"].map(|island| {
                let app = root.join("app");
                let island = app.join(format!("src/islands/{island}.rs"));
                let used = modules_used_by(&app, vec![island.clone()], &crates);
                let used = used.iter().filter(|file| **file != island);
                let used = used.map(|file| file.strip_prefix(&root).unwrap());
                used.map(|file| file.display().to_string()).collect()
            });
            let _ = fs::remove_dir_all(&root);
            Report { used }
        }

        fn assert_report(Report { used }: Report) -> Result<(), String> {
            let expected: [&[&str]; 5] = [
                &["app/src/sizes.rs", "app/src/state.rs", "app/src/words.rs"],
                &["app/src/style.rs"],
                &[
                    "kit/src/frames.rs",
                    "kit/src/ink.rs",
                    "kit/src/lib.rs",
                    "kit/src/paint.rs",
                ],
                &["kit/src/lib.rs", "kit/src/names.rs"],
                &["kit/src/frames.rs", "kit/src/lib.rs"],
            ];
            for (used, expected) in used.iter().zip(expected) {
                if used != expected {
                    return Err(format!("found {used:?}, not {expected:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.stale-assets-warning+3/test]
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
