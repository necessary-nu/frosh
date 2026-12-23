use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsFrameworkAdapter {
    #[default]
    Auto,
    Vanilla,
    Preact,
    React,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredJsIsland {
    pub name: String,
    pub rel_path: String,
    pub source_file: PathBuf,
    pub adapter: JsFrameworkAdapter,
}

const JS_EXTENSIONS: &[&str] = &["js", "mjs", "ts", "tsx", "jsx"];

fn is_js_island_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if file_name.starts_with('_')
        || file_name.ends_with(".d.ts")
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
    {
        return false;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    JS_EXTENSIONS.contains(&ext)
}

fn collect_js_files(dir: &Path, out: &mut Vec<(PathBuf, PathBuf)>, root: &Path) -> io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('_') || name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_js_files(&path, out, root)?;
        } else if is_js_island_file(&path) {
            out.push((root.to_path_buf(), path));
        }
    }
    Ok(())
}

pub fn detect_js_adapter(source: &str, ext: &str) -> JsFrameworkAdapter {
    for line in source.lines().take(24) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("// @frosh-adapter") {
            match rest.trim().to_ascii_lowercase().as_str() {
                "preact" => return JsFrameworkAdapter::Preact,
                "react" => return JsFrameworkAdapter::React,
                "vanilla" => return JsFrameworkAdapter::Vanilla,
                _ => {}
            }
        }
    }
    if source.contains("export function mount")
        || source.contains("export async function mount")
        || source.contains("export const mount")
    {
        return JsFrameworkAdapter::Vanilla;
    }
    if matches!(ext, "tsx" | "jsx") {
        if source.contains("from \"react\"")
            || source.contains("from 'react'")
            || source.contains("from \"react-dom\"")
            || source.contains("from 'react-dom'")
        {
            return JsFrameworkAdapter::React;
        }
        return JsFrameworkAdapter::Preact;
    }
    JsFrameworkAdapter::Vanilla
}

fn logical_js_island_name(scan_root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(scan_root).unwrap_or(file);
    let unix = rel.to_string_lossy().replace('\\', "/");
    for ext in JS_EXTENSIONS {
        let suffix = format!(".{ext}");
        if let Some(stem) = unix.strip_suffix(&suffix) {
            return stem.to_owned();
        }
    }
    unix
}

// [spec:frosh:req:islands.js-bundle]
pub fn discover_js_islands(project_root: &Path) -> io::Result<Vec<DiscoveredJsIsland>> {
    let mut found_files = Vec::new();
    for root_dir in [
        project_root.join("js_islands"),
        project_root.join("islands"),
        project_root.join("src/islands"),
    ] {
        collect_js_files(&root_dir, &mut found_files, &root_dir)?;
    }

    let mut islands = Vec::new();
    for (scan_root, file) in found_files {
        let source = fs::read_to_string(&file)?;
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        let name = logical_js_island_name(&scan_root, &file);
        let rel_path = file
            .strip_prefix(project_root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let adapter = detect_js_adapter(&source, ext);
        islands.push(DiscoveredJsIsland {
            name,
            rel_path,
            source_file: file,
            adapter,
        });
    }
    islands.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    islands.dedup_by(|a, b| a.name == b.name);
    Ok(islands)
}

// [spec:frosh:req:islands.js-bundle]
pub fn generate_js_islands_manifest(islands: &[DiscoveredJsIsland]) -> String {
    let mut out = String::from(
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub struct JsIslandManifestEntry {\n    pub name: &'static str,\n    pub rel_path: &'static str,\n}\n\npub const JS_ISLAND_MANIFEST: &[JsIslandManifestEntry] = &[\n",
    );
    for island in islands {
        out.push_str(&format!(
            "    JsIslandManifestEntry {{ name: {:?}, rel_path: {:?} }},\n",
            island.name, island.rel_path
        ));
    }
    out.push_str("];\n");
    out
}

// [spec:frosh:req:islands.js-bundle]
pub fn format_js_island_rerun_directives(
    project_root: &Path,
    islands: &[DiscoveredJsIsland],
) -> Vec<String> {
    let mut paths = Vec::new();
    for dir in [
        project_root.join("js_islands"),
        project_root.join("islands"),
        project_root.join("src/islands"),
    ] {
        if dir.is_dir() {
            paths.push(dir);
        }
    }
    for island in islands {
        paths.push(island.source_file.clone());
    }
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .map(|p| format!("cargo:rerun-if-changed={}", p.display()))
        .collect()
}

fn path_to_import_specifier(target: &Path) -> String {
    let canonical = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let normalized = canonical.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

// [spec:frosh:req:islands.js-bundle]
// [spec:frosh:req:islands.js-fallback]
pub fn generate_js_island_entry_shim(
    island: &DiscoveredJsIsland,
    adapter_override: JsFrameworkAdapter,
) -> Option<String> {
    let effective = match adapter_override {
        JsFrameworkAdapter::Auto => island.adapter,
        other => other,
    };
    let import_url = path_to_import_specifier(&island.source_file);
    match effective {
        JsFrameworkAdapter::Auto | JsFrameworkAdapter::Vanilla => None,
        JsFrameworkAdapter::Preact => Some(format!(
            "import {{ h, hydrate, render }} from \"preact\";\n\
             import * as __mod from {import_url:?};\n\n\
             export function mount(el, props, ctx) {{\n\
               if (typeof __mod.mount === \"function\") return __mod.mount(el, props, ctx);\n\
               const exportName = (ctx && ctx.exportName) || \"default\";\n\
               const Comp = __mod[exportName] || __mod.default;\n\
               if (typeof Comp !== \"function\") {{\n\
                 throw new Error(\"Frosh JS island missing Preact component export: \" + exportName);\n\
               }}\n\
               const vnode = h(Comp, props || {{}});\n\
               if (ctx && ctx.hasSsr) {{\n\
                 hydrate(vnode, el);\n\
               }} else {{\n\
                 el.replaceChildren();\n\
                 render(vnode, el);\n\
               }}\n\
               return () => render(null, el);\n\
             }}\n"
        )),
        JsFrameworkAdapter::React => Some(format!(
            "import React from \"react\";\n\
             import {{ createRoot, hydrateRoot }} from \"react-dom/client\";\n\
             import * as __mod from {import_url:?};\n\n\
             export function mount(el, props, ctx) {{\n\
               if (typeof __mod.mount === \"function\") return __mod.mount(el, props, ctx);\n\
               const exportName = (ctx && ctx.exportName) || \"default\";\n\
               const Comp = __mod[exportName] || __mod.default;\n\
               if (typeof Comp !== \"function\") {{\n\
                 throw new Error(\"Frosh JS island missing React component export: \" + exportName);\n\
               }}\n\
               const element = React.createElement(Comp, props || {{}});\n\
               const root = ctx && ctx.hasSsr ? hydrateRoot(el, element) : createRoot(el);\n\
               if (!(ctx && ctx.hasSsr)) root.render(element);\n\
               return () => root.unmount();\n\
             }}\n"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        JsFrameworkAdapter, discover_js_islands, format_js_island_rerun_directives,
        generate_js_island_entry_shim, generate_js_islands_manifest,
    };

    // [spec:frosh:req:islands.js-bundle/test]
    #[test]
    fn discovers_js_islands_detects_adapters_and_emits_shims() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-js-islands-{unique}"));
        fs::create_dir_all(dir.join("js_islands")).unwrap();
        fs::create_dir_all(dir.join("islands")).unwrap();

        fs::write(
            dir.join("js_islands/KeyboardPicker.tsx"),
            "// @frosh-adapter preact\nexport default function KeyboardPicker() { return null; }\n",
        )
        .unwrap();
        fs::write(
            dir.join("js_islands/_helper.ts"),
            "export const ignored = true;\n",
        )
        .unwrap();
        fs::write(
            dir.join("js_islands/KeyboardPicker.test.ts"),
            "export const ignoredTest = true;\n",
        )
        .unwrap();
        fs::write(
            dir.join("islands/Chart.ts"),
            "export function mount(el, props) { return () => {}; }\n",
        )
        .unwrap();
        fs::write(
            dir.join("islands/ReactWidget.tsx"),
            "import React from \"react\";\nexport default function ReactWidget() { return null; }\n",
        )
        .unwrap();

        let found = discover_js_islands(&dir).unwrap();
        let names: Vec<&str> = found.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Chart", "KeyboardPicker", "ReactWidget"]);
        assert_eq!(found[0].adapter, JsFrameworkAdapter::Vanilla);
        assert_eq!(found[1].adapter, JsFrameworkAdapter::Preact);
        assert_eq!(found[2].adapter, JsFrameworkAdapter::React);

        assert!(generate_js_island_entry_shim(&found[0], JsFrameworkAdapter::Auto).is_none());
        let preact_shim =
            generate_js_island_entry_shim(&found[1], JsFrameworkAdapter::Auto).unwrap();
        assert!(preact_shim.contains("from \"preact\""));
        assert!(preact_shim.contains("hydrate(vnode, el)"));
        let react_shim =
            generate_js_island_entry_shim(&found[2], JsFrameworkAdapter::Auto).unwrap();
        assert!(react_shim.contains("from \"react-dom/client\""));

        let manifest = generate_js_islands_manifest(&found);
        assert!(manifest.contains("name: \"KeyboardPicker\""));
        assert!(manifest.contains("rel_path: \"js_islands/KeyboardPicker.tsx\""));

        let reruns = format_js_island_rerun_directives(&dir, &found);
        assert!(reruns.iter().any(|r| r.contains("KeyboardPicker.tsx")));
        assert!(reruns.iter().any(|r| r.ends_with("js_islands")));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:islands.js-fallback/test]
    #[test]
    fn preact_components_replace_the_fallback() -> Result<(), String> {
        struct Report {
            outcome: String,
        }

        fn produce() -> Report {
            let dir =
                std::env::temp_dir().join(format!("frosh_js_fallback_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for (file, source) in [
                (
                    "node_modules/preact/package.json",
                    r#"{ "type": "module", "exports": "./index.js" }"#,
                ),
                // Like Preact, `render` leaves nodes it did not make in place.
                (
                    "node_modules/preact/index.js",
                    "export const h = (component) => component.name;\n\
                     export const render = (node, el) => el.children.unshift(node);\n\
                     export const hydrate = (node, el) => el.children.push(`hydrated ${node}`);\n",
                ),
                (
                    "js_islands/Picker.mjs",
                    "export default function Picker() {}\n",
                ),
                (
                    "main.mjs",
                    "import { mount } from './shim.mjs';\n\
                     const shown = (hasSsr) => {\n\
                       const el = {\n\
                         children: ['from the server'],\n\
                         replaceChildren(...nodes) { this.children = nodes; },\n\
                       };\n\
                       mount(el, {}, { hasSsr });\n\
                       return el.children.join(', ');\n\
                     };\n\
                     console.log(`${shown(false)}; ${shown(true)}`);\n",
                ),
            ] {
                let path = dir.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, source).unwrap();
            }
            let islands = discover_js_islands(&dir).unwrap();
            let shim =
                generate_js_island_entry_shim(&islands[0], JsFrameworkAdapter::Preact).unwrap();
            fs::write(dir.join("shim.mjs"), shim).unwrap();
            let output = std::process::Command::new("node")
                .arg("main.mjs")
                .current_dir(&dir)
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report {
                outcome: String::from_utf8([output.stdout, output.stderr].concat()).unwrap(),
            }
        }

        fn assert_report(Report { outcome }: Report) -> Result<(), String> {
            let expected = "Picker; from the server, hydrated Picker";
            if outcome.trim() != expected {
                return Err(format!("expected {expected:?}, got {outcome:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
