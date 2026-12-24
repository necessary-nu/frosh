//! Finds what is behind a name in the root of a crate: what the root imports
//! under it, or an item there with all that it is made of.

use std::collections::BTreeSet;

use proc_macro2::{Ident, TokenStream, TokenTree};
use quote::ToTokens;
use syn::{Item, Type, UseTree, Visibility};

use crate::module_uses::collect_paths;

/// All paths start at the root.
#[derive(Default)]
pub(crate) struct Behind {
    /// `None` if all public names are wanted.
    pub(crate) wanted: Option<String>,
    pub(crate) paths: Vec<Vec<String>>,
    /// Where all names are imported from.
    pub(crate) globs: Vec<Vec<String>>,
    /// Those of them that are passed on to whoever asks.
    pub(crate) public_globs: Vec<Vec<String>>,
    /// The names in use that only one of `globs` can have.
    pub(crate) unbound: BTreeSet<String>,
    pub(crate) has_item: bool,
}

struct Import {
    /// `None` for all that is at `path`.
    name: Option<String>,
    path: Vec<String>,
}

fn plain(name: &Ident) -> String {
    name.to_string().trim_start_matches("r#").to_owned()
}

fn collect_imports(tree: &UseTree, prefix: &[String], imports: &mut Vec<Import>) {
    let below = |name: &Ident| match plain(name) {
        name if name == "self" && !prefix.is_empty() => prefix.to_vec(),
        name => [prefix, &[name]].concat(),
    };
    let (name, path) = match tree {
        UseTree::Path(tree) => return collect_imports(&tree.tree, &below(&tree.ident), imports),
        UseTree::Group(group) => {
            let trees = group.items.iter();
            return trees.for_each(|tree| collect_imports(tree, prefix, imports));
        }
        UseTree::Name(tree) => {
            let path = below(&tree.ident);
            (path.last().cloned(), path)
        }
        UseTree::Rename(tree) => (Some(plain(&tree.rename)), below(&tree.ident)),
        UseTree::Glob(_) => (None, prefix.to_vec()),
    };
    imports.push(Import { name, path });
}

fn imports_of(item: &Item) -> Vec<Import> {
    let mut imports = Vec::new();
    if let Item::Use(item) = item {
        collect_imports(&item.tree, &[], &mut imports);
    }
    imports
}

/// The name of an item, or of the type that an `impl` is for. A module in a file
/// of its own has none here.
fn name_of(item: &Item) -> Option<String> {
    let name = match item {
        Item::Const(item) => &item.ident,
        Item::Enum(item) => &item.ident,
        Item::Fn(item) => &item.sig.ident,
        Item::Macro(item) => item.ident.as_ref()?,
        Item::Mod(item) if item.content.is_some() => &item.ident,
        Item::Static(item) => &item.ident,
        Item::Struct(item) => &item.ident,
        Item::Trait(item) => &item.ident,
        Item::Type(item) => &item.ident,
        Item::Union(item) => &item.ident,
        Item::Impl(item) => match &*item.self_ty {
            Type::Path(path) => &path.path.segments.last()?.ident,
            _ => return None,
        },
        _ => return None,
    };
    Some(plain(name))
}

fn is_public(item: &Item) -> bool {
    let visibility = match item {
        Item::Const(item) => &item.vis,
        Item::Enum(item) => &item.vis,
        Item::Fn(item) => &item.vis,
        Item::Mod(item) => &item.vis,
        Item::Static(item) => &item.vis,
        Item::Struct(item) => &item.vis,
        Item::Trait(item) => &item.vis,
        Item::Type(item) => &item.vis,
        Item::Union(item) => &item.vis,
        Item::Use(item) => &item.vis,
        _ => return false,
    };
    matches!(visibility, Visibility::Public(_))
}

fn collect_names(tokens: TokenStream, names: &mut Vec<String>) {
    for token in tokens {
        match token {
            TokenTree::Ident(name) => names.push(plain(&name)),
            TokenTree::Group(group) => collect_names(group.stream(), names),
            _ => {}
        }
    }
}

/// A path in the root, or in a module inside its file, as one from the root.
fn from_root(path: &[String]) -> Vec<String> {
    let is_way_up = |name: &&String| ["crate", "self", "super"].contains(&name.as_str());
    path.iter().skip_while(is_way_up).cloned().collect()
}

/// `path` starts at the root as well. If it is empty, all public names count.
pub(crate) fn behind(root: &[Item], path: &[String]) -> Behind {
    let mut module: Vec<&Item> = root.iter().collect();
    let mut scope = module.clone();
    let mut path = path.iter();
    let mut wanted = path.next();
    while let Some(name) = wanted {
        let inner = module.iter().find_map(|item| match item {
            Item::Mod(item) if item.ident == name => item.content.as_ref(),
            _ => None,
        });
        let Some((_, items)) = inner else { break };
        module = items.iter().collect();
        scope.extend(&module);
        wanted = path.next();
    }

    let mut found = Behind {
        wanted: wanted.cloned(),
        ..Behind::default()
    };
    let mut pending: Vec<String> = match wanted {
        Some(name) => vec![name.clone()],
        None => {
            let public = module.iter().filter(|item| is_public(item));
            let names = public.flat_map(|item| {
                let imported = imports_of(item)
                    .into_iter()
                    .filter_map(|import| import.name);
                name_of(item).into_iter().chain(imported)
            });
            names.collect()
        }
    };
    let mut seen = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let imports = scope.iter().flat_map(|item| imports_of(item));
        let imports: Vec<_> = imports
            .filter(|import| import.name.as_ref() == Some(&name))
            .collect();
        let items = scope
            .iter()
            .filter(|item| name_of(item).as_ref() == Some(&name));
        let items: Vec<_> = items.collect();
        if imports.is_empty() && items.is_empty() {
            found.unbound.insert(name);
            continue;
        }
        for import in imports {
            let path = from_root(&import.path);
            // It may be another name in the root.
            pending.extend(path.first().cloned());
            found.paths.push(path);
        }
        for item in items {
            found.has_item = true;
            let mut paths = Vec::new();
            collect_paths(item.to_token_stream(), &[], &mut paths);
            found.paths.extend(paths.iter().map(|path| from_root(path)));
            collect_names(item.to_token_stream(), &mut pending);
        }
    }
    let globs_of = |item: &&Item| {
        let imports = imports_of(item).into_iter();
        let globs = imports.filter(|import| import.name.is_none());
        globs
            .map(|import| from_root(&import.path))
            .collect::<Vec<_>>()
    };
    found.globs = scope.iter().flat_map(globs_of).collect();
    let public = module.iter().filter(|item| is_public(item));
    found.public_globs = public.flat_map(globs_of).collect();
    found
}

/// Whether a module has one of `names`, as far as its text tells.
pub(crate) fn has_any(items: &[Item], names: &BTreeSet<String>) -> bool {
    items.iter().any(|item| {
        let passes_on =
            !matches!(item, Item::Use(item) if matches!(item.vis, Visibility::Inherited));
        let mut imported = imports_of(item).into_iter().filter(|_| passes_on);
        name_of(item).is_some_and(|name| names.contains(&name))
            || imported.any(|import| import.name.is_none_or(|name| names.contains(&name)))
    })
}
