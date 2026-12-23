//! Islands kept beside their routes, in folders called `_islands`. The folder of
//! a route often has a name that no Rust module can have, so the generated routes
//! module declares a module of its own for each of these folders.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::islands::extract_island_components;
use crate::route_exports::refuse;
use crate::route_names::{module_ident, route_mod_ident};
use crate::routes::GENERATED_ROUTES_HEADER;
use crate::source_files::{entries_below, files_with_extension, url_path};

/// Every `_islands` folder below `routes_root`, with the name of its module.
// [spec:frosh:req:islands.colocated-folders]
pub(crate) fn island_folders(routes_root: &Path) -> io::Result<BTreeMap<PathBuf, String>> {
    let mut folders = BTreeMap::new();
    let mut used = BTreeSet::new();
    for entry in entries_below(routes_root, |entry| entry.file_type().is_dir()) {
        let entry = entry?;
        let is_inside = |folder: &PathBuf| entry.path().starts_with(folder);
        if entry.file_name() == "_islands" && !folders.keys().any(is_inside) {
            let beside = url_path(routes_root, &entry.path().with_file_name("islands"))?;
            folders.insert(entry.into_path(), route_mod_ident(&beside, &mut used));
        }
    }
    Ok(folders)
}

/// An app that wrote `routes/mod.rs` itself also declares its islands itself.
pub(crate) fn has_generated_routes(routes_root: &Path) -> bool {
    match fs::read_to_string(routes_root.join("mod.rs")) {
        Ok(module) => module.starts_with(GENERATED_ROUTES_HEADER),
        Err(_) => true,
    }
}

/// The module at `path`, on the way to `file`.
fn module_name(path: &Path, file: &Path) -> io::Result<String> {
    let name = match path.is_dir() {
        true => path.file_name(),
        false => path.file_stem(),
    };
    let name = name.unwrap_or_default().to_string_lossy();
    module_ident(&name).ok_or_else(|| {
        let problem = format!(
            "`{name}` cannot name a Rust module, so no code can refer to what is in it: rename it"
        );
        refuse(file, &problem)
    })
}

/// The Rust path of `file` below the module whose files are in `dir`.
// [spec:frosh:req:cli.generated-names]
pub(crate) fn module_path(dir: &Path, file: &Path) -> io::Result<Vec<String>> {
    let mut above: Vec<&Path> = file.ancestors().take_while(|path| *path != dir).collect();
    above.reverse();
    let mut modules = above
        .into_iter()
        .map(|path| module_name(path, file))
        .collect::<io::Result<Vec<_>>>()?;
    if modules.last().is_some_and(|last| last == "r#mod") {
        modules.pop();
    }
    Ok(modules)
}

/// Orders items as rustfmt does, which would rewrite the module otherwise.
fn by_rustfmt(a: &str, b: &str) -> Ordering {
    a.replace("r#", "").cmp(&b.replace("r#", ""))
}

/// Declares the modules in `dir` as a `mod.rs` there would. A module that has a
/// file of its own declares what is in the directory of its name.
fn declare_modules(dir: &Path, indent: &str, out: &mut String) -> io::Result<()> {
    let mut files = BTreeMap::new();
    let mut inline = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            files.insert(module_name(&path, &path)?, path);
        } else if path.is_dir() && !files_with_extension(&path, "rs")?.is_empty() {
            let name = module_name(&path, &path)?;
            if path.join("mod.rs").is_file() {
                files.insert(name, path.join("mod.rs"));
            } else {
                inline.insert(name, path);
            }
        }
    }
    inline.retain(|name, _| !files.contains_key(name));
    let mut modules: Vec<_> = files.into_iter().chain(inline).collect();
    modules.sort_by(|(a, _), (b, _)| by_rustfmt(a, b));
    for (name, path) in modules {
        if name.contains(char::is_uppercase) {
            out.push_str(&format!("{indent}#[allow(non_snake_case)]\n"));
        }
        if path.is_dir() {
            out.push_str(&format!("{indent}pub mod {name} {{\n"));
            declare_modules(&path, &format!("{indent}    "), out)?;
            out.push_str(&format!("{indent}}}\n"));
            continue;
        }
        if !name.is_ascii() {
            // Rust does not look for the file of such a name itself.
            let path = url_path(dir, &path)?;
            out.push_str(&format!("{indent}#[path = {path:?}]\n"));
        }
        out.push_str(&format!("{indent}pub mod {name};\n"));
    }
    Ok(())
}

/// The declarations of all folders that hold a Rust island. The folder's own
/// module is inside another one, because an island often has the name of its file
/// and one module cannot export both.
// [spec:frosh:req:islands.colocated-folders]
pub(crate) fn declare_island_folders(routes_root: &Path) -> io::Result<String> {
    let mut out = String::new();
    for (folder, name) in island_folders(routes_root)? {
        let mut exports = Vec::new();
        for file in files_with_extension(&folder, "rs")? {
            for component in extract_island_components(&fs::read_to_string(&file)?) {
                let mut path = vec!["self".to_owned(), "_islands".to_owned()];
                path.extend(module_path(&folder, &file)?);
                path.push(component);
                exports.push(format!("    pub use {};\n", path.join("::")));
            }
        }
        if exports.is_empty() {
            continue;
        }
        let beside = match url_path(routes_root, folder.parent().unwrap_or(routes_root))? {
            path if path.is_empty() => ".".to_owned(),
            path => path,
        };
        out.push_str(&format!("\n#[path = {beside:?}]\npub mod {name} {{\n"));
        if folder.join("mod.rs").is_file() {
            out.push_str("    pub mod _islands;\n\n");
        } else {
            out.push_str("    pub mod _islands {\n");
            declare_modules(&folder, "        ", &mut out)?;
            out.push_str("    }\n\n");
        }
        exports.sort_by(|a, b| by_rustfmt(a, b));
        out.extend(exports);
        out.push_str("}\n");
    }
    Ok(out)
}
