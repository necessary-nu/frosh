# CLI, Deployment & Fresh 2 Migration

## CLI Reference (`frosh`)

| Command | Description |
| --- | --- |
| `frosh init [dir] [--name <pkg>] [--force] [--frosh-path <path>]` | Scaffold a ready-to-develop Frosh project (`Cargo.toml`, `build.rs`, starter routes + generated `src/routes/mod.rs`, `Counter` island, SCSS, static favicon, and tests). |
| `frosh gen [--project-dir <dir>]` | Scan `routes/` or `src/routes/` and write a portable `routes/mod.rs` with relative `#[path]` imports, typed param structs, and `build_fs_router()`. |
| `frosh dev [--project-dir <dir>] [--poll-ms <ms>]` | Build and run the app, rebuild it after each edit, and reload the browser. |
| `frosh build [--release] [--embed] [--project-dir <dir>] [--out-dir <dir>]` | Build WASM (`wasm-bindgen` + `wasm-opt -Oz` in `--release`), minify the scripts that start it in `--release`, bundle `js_islands/`, compile SCSS, hash `static/` into `dist/assets/`, write `dist/frosh-assets.json`, and compile the native server binary. A build replaces `assets/` in the output directory once it has succeeded, so it refuses one that overlaps the project's own files. |

## WASM Release Size Optimization

`frosh build --release` makes the WASM module as small as it can. The server stays on the standard `release` profile.

- It compiles the client with a Cargo profile of its own, **`wasm-release`** (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`).
- It compiles the [standard library for size](#the-nightly-toolchain) too, if the nightly toolchain for that is installed.
- It runs `wasm-opt -Oz --strip-debug --strip-producers` with the WebAssembly 2.0 features on, if `wasm-opt` is installed.

- It puts the code of larger islands into [files of their own](#islands-that-load-on-use), so that a page does not load the islands of others. This needs `wasm-opt`.

Without one of the two tools, the build prints a note and goes on.

### Islands That Load on Use

Pages of a release load the main module, `/_frosh/client_bg.wasm`, and the code of the islands that they have, from `/_frosh/islands/`. The main module holds what all islands need: Frosh, Dioxus and the standard library. Code that only some islands use, such as a Markdown parser, stays out of it too. Each file is loaded once, also when the visitor goes on to other pages with client navigation. The HTML names the files, so the browser fetches them together with the main module.

There is nothing to write for this. An island with less than 4 KB of code of its own, before compression, stays in the main module, because a request would cost more. So does the island of an app that has only one, and debug builds have no files for islands at all.

If the code of an island fails to load, the island keeps its server HTML without handling events, and the console says so. The other islands work, and the next page with that island tries again. This can happen to a page that was opened before a deploy, when it navigates to an island that it has not loaded yet: its file is no longer on the server under the old name. Keep the files of the last release for a while, for example on a CDN, if your visitors leave pages open for long.

To have all islands in one file, set this in `Cargo.toml`:

```toml
[package.metadata.frosh]
split-islands = false
```

### The `wasm-release` Profile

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

### The Nightly Toolchain

The standard library that comes with Rust is compiled for speed. Compiling it for size makes the module of a new app 4% smaller after compression. Only a nightly Rust can do that, so Frosh has one fixed nightly for it:

```bash
rustup toolchain install nightly-2026-11-30 --profile minimal --component rust-src
```

Put this line into your CI and your `Dockerfile` as well. Frosh never installs a toolchain itself. If this one is missing, the build prints the command and compiles the client with the toolchain of your project.

Only the client of a release is compiled with the nightly. The server, `frosh dev`, debug builds and `cargo test` stay on the toolchain of your project. A crate in your islands may need a newer compiler than the nightly, or not work with it. Then name another nightly in `Cargo.toml`, or set `false` to use the toolchain of your project:

```toml
[package.metadata.frosh]
state = "crate::state::AppState"
client-nightly = "nightly-2026-12-20"   # or false
```

## Minified Scripts

`frosh build --release` also minifies the JavaScript that every page with islands or client navigation loads: the Frosh runtime, and the script that `wasm-bindgen` writes to start the WASM module, which becomes one file. Compressed, the two get about 40% smaller. It needs a bundler for this and takes the first of `deno`, `bun` and `esbuild` that is installed. Without one, the build prints a note and serves the scripts as they were written, in about a dozen files. `frosh dev` and debug builds always serve them that way.

The JavaScript of a `#[wasm_bindgen(module = "...")]` or `inline_js` import becomes part of that file too. What it imports from another site or by an absolute path stays an import. If it uses `import.meta`, for example to start a worker from a file beside it, it has to keep its own address: the build then prints a note, and minifies only the runtime.

## Single-Binary Deployment (`--embed`)

Pass `--embed` to generate `dist/embedded_assets.rs` (containing `include_bytes!` for every asset in `dist/assets/`, keyed by its original URL path) and compile the server binary with `FROSH_EMBEDDED_ASSETS` set to the module's absolute path:

```bash
frosh build --release --embed
```

An app made by `frosh init` serves these assets already. In any other app, put this into `src/app.rs`, declared in `src/lib.rs` with `#[cfg(server)] pub mod app;`. `frosh_build::build()` sets the `frosh_embedded_assets` cfg only when `FROSH_EMBEDDED_ASSETS` is set, so the crate still builds without `--embed`:

```rust
// src/app.rs
use frosh::prelude::*;

use crate::routes::build_fs_router;
use crate::state::AppState;

pub fn build_app() -> App<AppState> {
    with_client_assets(App::<AppState>::new()).fs_routes(build_fs_router())
}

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

### Another Directory Than `dist/` (`--out-dir`)

`frosh build --out-dir <dir>` writes the client to `<dir>`. A build cannot know where the files will be when the server runs, so you have to tell the server. Without that, it looks for `dist/` in the directory where it is started, and its islands do not start. Name the directory in `DIST_DIR`:

```bash
frosh build --release --out-dir /srv/shop-client
DIST_DIR=/srv/shop-client ./target/release/my-app
```

An app made by `frosh init` reads `DIST_DIR`. Any other app has to do it itself: take over `with_client_assets` from [above](#single-binary-deployment---embed). `frosh dev` sets the variable for the server that it runs. With `--embed` nobody needs it, and neither does a server that you ship with the directory beside it as `dist/`.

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
