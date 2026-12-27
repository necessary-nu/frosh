use std::borrow::Cow;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use crate::enclosing_workspace::{EnclosingWorkspace, enclosing_workspace, grammar_profiles};
use crate::scaffold::{GITIGNORE_PATH, ScaffoldWriter};

const STATE_TYPE: &str = "crate::state::AppState";
const ROUTES_MODULE_PATH: &str = "src/routes/mod.rs";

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

/// Where a scaffolded app gets the frosh crates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FroshSource {
    Commit { git: String, rev: String },
    Checkout(PathBuf),
}

impl FroshSource {
    pub fn describe(&self) -> String {
        match self {
            Self::Commit { git, rev } => format!("{git} at commit {rev}"),
            Self::Checkout(path) => path.display().to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitOutput {
    pub project_dir: PathBuf,
    pub package_name: String,
    pub frosh: FroshSource,
    pub created_files: Vec<PathBuf>,
    pub replaced_files: Vec<PathBuf>,
    /// Lines an existing `.gitignore` lacked.
    pub gitignore_additions: Vec<String>,
    pub workspace: Option<EnclosingWorkspace>,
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

fn is_frosh_checkout(path: &Path) -> bool {
    path.join("crates/frosh/Cargo.toml").is_file()
}

/// `published` is the commit this CLI was built from, if others can fetch it,
/// and `built_from` the directory that held its source.
// [spec:frosh:req:cli.init-pinned-source]
fn frosh_source(
    frosh_path: Option<&Path>,
    published: Option<(&str, &str)>,
    built_from: &Path,
) -> io::Result<FroshSource> {
    if let Some(path) = frosh_path {
        let checkout = std::path::absolute(path)?;
        return if is_frosh_checkout(&checkout) {
            Ok(FroshSource::Checkout(checkout))
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("--frosh-path {} is not a frosh checkout", path.display()),
            ))
        };
    }
    if let Some((git, rev)) = published {
        return Ok(FroshSource::Commit {
            git: git.to_owned(),
            rev: rev.to_owned(),
        });
    }
    // Cargo deletes its own checkouts when it cleans its cache.
    if is_frosh_checkout(built_from) && !built_from.join(".cargo-ok").exists() {
        return Ok(FroshSource::Checkout(built_from.to_path_buf()));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "cannot tell which frosh the app should depend on, because this CLI was not built from a \
         commit that can be fetched; pass --frosh-path <checkout>",
    ))
}

// [spec:frosh:req:cli.generated-names]
fn dependency(frosh: &FroshSource, crate_name: &str) -> String {
    // Every JSON string is a TOML basic string; Rust's `{:?}` escapes are not.
    let quote = |text: &str| serde_json::Value::from(text).to_string();
    match frosh {
        FroshSource::Commit { git, rev } => {
            format!("{{ git = {}, rev = {} }}", quote(git), quote(rev))
        }
        FroshSource::Checkout(checkout) => {
            let path = checkout.join("crates").join(crate_name);
            let path = path.to_string_lossy().replace(MAIN_SEPARATOR, "/");
            format!("{{ path = {} }}", quote(&path))
        }
    }
}

fn standalone_profiles() -> String {
    format!(
        r#"
[profile.wasm-release]
inherits = "release"
opt-level = "z"
lto = true
codegen-units = 1
panic = "abort"

# These generate the grammars for syntax highlighting in the first build, which
# can take twice as long without this. Remove the lines if you turn off frosh's
# `markdown` feature: nothing else needs them.
{}"#,
        grammar_profiles()
    )
}

// [spec:frosh:req:app.test-client]
// [spec:frosh:req:cli.init-first-build+2]
fn render_cargo_toml(
    package_name: &str,
    lib_ident: &str,
    frosh: &FroshSource,
    profiles: &str,
) -> String {
    let frosh_dep = dependency(frosh, "frosh");
    let frosh_build_dep = dependency(frosh, "frosh-build");
    let frosh_dev_dep = format!(
        "{}, features = [\"test-support\"] }}",
        frosh_dep.trim_end_matches(" }")
    );
    format!(
        r#"[package]
name = "{package_name}"
version = "0.1.0"
edition = "2024"

[package.metadata.frosh]
state = "{STATE_TYPE}"

[lib]
name = "{lib_ident}"
path = "src/lib.rs"
crate-type = ["cdylib", "rlib"]

[[bin]]
name = "{package_name}"
path = "src/main.rs"
{profiles}
[dependencies]
frosh = {frosh_dep}
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
tokio = {{ version = "1", features = ["macros", "rt-multi-thread"] }}
tracing = "0.1"
tracing-subscriber = {{ version = "0.3", features = ["env-filter"] }}

[build-dependencies]
frosh-build = {frosh_build_dep}

[dev-dependencies]
frosh = {frosh_dev_dep}
"#
    )
}

const GITIGNORE: &str = "/target
/dist
/static/styles.css
.DS_Store
";

const BUILD_RS: &str = r#"fn main() {
    frosh_build::build();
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

// [spec:frosh:req:cli.single-binary-output+1]
// [spec:frosh:req:cli.dist-dir]
const APP_RS: &str = r#"use frosh::prelude::*;

use crate::routes::build_fs_router;
use crate::state::AppState;

pub fn build_app() -> App<AppState> {
    with_client_assets(App::<AppState>::new())
        .rsx_app_wrapper(crate::routes::_app::app_wrapper)
        .fs_routes(build_fs_router())
}

// `frosh build --embed` compiles the client assets into the binary.
#[cfg(frosh_embedded_assets)]
mod embedded {
    include!(env!("FROSH_EMBEDDED_ASSETS"));
}

#[cfg(frosh_embedded_assets)]
fn with_client_assets(app: App<AppState>) -> App<AppState> {
    let assets = embedded::embedded_assets();
    let manifest = AssetManifest::from_embedded(&assets);
    let boot = ClientBootConfig::from_manifest(&manifest);
    let mut app = app.asset_manifest(manifest);
    if let Some(boot) = boot {
        app = app.client_boot(boot);
    }
    app.with(static_files_embedded(assets))
}

// Any other build reads them from `dist/` in the directory the server is started in,
// or from the directory that DIST_DIR names.
#[cfg(not(frosh_embedded_assets))]
fn with_client_assets(app: App<AppState>) -> App<AppState> {
    use std::path::Path;

    let manifest = AssetManifest::from_dir(Path::new("static")).unwrap_or_default();
    let mut app = app.asset_manifest(manifest);
    let dist = std::env::var("DIST_DIR").unwrap_or_else(|_| "dist".to_owned());
    let dist = Path::new(&dist);
    if let Ok(boot) = ClientBootConfig::from_build_manifest(&dist.join("frosh-assets.json")) {
        app = app.with(static_files(dist.join("assets"))).client_boot(boot);
    }
    app.with(static_files("static"))
}
"#;

const LIB_RS: &str = r#"pub mod islands;
pub mod routes;

#[cfg(server)]
pub mod app;
#[cfg(server)]
pub mod state;

frosh::include_islands!();

#[cfg(all(test, server))]
mod tests {
    use frosh::poem::http::StatusCode;
    use frosh::test::TestAppContext;

    use crate::app::build_app;

    #[tokio::test]
    async fn starter_routes_and_api_work() {
        assert!(cfg!(server) && !cfg!(browser));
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
        assert!(err_html.contains("Page not found"));
        assert!(err_html.contains("<title>404"));
    }

    #[frosh::test]
    fn starter_counter_island_hydrates(cx: &TestAppContext) -> Result<(), String> {
        let app = cx.mount_app_with_islands(build_app(), crate::build_test_island_registry())?;
        let mut page = app.open("/")?;
        assert_eq!(page.find(".counter span")?.text(), "3");
        page.click(".counter button:last-of-type")?;
        assert_eq!(page.find(".counter span")?.text(), "4");
        Ok(())
    }
}
"#;

// [spec:frosh:req:cli.init-loopback]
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

    // Set HOST=0.0.0.0 to accept connections from other machines.
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port = std::env::var("PORT").unwrap_or_else(|_| "8000".to_owned());
    let addr = format!("{{host}}:{{port}}");
    tracing::info!("Listening on http://{{addr}}");
    build_app().listen(&addr).await
}}
"#
    )
}

fn scaffold_files(
    package_name: &str,
    frosh: &FroshSource,
    profiles: &str,
) -> Vec<(&'static str, Cow<'static, str>)> {
    let lib_ident = package_name.replace('-', "_");
    vec![
        (
            "Cargo.toml",
            render_cargo_toml(package_name, &lib_ident, frosh, profiles).into(),
        ),
        ("build.rs", BUILD_RS.into()),
        ("assets/styles.scss", STYLES_SCSS.into()),
        ("static/favicon.svg", FAVICON_SVG.into()),
        ("src/state.rs", STATE_RS.into()),
        ("src/islands/mod.rs", ISLANDS_MOD_RS.into()),
        ("src/islands/counter.rs", COUNTER_ISLAND_RS.into()),
        ("src/routes/_app.rs", APP_WRAPPER_RS.into()),
        ("src/routes/_layout.rs", LAYOUT_RS.into()),
        ("src/routes/_error.rs", ERROR_RS.into()),
        ("src/routes/index.rs", render_index_rs(package_name).into()),
        ("src/routes/api/hello.rs", API_HELLO_RS.into()),
        ("src/app.rs", APP_RS.into()),
        ("src/lib.rs", LIB_RS.into()),
        ("src/main.rs", render_main_rs(&lib_ident).into()),
    ]
}

fn write_scaffold(
    root: &Path,
    files: &[(&'static str, Cow<'static, str>)],
    writer: &mut ScaffoldWriter,
) -> io::Result<Vec<String>> {
    for (rel, contents) in files {
        writer.write(rel, contents.as_bytes())?;
    }
    let routes = frosh_build::scan_routes(root)?;
    let routes_module = frosh_build::generate_routes_module(&routes, STATE_TYPE)?;
    writer.write(ROUTES_MODULE_PATH, routes_module.as_bytes())?;
    writer.merge_gitignore(GITIGNORE)
}

// [spec:frosh:req:cli.init+1]
pub fn run_init(config: &InitConfig) -> io::Result<InitOutput> {
    let root = &config.target_dir;
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let frosh = frosh_source(
        config.frosh_path.as_deref(),
        option_env!("FROSH_SOURCE").and_then(|source| source.rsplit_once('#')),
        crate_dir.ancestors().nth(2).unwrap_or(crate_dir),
    )?;
    let package_name = resolve_package_name(config);
    let workspace = enclosing_workspace(root)?;
    let profiles = match workspace {
        Some(_) => String::new(),
        None => standalone_profiles(),
    };
    let files = scaffold_files(&package_name, &frosh, &profiles);
    let planned = files
        .iter()
        .map(|(rel, _)| *rel)
        .chain([ROUTES_MODULE_PATH, GITIGNORE_PATH])
        .collect();
    let mut writer = ScaffoldWriter::plan(root, planned, config.force)?;
    let gitignore_additions =
        write_scaffold(root, &files, &mut writer).map_err(|err| writer.interrupted(err))?;

    Ok(InitOutput {
        project_dir: root.clone(),
        package_name,
        frosh,
        created_files: writer.created_files(),
        replaced_files: writer.replaced_files(),
        gitignore_additions,
        workspace,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{
        FroshSource, InitConfig, frosh_source, render_cargo_toml, run_init, sanitize_package_name,
        standalone_profiles,
    };

    static INIT_TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    // [spec:frosh:req:cli.generated-names/test]
    #[cfg(unix)]
    #[test]
    fn manifest_keeps_a_backslash_in_the_checkout() -> Result<(), String> {
        struct Report {
            manifest: String,
        }

        fn produce() -> Report {
            let checkout = FroshSource::Checkout(PathBuf::from("/src/a\\b/frosh"));
            Report {
                manifest: render_cargo_toml("app", "app", &checkout, ""),
            }
        }

        fn assert_report(Report { manifest }: Report) -> Result<(), String> {
            let path = r#"frosh-build = { path = "/src/a\\b/frosh/crates/frosh-build" }"#;
            if !manifest.contains(path) {
                return Err(format!("expected {path} in {manifest}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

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

    // [spec:frosh:req:cli.init+1/test]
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
        assert!(!cargo_toml.contains("strip"));
        assert!(cargo_toml.contains("crate-type = [\"cdylib\", \"rlib\"]"));
        assert!(
            !cargo_toml.contains("\ndioxus"),
            "the scaffold reaches Dioxus through `frosh::dioxus`; a direct dependency links a second copy"
        );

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
        forced.frosh_path = Some(PathBuf::from("../.."));
        let second = run_init(&forced).expect("forced init succeeds");
        assert_eq!(second.package_name, "custom-demo");
        let updated = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(updated.contains("name = \"custom-demo\""));

        let _ = fs::remove_dir_all(&dir);
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Entry {
        Dir,
        File(Vec<u8>),
        Link(PathBuf),
    }

    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Entry> {
        let mut entries = BTreeMap::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(current) = pending.pop() {
            for item in fs::read_dir(&current).unwrap() {
                let path = item.unwrap().path();
                let kind = fs::symlink_metadata(&path).unwrap().file_type();
                let entry = if kind.is_symlink() {
                    Entry::Link(fs::read_link(&path).unwrap())
                } else if kind.is_dir() {
                    pending.push(path.clone());
                    Entry::Dir
                } else {
                    Entry::File(fs::read(&path).unwrap())
                };
                entries.insert(path, entry);
            }
        }
        entries
    }

    // [spec:frosh:req:cli.init+1/test]
    #[cfg(unix)]
    #[test]
    fn init_refusal_leaves_the_directory_untouched() -> Result<(), String> {
        struct Report {
            message: String,
            untouched: bool,
        }

        fn produce() -> Report {
            let dir = temp_dir("occupied");
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::create_dir_all(dir.join("build.rs")).unwrap();
            fs::create_dir_all(dir.join("static")).unwrap();
            fs::write(dir.join("src/lib.rs"), "// mine\n").unwrap();
            symlink(dir.join("nowhere"), dir.join("static/favicon.svg")).unwrap();
            symlink(dir.join("static"), dir.join("assets")).unwrap();
            let before = snapshot(&dir);
            let message = match run_init(&InitConfig::for_dir(&dir)) {
                Ok(_) => "init succeeded".to_owned(),
                Err(err) => err.to_string(),
            };
            let untouched = snapshot(&dir) == before;
            let _ = fs::remove_dir_all(&dir);
            Report { message, untouched }
        }

        fn assert_report(Report { message, untouched }: Report) -> Result<(), String> {
            if !untouched {
                return Err(format!("a refused init changed the directory: {message}"));
            }
            for part in [
                "src/lib.rs",
                "build.rs",
                "static/favicon.svg",
                "assets",
                "--force",
            ] {
                if !message.contains(part) {
                    return Err(format!("the refusal does not mention {part}: {message}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init+1/test]
    #[test]
    fn a_cloned_repository_keeps_its_gitignore() -> Result<(), String> {
        struct Report {
            first_run: BTreeMap<PathBuf, Entry>,
            added: Vec<String>,
            forced_gitignore: String,
            forced_added: Vec<String>,
        }

        fn produce() -> Report {
            let dir = temp_dir("cloned");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("README.md"), "# Mine\n").unwrap();
            fs::write(dir.join("LICENSE"), "MIT\n").unwrap();
            fs::write(dir.join(".gitignore"), "/target\nsecrets.env").unwrap();
            let added = run_init(&InitConfig::for_dir(&dir))
                .unwrap()
                .gitignore_additions;
            let mut first_run = snapshot(&dir);
            first_run.retain(|path, _| path.parent() == Some(&dir));
            let first_run = first_run
                .into_iter()
                .map(|(path, entry)| (path.strip_prefix(&dir).unwrap().to_path_buf(), entry))
                .collect();
            let mut forced = InitConfig::for_dir(&dir);
            forced.force = true;
            let forced_added = run_init(&forced).unwrap().gitignore_additions;
            let forced_gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report {
                first_run,
                added,
                forced_gitignore,
                forced_added,
            }
        }

        fn assert_report(
            Report {
                first_run,
                added,
                forced_gitignore,
                forced_added,
            }: Report,
        ) -> Result<(), String> {
            let merged = "/target\nsecrets.env\n/dist\n/static/styles.css\n.DS_Store\n";
            for (name, contents) in [
                ("README.md", "# Mine\n"),
                ("LICENSE", "MIT\n"),
                (".gitignore", merged),
            ] {
                let expected = Entry::File(contents.as_bytes().to_vec());
                if first_run.get(Path::new(name)) != Some(&expected) {
                    return Err(format!(
                        "{name} is now {:?}",
                        first_run.get(Path::new(name))
                    ));
                }
            }
            if added != ["/dist", "/static/styles.css", ".DS_Store"] {
                return Err(format!("reported additions: {added:?}"));
            }
            if forced_gitignore != merged || !forced_added.is_empty() {
                return Err(format!("--force changed .gitignore: {forced_gitignore}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init+1/test]
    #[cfg(unix)]
    #[test]
    fn forced_init_replaces_only_scaffold_files() -> Result<(), String> {
        struct Report {
            replaced: Vec<PathBuf>,
            changed: Vec<PathBuf>,
            linked_manifest: String,
            linked_gitignore: String,
            gitignore: Entry,
        }

        fn produce() -> Report {
            let dir = temp_dir("forced");
            let outside = temp_dir("forced-outside");
            fs::create_dir_all(dir.join("src/routes")).unwrap();
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("Cargo.toml"), "# shared\n").unwrap();
            fs::write(outside.join("ignored"), "secrets.env\n").unwrap();
            symlink(outside.join("Cargo.toml"), dir.join("Cargo.toml")).unwrap();
            symlink(outside.join("ignored"), dir.join(".gitignore")).unwrap();
            symlink(dir.join("nowhere"), dir.join("build.rs")).unwrap();
            fs::write(dir.join("src/routes/mod.rs"), "// by hand\n").unwrap();
            fs::write(dir.join("src/notes.rs"), "// mine\n").unwrap();
            fs::write(dir.join("README.md"), "# Mine\n").unwrap();
            let before = snapshot(&dir);

            let mut cfg = InitConfig::for_dir(&dir);
            cfg.force = true;
            let replaced = run_init(&cfg).unwrap().replaced_files;
            let mut after = snapshot(&dir);
            let within = |path: &Path| path.strip_prefix(&dir).unwrap().to_path_buf();
            let report = Report {
                replaced: replaced.iter().map(|path| within(path)).collect(),
                changed: before
                    .iter()
                    .filter(|(path, entry)| after.get(*path) != Some(entry))
                    .map(|(path, _)| within(path))
                    .collect(),
                linked_manifest: fs::read_to_string(outside.join("Cargo.toml")).unwrap(),
                linked_gitignore: fs::read_to_string(outside.join("ignored")).unwrap(),
                gitignore: after.remove(&dir.join(".gitignore")).unwrap(),
            };
            let _ = fs::remove_dir_all(&dir);
            let _ = fs::remove_dir_all(&outside);
            report
        }

        fn assert_report(
            Report {
                mut replaced,
                changed,
                linked_manifest,
                linked_gitignore,
                gitignore,
            }: Report,
        ) -> Result<(), String> {
            replaced.sort();
            let expected = [".gitignore", "Cargo.toml", "build.rs", "src/routes/mod.rs"]
                .map(PathBuf::from)
                .to_vec();
            if replaced != expected || changed != expected {
                return Err(format!("reported {replaced:?}, changed {changed:?}"));
            }
            if linked_manifest != "# shared\n" || linked_gitignore != "secrets.env\n" {
                return Err(format!(
                    "wrote through a link: {linked_manifest:?} {linked_gitignore:?}"
                ));
            }
            let merged = b"secrets.env\n/target\n/dist\n/static/styles.css\n.DS_Store\n";
            if gitignore != Entry::File(merged.to_vec()) {
                return Err(format!("the linked ignore lines were lost: {gitignore:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init+1/test]
    #[cfg(unix)]
    #[test]
    fn forced_init_never_replaces_directories() -> Result<(), String> {
        struct Report {
            message: String,
            untouched: bool,
        }

        fn produce() -> Report {
            let dir = temp_dir("forced-dirs");
            let outside = temp_dir("forced-dirs-outside");
            fs::create_dir_all(dir.join("build.rs")).unwrap();
            fs::create_dir_all(&outside).unwrap();
            fs::write(dir.join("build.rs/keep"), "mine").unwrap();
            fs::write(dir.join("Cargo.toml"), "# mine\n").unwrap();
            symlink(&outside, dir.join("src")).unwrap();
            let before = (snapshot(&dir), snapshot(&outside));
            let mut cfg = InitConfig::for_dir(&dir);
            cfg.force = true;
            let message = match run_init(&cfg) {
                Ok(_) => "init succeeded".to_owned(),
                Err(err) => err.to_string(),
            };
            let untouched = (snapshot(&dir), snapshot(&outside)) == before;
            let _ = fs::remove_dir_all(&dir);
            let _ = fs::remove_dir_all(&outside);
            Report { message, untouched }
        }

        fn assert_report(Report { message, untouched }: Report) -> Result<(), String> {
            if !untouched {
                return Err(format!("a refused init changed something: {message}"));
            }
            let obstacles = "--force only replaces files:\n  build.rs (a file is needed here)\n  \
                             src (a directory is needed here)";
            if !message.contains(obstacles) {
                return Err(format!("the refusal does not name both: {message}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init+1/test]
    #[test]
    fn an_interrupted_init_lists_what_it_wrote() -> Result<(), String> {
        struct Report {
            message: String,
            written: Vec<bool>,
        }

        fn produce() -> Report {
            let dir = temp_dir("interrupted");
            fs::create_dir_all(dir.join("src/routes")).unwrap();
            fs::write(dir.join("src/routes/latin1.rs"), [0xe9]).unwrap();
            let message = match run_init(&InitConfig::for_dir(&dir)) {
                Ok(_) => "init succeeded".to_owned(),
                Err(err) => err.to_string(),
            };
            let (_, lists) = message.split_once("\nWritten:").unwrap_or_default();
            let (written, unwritten) = lists.split_once("\nNot written:").unwrap_or_default();
            let exists = |rel: &str| dir.join(rel.trim()).exists();
            let written = written
                .lines()
                .skip(1)
                .map(exists)
                .chain(unwritten.lines().skip(1).map(|rel| !exists(rel)))
                .collect();
            let _ = fs::remove_dir_all(&dir);
            Report { message, written }
        }

        fn assert_report(Report { message, written }: Report) -> Result<(), String> {
            if written.len() != 17 || written.contains(&false) {
                return Err(format!("the lists do not match the directory: {message}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init+1/test]
    #[test]
    fn relative_frosh_path_still_resolves() -> Result<(), String> {
        struct Report {
            manifest: String,
            app: PathBuf,
        }

        fn produce() -> Report {
            let app = temp_dir("relative-frosh");
            let mut cfg = InitConfig::for_dir(&app);
            cfg.frosh_path = Some(PathBuf::from("../.."));
            run_init(&cfg).unwrap();
            let manifest = fs::read_to_string(app.join("Cargo.toml")).unwrap();
            let _ = fs::remove_dir_all(&app);
            Report { manifest, app }
        }

        fn assert_report(Report { manifest, app }: Report) -> Result<(), String> {
            for dep in ["frosh", "frosh-build"] {
                let prefix = format!("{dep} = {{ path = \"");
                let path = manifest
                    .lines()
                    .find_map(|line| line.strip_prefix(&prefix)?.strip_suffix("\" }"))
                    .ok_or_else(|| format!("no path dependency on {dep}: {manifest}"))?;
                if !app.join(path).join("Cargo.toml").is_file() {
                    return Err(format!("{dep} is not at {path} as seen from the app"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.single-binary-output+1/test]
    #[test]
    fn scaffold_serves_embedded_assets() -> Result<(), String> {
        struct Report {
            embedded: String,
        }

        fn produce() -> Report {
            let dir = temp_dir("embedded");
            run_init(&InitConfig::for_dir(&dir)).unwrap();
            let app = fs::read_to_string(dir.join("src/app.rs")).unwrap();
            let _ = fs::remove_dir_all(&dir);
            let embedded = app
                .split("\n\n")
                .filter(|item| item.contains("#[cfg(frosh_embedded_assets)]"))
                .collect();
            Report { embedded }
        }

        fn assert_report(Report { embedded }: Report) -> Result<(), String> {
            for part in [
                "include!(env!(\"FROSH_EMBEDDED_ASSETS\"))",
                "AssetManifest::from_embedded(",
                "client_boot(",
                "static_files_embedded(",
            ] {
                if !embedded.contains(part) {
                    return Err(format!(
                        "an embedded build of the scaffold lacks {part}: {embedded}"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-pinned-source/test]
    #[test]
    fn scaffold_never_follows_a_moving_branch() -> Result<(), String> {
        struct Report {
            manifest: String,
        }

        fn produce() -> Report {
            let dir = temp_dir("pinned");
            run_init(&InitConfig::for_dir(&dir)).unwrap();
            let manifest = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report { manifest }
        }

        fn assert_report(Report { manifest }: Report) -> Result<(), String> {
            for dep in ["frosh = ", "frosh-build = "] {
                let line = manifest
                    .lines()
                    .find(|line| line.starts_with(dep))
                    .ok_or_else(|| format!("no dependency {dep}: {manifest}"))?;
                if !line.contains("rev = \"") && !line.contains("path = \"") {
                    return Err(format!("the dependency follows a branch: {line}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-loopback/test]
    #[test]
    fn scaffold_listens_on_loopback_by_default() -> Result<(), String> {
        struct Report {
            main: String,
        }

        fn produce() -> Report {
            let dir = temp_dir("loopback");
            run_init(&InitConfig::for_dir(&dir)).unwrap();
            let main = fs::read_to_string(dir.join("src/main.rs")).unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report { main }
        }

        fn assert_report(Report { main }: Report) -> Result<(), String> {
            if !main.contains("var(\"HOST\").unwrap_or_else(|_| \"127.0.0.1\"") {
                return Err(format!("HOST does not choose the address: {main}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-pinned-source/test]
    #[test]
    fn each_kind_of_cli_build_names_its_source() -> Result<(), String> {
        struct Report {
            published: String,
            checkout: String,
            expected_checkout: String,
            refused: Vec<Option<String>>,
        }

        fn produce() -> Report {
            let root = temp_dir("sources");
            let checkout = root.join("my \"frosh\"");
            let cargo_cache = root.join("cache");
            for source in [&checkout, &cargo_cache] {
                fs::create_dir_all(source.join("crates/frosh")).unwrap();
                fs::write(source.join("crates/frosh/Cargo.toml"), "").unwrap();
            }
            fs::write(cargo_cache.join(".cargo-ok"), "").unwrap();
            let manifest = |published: Option<(&str, &str)>, built_from: &Path| {
                let source = frosh_source(None, published, built_from)?;
                std::io::Result::Ok(render_cargo_toml("app", "app", &source, ""))
            };
            let commit = Some(("https://example.com/frosh", "abc1234"));
            let missing = root.join("missing");
            let report = Report {
                published: manifest(commit, &checkout).unwrap(),
                checkout: manifest(None, &checkout).unwrap(),
                expected_checkout: checkout.display().to_string().replace('"', "\\\""),
                refused: vec![
                    manifest(None, &cargo_cache).err(),
                    manifest(None, &missing).err(),
                    frosh_source(Some(&missing), commit, &checkout).err(),
                ]
                .into_iter()
                .map(|err| err.map(|err| err.to_string()))
                .collect(),
            };
            let _ = fs::remove_dir_all(&root);
            report
        }

        fn assert_report(
            Report {
                published,
                checkout,
                expected_checkout,
                refused,
            }: Report,
        ) -> Result<(), String> {
            let commit = "{ git = \"https://example.com/frosh\", rev = \"abc1234\" }";
            for (manifest, frosh, frosh_build) in [
                (published, commit.to_owned(), commit.to_owned()),
                (
                    checkout,
                    format!("{{ path = \"{expected_checkout}/crates/frosh\" }}"),
                    format!("{{ path = \"{expected_checkout}/crates/frosh-build\" }}"),
                ),
            ] {
                if !manifest.contains(&format!("\nfrosh = {frosh}\n"))
                    || !manifest.contains(&format!("\nfrosh-build = {frosh_build}\n"))
                {
                    return Err(format!("expected {frosh} in {manifest}"));
                }
            }
            for message in refused {
                if !message
                    .as_ref()
                    .is_some_and(|text| text.contains("--frosh-path"))
                {
                    return Err(format!("a source nobody can fetch passed: {message:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:app.test-client/test]
    #[test]
    fn scaffold_enables_the_test_client_for_tests() -> Result<(), String> {
        struct Report {
            manifests: [String; 2],
        }

        fn produce() -> Report {
            let sources = [
                FroshSource::Checkout(PathBuf::from("/workspace/frosh")),
                FroshSource::Commit {
                    git: "https://example.com/frosh".to_owned(),
                    rev: "abc123".to_owned(),
                },
            ];
            Report {
                manifests: sources.map(|frosh| render_cargo_toml("app", "app", &frosh, "")),
            }
        }

        fn assert_report(Report { manifests }: Report) -> Result<(), String> {
            for manifest in manifests {
                let (production, tests) = manifest
                    .split_once("[dev-dependencies]\n")
                    .ok_or_else(|| format!("no dev-dependencies in {manifest}"))?;
                let dependency = production
                    .lines()
                    .find_map(|line| line.strip_suffix(" }")?.strip_prefix("frosh = "))
                    .ok_or_else(|| format!("no frosh dependency in {production}"))?;
                let expected = format!("frosh = {dependency}, features = [\"test-support\"] }}\n");
                if !tests.starts_with(&expected)
                    || production.contains("test-client")
                    || production.contains("test-support")
                {
                    return Err(format!("expected {expected:?} for tests only: {manifest}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn scaffold_keeps_state_out_of_the_browser() -> Result<(), String> {
        struct Report {
            lib: String,
        }

        fn produce() -> Report {
            let dir = temp_dir("server-state");
            run_init(&InitConfig::for_dir(&dir)).unwrap();
            let lib = fs::read_to_string(dir.join("src/lib.rs")).unwrap();
            let _ = fs::remove_dir_all(&dir);
            Report { lib }
        }

        fn assert_report(Report { lib }: Report) -> Result<(), String> {
            if !lib.contains("#[cfg(server)]\npub mod state;") {
                return Err(format!(
                    "a state with a JsBridge or a database pool would not compile for WASM: {lib}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-first-build+2/test]
    #[test]
    fn scaffold_optimizes_the_grammar_generator() -> Result<(), String> {
        struct Report {
            optimized: Vec<(&'static str, Vec<String>)>,
            locked: String,
        }

        fn produce() -> Report {
            let manifest = render_cargo_toml(
                "app",
                "app",
                &FroshSource::Checkout(PathBuf::new()),
                &standalone_profiles(),
            );
            let manifest: toml_edit::DocumentMut = manifest.parse().unwrap();
            let optimized = ["dev", "release"].map(|profile| {
                let packages = manifest
                    .get("profile")
                    .and_then(|profiles| profiles.get(profile)?.get("package")?.as_table())
                    .into_iter()
                    .flat_map(|packages| packages.iter())
                    .filter(|(_, settings)| settings["opt-level"].as_integer() >= Some(2))
                    .map(|(name, _)| name.to_owned());
                (profile, packages.collect())
            });
            Report {
                optimized: optimized.to_vec(),
                locked: fs::read_to_string("../../Cargo.lock").unwrap(),
            }
        }

        fn assert_report(Report { optimized, locked }: Report) -> Result<(), String> {
            for (profile, packages) in optimized {
                if !packages.iter().any(|name| name == "tree-sitter-generate") {
                    return Err(format!(
                        "the {profile} profile runs it slowly: {packages:?}"
                    ));
                }
                for name in packages {
                    // Cargo warns in every build about a crate that is not there.
                    if !locked.contains(&format!("\nname = \"{name}\"\n")) {
                        return Err(format!("frosh no longer depends on {name}"));
                    }
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
