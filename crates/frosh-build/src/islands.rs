use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredIsland {
    pub component: String,
    pub module_path: String,
    pub source_file: PathBuf,
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn collect_colocated_island_files(routes_dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if !routes_dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(routes_dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("_islands") {
                collect_rs_files(&path, out)?;
            } else {
                collect_colocated_island_files(&path, out)?;
            }
        }
    }
    Ok(())
}

fn extract_island_components(source: &str) -> Vec<String> {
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

fn file_to_module_path(root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file);
    let mut parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.first().map(String::as_str) == Some("src") {
        parts.remove(0);
    }
    if let Some(last) = parts.last_mut() {
        if let Some(stem) = last.strip_suffix(".rs") {
            *last = stem.to_owned();
        }
        if last == "mod" {
            parts.pop();
        }
    }
    parts.join("::")
}

// [spec:frosh:req:islands.discovery]
pub fn discover_islands(project_root: &Path) -> io::Result<Vec<DiscoveredIsland>> {
    let mut files = Vec::new();
    for root_dir in [
        project_root.join("islands"),
        project_root.join("src/islands"),
    ] {
        collect_rs_files(&root_dir, &mut files)?;
    }
    for routes_dir in [project_root.join("routes"), project_root.join("src/routes")] {
        collect_colocated_island_files(&routes_dir, &mut files)?;
    }
    files.sort();
    files.dedup();

    let mut islands = Vec::new();
    for file in files {
        let source = fs::read_to_string(&file)?;
        let module_path = file_to_module_path(project_root, &file);
        for component in extract_island_components(&source) {
            islands.push(DiscoveredIsland {
                component,
                module_path: module_path.clone(),
                source_file: file.clone(),
            });
        }
    }
    islands.sort_by(|a, b| {
        a.component
            .cmp(&b.component)
            .then_with(|| a.module_path.cmp(&b.module_path))
    });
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
        assert!(manifest.contains("module_path: \"routes::blog::_islands::CommentForm\""));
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
