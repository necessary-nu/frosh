use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const DEFAULT_FROSH_GIT: &str = "https://github.com/necessary-nu/frosh";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitConfig {
    pub target_dir: PathBuf,
    pub name: Option<String>,
    pub force: bool,
    pub frosh_path: Option<PathBuf>,
}

impl InitConfig {
    pub fn for_dir(target_dir: impl Into<PathBuf>) -> Self {
        Self {
            target_dir: target_dir.into(),
            name: None,
            force: false,
            frosh_path: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitOutput {
    pub project_dir: PathBuf,
    pub package_name: String,
    pub created_files: Vec<PathBuf>,
}

pub fn sanitize_package_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(ch, '-' | '_' | ' ' | '.') && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        return "frosh-app".to_owned();
    }
    if trimmed.as_bytes()[0].is_ascii_digit() {
        format!("app-{trimmed}")
    } else {
        trimmed
    }
}

fn resolve_package_name(config: &InitConfig) -> String {
    if let Some(explicit) = &config.name {
        return sanitize_package_name(explicit);
    }
    let dir_name = config
        .target_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != ".")
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
        })
        .unwrap_or_else(|| "frosh-app".to_owned());
    sanitize_package_name(&dir_name)
}

fn write_project_file(
    root: &Path,
    rel: &str,
    contents: &str,
    created: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let dest = root.join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, contents)?;
    created.push(dest);
    Ok(())
}

fn render_cargo_toml(package_name: &str, lib_ident: &str, frosh_path: Option<&Path>) -> String {
    let (frosh_dep, frosh_build_dep) = match frosh_path {
        Some(base) => {
            let frosh_crate = base.join("crates/frosh");
            let build_crate = base.join("crates/frosh-build");
            (
                format!(
                    "{{ path = {:?} }}",
                    frosh_crate.to_string_lossy().replace('\\', "/")
                ),
                format!(
                    "{{ path = {:?} }}",
                    build_crate.to_string_lossy().replace('\\', "/")
                ),
            )
        }
        None => (
            format!("{{ git = \"{DEFAULT_FROSH_GIT}\" }}"),
            format!("{{ git = \"{DEFAULT_FROSH_GIT}\" }}"),
        ),
    };

    format!(
        r#"[package]
name = "{package_name}"
version = "0.1.0"
edition = "2024"

[package.metadata.frosh]
state = "crate::state::AppState"

[lib]
name = "{lib_ident}"
path = "src/lib.rs"
crate-type = ["cdylib", "rlib"]

[[bin]]
name = "{package_name}"
path = "src/main.rs"

[profile.wasm-release]
inherits = "release"
opt-level = "z"
lto = true
codegen-units = 1
panic = "abort"
strip = true

[dependencies]
dioxus = {{ version = "0.7.10", default-features = false, features = ["macro", "html", "signals", "hooks"] }}
frosh = {frosh_dep}
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
tokio = {{ version = "1", features = ["macros", "rt-multi-thread"] }}
tracing = "0.1"
tracing-subscriber = {{ version = "0.3", features = ["env-filter"] }}

[build-dependencies]
frosh-build = {frosh_build_dep}
"#
    )
}

const GITIGNORE: &str = "/target
/dist
/static/styles.css
.DS_Store
";

const BUILD_RS: &str = r#"use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let islands = frosh_build::discover_islands(&manifest_dir).expect("discover src/islands");
    for island in &islands {
        println!("cargo:rerun-if-changed={}", island.source_file.display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("src/islands").display()
    );

    let registry = frosh_build::generate_island_registry(&islands);
    fs::write(out_dir.join("island_registry.rs"), registry).expect("write island_registry.rs");

    let assets_dir = manifest_dir.join("assets");
    let scss_entry = assets_dir.join("styles.scss");
    if scss_entry.is_file() {
        let compressed = env::var("PROFILE").as_deref() == Ok("release");
        let compiled = frosh_build::compile_scss_to_file(
            &scss_entry,
            &manifest_dir.join("static/styles.css"),
            std::slice::from_ref(&assets_dir),
            compressed,
        )
        .expect("compile assets/styles.scss");
        for directive in frosh_build::format_scss_rerun_directives(&compiled) {
            println!("{directive}");
        }
    }
}
"#;

const STYLES_SCSS: &str = r#":root {
  color-scheme: light dark;
  --bg: #ffffff;
  --fg: #111827;
  --muted: #6b7280;
  --accent: #0f766e;
  --border: #e5e7eb;
}

@media (prefers-color-scheme: dark) {
  :root {
    --bg: #0f172a;
    --fg: #f8fafc;
    --muted: #94a3b8;
    --accent: #2dd4bf;
    --border: #1e293b;
  }
}

* {
  box-sizing: border-box;
}

body {
  margin: 0;
  font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  background: var(--bg);
  color: var(--fg);
  line-height: 1.6;
}

.site-header {
  border-bottom: 1px solid var(--border);
  padding: 1rem 1.5rem;
  display: flex;
  align-items: center;
  justify-content: space-between;

  a {
    color: inherit;
    text-decoration: none;
    font-weight: 600;
  }

  nav {
    display: flex;
    gap: 1rem;
  }
}

.site-main {
  max-width: 48rem;
  margin: 3rem auto;
  padding: 0 1.5rem;
}

.hero {
  display: flex;
  flex-direction: column;
  gap: 1rem;

  h1 {
    margin: 0;
    font-size: 2.25rem;
  }

  p {
    margin: 0;
    color: var(--muted);
  }
}

.counter {
  display: inline-flex;
  align-items: center;
  gap: 0.75rem;
  margin-top: 1rem;
  padding: 0.75rem 1rem;
  border: 1px solid var(--border);
  border-radius: 0.5rem;

  button {
    font: inherit;
    font-weight: 600;
    padding: 0.35rem 0.75rem;
    border-radius: 0.375rem;
    border: 1px solid var(--accent);
    background: transparent;
    color: var(--accent);
    cursor: pointer;
  }

  span {
    min-width: 2rem;
    text-align: center;
    font-weight: 700;
  }
}

.error-page {
  text-align: center;
  padding: 4rem 1rem;

  h1 {
    font-size: 3rem;
    margin: 0;
  }
}
"#;

const FAVICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <rect width="64" height="64" rx="14" fill="#0f766e"/>
  <path d="M18 44V20h28v6H25v4h17v6H25v8z" fill="#f8fafc"/>
</svg>
"##;

const STATE_RS: &str = r#"#[derive(Clone, Default)]
pub struct AppState {}
"#;

const ISLANDS_MOD_RS: &str = r#"pub mod counter;

pub use counter::Counter;
"#;

const COUNTER_ISLAND_RS: &str = r#"use frosh::prelude::*;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "counter",
            button {
                r#type: "button",
                onclick: move |_| count -= 1,
                "-1"
            }
            span { "{count}" }
            button {
                r#type: "button",
                onclick: move |_| count += 1,
                "+1"
            }
        }
    }
}
"#;

const APP_WRAPPER_RS: &str = r#"use frosh::prelude::*;

use crate::state::AppState;

pub fn app_wrapper(ctx: &Context<AppState>, children: Element) -> Element {
    let styles_href = ctx.asset("/styles.css");

    rsx! {
        Document { lang: "en",
            head {
                meta { charset: "utf-8" }
                meta { name: "viewport", content: "width=device-width, initial-scale=1.0" }
                title { "Frosh App" }
                link { rel: "icon", href: "/favicon.svg", r#type: "image/svg+xml" }
                link { rel: "stylesheet", href: "{styles_href}" }
            }
            body {
                {children}
            }
        }
    }
}
"#;

const LAYOUT_RS: &str = r#"use frosh::prelude::*;

use crate::state::AppState;

pub fn layout(_ctx: &Context<AppState>, children: Element) -> Element {
    rsx! {
        header { class: "site-header",
            a { href: "/", "Frosh" }
            nav {
                a { href: "/", "Home" }
                a { href: "/api/hello?name=Frosh", "API" }
            }
        }
        main { class: "site-main",
            {children}
        }
    }
}
"#;

const ERROR_RS: &str = r#"use frosh::poem::{Error, Response};
use frosh::prelude::*;

use crate::state::AppState;

pub async fn error(ctx: Context<AppState>, err: Error) -> Response {
    let status = err.status().as_u16();
    let heading = if status == 404 {
        "Page not found"
    } else {
        "Internal server error"
    };

    ctx.render_error(
        &err,
        rsx! {
            Head {
                title { "{status} - {heading}" }
            }
            section { class: "error-page",
                h1 { "{status}" }
                p { "{heading}" }
                a { href: "/", "Back to home" }
            }
        },
    )
}
"#;

fn render_index_rs(package_name: &str) -> String {
    format!(
        r#"use frosh::prelude::*;

use crate::islands::Counter;
use crate::state::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {{
    rsx! {{
        Head {{
            title {{ "Welcome to {package_name}" }}
            meta {{ name: "description", content: "Built with Frosh" }}
        }}
        section {{ class: "hero",
            h1 {{ "Welcome to {package_name}" }}
            p {{
                "Edit "
                code {{ "src/routes/index.rs" }}
                " or "
                code {{ "src/islands/counter.rs" }}
                " to get started."
            }}
            Counter {{ initial: 3 }}
        }}
    }}
}}
"#
    )
}

const API_HELLO_RS: &str = r#"use frosh::poem::Response;
use frosh::prelude::*;

use crate::state::AppState;

pub async fn get(ctx: Context<AppState>) -> Response {
    let name = ctx.query_param("name").unwrap_or_else(|| "world".to_owned());
    let body = serde_json::json!({
        "message": format!("Hello, {name}!"),
    })
    .to_string();

    Response::builder()
        .content_type("application/json; charset=utf-8")
        .body(body)
}
"#;

const APP_RS: &str = r#"use std::path::Path;

use frosh::prelude::*;

use crate::routes::build_fs_router;
use crate::state::AppState;

pub fn build_app() -> App<AppState> {
    let static_dir = Path::new("static");
    let manifest = AssetManifest::from_dir(static_dir).unwrap_or_default();

    let mut app = App::<AppState>::new()
        .asset_manifest(manifest)
        .rsx_app_wrapper(crate::routes::_app::app_wrapper);

    let dist_assets = Path::new("dist/assets");
    if dist_assets.is_dir() {
        app = app.with(static_files(dist_assets));
    }
    let manifest_json = Path::new("dist/frosh-assets.json");
    if let Ok(boot) = ClientBootConfig::from_build_manifest(manifest_json) {
        app = app.client_boot(boot);
    }

    app.with(static_files(static_dir))
        .fs_routes(build_fs_router())
        .not_found(|ctx| async move {
            let err: frosh::poem::Error = HttpError::not_found("Page not found").into();
            crate::routes::_error::error(ctx, err).await
        })
}
"#;

const LIB_RS: &str = r#"pub mod islands;
pub mod routes;
pub mod state;

#[cfg(not(target_arch = "wasm32"))]
pub mod app;

pub mod generated {
    include!(concat!(env!("OUT_DIR"), "/island_registry.rs"));
}

#[cfg(target_arch = "wasm32")]
pub use generated::{build_island_registry, frosh_hydrate_document, frosh_hydrate_root};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use frosh::poem::http::StatusCode;

    use crate::app::build_app;

    #[tokio::test]
    async fn starter_routes_and_api_work() {
        let client = build_app().test_client();

        let home = client.get("/").send().await;
        home.assert_status(StatusCode::OK);
        let html = home.0.into_body().into_string().await.unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("data-frosh-island=\"Counter\""));

        let api = client.get("/api/hello?name=Rust").send().await;
        api.assert_status(StatusCode::OK);
        let body = api.0.into_body().into_string().await.unwrap();
        assert!(body.contains("Hello, Rust!"));

        let missing = client.get("/does-not-exist").send().await;
        missing.assert_status(StatusCode::NOT_FOUND);
        let err_html = missing.0.into_body().into_string().await.unwrap();
        assert!(err_html.contains("404"));
    }
}
"#;

fn render_main_rs(lib_ident: &str) -> String {
    format!(
        r#"use {lib_ident}::app::build_app;

#[tokio::main]
async fn main() -> std::io::Result<()> {{
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let port = std::env::var("PORT").unwrap_or_else(|_| "8000".to_owned());
    let addr = format!("0.0.0.0:{{port}}");
    tracing::info!("Listening on http://127.0.0.1:{{port}}");
    build_app().listen(&addr).await
}}
"#
    )
}

// [spec:frosh:req:cli.init]
pub fn run_init(config: &InitConfig) -> io::Result<InitOutput> {
    let root = &config.target_dir;
    if !config.force && root.join("Cargo.toml").exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "refusing to overwrite existing Cargo.toml in {} (pass --force to overwrite)",
                root.display()
            ),
        ));
    }

    fs::create_dir_all(root)?;
    let package_name = resolve_package_name(config);
    let lib_ident = package_name.replace('-', "_");
    let mut created = Vec::new();

    write_project_file(root, ".gitignore", GITIGNORE, &mut created)?;
    write_project_file(
        root,
        "Cargo.toml",
        &render_cargo_toml(&package_name, &lib_ident, config.frosh_path.as_deref()),
        &mut created,
    )?;
    write_project_file(root, "build.rs", BUILD_RS, &mut created)?;
    write_project_file(root, "assets/styles.scss", STYLES_SCSS, &mut created)?;
    write_project_file(root, "static/favicon.svg", FAVICON_SVG, &mut created)?;
    write_project_file(root, "src/state.rs", STATE_RS, &mut created)?;
    write_project_file(root, "src/islands/mod.rs", ISLANDS_MOD_RS, &mut created)?;
    write_project_file(
        root,
        "src/islands/counter.rs",
        COUNTER_ISLAND_RS,
        &mut created,
    )?;
    write_project_file(root, "src/routes/_app.rs", APP_WRAPPER_RS, &mut created)?;
    write_project_file(root, "src/routes/_layout.rs", LAYOUT_RS, &mut created)?;
    write_project_file(root, "src/routes/_error.rs", ERROR_RS, &mut created)?;
    write_project_file(
        root,
        "src/routes/index.rs",
        &render_index_rs(&package_name),
        &mut created,
    )?;
    write_project_file(root, "src/routes/api/hello.rs", API_HELLO_RS, &mut created)?;
    write_project_file(root, "src/app.rs", APP_RS, &mut created)?;
    write_project_file(root, "src/lib.rs", LIB_RS, &mut created)?;
    write_project_file(
        root,
        "src/main.rs",
        &render_main_rs(&lib_ident),
        &mut created,
    )?;

    if let Some(routes_mod) =
        frosh_build::write_routes_module(root, Some("crate::state::AppState"))?
    {
        created.push(routes_mod);
    }

    Ok(InitOutput {
        project_dir: root.clone(),
        package_name,
        created_files: created,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{InitConfig, run_init, sanitize_package_name};

    static INIT_TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = INIT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "frosh_init_test_{}_{}_{}",
            std::process::id(),
            id,
            label
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn sanitize_package_name_normalizes_inputs() {
        assert_eq!(sanitize_package_name("My App!"), "my-app");
        assert_eq!(sanitize_package_name("123-demo"), "app-123-demo");
        assert_eq!(sanitize_package_name("___"), "frosh-app");
        assert_eq!(sanitize_package_name("cool_site"), "cool-site");
    }

    // [spec:frosh:req:cli.init/test]
    #[test]
    fn init_scaffolds_project_and_guards_overwrite() {
        let dir = temp_dir("my-frosh-app");
        let cfg = InitConfig::for_dir(&dir);
        let output = run_init(&cfg).expect("init new project");

        assert!(output.package_name.ends_with("my-frosh-app"));
        for rel in [
            ".gitignore",
            "Cargo.toml",
            "build.rs",
            "assets/styles.scss",
            "static/favicon.svg",
            "src/state.rs",
            "src/app.rs",
            "src/lib.rs",
            "src/main.rs",
            "src/islands/mod.rs",
            "src/islands/counter.rs",
            "src/routes/mod.rs",
            "src/routes/_app.rs",
            "src/routes/_layout.rs",
            "src/routes/_error.rs",
            "src/routes/index.rs",
            "src/routes/api/hello.rs",
        ] {
            assert!(
                dir.join(rel).is_file(),
                "expected scaffolded file {rel} to exist"
            );
        }

        let cargo_toml = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(cargo_toml.contains("[package.metadata.frosh]"));
        assert!(cargo_toml.contains("[profile.wasm-release]"));
        assert!(cargo_toml.contains("crate-type = [\"cdylib\", \"rlib\"]"));

        let routes_mod = fs::read_to_string(dir.join("src/routes/mod.rs")).unwrap();
        assert!(routes_mod.contains("#[path = \"index.rs\"]"));
        assert!(routes_mod.contains("#[path = \"api/hello.rs\"]"));
        assert!(
            routes_mod
                .contains("pub fn build_fs_router() -> ::frosh::FsRouter<crate::state::AppState>")
        );

        let islands = frosh_build::discover_islands(&dir).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component, "Counter");

        let err = run_init(&cfg).expect_err("second init without --force must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);

        let mut forced = InitConfig::for_dir(&dir);
        forced.force = true;
        forced.name = Some("custom-demo".to_owned());
        forced.frosh_path = Some(PathBuf::from("/workspace/frosh"));
        let second = run_init(&forced).expect("forced init succeeds");
        assert_eq!(second.package_name, "custom-demo");
        let updated = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(updated.contains("name = \"custom-demo\""));
        assert!(updated.contains("/workspace/frosh/crates/frosh"));

        let _ = fs::remove_dir_all(&dir);
    }
}
