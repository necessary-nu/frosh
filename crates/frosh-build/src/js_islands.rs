use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use walkdir::DirEntry;

use crate::island_folders::island_folders;
use crate::js_framework::detect_js_adapter;
use crate::routes::routes_root;
use crate::source_files::{entries_below, url_path};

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
    if file_name.ends_with(".d.ts") || file_name.contains(".test.") || file_name.contains(".spec.")
    {
        return false;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    JS_EXTENSIONS.contains(&ext)
}

// [spec:frosh:req:islands.js-bundle+1]
// [spec:frosh:req:islands.colocated-folders]
pub fn discover_js_islands(project_root: &Path) -> io::Result<Vec<DiscoveredJsIsland>> {
    let mut dirs: Vec<(PathBuf, String)> = ["js_islands", "islands", "src/islands"]
        .map(|dir| (project_root.join(dir), String::new()))
        .into();
    for (folder, module) in island_folders(&routes_root(project_root))? {
        dirs.push((folder, format!("{module}/")));
    }
    let mut islands = Vec::new();
    for (scan_root, prefix) in dirs {
        let visible = |entry: &DirEntry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0 || !name.starts_with(['_', '.'])
        };
        for entry in entries_below(&scan_root, visible) {
            let entry = entry?;
            if !entry.file_type().is_file() || !is_js_island_file(entry.path()) {
                continue;
            }
            let file = entry.into_path();
            let source = fs::read_to_string(&file)?;
            let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
            let mut name = prefix.clone() + &url_path(&scan_root, &file)?;
            name.truncate(name.len() - ext.len() - 1);
            islands.push(DiscoveredJsIsland {
                name,
                rel_path: url_path(project_root, &file)?,
                adapter: detect_js_adapter(&source, &file),
                source_file: file,
            });
        }
    }
    islands.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    islands.dedup_by(|a, b| a.name == b.name);
    Ok(islands)
}

/// The files of all JavaScript islands and those they import by a relative path,
/// directly or not. Bundlers do not agree on a way to ask them.
// [spec:frosh:req:cli.smart-dev-watcher+12]
pub fn js_island_sources(project_root: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let islands = discover_js_islands(project_root)?;
    let mut pending: Vec<PathBuf> = islands.into_iter().map(|i| i.source_file).collect();
    let mut sources = BTreeSet::new();
    while let Some(file) = pending.pop() {
        let Ok(file) = fs::canonicalize(file) else {
            continue;
        };
        if sources.insert(file.clone())
            && is_js_island_file(&file)
            && let Ok(source) = fs::read_to_string(&file)
            && let Some(dir) = file.parent()
        {
            let texts = source.split(['"', '\'', '`']);
            let imports = texts.filter(|text| text.starts_with("./") || text.starts_with("../"));
            pending.extend(imports.filter_map(|import| imported_file(&dir.join(import))));
        }
    }
    Ok(sources)
}

/// The file that an import means, whose ending may be left out or be that of the
/// script compiled from it.
fn imported_file(path: &Path) -> Option<PathBuf> {
    let with_endings = JS_EXTENSIONS.iter().flat_map(|ending| {
        let mut complete = path.as_os_str().to_owned();
        complete.push(format!(".{ending}"));
        let index = path.join("index").with_extension(ending);
        [complete.into(), path.with_extension(ending), index]
    });
    let mut candidates = std::iter::once(path.to_path_buf()).chain(with_endings);
    candidates.find(|path| path.is_file())
}

// [spec:frosh:req:islands.js-bundle+1]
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

// [spec:frosh:req:islands.js-bundle+1]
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

/// `import` is how the shim's bundler finds the island's source file. The shim
/// takes exports that may not be there out of the module, since bundlers warn of
/// `__mod.mount` if there is none.
// [spec:frosh:req:islands.js-bundle+1]
// [spec:frosh:req:islands.js-fallback]
// [spec:frosh:req:partials.kept-island-props]
pub fn generate_js_island_entry_shim(
    island: &DiscoveredJsIsland,
    adapter_override: JsFrameworkAdapter,
    import: &str,
) -> Option<String> {
    let effective = match adapter_override {
        JsFrameworkAdapter::Auto => island.adapter,
        other => other,
    };
    match effective {
        JsFrameworkAdapter::Auto | JsFrameworkAdapter::Vanilla => None,
        JsFrameworkAdapter::Preact => Some(format!(
            "import {{ h, hydrate, render }} from \"preact\";\n\
             import * as __mod from {import:?};\n\n\
             export function mount(el, props, ctx) {{\n\
               const {{ mount: ownMount, default: main }} = __mod;\n\
               if (typeof ownMount === \"function\") return ownMount(el, props, ctx);\n\
               const exportName = (ctx && ctx.exportName) || \"default\";\n\
               const Comp = __mod[exportName] || main;\n\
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
               return {{\n\
                 update: (next) => render(h(Comp, next || {{}}), el),\n\
                 unmount: () => render(null, el),\n\
               }};\n\
             }}\n"
        )),
        JsFrameworkAdapter::React => Some(format!(
            "import React from \"react\";\n\
             import {{ createRoot, hydrateRoot }} from \"react-dom/client\";\n\
             import * as __mod from {import:?};\n\n\
             export function mount(el, props, ctx) {{\n\
               const {{ mount: ownMount, default: main }} = __mod;\n\
               if (typeof ownMount === \"function\") return ownMount(el, props, ctx);\n\
               const exportName = (ctx && ctx.exportName) || \"default\";\n\
               const Comp = __mod[exportName] || main;\n\
               if (typeof Comp !== \"function\") {{\n\
                 throw new Error(\"Frosh JS island missing React component export: \" + exportName);\n\
               }}\n\
               const element = React.createElement(Comp, props || {{}});\n\
               const root = ctx && ctx.hasSsr ? hydrateRoot(el, element) : createRoot(el);\n\
               if (!(ctx && ctx.hasSsr)) root.render(element);\n\
               return {{\n\
                 update: (next) => root.render(React.createElement(Comp, next || {{}})),\n\
                 unmount: () => root.unmount(),\n\
               }};\n\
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
        generate_js_island_entry_shim, generate_js_islands_manifest, js_island_sources,
    };

    // [spec:frosh:req:islands.js-bundle+1/test]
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

        assert!(generate_js_island_entry_shim(&found[0], JsFrameworkAdapter::Auto, "/a").is_none());
        let preact_shim =
            generate_js_island_entry_shim(&found[1], JsFrameworkAdapter::Auto, "/a").unwrap();
        assert!(preact_shim.contains("from \"preact\""));
        assert!(preact_shim.contains("hydrate(vnode, el)"));
        let react_shim =
            generate_js_island_entry_shim(&found[2], JsFrameworkAdapter::Auto, "/a").unwrap();
        assert!(react_shim.contains("from \"react-dom/client\""));

        let manifest = generate_js_islands_manifest(&found);
        assert!(manifest.contains("name: \"KeyboardPicker\""));
        assert!(manifest.contains("rel_path: \"js_islands/KeyboardPicker.tsx\""));

        let reruns = format_js_island_rerun_directives(&dir, &found);
        assert!(reruns.iter().any(|r| r.contains("KeyboardPicker.tsx")));
        assert!(reruns.iter().any(|r| r.ends_with("js_islands")));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:islands.js-bundle+1/test]
    #[test]
    fn frameworks_are_told_by_the_jsx_setting() -> Result<(), String> {
        use JsFrameworkAdapter::{Preact, React, Vanilla};

        const PLAIN: &str = "export default () => <b/>;";
        const REACT: &str = "{ \"compilerOptions\": { \"jsxImportSource\": \"react\" } }";
        /// The config of a project, if any, an island in it, and whose it is.
        const ISLANDS: [(&str, &str, &str, JsFrameworkAdapter); 16] = [
            ("", "", PLAIN, Preact),
            ("deno.json", REACT, PLAIN, React),
            ("../tsconfig.json", REACT, PLAIN, React),
            (
                "tsconfig.json",
                "{ \"extends\": \"./base.json\" }",
                PLAIN,
                React,
            ),
            (
                "deno.jsonc",
                "{\n// \"jsxImportSource\": \"react\"\n\"jsxImportSource\": \"npm:preact@10\" }",
                PLAIN,
                Preact,
            ),
            // The transform is React's own unless it is told of another.
            ("tsconfig.json", "{ \"jsx\": \"react-jsx\" }", PLAIN, React),
            (
                "deno.json",
                REACT,
                "import { h } from 'preact'; export default () => <b/>;",
                Preact,
            ),
            (
                "deno.json",
                REACT,
                "/** @jsxImportSource preact */ export default () => <b/>;",
                Preact,
            ),
            (
                "deno.json",
                REACT,
                "// @frosh-adapter preact\nexport default () => <b/>;",
                Preact,
            ),
            ("deno.json", REACT, "export function mount(el) {}", Vanilla),
            (
                "",
                "",
                "/** @jsxImportSource react */ export default () => <b/>;",
                React,
            ),
            (
                "",
                "",
                "/* @jsxImportSource npm:react@19 */ export default () => <b/>;",
                React,
            ),
            (
                "",
                "",
                "/** @jsxImportSource preact */ import { useId } from \"react\";",
                Preact,
            ),
            (
                "",
                "",
                "import { motion } from \"motion/react\"; export default 1;",
                React,
            ),
            (
                "",
                "",
                "import { createRoot } from 'react-dom/client';",
                React,
            ),
            (
                "",
                "",
                "import { list } from './react/list.ts'; export default 1;",
                Preact,
            ),
        ];

        struct Report {
            found: Vec<JsFrameworkAdapter>,
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-jsx-{}", std::process::id()));
            let found = ISLANDS.iter().map(|(config, setting, island, _)| {
                let project = root.join("app");
                fs::create_dir_all(project.join("js_islands")).unwrap();
                fs::write(project.join("base.json"), REACT).unwrap();
                fs::write(project.join("js_islands/One.tsx"), island).unwrap();
                if !config.is_empty() {
                    fs::write(project.join(config), setting).unwrap();
                }
                let islands = discover_js_islands(&project).unwrap();
                fs::remove_dir_all(&root).unwrap();
                islands[0].adapter
            });
            Report {
                found: found.collect(),
            }
        }

        fn assert_report(Report { found }: Report) -> Result<(), String> {
            for ((config, setting, island, expected), found) in ISLANDS.iter().zip(found) {
                if found != *expected {
                    return Err(format!("{found:?} for {island} with {config:?}: {setting}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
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
            let shim = generate_js_island_entry_shim(
                &islands[0],
                JsFrameworkAdapter::Preact,
                "./js_islands/Picker.mjs",
            )
            .unwrap();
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

    // [spec:frosh:req:partials.kept-island-props/test]
    #[test]
    fn component_shims_take_new_props_and_unmount() -> Result<(), String> {
        struct Report {
            outcomes: [String; 2],
        }

        fn produce() -> Report {
            let dir =
                std::env::temp_dir().join(format!("frosh_js_new_props_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for (file, source) in [
                (
                    "node_modules/preact/index.mjs",
                    "export const h = (component, props) => component(props);\n\
                     export const render = (node, el) => el.log.push(`render ${node}`);\n\
                     export const hydrate = (node, el) => el.log.push(`hydrate ${node}`);\n",
                ),
                (
                    "node_modules/preact/package.json",
                    r#"{ "exports": "./index.mjs" }"#,
                ),
                (
                    "node_modules/react/index.mjs",
                    "export default { createElement: (component, props) => component(props) };\n",
                ),
                (
                    "node_modules/react/package.json",
                    r#"{ "exports": "./index.mjs" }"#,
                ),
                (
                    "node_modules/react-dom/client.mjs",
                    "export const createRoot = (el) => ({\n\
                       render: (node) => el.log.push(`render ${node}`),\n\
                       unmount: () => el.log.push('render null'),\n\
                     });\n\
                     export const hydrateRoot = (el, node) => {\n\
                       el.log.push(`hydrate ${node}`);\n\
                       return createRoot(el);\n\
                     };\n",
                ),
                (
                    "node_modules/react-dom/package.json",
                    r#"{ "exports": { "./client": "./client.mjs" } }"#,
                ),
                (
                    "js_islands/Price.mjs",
                    "export default ({ currency }) => currency;\n",
                ),
                (
                    "main.mjs",
                    "const { mount } = await import(process.argv[2]);\n\
                     const el = { log: [] };\n\
                     const mounted = mount(el, { currency: 'NOK' }, { hasSsr: true });\n\
                     mounted.update({ currency: 'SEK' });\n\
                     mounted.unmount();\n\
                     console.log(el.log.join(', '));\n",
                ),
            ] {
                let path = dir.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, source).unwrap();
            }
            let islands = discover_js_islands(&dir).unwrap();
            let adapters = [
                (JsFrameworkAdapter::Preact, "./preact.mjs"),
                (JsFrameworkAdapter::React, "./react.mjs"),
            ];
            let outcomes = adapters.map(|(adapter, file)| {
                let import = "./js_islands/Price.mjs";
                let shim = generate_js_island_entry_shim(&islands[0], adapter, import).unwrap();
                fs::write(dir.join(file), shim).unwrap();
                let output = std::process::Command::new("node")
                    .args(["main.mjs", file])
                    .current_dir(&dir)
                    .output()
                    .unwrap();
                String::from_utf8([output.stdout, output.stderr].concat()).unwrap()
            });
            let _ = fs::remove_dir_all(&dir);
            Report { outcomes }
        }

        fn assert_report(Report { outcomes }: Report) -> Result<(), String> {
            for outcome in outcomes {
                if outcome.trim() != "hydrate NOK, render SEK, render null" {
                    return Err(format!("the component should render again: {outcome:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn js_sources_include_what_islands_import() -> Result<(), String> {
        struct Report {
            sources: Vec<String>,
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-js-src-{}", std::process::id()));
            let app = root.join("app");
            for (file, text) in [
                (
                    "app/js_islands/Chart.tsx",
                    "// It doesn't use \"../lib/unused\".\n\
                     import axis from '../lib/axis';\n\
                     import { scale } from \"../../shared/scale.js\";\n\
                     import data from './data.json';\n\
                     import 'preact'; import './gone';",
                ),
                ("app/js_islands/data.json", "{}"),
                ("app/lib/axis/index.ts", "await import(`../tick.mjs`)"),
                ("app/lib/tick.mjs", "import '../js_islands/Chart.tsx'"),
                ("app/lib/other.ts", ""),
                ("shared/scale.ts", ""),
            ] {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let sources = js_island_sources(&app).unwrap();
            let base = fs::canonicalize(&root).unwrap();
            let sources = sources.iter().map(|file| file.strip_prefix(&base).unwrap());
            let sources = sources.map(|file| file.display().to_string()).collect();
            let _ = fs::remove_dir_all(&root);
            Report { sources }
        }

        fn assert_report(Report { sources }: Report) -> Result<(), String> {
            let expected = [
                "app/js_islands/Chart.tsx",
                "app/js_islands/data.json",
                "app/lib/axis/index.ts",
                "app/lib/tick.mjs",
                "shared/scale.ts",
            ];
            if sources != expected {
                return Err(format!("the sources are {sources:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
