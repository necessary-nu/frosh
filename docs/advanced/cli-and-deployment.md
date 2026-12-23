# CLI, Deployment & Fresh 2 Migration

## CLI Reference (`frosh`)

| Command | Description |
| --- | --- |
| `frosh init [dir] [--name <pkg>] [--force] [--frosh-path <path>]` | Scaffold a ready-to-develop Frosh project (`Cargo.toml`, `build.rs`, starter routes + generated `src/routes/mod.rs`, `Counter` island, SCSS, static favicon, and tests). |
| `frosh gen [--project-dir <dir>]` | Scan `routes/` or `src/routes/` and write a portable `routes/mod.rs` with relative `#[path]` imports, typed param structs, and `build_fs_router()`. |
| `frosh dev [--project-dir <dir>] [--poll-ms <ms>]` | Build and run the app, rebuild it after each edit, and reload the browser. |
| `frosh build [--release] [--embed] [--project-dir <dir>] [--out-dir <dir>]` | Build WASM (`wasm-bindgen` + `wasm-opt -Oz` in `--release`), bundle `js_islands/`, compile SCSS, hash `static/` into `dist/assets/`, write `dist/frosh-assets.json`, and compile the native server binary. A build replaces `assets/` in the output directory once it has succeeded, so it refuses one that overlaps the project's own files. |

## WASM Release Size Optimization

In `--release` mode, `frosh build --release` automatically builds the WASM crate with a dedicated **`wasm-release`** Cargo profile (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`) while keeping the native server binary on standard `--release` (`opt-level = 3`), then runs `wasm-opt -Oz --strip-debug --strip-producers` (with WebAssembly 2.0 feature flags enabled), if `wasm-opt` is installed, and removes stale hashed assets from previous builds.

If you want to customize WASM release settings explicitly, define `[profile.wasm-release]` in your `Cargo.toml` and `frosh build --release` will use your profile as-is. For an app in a workspace that has to be the `Cargo.toml` of the workspace root, because Cargo ignores the profiles of its members:

```toml
[profile.wasm-release]
inherits = "release"
opt-level = "z"
lto = true
codegen-units = 1
panic = "abort"
```

Leave out `strip = true`, which also removes the information `wasm-bindgen` needs to use newer WebAssembly features. `frosh build --release` strips the finished module.

## Single-Binary Deployment (`--embed`)

Pass `--embed` to generate `dist/embedded_assets.rs` (containing `include_bytes!` for every asset in `dist/assets/`, keyed by its original URL path) and compile the server binary with `FROSH_EMBEDDED_ASSETS` set to the module's absolute path:

```bash
frosh build --release --embed
```

`frosh_build::build()` sets the `frosh_embedded_assets` cfg exactly when `FROSH_EMBEDDED_ASSETS` is set, so the same crate still builds under `frosh dev` and plain `frosh build`. An app made by `frosh init` already uses the module (see its `src/app.rs`). In any other app, include the generated module at module level, and serve it with `static_files_embedded(...)`, deriving the asset manifest and client boot config from the same set:

```rust
#[cfg(frosh_embedded_assets)]
mod embedded {
    include!(env!("FROSH_EMBEDDED_ASSETS"));
}

#[cfg(frosh_embedded_assets)]
fn with_assets(app: App<AppState>) -> App<AppState> {
    let assets = embedded::embedded_assets();
    let manifest = AssetManifest::from_embedded(&assets);
    let boot = ClientBootConfig::from_manifest(&manifest);
    let mut app = app.asset_manifest(manifest);
    if let Some(boot) = boot {
        app = app.client_boot(boot);
    }
    app.with(static_files_embedded(assets))
}
```

If the app never includes the module, `frosh build --embed` ends with a warning, since the binary would go on looking for `dist/` and `static/` on disk.

Then deploy the single compiled binary (`target/release/my-app`) anywhere with zero runtime filesystem dependencies (unless you also run `JsBridge`, which needs Deno/Bun/Node installed on the host).

An app made by `frosh init` only accepts connections from its own machine. That suits a reverse proxy on the same host; in a container, set `HOST=0.0.0.0`. `PORT` chooses the port.

### Standard Deployment (Binary + `dist/` + `static/`)

If you prefer serving assets from disk (or behind a CDN/reverse proxy like Nginx/Cloudflare):

1. Run `frosh build --release`.
2. Ship `target/release/my-app`, `dist/`, `static/`, and any content directories (e.g. `content/`, `locales/`).
3. Put a reverse proxy with TLS in front of the server, and tell `App` its address with [`.trust_proxies([...])`](security.md#ip-cidr-filtering-ip_filter--proxy-trust), so that `ctx.info()` reports the client instead of the proxy.

Like Deno, an `App` compresses compressible responses with brotli or gzip as the client prefers, adding `Vary: Accept-Encoding`. A proxy that compresses on its own leaves these responses alone, since they already carry `Content-Encoding`; to let the proxy do all of it instead, call `.compression(false)`.

## Migrating from Fresh 2 to Frosh

| Fresh 2 (Deno / Preact) | Frosh (Rust / Poem + Dioxus 0.8) |
| --- | --- |
| `routes/index.tsx` | `routes/index.rs` (or `src/routes/index.rs`) |
| `routes/[id].tsx`, `[[lang]]/`, `[...slug].tsx`, `(group)/` | Identical directory/file naming + `frosh gen` |
| `routes/_app.tsx` | `routes/_app.rs` (`pub fn app_wrapper` + `<Document>`) |
| `routes/_layout.tsx` | `routes/_layout.rs` (`pub fn layout`) |
| `routes/_middleware.ts` | `routes/_middleware.rs` (`pub fn middleware` / `middlewares`) |
| `routes/_error.tsx` | `routes/_error.rs` (`pub async fn error` + `ctx.render_error`) |
| `define.handlers({ GET, POST })` | `pub async fn get(ctx)` / `pub async fn post(ctx)` |
| `define.page(async (ctx) => ...)` | `pub async fn page(ctx: Context<S>) -> Element` |
| `islands/Counter.tsx` | `src/islands/counter.rs` (`#[island]`) or `js_islands/Chart.tsx` (`<JsIsland>`) |
| `<Head>` | `<Head>` (`frosh::prelude::Head`) |
| `<Partial name="x" mode="replace">` | `<Partial name: "x", mode: PartialMode::Replace>` |
| `f-client-nav`, `f-partial`, `f-view-transition` | Identical HTML attributes |
| `IS_BROWSER` | `#[cfg(browser)]` / `cfg!(browser)` (or `IS_BROWSER`) |
| `asset("/logo.svg")` | `ctx.asset("/logo.svg")` |
| `staticFiles()`, `cors()`, `csp()`, `csrf()`, `trailingSlashes()` | `static_files()`, `cors()`, `csp()`, `csrf()`, `trailing_slashes()` |
| `deno task dev` / `deno task build` | `frosh dev` / `frosh build --release` |
