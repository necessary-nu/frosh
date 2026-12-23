use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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

pub(crate) fn extract_island_components(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let is_island_attr = trimmed == "#[island]"
            || trimmed.starts_with("#[island(")
            || trimmed == "#[frosh::island]"
            || trimmed.starts_with("#[frosh::island(");
        if is_island_attr {
            let mut j = i + 1;
            while j < lines.len() {
                let candidate = lines[j].trim();
                if candidate.is_empty() || candidate.starts_with('#') || candidate.starts_with("//")
                {
                    j += 1;
                    continue;
                }
                if let Some(after_fn) = candidate.split("fn ").nth(1) {
                    let ident: String = after_fn
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !ident.is_empty() {
                        names.push(ident);
                    }
                }
                break;
            }
        }
        i += 1;
    }
    names
}

// [spec:frosh:req:islands.discovery]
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
            for component in extract_island_components(&fs::read_to_string(&file)?) {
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

// [spec:frosh:req:islands.discovery]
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
pub fn generate_island_registry(islands: &[DiscoveredIsland]) -> String {
    let binding = if islands.is_empty() {
        "let registry"
    } else {
        "let mut registry"
    };
    let mut out = format!(
        "#[cfg(browser)]\n\
         pub fn build_island_registry() -> ::frosh::IslandRegistry {{\n\
             {binding} = ::frosh::IslandRegistry::default();\n"
    );
    for island in islands {
        let prefix = if island.module_path.is_empty() {
            "crate".to_owned()
        } else {
            format!("crate::{}", island.module_path)
        };
        let name = &island.component;
        out.push_str(&format!(
            "    registry.register(\n\
                 \"{}\",\n\
                 {prefix}::__frosh_hydrate_{name},\n\
                 {prefix}::__frosh_inner_{name},\n\
             );\n",
            name
        ));
    }
    out.push_str(
        "    registry\n\
         }\n\n\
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
             state_json: &str,\n\
         ) -> ::core::result::Result<usize, ::frosh::wasm_bindgen::JsValue> {\n\
             ::frosh::hydrate_root_with_json(&root, state_json)\n\
                 .map_err(|e| ::frosh::wasm_bindgen::JsValue::from_str(&e))\n\
         }\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{discover_islands, generate_island_registry, generate_islands_manifest};

    // [spec:frosh:req:islands.discovery/test]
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

        let registry_src = generate_island_registry(&found);
        assert!(registry_src.contains("crate::islands::counter_box::__frosh_hydrate_counter_box"));
        assert!(registry_src.contains("pub fn frosh_hydrate_document()"));
        assert!(registry_src.contains("pub fn frosh_hydrate_root("));
        assert_eq!(registry_src.matches("#[cfg(browser)]").count(), 3);
        assert!(!registry_src.contains("target_arch"));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:islands.client-boot/test]
    #[test]
    fn island_less_apps_get_a_warning_free_registry() {
        let registry_src = generate_island_registry(&[]);
        assert!(registry_src.contains("let registry = ::frosh::IslandRegistry::default();"));
        assert!(!registry_src.contains("let mut registry"));
        assert!(!registry_src.contains("registry.register("));
    }
}
