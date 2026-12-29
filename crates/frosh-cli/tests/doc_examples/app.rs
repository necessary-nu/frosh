//! One crate that holds, for every page of the documentation, the app a reader
//! has after copying the page's examples into what `frosh init` makes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use frosh_cli::{InitConfig, run_init};
use serde_json::Value;
use toml_edit::{DocumentMut, Item, Table};

use crate::markdown::{Block, Page, repository};

const DEPENDENCIES: [&str; 3] = ["dependencies", "build-dependencies", "dev-dependencies"];

/// What `src/app.rs` and the routes of a new app have in scope.
const IN_SCOPE: &str = "#[allow(unused_imports)] use frosh::prelude::*; \
                        #[allow(unused_imports)] use crate::routes::build_fs_router; \
                        #[allow(unused_imports)] use crate::state::AppState; ";

pub struct Examples {
    dir: PathBuf,
    /// The page that each file of the crate was copied from.
    sources: BTreeMap<PathBuf, String>,
    uses: Vec<Uses>,
    problems: Vec<String>,
}

struct Uses {
    place: String,
    text: String,
    /// The crates that the page's app has.
    dependencies: BTreeSet<String>,
}

impl Uses {
    fn names(&self, dependency: &str) -> bool {
        let path = format!("{dependency}::");
        self.text.match_indices(&path).any(|(start, _)| {
            !self.text[..start].ends_with(|ch: char| ch.is_alphanumeric() || "_:".contains(ch))
        })
    }
}

impl Examples {
    /// Writes the crate to a directory called `name`.
    pub fn write(pages: &[Page], name: &str) -> Result<Self, String> {
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let staged = tmp.join(format!("{name}.new"));
        let _ = fs::remove_dir_all(&staged);
        let mut examples = Self {
            dir: staged.clone(),
            sources: BTreeMap::new(),
            uses: Vec::new(),
            problems: Vec::new(),
        };
        examples.write_crate(pages).map_err(|err| err.to_string())?;
        // Cargo compiles again what has a new date, so only edits are written.
        examples.dir = tmp.join(name);
        update_dir(&staged, &examples.dir).map_err(|err| err.to_string())?;
        let _ = fs::remove_dir_all(&staged);
        Ok(examples)
    }

    fn write_crate(&mut self, pages: &[Page]) -> std::io::Result<()> {
        let mut manifest = new_app(&self.dir.join("app"))?;
        let mut crate_root = String::from("#![allow(dead_code)]\n");
        for page in pages {
            let tables = self.parse_manifests(page);
            for table in &tables {
                merge_dependencies(&mut manifest, table);
            }
            if !page.blocks.iter().any(|block| block.language == "rust") {
                continue;
            }
            let module = module_name(&page.path);
            self.write_page(page, &module, &tables)?;
            crate_root.push_str(&format!(
                "#[path = \"../pages/{module}/src/lib.rs\"]\npub mod {module};\n"
            ));
        }
        fs::remove_dir_all(self.dir.join("app"))?;
        write(&self.dir.join("src/lib.rs"), &crate_root)?;
        write(
            &self.dir.join("build.rs"),
            "fn main() {\n    frosh_build::build();\n}\n",
        )?;
        let workspace = fs::read_to_string(repository().join("Cargo.toml"))?;
        let workspace: DocumentMut = workspace.parse().map_err(std::io::Error::other)?;
        manifest["profile"] = workspace["profile"].clone();
        // The examples of `build.rs` are modules of the crate too.
        manifest["target"]["cfg(not(target_arch = \"wasm32\"))"]["dependencies"]["frosh-build"] =
            manifest["build-dependencies"]["frosh-build"].clone();
        // Cargo mixes up two crates of one name in one target directory.
        let name = self.dir.file_stem().unwrap_or_default().to_string_lossy();
        manifest["package"]["name"] = toml_edit::value(&*name);
        manifest["lib"]["name"] = toml_edit::value(name.replace('-', "_"));
        self.report_undeclared(&dependency_names(&manifest));
        write(&self.dir.join("Cargo.toml"), &manifest.to_string())?;
        fs::copy(repository().join("Cargo.lock"), self.dir.join("Cargo.lock"))?;
        Ok(())
    }

    fn parse_manifests(&mut self, page: &Page) -> Vec<DocumentMut> {
        let mut manifests = Vec::new();
        for block in page.blocks.iter().filter(|b| b.language == "toml") {
            match block.text.parse::<DocumentMut>() {
                Ok(table) => manifests.push(table),
                Err(err) => self.report(page, block, &format!("invalid TOML: {err}")),
            }
        }
        manifests
    }

    fn write_page(
        &mut self,
        page: &Page,
        module: &str,
        manifests: &[DocumentMut],
    ) -> std::io::Result<()> {
        let app = self.dir.join("pages").join(module);
        // A page with a whole Cargo.toml does without `frosh init`.
        let mut whole = manifests
            .iter()
            .filter(|t| t.get("package").is_some_and(|p| p.get("name").is_some()));
        let mut allowed = match whole.next() {
            Some(manifest) => {
                write(&app.join("Cargo.toml"), &manifest.to_string())?;
                dependency_names(manifest)
            }
            None => dependency_names(&new_app(&app)?),
        };
        allowed.extend(manifests.iter().flat_map(dependency_names));

        let mut files: BTreeMap<String, usize> = BTreeMap::new();
        let mut fragments = String::new();
        for block in page.blocks.iter().filter(|b| b.language == "rust") {
            let marks: Vec<&str> = block.marks.iter().map(String::as_str).collect();
            let (file, before, after) = match (marks.as_slice(), file_name(block)) {
                ([], Some(file)) => (file.to_owned(), "", ""),
                (["fragment"], None) => (
                    format!("src/fragments/l{}.rs", block.fence),
                    "#[allow(unused)] pub async fn fragment(mut ctx: Context<AppState>) { let _ = {",
                    "}; }\n",
                ),
                (["rsx"], None) => (
                    format!("src/fragments/l{}.rs", block.fence),
                    "#[allow(unused_imports)] use crate::islands::*; \
                     #[allow(unused)] pub fn fragment(ctx: &Context<AppState>) -> Element { rsx! {",
                    "} }\n",
                ),
                _ => {
                    self.report(
                        page,
                        block,
                        "a Rust example starts with the name of its file, as in \
                         `// src/routes/about.rs`, or says in its fence what it is a part of: \
                         ```rust,fragment for statements, ```rust,rsx for markup",
                    );
                    continue;
                }
            };
            self.uses.push(Uses {
                place: format!("{}:{}", page.path, block.fence),
                text: block.text.clone(),
                dependencies: allowed.clone(),
            });
            if let Some(first) = files.insert(file.clone(), block.fence) {
                self.report(page, block, &format!("line {first} also has {file}"));
            }
            let mut text = "\n".repeat(block.fence - 1);
            if !before.is_empty() {
                fragments.push_str(&format!("pub mod l{};\n", block.fence));
                text.push_str(IN_SCOPE);
                text.push_str(before);
            }
            text.push('\n');
            text.push_str(&block.text);
            text.push_str(after);
            write(&app.join(&file), &text)?;
            let copied = Path::new("pages").join(module).join(&file);
            self.sources.insert(copied, page.path.clone());
        }

        self.declare_modules(page, &app, &files)?;
        if let Err(err) = frosh_build::write_routes_module(&app) {
            self.problems.push(format!("{}: {err}", page.path));
        }
        match frosh_build::discover_islands(&app) {
            Ok(islands) => {
                let registry = frosh_build::generate_island_registry(&islands, false);
                write(&app.join("src/generated.rs"), &registry)?;
            }
            Err(err) => self.problems.push(format!("{}: {err}", page.path)),
        }
        let lib = app.join("src/lib.rs");
        let mut root = fs::read_to_string(&lib)?.replace(
            "frosh::include_islands!();",
            "#[allow(unused_imports)] pub mod generated;\n\
             frosh::__with_test_support! { #[cfg(server)] #[allow(unused_imports)] pub use generated::build_test_island_registry; }",
        );
        if !fragments.is_empty() {
            write(&app.join("src/fragments/mod.rs"), &fragments)?;
            root.push_str("#[cfg(server)]\npub mod fragments;\n");
        }
        if app.join("src/main.rs").exists() {
            root.push_str("#[cfg(server)]\npub mod main;\n");
        }
        for file in files.keys().filter(|file| !file.starts_with("src/")) {
            root.push_str(&format!(
                "#[cfg(server)]\n#[path = \"../{file}\"]\npub mod {};\n",
                module_name(file.trim_end_matches(".rs"))
            ));
        }
        write(&lib, &root)?;
        for file in rust_files(&app)? {
            let text = fs::read_to_string(&file)?;
            write(&file, &in_module(&text, module))?;
        }
        Ok(())
    }

    /// Declares new modules as a reader does: an island in `src/islands/mod.rs`,
    /// and any other in `src/lib.rs` with the line that the page gives.
    fn declare_modules(
        &mut self,
        page: &Page,
        app: &Path,
        files: &BTreeMap<String, usize>,
    ) -> std::io::Result<()> {
        for (parent, dir) in [
            ("src/islands/mod.rs", "src/islands/"),
            ("src/lib.rs", "src/"),
        ] {
            let mut declarations = fs::read_to_string(app.join(parent)).unwrap_or_default();
            let declared = declarations.clone();
            for (file, line) in files {
                let Some(name) = file.strip_prefix(dir) else {
                    continue;
                };
                let name = name
                    .strip_suffix("/mod.rs")
                    .or_else(|| name.strip_suffix(".rs"))
                    .unwrap_or(name);
                let known = declared.contains(&format!("mod {name};"));
                if known || name.contains('/') || ["lib", "main", "mod"].contains(&name) {
                    continue;
                }
                let plain = format!("pub mod {name};");
                let on_server = format!("#[cfg(server)] {plain}");
                if dir == "src/islands/" {
                    declarations.push_str(&format!("{plain}\npub use {name}::*;\n"));
                } else if page.says(&format!("`{on_server}`")) {
                    declarations.push_str(&format!("{on_server}\n"));
                } else if page.says(&format!("`{plain}`")) {
                    declarations.push_str(&format!("{plain}\n"));
                } else {
                    self.problems.push(format!(
                        "{}:{line}: the page has to say how to declare this module, \
                         `{plain}` or `{on_server}`",
                        page.path
                    ));
                }
            }
            if declarations != declared {
                write(&app.join(parent), &declarations)?;
            }
        }
        Ok(())
    }

    /// All pages share the dependencies of one crate, so the compiler does not
    /// notice when a page fails to mention one.
    fn report_undeclared(&mut self, dependencies: &BTreeSet<String>) {
        for uses in &self.uses {
            for name in dependencies.difference(&uses.dependencies) {
                if uses.names(name) {
                    self.problems.push(format!(
                        "{}: neither a new app nor this page has `{name}` in Cargo.toml",
                        uses.place
                    ));
                }
            }
        }
    }

    fn report(&mut self, page: &Page, block: &Block, problem: &str) {
        self.problems
            .push(format!("{}:{}: {problem}", page.path, block.fence));
    }

    /// What the compiler says about the examples, on the server and in the
    /// browser, with places in the documentation.
    pub fn check(mut self) -> Result<Vec<String>, String> {
        // The workspace's own, whose dependencies are compiled already.
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let target = tmp.parent().unwrap_or(tmp);
        let mut seen = BTreeSet::new();
        for args in [
            &["--tests"][..],
            &["--lib", "--target", "wasm32-unknown-unknown"],
        ] {
            let output = Command::new(env!("CARGO"))
                .arg("check")
                .args(args)
                .args(["--message-format", "json"])
                .env("CARGO_TARGET_DIR", target)
                .env("CARGO_BUILD_BUILD_DIR", target)
                .current_dir(&self.dir)
                .stderr(Stdio::piped())
                .output()
                .map_err(|err| err.to_string())?;
            let mut explained = false;
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let message: Value = serde_json::from_str(line).map_err(|err| err.to_string())?;
                let of_examples = message["target"]["src_path"]
                    .as_str()
                    .is_some_and(|path| Path::new(path).starts_with(&self.dir));
                let Some(text) = message["message"]["rendered"].as_str() else {
                    continue;
                };
                if of_examples && !message["message"]["spans"][0].is_null() {
                    explained = true;
                    if seen.insert(text.to_owned()) {
                        self.problems.push(self.in_documentation(text));
                    }
                }
            }
            if !output.status.success() && !explained {
                return Err(String::from_utf8_lossy(&output.stderr).into_owned());
            }
        }
        Ok(self.problems)
    }

    fn in_documentation(&self, message: &str) -> String {
        let mut message = message.to_owned();
        for (file, page) in &self.sources {
            let file = Path::new("src/..").join(file);
            message = message.replace(&*file.to_string_lossy(), page);
        }
        message
    }
}

/// Makes a new app and returns its manifest, as that of the examples' crate.
fn new_app(dir: &Path) -> std::io::Result<DocumentMut> {
    let mut config = InitConfig::for_dir(dir);
    config.name = Some("my-app".to_owned());
    config.frosh_path = Some(repository().to_path_buf());
    run_init(&config)?;
    let manifest = fs::read_to_string(dir.join("Cargo.toml"))?;
    let mut manifest: DocumentMut = manifest.parse().map_err(std::io::Error::other)?;
    manifest.remove("bin");
    manifest["workspace"] = Item::Table(Table::new());
    Ok(manifest)
}

/// `docs/concepts/head.md` as a module name.
fn module_name(page: &str) -> String {
    page.trim_end_matches(".md")
        .to_lowercase()
        .replace(|ch: char| !ch.is_ascii_alphanumeric(), "_")
}

fn file_name(block: &Block) -> Option<&str> {
    let name = block.text.lines().next()?.strip_prefix("// ")?;
    (name.ends_with(".rs") && !name.contains(' ')).then_some(name)
}

/// Every page is an app of its own, but a module of the crate that is compiled.
fn in_module(text: &str, module: &str) -> String {
    let own = format!("crate::{module}::");
    text.replace("$crate::", "$crate\0")
        .replace("crate::", &own)
        .replace("my_app::", &own)
        .replace("$crate\0", "$crate::")
}

fn dependency_tables(manifest: &DocumentMut) -> impl Iterator<Item = (Option<&str>, &str, &Table)> {
    let general = DEPENDENCIES
        .into_iter()
        .filter_map(|kind| Some((None, kind, manifest.get(kind)?.as_table()?)));
    let targets = manifest.get("target").and_then(Item::as_table);
    let of_targets = targets.into_iter().flat_map(|targets| {
        targets.iter().flat_map(|(target, tables)| {
            DEPENDENCIES
                .into_iter()
                .filter_map(move |kind| Some((Some(target), kind, tables.get(kind)?.as_table()?)))
        })
    });
    general.chain(of_targets)
}

fn dependency_names(manifest: &DocumentMut) -> BTreeSet<String> {
    dependency_tables(manifest)
        .flat_map(|(_, _, table)| table.iter())
        .map(|(name, _)| name.replace('-', "_"))
        .collect()
}

/// Adds the dependencies that a page asks for. The frosh crates stay the ones
/// in this repository, while any requested features (such as `test-support`)
/// are merged into the corresponding entry.
fn merge_dependencies(manifest: &mut DocumentMut, page: &DocumentMut) {
    for (target, kind, table) in dependency_tables(page) {
        for (name, spec) in table {
            let root = match target {
                Some(target) => &mut manifest["target"][target],
                None => manifest.as_item_mut(),
            };
            if name.starts_with("frosh") {
                let deps = root[kind].or_insert(Item::Table(Table::new()));
                if deps.get(name).is_none() {
                    let crate_path = repository().join("crates").join(name);
                    if crate_path.is_dir() {
                        let mut table = toml_edit::InlineTable::new();
                        table.insert("path", crate_path.to_string_lossy().as_ref().into());
                        deps[name] = Item::Value(toml_edit::Value::InlineTable(table));
                    }
                }
                if let Some(features) = spec.get("features").and_then(Item::as_array) {
                    merge_frosh_features(&mut deps[name], features);
                }
                continue;
            }
            let mut spec = spec.clone();
            if name == "reqwest" {
                // TLS takes longer to compile than all else, and no example names it.
                spec["default-features"] = toml_edit::value(false);
            }
            root[kind].or_insert(Item::Table(Table::new()))[name] = spec;
        }
    }
}

fn merge_frosh_features(existing: &mut Item, extra: &toml_edit::Array) {
    let target_array = if let Some(inline) = existing.as_inline_table_mut() {
        let entry = inline
            .entry("features")
            .or_insert_with(|| toml_edit::Value::Array(toml_edit::Array::new()));
        entry.as_array_mut()
    } else if let Some(table) = existing.as_table_mut() {
        table
            .entry("features")
            .or_insert_with(|| Item::Value(toml_edit::Value::Array(toml_edit::Array::new())))
            .as_array_mut()
    } else {
        None
    };
    let Some(target_array) = target_array else {
        return;
    };
    for feat in extra.iter().filter_map(|v| v.as_str()) {
        if !target_array.iter().any(|v| v.as_str() == Some(feat)) {
            target_array.push(feat);
        }
    }
}

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

fn rust_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = all_files(dir)?;
    files.retain(|file| file.extension().is_some_and(|ext| ext == "rs"));
    Ok(files)
}

fn all_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
    }
    Ok(files)
}

fn update_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut wanted = BTreeSet::new();
    for file in all_files(from)? {
        let name = file.strip_prefix(from).unwrap_or(&file).to_path_buf();
        let text = fs::read(&file)?;
        let target = to.join(&name);
        if fs::read(&target).ok().as_ref() != Some(&text) {
            fs::create_dir_all(target.parent().unwrap_or(to))?;
            fs::write(&target, &text)?;
        }
        wanted.insert(name);
    }
    for file in all_files(to)? {
        let name = file.strip_prefix(to).unwrap_or(&file);
        if !wanted.contains(name) {
            fs::remove_file(&file)?;
        }
    }
    Ok(())
}
