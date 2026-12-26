use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, LexError, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::{Meta, Token};

use crate::island_folders::{has_generated_routes, island_folders, module_path};
use crate::route_exports::refuse;
use crate::routes::routes_root;
use crate::source_files::files_with_extension;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredIsland {
    pub component: String,
    pub module_path: String,
    pub source_file: PathBuf,
}

/// Whether what has this attribute is compiled for tests alone.
fn is_test_cfg(attribute: &Meta) -> bool {
    fn needs_test(condition: &Meta) -> bool {
        match condition {
            Meta::Path(path) => path.is_ident("test"),
            Meta::List(list) if list.path.is_ident("all") => list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .is_ok_and(|conditions| conditions.iter().any(needs_test)),
            _ => false,
        }
    }
    match attribute {
        Meta::List(list) if list.path.is_ident("cfg") => list
            .parse_args()
            .is_ok_and(|condition| needs_test(&condition)),
        _ => false,
    }
}

/// Goes through tokens, not items: an island may be in code that a macro takes,
/// which `syn` does not parse.
fn collect_islands(tokens: TokenStream, names: &mut Vec<String>) {
    let is_punct =
        |token: &TokenTree, char| matches!(token, TokenTree::Punct(p) if p.as_char() == char);
    let mut is_island = false;
    let mut is_for_tests = false;
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            token if is_punct(&token, '#') => {
                let is_inner = tokens.next_if(|token| is_punct(token, '!')).is_some();
                let Some(TokenTree::Group(attribute)) = tokens.peek() else {
                    continue;
                };
                let Ok(attribute) = syn::parse2(attribute.stream()) else {
                    continue;
                };
                if is_inner && is_test_cfg(&attribute) {
                    return;
                }
                is_for_tests |= is_test_cfg(&attribute);
                let name = attribute.path().segments.last();
                is_island |= name.is_some_and(|name| name.ident == "island");
            }
            TokenTree::Ident(keyword) if is_island && keyword == "fn" => {
                is_island = false;
                if let Some(TokenTree::Ident(name)) = tokens.peek()
                    && !is_for_tests
                {
                    names.push(name.to_string());
                }
            }
            TokenTree::Group(group) => {
                if !is_for_tests {
                    collect_islands(group.stream(), names);
                }
                if group.delimiter() == Delimiter::Brace {
                    (is_island, is_for_tests) = (false, false);
                }
            }
            token if is_punct(&token, ';') => (is_island, is_for_tests) = (false, false),
            _ => {}
        }
    }
}

// [spec:frosh:req:islands.discovery+1]
pub(crate) fn islands_in(file: &Path) -> io::Result<Vec<String>> {
    let source = fs::read_to_string(file)?;
    let mut names = Vec::new();
    if source.contains("island") {
        let tokens = source.parse().map_err(|err: LexError| {
            let line = err.span().start().line;
            refuse(file, &format!("cannot be read at line {line}: {err}"))
        })?;
        collect_islands(tokens, &mut names);
    }
    Ok(names)
}

// [spec:frosh:req:islands.discovery+1]
// [spec:frosh:req:islands.colocated-folders]
pub fn discover_islands(project_root: &Path) -> io::Result<Vec<DiscoveredIsland>> {
    // Each directory with the directory and the name of the module it lies in.
    let mut dirs = Vec::new();
    for crate_dir in [project_root.to_path_buf(), project_root.join("src")] {
        dirs.push((crate_dir.join("islands"), crate_dir, None));
    }
    let routes_root = routes_root(project_root);
    let is_generated = has_generated_routes(&routes_root);
    for (folder, name) in island_folders(&routes_root)? {
        if is_generated {
            dirs.push((
                folder.clone(),
                folder,
                Some(format!("routes::{name}::_islands")),
            ));
        } else {
            let crate_dir = routes_root.parent().unwrap_or(project_root);
            dirs.push((folder, crate_dir.to_path_buf(), None));
        }
    }

    let mut islands = Vec::new();
    for (dir, module_dir, module) in dirs {
        for file in files_with_extension(&dir, "rs")? {
            for component in islands_in(&file)? {
                let modules = module_path(&module_dir, &file)?;
                let modules: Vec<String> = module.iter().cloned().chain(modules).collect();
                islands.push(DiscoveredIsland {
                    component,
                    module_path: modules.join("::"),
                    source_file: file.clone(),
                });
            }
        }
    }
    islands.sort_by(|a, b| {
        a.component
            .cmp(&b.component)
            .then_with(|| a.module_path.cmp(&b.module_path))
    });
    islands.dedup();
    // The page names an island by its component, and the browser finds it so.
    let clash = islands
        .windows(2)
        .find(|pair| pair[0].component == pair[1].component);
    if let Some([first, second]) = clash {
        let problem = format!(
            "defines an island called `{}`, and so does {}: give one another name",
            second.component,
            first.source_file.display()
        );
        return Err(refuse(&second.source_file, &problem));
    }
    Ok(islands)
}

// [spec:frosh:req:islands.discovery+1]
pub fn generate_islands_manifest(islands: &[DiscoveredIsland]) -> String {
    let mut out = String::from(
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub struct IslandManifestEntry {\n    pub name: &'static str,\n    pub module_path: &'static str,\n}\n\npub const ISLAND_MANIFEST: &[IslandManifestEntry] = &[\n",
    );
    for island in islands {
        out.push_str(&format!(
            "    IslandManifestEntry {{ name: {:?}, module_path: {:?} }},\n",
            island.component, island.module_path
        ));
    }
    out.push_str("];\n");
    out
}

// [spec:frosh:req:islands.client-boot]
// [spec:frosh:req:cli.generated-cfgs]
///
/// With `in_parts`, the code of each island can be cut out of the WASM module.
/// `frosh build` does so by the names of the functions here, which are those that
/// `wasm-split-cli` looks for.
// [spec:frosh:req:islands.load-on-use]
// [spec:frosh:req:testing.codegen-and-scaffold]
pub fn generate_island_registry(islands: &[DiscoveredIsland], in_parts: bool) -> String {
    let mut parts = String::new();
    let mut added = String::new();
    let mut native_added = String::new();
    for island in islands {
        let prefix = if island.module_path.is_empty() {
            "crate".to_owned()
        } else {
            format!("crate::{}", island.module_path)
        };
        let name = &island.component;
        let register = format!(
            "registry.register(\n\
                 \"{name}\",\n\
                 {prefix}::__frosh_hydrate_{name},\n\
                 {prefix}::__frosh_inner_{name},\n\
             );\n"
        );
        native_added.push_str(&register);
        if !in_parts {
            added.push_str(&register);
            continue;
        }
        let (export, import) = ["export", "import"]
            .map(|kind| format!("__wasm_split_00___{name}___00_{kind}_0_{name}"))
            .into();
        added.push_str(&format!("\"{name}\" => unsafe {{ {import}(registry) }},\n"));
        parts.push_str(&format!(
            "#[cfg(browser)]\n\
             #[unsafe(no_mangle)]\n\
             #[allow(improper_ctypes_definitions, non_snake_case)]\n\
             pub extern \"C\" fn {export}(registry: &::frosh::IslandRegistry) {{\n\
                 {register}\
             }}\n\n\
             #[cfg(browser)]\n\
             #[link(wasm_import_module = \"./snippets/frosh_islands.js\")]\n\
             #[allow(improper_ctypes)]\n\
             unsafe extern \"C\" {{\n\
                 fn {import}(registry: &::frosh::IslandRegistry);\n\
             }}\n\n"
        ));
    }
    let registry = if in_parts {
        let names: Vec<_> = islands.iter().map(|island| &island.component).collect();
        format!(
            "::frosh::IslandRegistry::in_parts(&{names:?}, |name, registry| match name {{\n\
                 {added}\
                 _ => {{}}\n\
             }})\n"
        )
    } else {
        format!(
            "let registry = ::frosh::IslandRegistry::default();\n\
             {added}\
             registry\n"
        )
    };
    let mut out = format!(
        "{parts}\
         #[cfg(browser)]\n\
         pub fn build_island_registry() -> ::frosh::IslandRegistry {{\n\
             {registry}\
         }}\n\n"
    );
    out.push_str(
        "\
         #[cfg(browser)]\n\
         #[::frosh::wasm_bindgen::prelude::wasm_bindgen(wasm_bindgen = ::frosh::wasm_bindgen)]\n\
         pub fn frosh_hydrate_document() -> ::core::result::Result<usize, ::frosh::wasm_bindgen::JsValue> {\n\
             ::frosh::install_global_registry(build_island_registry());\n\
             ::frosh::hydrate_document_global().map_err(|e| ::frosh::wasm_bindgen::JsValue::from_str(&e))\n\
         }\n\n\
         #[cfg(browser)]\n\
         #[::frosh::wasm_bindgen::prelude::wasm_bindgen(wasm_bindgen = ::frosh::wasm_bindgen)]\n\
         pub fn frosh_hydrate_root(\n\
             root: ::frosh::web_sys::Node,\n\
             state_json: &::frosh::wasm_bindgen::JsValue,\n\
         ) -> ::core::result::Result<usize, ::frosh::wasm_bindgen::JsValue> {\n\
             ::frosh::hydrate_root_with_json(&root, state_json)\n\
                 .map_err(|e| ::frosh::wasm_bindgen::JsValue::from_str(&e))\n\
         }\n\n",
    );
    out.push_str(&format!(
        "::frosh::__with_test_support! {{\n\
             #[cfg(server)]\n\
             pub fn build_test_island_registry() -> ::frosh::test::TestIslandRegistry {{\n\
                 let registry = ::frosh::test::TestIslandRegistry::new();\n\
                 {native_added}\
                 registry\n\
             }}\n\
         }}\n"
    ));
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        DiscoveredIsland, discover_islands, generate_island_registry, generate_islands_manifest,
    };

    // [spec:frosh:req:islands.discovery+1/test]
    // [spec:frosh:req:cli.generated-cfgs/test]
    #[test]
    fn discovers_snake_and_pascal_islands_and_colocated() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-islands-test-{unique}"));
        fs::create_dir_all(dir.join("src/islands")).unwrap();
        fs::create_dir_all(dir.join("src/routes/blog/_islands")).unwrap();

        fs::write(
            dir.join("src/islands/counter_box.rs"),
            "#[island]\npub fn counter_box(n: i32) -> Element { rsx! {} }\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/islands/ThemeToggle.rs"),
            "#[island(wrapper = \"span\")]\npub fn ThemeToggle() -> Element { rsx! {} }\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/routes/blog/_islands/CommentForm.rs"),
            "#[frosh::island]\npub fn CommentForm(post_id: u64) -> Element { rsx! {} }\n",
        )
        .unwrap();

        let found = discover_islands(&dir).unwrap();
        let names: Vec<&str> = found.iter().map(|i| i.component.as_str()).collect();
        assert_eq!(names, vec!["CommentForm", "ThemeToggle", "counter_box"]);

        let manifest = generate_islands_manifest(&found);
        assert!(manifest.contains("name: \"CommentForm\""));
        assert!(manifest.contains("module_path: \"routes::blog_islands::_islands::CommentForm\""));
        assert!(manifest.contains("name: \"ThemeToggle\""));
        assert!(manifest.contains("name: \"counter_box\""));

        let registry_src = generate_island_registry(&found, false);
        assert!(registry_src.contains("crate::islands::counter_box::__frosh_hydrate_counter_box"));
        assert!(registry_src.contains("pub fn frosh_hydrate_document()"));
        assert!(registry_src.contains("pub fn frosh_hydrate_root("));
        assert_eq!(registry_src.matches("#[cfg(browser)]").count(), 3);
        assert!(!registry_src.contains("target_arch"));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:islands.discovery+1/test]
    #[test]
    fn islands_are_found_however_they_are_written() -> Result<(), String> {
        const SOURCES: [(&str, &[&str]); 20] = [
            (
                "#[island]\npub fn Plain() -> Element { rsx! {} }",
                &["Plain"],
            ),
            (
                "#[island] pub fn Inline() -> Element { rsx! {} }",
                &["Inline"],
            ),
            ("#[island(wrapper = \"span\")] pub fn Tag() {}", &["Tag"]),
            (
                "#[frosh::island]pub fn A(){} #[island]pub fn B(){}",
                &["A", "B"],
            ),
            (
                "# [ ::frosh :: prelude :: island ( ) ]\npub fn Far() {}",
                &["Far"],
            ),
            (
                "#[island(\n    wrapper = \"li\",\n)]\npub fn Split() {}",
                &["Split"],
            ),
            (
                "#[island]\n#[allow(non_snake_case)] /* fn No */ /// fn Doc\npub(crate)\nfn\nLate() {}",
                &["Late"],
            ),
            (
                "#[doc = \"x\"] #[allow(a)] #[island] pub fn Last() {}",
                &["Last"],
            ),
            ("#[island]\npub fn Tællertal() {}", &["Tællertal"]),
            (
                "themed! {\n    #[island] pub fn InMacro() {}\n}",
                &["InMacro"],
            ),
            (
                "#[cfg(not(test))] #[island] pub fn Shipped() {}",
                &["Shipped"],
            ),
            ("// #[island] pub fn Line() {}", &[]),
            ("/*\n#[island]\npub fn Block() {}\n*/", &[]),
            (
                "/// ```\n/// #[island]\n/// pub fn Doc() {}\n/// ```\nfn a() {}",
                &[],
            ),
            ("const S: &str = \"\n#[island]\npub fn Text() {}\n\";", &[]),
            (
                "const S: &str = r#\"\n#[island]\npub fn Raw() {}\n\"#;",
                &[],
            ),
            (
                "#[cfg(test)]\nmod tests {\n    #[island]\n    fn Probe() {}\n}\n#[island] pub fn After() {}",
                &["After"],
            ),
            (
                "#[island] #[cfg(all(test, browser))] fn Probe() {}\n#[island] pub fn Next() {}",
                &["Next"],
            ),
            ("#![cfg(test)]\n#[island]\npub fn Probe() {}", &[]),
            (
                "#[islands] pub fn Many() {}\n#[doc(island)] pub fn Other() {}",
                &[],
            ),
        ];

        struct Report {
            found: Vec<Vec<String>>,
            broken: String,
        }

        fn produce() -> Report {
            let project = std::env::temp_dir().join(format!("frosh-forms-{}", std::process::id()));
            fs::create_dir_all(project.join("src/islands")).unwrap();
            let found = SOURCES.map(|(source, _)| {
                fs::write(project.join("src/islands/x.rs"), source).unwrap();
                let islands = discover_islands(&project).unwrap();
                islands.into_iter().map(|island| island.component).collect()
            });
            fs::write(
                project.join("src/islands/x.rs"),
                "#[island]\npub fn A() {\n\"",
            )
            .unwrap();
            let broken = discover_islands(&project).unwrap_err().to_string();
            fs::remove_dir_all(&project).unwrap();
            Report {
                found: found.to_vec(),
                broken,
            }
        }

        fn assert_report(Report { found, broken }: Report) -> Result<(), String> {
            if !broken.contains("x.rs") || !broken.contains("line 3") {
                return Err(format!("the broken file is not named: {broken}"));
            }
            let wrong: Vec<String> = SOURCES
                .iter()
                .zip(found)
                .filter(|((_, expected), found)| found != expected)
                .map(|((source, expected), found)| format!("{source}\n  {expected:?}: {found:?}"))
                .collect();
            match wrong.is_empty() {
                true => Ok(()),
                false => Err(wrong.join("\n")),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.client-boot/test]
    #[test]
    fn island_less_apps_get_a_warning_free_registry() {
        let registry_src = generate_island_registry(&[], false);
        assert!(registry_src.contains("let registry = ::frosh::IslandRegistry::default();"));
        assert!(!registry_src.contains("let mut registry"));
        assert!(!registry_src.contains("registry.register("));
    }

    // [spec:frosh:req:islands.load-on-use/test]
    #[test]
    fn each_island_can_be_cut_out() -> Result<(), String> {
        struct Report {
            in_parts: String,
        }

        fn produce() -> Report {
            let island = |name: &str| DiscoveredIsland {
                component: name.to_owned(),
                module_path: "islands".to_owned(),
                source_file: "src/islands/mod.rs".into(),
            };
            Report {
                in_parts: generate_island_registry(&[island("Cart"), island("tabs")], true),
            }
        }

        fn assert_report(Report { in_parts }: Report) -> Result<(), String> {
            let browser = in_parts
                .split("::frosh::__with_test_support!")
                .next()
                .unwrap_or(&in_parts);
            if !browser.contains("IslandRegistry::in_parts(&[\"Cart\", \"tabs\"], ") {
                return Err(format!("the client cannot tell its parts: {browser}"));
            }
            for name in ["Cart", "tabs"] {
                let [export, import] = ["export", "import"]
                    .map(|kind| format!("fn __wasm_split_00___{name}___00_{kind}_0_{name}("));
                let register = format!("__frosh_hydrate_{name},");
                let has_once = |text: &str| browser.matches(text).count() == 1;
                if ![export, import, register].iter().all(|text| has_once(text)) {
                    return Err(format!("{name} cannot be cut out: {browser}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:testing.codegen-and-scaffold/test]
    #[test]
    fn generates_native_test_island_registry_for_server() -> Result<(), String> {
        struct Report {
            whole: String,
            in_parts: String,
        }

        fn produce() -> Report {
            let island = DiscoveredIsland {
                component: "Counter".to_owned(),
                module_path: "islands".to_owned(),
                source_file: "src/islands/mod.rs".into(),
            };
            Report {
                whole: generate_island_registry(std::slice::from_ref(&island), false),
                in_parts: generate_island_registry(&[island], true),
            }
        }

        fn assert_report(Report { whole, in_parts }: Report) -> Result<(), String> {
            for generated in [&whole, &in_parts] {
                if generated.contains("target_arch") {
                    return Err(format!(
                        "generated registry must not use target_arch: {generated}"
                    ));
                }
                for needle in [
                    "::frosh::__with_test_support!",
                    "#[cfg(server)]",
                    "pub fn build_test_island_registry() -> ::frosh::test::TestIslandRegistry",
                    "crate::islands::__frosh_hydrate_Counter,",
                    "crate::islands::__frosh_inner_Counter,",
                ] {
                    if !generated.contains(needle) {
                        return Err(format!(
                            "missing `{needle}` in generated registry: {generated}"
                        ));
                    }
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
