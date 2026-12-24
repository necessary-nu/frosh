use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use frosh_core::island::FroshPageState;
use frosh_core::serde_json::Value;

use crate::base_path::BasePath;
use crate::fingerprint::AssetManifest;
use crate::island_preloads::{island_part_name, preload_fetch_link};
use crate::request_path::escape_path;

/// What `wasm-bindgen` calls the files that it writes for an app, whatever the app
/// itself is called.
// [spec:frosh:req:cli.client-name]
pub const CLIENT_NAME: &str = "client";

pub(crate) const RUNTIME_URL: &str = "/_frosh/runtime.js";

/// The script that starts the WASM module, by its URL before it gets a hash.
pub(crate) fn glue_url() -> String {
    format!("/_frosh/{CLIENT_NAME}.js")
}

fn wasm_url() -> String {
    format!("/_frosh/{CLIENT_NAME}_bg.wasm")
}

// [spec:frosh:req:islands.client-boot]
// [spec:frosh:req:islands.js-island]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientBootConfig {
    pub runtime_js: String,
    pub wasm_js: Option<String>,
    pub wasm_bg: Option<String>,
    /// The code of each Rust island that is not in `wasm_bg`, by its name.
    pub islands: BTreeMap<String, String>,
    pub js_islands: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct PreparedClientBoot {
    pub(crate) config: ClientBootConfig,
    full_js_manifest_json: String,
}

impl PreparedClientBoot {
    pub(crate) fn new(config: ClientBootConfig) -> Self {
        let full_js_manifest_json = if config.js_islands.is_empty() {
            "{}".to_owned()
        } else {
            let raw = frosh_core::serde_json::to_string(&config.js_islands)
                .unwrap_or_else(|_| "{}".to_owned());
            frosh_core::island::escape_json_for_script(&raw)
        };
        Self {
            config,
            full_js_manifest_json,
        }
    }

    pub(crate) fn render_boot_script_for_state(
        &self,
        state: &FroshPageState,
        has_client_nav: bool,
        shell_head: &str,
        csp_nonce: Option<&str>,
        timing: ScriptTiming,
    ) -> Option<String> {
        let js_modules: Vec<&str> = state.js_islands.iter().map(|i| i.module.as_str()).collect();
        let mut body = pass_shell_head(shell_head);
        body.push_str(&self.config.document_boot_body(
            !state.islands.is_empty(),
            &js_modules,
            has_client_nav,
            Some(&self.full_js_manifest_json),
        ));
        module_script(&body, csp_nonce, timing)
    }

    /// `shell_head` is there if the boundary turns client navigation on, and
    /// holds what the page replaced in the head of its shell.
    // [spec:frosh:req:ssr.streaming-islands]
    // [spec:frosh:req:ssr.streaming-late-content]
    // [spec:frosh:req:partials.page-head]
    pub(crate) fn render_boundary_script(
        &self,
        state: &FroshPageState,
        page_has_islands: bool,
        shell_head: Option<&str>,
        csp_nonce: Option<&str>,
    ) -> Option<String> {
        let js_modules: Vec<&str> = state.js_islands.iter().map(|i| i.module.as_str()).collect();
        let installs_client_nav = shell_head.is_some();
        let mut body = pass_shell_head(shell_head.unwrap_or_default());
        body.push_str(&self.config.runtime_prelude(
            &js_modules,
            installs_client_nav,
            Some(&self.full_js_manifest_json),
        ));
        let raw_state =
            frosh_core::serde_json::to_string(state).unwrap_or_else(|_| "{}".to_owned());
        let state_literal = encode_js_string(&raw_state);
        let rust_boot = self
            .config
            .wasm_start()
            .map(|start| format!("{start}frosh_hydrate_root(document,{state_literal});"));
        if !state.islands.is_empty()
            && let Some(boot) = &rust_boot
        {
            body.push_str(boot);
        } else if installs_client_nav && let Some(start) = self.config.lazy_wasm_start() {
            body.push_str(&start);
        }
        if !js_modules.is_empty() {
            body.push_str(&format!(
                "await hydrateJsIslands(document,JSON.parse({state_literal}),window.__froshJsManifest);"
            ));
            // A Rust island of the page mounts the ones in its closed slots.
            if state.islands.is_empty()
                && page_has_islands
                && let Some(boot) = &rust_boot
            {
                body.push_str(boot);
            }
        }
        module_script(&body, csp_nonce, ScriptTiming::Immediate)
    }

    pub(crate) fn render_preload_links(
        &self,
        state: &FroshPageState,
        has_client_nav: bool,
    ) -> Option<String> {
        self.config.render_preload_links(state, has_client_nav)
    }
}

/// When a module script runs. The browser holds one back until the whole
/// document has arrived, which on a streamed page means its slowest boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScriptTiming {
    AfterDocument,
    Immediate,
}

/// What the boot scripts, `js/runtime.js` and the WASM module share. All of
/// them read a name as unset until one of them sets it, but an element with
/// that id is a property of the window too, until the window has its own.
const WINDOW_HANDLES: [&str; 18] = [
    "__froshHeadRecords",
    "__froshHeldSignals",
    "__froshHydrateJsRoot",
    "__froshHydrateRoot",
    "__froshIslands",
    "__froshJsManifest",
    "__froshLoadIsland",
    "__froshLoadWasm",
    "__froshMarkLinks",
    "__froshOwnNodes",
    "__froshReplaceNodes",
    "__froshShellHead",
    "__froshSignals",
    "__froshSignalValues",
    "__froshUnmountWasmIsland",
    "__froshWasm",
    "__froshWasmReplaceSignals",
    "__froshWasmWriteSignal",
];

// [spec:frosh:req:security.user-html]
fn claim_window_handles() -> String {
    format!("for(const n of {WINDOW_HANDLES:?})if(!Object.hasOwn(window,n))window[n]=undefined;")
}

fn pass_shell_head(shell_head: &str) -> String {
    if shell_head.is_empty() {
        return String::new();
    }
    format!("window.__froshShellHead={};", encode_js_string(shell_head))
}

fn module_script(body: &str, csp_nonce: Option<&str>, timing: ScriptTiming) -> Option<String> {
    if body.is_empty() {
        return None;
    }
    let async_attr = match timing {
        ScriptTiming::AfterDocument => "",
        ScriptTiming::Immediate => " async",
    };
    let nonce_attr = match csp_nonce {
        Some(n) if !n.is_empty() => format!(" nonce=\"{}\"", escape_html_attr(n)),
        _ => String::new(),
    };
    let claim = claim_window_handles();
    Some(format!(
        "<script type=\"module\"{async_attr}{nonce_attr}>{claim}{body}</script>"
    ))
}

pub(crate) fn escape_html_attr(value: &str) -> String {
    if !value.contains(['&', '"', '<', '>']) {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn encode_js_string(value: &str) -> String {
    let raw = frosh_core::serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
    frosh_core::island::escape_json_for_script(&raw)
}

/// The island that the asset at `url_path` is. A file that islands share or load
/// later has its `hash` in its name before it is built into the app.
// [spec:frosh:req:islands.js-asset-urls]
fn js_island_name<'a>(url_path: &'a str, hash: &str) -> Option<&'a str> {
    let name = url_path.strip_prefix("/_frosh/js/")?.strip_suffix(".js")?;
    (!name.is_empty() && !name.ends_with(&format!(".{hash}"))).then_some(name)
}

impl ClientBootConfig {
    // [spec:frosh:req:cli.client-name]
    pub fn from_manifest(assets: &AssetManifest) -> Option<Self> {
        let find = |url: &str| assets.has(url).then(|| assets.asset(url));
        let runtime_js = find(RUNTIME_URL);
        let wasm_js = find(&glue_url());
        let js_islands: BTreeMap<String, String> = assets
            .iter()
            .filter_map(|(key, hash)| {
                let name = js_island_name(key, hash)?;
                let url = assets.asset(key).replacen(key, &escape_path(key), 1);
                Some((name.to_owned(), url))
            })
            .collect();
        if runtime_js.is_none() && wasm_js.is_none() && js_islands.is_empty() {
            return None;
        }
        Some(Self {
            runtime_js: runtime_js.unwrap_or_else(|| assets.asset(RUNTIME_URL)),
            wasm_js,
            wasm_bg: find(&wasm_url()),
            islands: (assets.iter())
                .filter_map(|(key, hash)| Some((island_part_name(key, hash)?, key)))
                .map(|(name, url)| (name.to_owned(), url.clone()))
                .collect(),
            js_islands,
        })
    }

    // [spec:frosh:req:app.base-path+1]
    pub(crate) fn served_below(self, base_path: &BasePath) -> Self {
        let add_to = |url: String| base_path.add_to(&url);
        Self {
            runtime_js: add_to(self.runtime_js),
            wasm_js: self.wasm_js.map(add_to),
            wasm_bg: self.wasm_bg.map(add_to),
            islands: (self.islands.into_iter())
                .map(|(name, url)| (name, add_to(url)))
                .collect(),
            js_islands: self
                .js_islands
                .into_iter()
                .map(|(name, url)| (name, add_to(url)))
                .collect(),
        }
    }

    // [spec:frosh:req:cli.client-name]
    pub fn from_build_manifest(path: &Path) -> io::Result<Self> {
        crate::client_build::warn_unless_current(path);
        let raw = fs::read_to_string(path)?;
        let json: Value = frosh_core::serde_json::from_str(&raw).map_err(io::Error::other)?;
        let entries = json
            .get("entries")
            .and_then(|v| v.as_object())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing entries object"))?;

        let text = |entry: &Value, field| Some(entry.get(field)?.as_str()?.to_owned());
        let find = |url: &str| text(entries.get(url)?, "hashed_path");
        let js_islands = entries.iter().filter_map(|(url, entry)| {
            let hash = text(entry, "hash").unwrap_or_default();
            let name = js_island_name(url, &hash)?;
            Some((name.to_owned(), escape_path(&text(entry, "hashed_path")?)))
        });
        Ok(Self {
            runtime_js: find(RUNTIME_URL).unwrap_or_else(|| RUNTIME_URL.to_owned()),
            wasm_js: find(&glue_url()),
            wasm_bg: find(&wasm_url()),
            islands: (entries.iter())
                .filter_map(|(url, entry)| {
                    let hash = text(entry, "hash")?;
                    Some((island_part_name(url, &hash)?.to_owned(), url.clone()))
                })
                .collect(),
            js_islands: js_islands.collect(),
        })
    }

    pub fn render_boot_script(
        &self,
        has_islands: bool,
        has_client_nav: bool,
        csp_nonce: Option<&str>,
    ) -> Option<String> {
        let body = self.document_boot_body(has_islands, &[], has_client_nav, None);
        module_script(&body, csp_nonce, ScriptTiming::AfterDocument)
    }

    // [spec:frosh:req:islands.js-island]
    pub fn render_boot_script_for_state(
        &self,
        state: &FroshPageState,
        has_client_nav: bool,
        csp_nonce: Option<&str>,
    ) -> Option<String> {
        let js_modules: Vec<&str> = state.js_islands.iter().map(|i| i.module.as_str()).collect();
        let body =
            self.document_boot_body(!state.islands.is_empty(), &js_modules, has_client_nav, None);
        module_script(&body, csp_nonce, ScriptTiming::AfterDocument)
    }

    pub fn render_preload_links(
        &self,
        state: &FroshPageState,
        has_client_nav: bool,
    ) -> Option<String> {
        let has_rust_islands = !state.islands.is_empty();
        let has_js_islands = !state.js_islands.is_empty();
        if !has_rust_islands && !has_js_islands && !has_client_nav {
            return None;
        }
        let mut out = String::new();
        if has_client_nav || has_js_islands {
            out.push_str(&format!(
                "<link rel=\"modulepreload\" href=\"{}\">",
                escape_html_attr(&self.runtime_js)
            ));
        }
        if has_rust_islands {
            if let Some(ref wasm_js) = self.wasm_js {
                out.push_str(&format!(
                    "<link rel=\"modulepreload\" href=\"{}\">",
                    escape_html_attr(wasm_js)
                ));
            }
            if let Some(ref wasm_bg) = self.wasm_bg {
                out.push_str(&preload_fetch_link(wasm_bg));
            }
        }
        if has_js_islands {
            let mut seen = HashSet::new();
            for item in &state.js_islands {
                if seen.insert(item.module.as_str())
                    && let Some(url) = self.js_islands.get(&item.module)
                {
                    out.push_str(&format!(
                        "<link rel=\"modulepreload\" href=\"{}\">",
                        escape_html_attr(url)
                    ));
                }
            }
        }
        if out.is_empty() { None } else { Some(out) }
    }

    fn runtime_prelude(
        &self,
        js_modules: &[&str],
        has_client_nav: bool,
        cached_full_manifest: Option<&str>,
    ) -> String {
        let mut body = String::new();
        let need_js_runtime =
            !js_modules.is_empty() || (has_client_nav && !self.js_islands.is_empty());
        let mut runtime_imports = Vec::new();
        if has_client_nav {
            runtime_imports.push("installClientNav");
        }
        if need_js_runtime {
            runtime_imports.push("hydrateJsIslands");
        }
        if !runtime_imports.is_empty() {
            body.push_str(&format!(
                "import{{{}}}from{};",
                runtime_imports.join(","),
                encode_js_string(&self.runtime_js)
            ));
        }

        if need_js_runtime {
            let owned_manifest;
            let safe_manifest: &str = if has_client_nav {
                if let Some(cached) = cached_full_manifest {
                    cached
                } else {
                    let raw = frosh_core::serde_json::to_string(&self.js_islands)
                        .unwrap_or_else(|_| "{}".to_owned());
                    owned_manifest = frosh_core::island::escape_json_for_script(&raw);
                    &owned_manifest
                }
            } else {
                let mut active_map: BTreeMap<&str, &str> = BTreeMap::new();
                for module in js_modules {
                    if let Some(url) = self.js_islands.get(*module) {
                        active_map.insert(*module, url.as_str());
                    }
                }
                let raw = frosh_core::serde_json::to_string(&active_map)
                    .unwrap_or_else(|_| "{}".to_owned());
                owned_manifest = frosh_core::island::escape_json_for_script(&raw);
                &owned_manifest
            };
            body.push_str(&format!(
                "window.__froshJsManifest=Object.assign(window.__froshJsManifest||{{}},{safe_manifest});"
            ));
        }

        if has_client_nav {
            body.push_str("installClientNav(window);");
        }
        body
    }

    fn wasm_init_arg(&self) -> String {
        match &self.wasm_bg {
            Some(wasm_bg) => format!("{{module_or_path:{}}}", encode_js_string(wasm_bg)),
            None => String::new(),
        }
    }

    /// Starts the WASM module and hydrates the document. Scripts on one page
    /// share `__froshWasm`, since a second `init` before the first finishes
    /// would replace the instance that live islands run in. An island of the
    /// document that throws must not reject it: every later script awaits it.
    fn wasm_start(&self) -> Option<String> {
        let wasm_js = encode_js_string(self.wasm_js.as_deref()?);
        let init_arg = self.wasm_init_arg();
        Some(format!(
            "import init,{{frosh_hydrate_document,frosh_hydrate_root}}from{wasm_js};\
             await(window.__froshWasm??=init({init_arg}).then(()=>{{\
             window.__froshHydrateRoot=(r,s)=>frosh_hydrate_root(r,s);\
             try{{frosh_hydrate_document();}}catch(e){{reportError(e);}}}}));"
        ))
    }

    /// Lets the runtime start the WASM module once a swap brings in an island.
    /// Neither script may set `__froshHydrateRoot` ahead of the document's own
    /// hydration: while it is missing, the runtime withholds the islands it
    /// swaps in, which that hydration would pair with the wrong state.
    // [spec:frosh:req:partials.swap-modes-and-head+3]
    fn lazy_wasm_start(&self) -> Option<String> {
        let wasm_js = encode_js_string(self.wasm_js.as_deref()?);
        let init_arg = self.wasm_init_arg();
        Some(format!(
            "window.__froshLoadWasm=async()=>{{const m=await import({wasm_js});\
             await(window.__froshWasm??=m.default({init_arg}).then(()=>{{\
             window.__froshHydrateRoot=(r,s)=>m.frosh_hydrate_root(r,s);\
             try{{m.frosh_hydrate_document();}}catch(e){{reportError(e);}}}}));}};"
        ))
    }

    fn document_boot_body(
        &self,
        has_rust_islands: bool,
        js_modules: &[&str],
        has_client_nav: bool,
        cached_full_manifest: Option<&str>,
    ) -> String {
        let mut body = self.runtime_prelude(js_modules, has_client_nav, cached_full_manifest);
        let wasm = if has_rust_islands {
            self.wasm_start()
        } else if has_client_nav {
            self.lazy_wasm_start()
        } else {
            None
        };
        body.push_str(wasm.as_deref().unwrap_or_default());
        if !js_modules.is_empty() {
            body.push_str("await hydrateJsIslands(document,null,window.__froshJsManifest);");
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{ClientBootConfig, PreparedClientBoot};
    use crate::AssetManifest;

    #[test]
    fn preload_hints_match_eager_island_assets_only() {
        let mut manifest = AssetManifest::default();
        manifest.insert("/_frosh/runtime.js", "rt1");
        manifest.insert("/_frosh/client.js", "js1");
        manifest.insert("/_frosh/client_bg.wasm", "ws1");
        manifest.insert("/_frosh/js/Chart.js", "ch1");
        manifest.insert("/_frosh/js/Unused.js", "un1");
        let prepared = PreparedClientBoot::new(ClientBootConfig::from_manifest(&manifest).unwrap());

        let empty_state = frosh_core::island::FroshPageState::default();
        assert!(prepared.render_preload_links(&empty_state, false).is_none());

        let nav_preloads = prepared.render_preload_links(&empty_state, true).unwrap();
        assert!(nav_preloads.contains("href=\"/_frosh/runtime.js?__frosh=rt1\""));
        assert!(!nav_preloads.contains("client_bg.wasm"));

        let mut rust_and_js = frosh_core::island::FroshPageState::default();
        rust_and_js
            .islands
            .push(frosh_core::island::IslandInstance {
                id: 0,
                name: "Counter".to_owned(),
                key: None,
                props: frosh_core::serde_json::json!({}),
            });
        rust_and_js
            .js_islands
            .push(frosh_core::island::JsIslandInstance {
                id: 0,
                module: "Chart".to_owned(),
                export: Some("default".to_owned()),
                key: None,
                props: frosh_core::serde_json::json!({}),
            });
        let full_preloads = prepared.render_preload_links(&rust_and_js, false).unwrap();
        assert!(
            full_preloads.contains("rel=\"modulepreload\" href=\"/_frosh/client.js?__frosh=js1\"")
        );
        assert!(
            full_preloads.contains("rel=\"preload\" href=\"/_frosh/client_bg.wasm?__frosh=ws1\"")
        );
        assert!(full_preloads.contains("href=\"/_frosh/js/Chart.js?__frosh=ch1\""));
        assert!(!full_preloads.contains("Unused.js"));
    }

    // [spec:frosh:req:security.user-html/test]
    #[test]
    fn boot_scripts_claim_every_shared_handle() -> Result<(), String> {
        struct Report {
            scripts: Vec<String>,
            used: Vec<String>,
        }

        /// Every `__frosh` property a source reads from or writes to the window.
        fn window_handles(source: &str) -> impl Iterator<Item = String> {
            source.match_indices(".__frosh").filter_map(|(dot, _)| {
                let owner = source[..dot].trim_end_matches('?');
                let is_window = ["window", "globalThis", "env"]
                    .iter()
                    .any(|name| owner.ends_with(name));
                let name = source[dot + 1..].chars();
                is_window.then(|| {
                    name.take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect()
                })
            })
        }

        fn produce() -> Report {
            let mut manifest = AssetManifest::default();
            manifest.insert("/_frosh/client.js", "js1");
            let config = ClientBootConfig::from_manifest(&manifest).unwrap();
            let state = frosh_core::island::FroshPageState::default();
            let mut scripts = vec![
                config.render_boot_script(true, true, None).unwrap(),
                config.render_boot_script(false, true, None).unwrap(),
            ];
            scripts.extend(PreparedClientBoot::new(config).render_boundary_script(
                &state,
                false,
                Some(""),
                None,
            ));
            let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
            let used = ["../../js", "../frosh-client/src", "src"]
                .iter()
                .flat_map(|dir| std::fs::read_dir(crates.join(dir)).unwrap())
                .map(|file| file.unwrap().path())
                .filter(|path| {
                    let name = path.to_string_lossy();
                    name.ends_with(".rs") || name.ends_with(".js") && !name.ends_with(".test.js")
                })
                .flat_map(|path| {
                    window_handles(&std::fs::read_to_string(path).unwrap()).collect::<Vec<_>>()
                })
                .collect();
            Report { scripts, used }
        }

        fn assert_report(Report { scripts, used }: Report) -> Result<(), String> {
            if used.is_empty() {
                return Err("no source uses a handle".to_owned());
            }
            for script in scripts {
                let (claim, _) = script
                    .split_once("window[n]=undefined;")
                    .ok_or_else(|| format!("nothing is claimed: {script}"))?;
                for name in &used {
                    if !claim.contains(&format!("\"{name}\"")) {
                        return Err(format!("an element's id can stand in for {name}: {claim}"));
                    }
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.streaming-islands/test]
    #[test]
    fn boot_scripts_share_one_wasm_instance() -> Result<(), String> {
        struct Report {
            document: String,
            client_nav: String,
            boundary: String,
        }

        fn produce() -> Report {
            let mut manifest = AssetManifest::default();
            manifest.insert("/_frosh/client.js", "js1");
            manifest.insert("/_frosh/client_bg.wasm", "ws1");
            let config = ClientBootConfig::from_manifest(&manifest).unwrap();
            let mut state = frosh_core::island::FroshPageState::default();
            state.islands.push(frosh_core::island::IslandInstance {
                id: 4,
                name: "Counter".to_owned(),
                key: None,
                props: frosh_core::serde_json::json!({}),
            });
            Report {
                document: config.render_boot_script(true, false, None).unwrap(),
                client_nav: config.render_boot_script(false, true, None).unwrap(),
                boundary: PreparedClientBoot::new(config)
                    .render_boundary_script(&state, false, None, None)
                    .unwrap(),
            }
        }

        fn assert_report(
            Report {
                document,
                client_nav,
                boundary,
            }: Report,
        ) -> Result<(), String> {
            for script in [document, client_nav, boundary] {
                if script.matches("module_or_path").count() != 1
                    || !script.contains("await(window.__froshWasm??=")
                {
                    return Err(format!("the script may start a second instance: {script}"));
                }
                if !script.contains("frosh_hydrate_document();}catch(e){reportError(e);}") {
                    return Err(format!("one broken island stops the page: {script}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[test]
    fn late_client_nav_can_hydrate_the_next_page() -> Result<(), String> {
        struct Report {
            boundary: String,
        }

        fn produce() -> Report {
            let mut manifest = AssetManifest::default();
            manifest.insert("/_frosh/client.js", "js1");
            let config = ClientBootConfig::from_manifest(&manifest).unwrap();
            let state = frosh_core::island::FroshPageState::default();
            Report {
                boundary: PreparedClientBoot::new(config)
                    .render_boundary_script(&state, false, Some("<title>Shop</title>"), None)
                    .unwrap(),
            }
        }

        fn assert_report(Report { boundary }: Report) -> Result<(), String> {
            let head = boundary.find("window.__froshShellHead=\"\\u003ctitle\\u003eShop");
            if head.is_none() || head > boundary.find("installClientNav(window);") {
                return Err(format!(
                    "the runtime must find the shell's head: {boundary}"
                ));
            }
            if !boundary.contains("installClientNav(window);")
                || !boundary.contains("window.__froshHydrateRoot=")
            {
                return Err(format!("the next page's islands stay dead: {boundary}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[test]
    fn late_js_islands_are_known_to_rust_ones() -> Result<(), String> {
        struct Report {
            beside_rust: String,
            alone: String,
        }

        fn produce() -> Report {
            let mut manifest = AssetManifest::default();
            manifest.insert("/_frosh/client.js", "js1");
            let config = ClientBootConfig::from_manifest(&manifest).unwrap();
            let boot = PreparedClientBoot::new(config);
            let mut state = frosh_core::island::FroshPageState::default();
            state.js_islands.push(frosh_core::JsIslandInstance {
                id: 0,
                module: "/chart.js".to_owned(),
                export: None,
                props: frosh_core::serde_json::Value::Null,
                key: None,
            });
            let script = |page_has_islands| {
                boot.render_boundary_script(&state, page_has_islands, None, None)
                    .unwrap()
            };
            Report {
                beside_rust: script(true),
                alone: script(false),
            }
        }

        fn assert_report(Report { beside_rust, alone }: Report) -> Result<(), String> {
            let mount = beside_rust.find("await hydrateJsIslands(document,");
            let share = beside_rust.find("frosh_hydrate_root(document,");
            if mount.is_none() || share < mount {
                return Err(format!(
                    "JS islands should not wait for WASM: {beside_rust}"
                ));
            }
            if alone.contains("frosh_hydrate_root") {
                return Err(format!("a page without Rust islands loads WASM: {alone}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.swap-modes-and-head+3/test]
    #[test]
    fn swaps_hydrate_only_after_the_document() -> Result<(), String> {
        struct Report {
            eager: String,
            lazy: String,
        }

        fn produce() -> Report {
            let mut manifest = AssetManifest::default();
            manifest.insert("/_frosh/client.js", "js1");
            let config = ClientBootConfig::from_manifest(&manifest).unwrap();
            Report {
                eager: config.render_boot_script(true, true, None).unwrap(),
                lazy: config.render_boot_script(false, true, None).unwrap(),
            }
        }

        fn assert_report(Report { eager, lazy }: Report) -> Result<(), String> {
            if !lazy.contains("window.__froshLoadWasm=async()=>") {
                return Err(format!("the runtime cannot start the module: {lazy}"));
            }
            for script in [eager, lazy] {
                let (before, after) = script
                    .split_once("window.__froshHydrateRoot=")
                    .ok_or_else(|| format!("a swap cannot hydrate: {script}"))?;
                if !before.ends_with(".then(()=>{") || !after.contains("frosh_hydrate_document();")
                {
                    return Err(format!("a swap may hydrate before the document: {script}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.client-name/test]
    #[test]
    fn only_the_client_itself_is_started() -> Result<(), String> {
        const FILES: [&str; 10] = [
            "/_frosh/a_bg.wasm",
            "/_frosh/client.js",
            "/_frosh/client_bg.wasm",
            "/_frosh/islands/Counter.h1.wasm",
            "/_frosh/islands/client.js",
            "/_frosh/islands/client_bg.wasm",
            "/_frosh/islands/shared-0.h1.wasm",
            "/_frosh/runtime.js",
            "/_frosh/z.js",
            "/_frosh/z_bg.wasm",
        ];

        struct Report {
            built: ClientBootConfig,
            embedded: ClientBootConfig,
        }

        fn produce() -> Report {
            let mut assets = AssetManifest::default();
            let mut entries = frosh_core::serde_json::Map::new();
            for url in FILES {
                assets.insert(url, "h1");
                let entry = frosh_core::serde_json::json!({ "hashed_path": url, "hash": "h1" });
                entries.insert(url.to_owned(), entry);
            }
            let file = std::env::temp_dir().join(format!("frosh-client-{}", std::process::id()));
            let manifest = frosh_core::serde_json::json!({ "entries": entries });
            std::fs::write(&file, manifest.to_string()).unwrap();
            let built = ClientBootConfig::from_build_manifest(&file).unwrap();
            let _ = std::fs::remove_file(&file);
            Report {
                built,
                embedded: ClientBootConfig::from_manifest(&assets).unwrap(),
            }
        }

        fn assert_report(Report { built, embedded }: Report) -> Result<(), String> {
            let expected = |suffix: &str| ClientBootConfig {
                runtime_js: format!("/_frosh/runtime.js{suffix}"),
                wasm_js: Some(format!("/_frosh/client.js{suffix}")),
                wasm_bg: Some(format!("/_frosh/client_bg.wasm{suffix}")),
                islands: [("Counter", "/_frosh/islands/Counter.h1.wasm")]
                    .map(|(name, url)| (name.to_owned(), url.to_owned()))
                    .into(),
                js_islands: Default::default(),
            };
            if built != expected("") || embedded != expected("?__frosh=h1") {
                return Err(format!("the browser loads {built:?} or {embedded:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.js-asset-urls/test]
    #[test]
    fn js_islands_are_found_under_any_name() -> Result<(), String> {
        struct Report {
            built: BTreeMap<String, String>,
            embedded: BTreeMap<String, String>,
        }

        const FILES: [(&str, &str, &str); 4] = [
            ("/_frosh/js/C#.js", "/_frosh/js/C#.a1.js", "a1"),
            (
                "/_frosh/js/chunk-50%.js",
                "/_frosh/js/chunk-50%.b2.js",
                "b2",
            ),
            ("/_frosh/js/lazy-X.c3.js", "/_frosh/js/lazy-X.c3.js", "c3"),
            (
                "/_frosh/js/charts/Pie.js",
                "/_frosh/js/charts/Pie.d4.js",
                "d4",
            ),
        ];

        fn produce() -> Report {
            let mut assets = AssetManifest::default();
            let mut entries = frosh_core::serde_json::Map::new();
            for (url, hashed_path, hash) in FILES {
                assets.insert(url, hash);
                let entry = frosh_core::serde_json::json!({
                    "hashed_path": hashed_path,
                    "hash": hash,
                });
                entries.insert(url.to_owned(), entry);
            }
            let file = std::env::temp_dir().join(format!("frosh-boot-{}", std::process::id()));
            let manifest = frosh_core::serde_json::json!({ "entries": entries });
            std::fs::write(&file, manifest.to_string()).unwrap();
            let built = ClientBootConfig::from_build_manifest(&file).unwrap();
            let _ = std::fs::remove_file(&file);
            Report {
                built: built.js_islands,
                embedded: ClientBootConfig::from_manifest(&assets).unwrap().js_islands,
            }
        }

        fn assert_report(Report { built, embedded }: Report) -> Result<(), String> {
            let built: Vec<_> = built
                .iter()
                .map(|(name, url)| format!("{name} {url}"))
                .collect();
            let expected = [
                "C# /_frosh/js/C%23.a1.js",
                "charts/Pie /_frosh/js/charts/Pie.d4.js",
                "chunk-50% /_frosh/js/chunk-50%25.b2.js",
            ];
            if built != expected {
                return Err(format!("expected the three islands: {built:?}"));
            }
            for (name, file) in [("C#", "C%23.js"), ("chunk-50%", "chunk-50%25.js")] {
                let url = embedded.get(name).map(String::as_str).unwrap_or_default();
                if !url.starts_with(&format!("/_frosh/js/{file}")) {
                    return Err(format!("the browser cannot load {name}: {embedded:?}"));
                }
            }
            if embedded.len() != expected.len() {
                return Err(format!("a chunk is no island: {embedded:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn boot_config_escapes_html_and_js_asset_urls() -> Result<(), String> {
        struct Report {
            preloads: String,
            script: String,
        }

        fn produce() -> Report {
            let mut js_islands = std::collections::BTreeMap::new();
            js_islands.insert("Chart".to_owned(), "/_frosh/js/a\"b</script>.js".to_owned());
            let cfg = ClientBootConfig {
                runtime_js: "/_frosh/rt\"</script>.js".to_owned(),
                wasm_js: Some("/_frosh/app\"</script>.js".to_owned()),
                wasm_bg: Some("/_frosh/app\"</script>_bg.wasm".to_owned()),
                islands: BTreeMap::new(),
                js_islands,
            };
            let mut state = frosh_core::island::FroshPageState::default();
            state.islands.push(frosh_core::island::IslandInstance {
                id: 0,
                name: "Counter".to_owned(),
                key: None,
                props: frosh_core::serde_json::json!({}),
            });
            state.js_islands.push(frosh_core::island::JsIslandInstance {
                id: 0,
                module: "Chart".to_owned(),
                export: Some("default".to_owned()),
                key: None,
                props: frosh_core::serde_json::json!({}),
            });
            Report {
                preloads: cfg.render_preload_links(&state, true).unwrap_or_default(),
                script: cfg
                    .render_boot_script_for_state(&state, true, Some("n\"x"))
                    .unwrap_or_default(),
            }
        }

        fn assert_report(Report { preloads, script }: Report) -> Result<(), String> {
            if preloads.contains("</script>") || !preloads.contains("&quot;") {
                return Err(format!("preloads must HTML-escape asset URLs: {preloads}"));
            }
            let inner = script
                .strip_prefix("<script type=\"module\" nonce=\"n&quot;x\">")
                .and_then(|s| s.strip_suffix("</script>"))
                .ok_or_else(|| format!("unexpected script wrapper: {script}"))?;
            if inner.contains("</script>") || !inner.contains("\\u003c") {
                return Err(format!("boot script body must escape </script>: {inner}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
