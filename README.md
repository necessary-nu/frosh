# Frosh

**Frosh** is a full-stack, islands-architecture web framework for Rust modeled on [Deno Fresh 2](https://fresh.deno.dev/). It renders HTML on the server with [Poem](https://github.com/poem-web/poem) and [Dioxus 0.7](https://dioxuslabs.com/) RSX, ships **zero JS/WASM by default**, and selectively hydrates interactive components as either Rust/WASM islands or JS/TS islands.

## Features

- **Zero JS/WASM by default** — Static pages and server components render to pure HTML with no client runtime unless a page uses islands or partials.
- **File-system routing (`routes/`)** — Fresh-style route files (`index.rs`, `[slug].rs`, `[[lang]]/`, `[...path].rs`, `(group)/`), nested `_app.rs`, `_layout.rs`, `_middleware.rs`, and `_error.rs`, plus generated portable `routes/mod.rs` via `frosh gen` (zero `rust-analyzer` errors, typed `FromParams` structs).
- **Rust/WASM islands (`#[island]`)** — Mark interactive Dioxus components with `#[island]` for automatic SSR boundaries, JSON state serialization, in-place WASM hydration, server-rendered `<Slot>` passthrough, and cross-island reactive `IslandSignal<T>`.
- **First-class JS/TS islands & server bridge** — Embed existing Preact, React, Vanilla JS, or Web Component islands via `<JsIsland>` (with automatic bundling via Deno/Bun/esbuild and bi-directional WASM ↔ JS signals) and optionally SSR or call npm/JSR packages on the server via a sandboxed `JsBridge`.
- **Partials & client-side navigation** — Fresh-compatible `<Partial name mode>` (`Replace`, `Append`, `Prepend`), `f-client-nav`, `f-partial`, `f-view-transition`, keyed island state preservation, and automatic active link attributes (`data-current`, `data-ancestor`, `aria-current="page"`).
- **Streaming SSR & `<Head>` management** — Async pages, out-of-order streaming `<Suspense>` boundaries (`ctx.render_stream`), and deduplicated server + client `<Head>` tags.
- **Built-in assets, SCSS & Markdown** — Content-hashed static asset serving with `ETag`/`304`, built-in SCSS compilation (`grass`), and YAML-frontmatter Markdown with heading TOC extraction and `ntreesitter` syntax highlighting (`markdawn`).
- **Batteries-included security & observability** — Built-in CORS, CSP (with per-request `{nonce}`), CSRF (`<CsrfInput>`), IP CIDR filtering, trailing-slash canonicalization, WebSockets, and W3C-traceparent OpenTelemetry middleware.
- **Small release WASM & single-binary deploy** — `frosh build --release` compiles WASM with a dedicated size-optimized `wasm-release` profile (`opt-level = "z"`, LTO, `wasm-opt -Oz`) while keeping the native server at full speed, and `--embed` bundles all hashed assets into a single executable.

## Quick Start

### Prerequisites

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli
# Optional (recommended for release WASM optimization and JS/TS islands):
# brew install binaryen   # provides wasm-opt
# brew install deno       # for JS/TS islands and JsBridge
```

### Scaffold a new project (`frosh init`)

Install the `frosh` CLI and scaffold a ready-to-develop app in one command:

```bash
cargo install --git https://github.com/necessary-nu/frosh frosh-cli

frosh init my-app
cd my-app
frosh dev
```

`frosh init` generates a dual-target `Cargo.toml` (with `[package.metadata.frosh]` and `[profile.wasm-release]`), `build.rs`, `assets/styles.scss`, `static/favicon.svg`, an interactive `Counter` `#[island]`, starter `_app.rs` / `_layout.rs` / `_error.rs` / `index.rs` / `api/hello.rs` routes, a generated `src/routes/mod.rs`, and a passing `cargo test` suite.

Or set up an existing crate manually:

### 1. Configure `Cargo.toml`

A Frosh app builds both a native server binary (`src/main.rs`) and a WASM library (`src/lib.rs`) for islands:

```toml
[package]
name = "my-app"
version = "0.1.0"
edition = "2024"

[package.metadata.frosh]
state = "crate::AppState"

[lib]
crate-type = ["cdylib", "rlib"]

[[bin]]
name = "my-app"
path = "src/main.rs"

[dependencies]
dioxus = { version = "0.7", default-features = false, features = ["macro", "html", "signals", "hooks"] }
frosh = { git = "https://github.com/necessary-nu/frosh" }
serde = { version = "1", features = ["derive"] }
serde_json = "1"

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

[build-dependencies]
frosh-build = { git = "https://github.com/necessary-nu/frosh" }
```

### 2. Discover islands in `build.rs`

```rust
use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());

    let islands = frosh_build::discover_islands(&root).unwrap();
    for island in &islands {
        println!("cargo:rerun-if-changed={}", island.source_file.display());
    }
    println!("cargo:rerun-if-changed={}", root.join("src/islands").display());

    let registry = frosh_build::generate_island_registry(&islands);
    fs::write(out.join("island_registry.rs"), registry).unwrap();
}
```

### 3. Create an island (`src/islands/counter.rs`)

```rust
use frosh::prelude::*;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "counter",
            button { onclick: move |_| count += 1, "Count: {count}" }
        }
    }
}
```

### 4. Create a route (`src/routes/index.rs`)

```rust
use frosh::prelude::*;
use crate::AppState;
use crate::islands::Counter;

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! {
        Head { title { "Hello Frosh" } }
        main {
            h1 { "Welcome to Frosh" }
            Counter { initial: 0 }
        }
    }
}
```

### 5. Wire `src/lib.rs` and `src/main.rs`

```rust
// src/lib.rs
pub mod islands;
pub mod routes;

#[derive(Clone, Default)]
pub struct AppState;

pub mod generated {
    include!(concat!(env!("OUT_DIR"), "/island_registry.rs"));
}

#[cfg(target_arch = "wasm32")]
pub use generated::{build_island_registry, frosh_hydrate_document, frosh_hydrate_root};
```

```rust
// src/main.rs
use std::path::Path;
use frosh::prelude::*;
use my_app::{AppState, routes};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut app = App::<AppState>::new()
        .with(static_files("static"))
        .fs_routes(routes::build_fs_router());

    if let Ok(boot) = ClientBootConfig::from_build_manifest(Path::new("dist/frosh-assets.json")) {
        app = app.with(static_files("dist/assets")).client_boot(boot);
    }

    app.listen("127.0.0.1:8000").await
}
```

### 6. Generate routes, develop, and build

```bash
# Generate src/routes/mod.rs (also synced automatically by `frosh dev` and `frosh build`)
frosh gen

# Start the dev watcher + live reload loop
frosh dev

# Production release build (size-optimized WASM + wasm-opt -Oz + release server)
frosh build --release

# Or package all hashed assets directly into the server binary
frosh build --release --embed
```

## Documentation

Full guides and reference documentation live in [`docs/`](docs/README.md):

- **Getting Started**
  - [Installation & Project Structure](docs/getting-started/index.md)
  - [Running Locally & Testing](docs/getting-started/running-locally.md)
- **Concepts**
  - [Routing](docs/concepts/routing.md)
  - [App Wrapper & Layouts](docs/concepts/app-wrapper-and-layouts.md)
  - [Middleware & State](docs/concepts/middleware.md)
  - [Error Pages](docs/concepts/error-pages.md)
  - [Islands (Rust / WASM)](docs/concepts/islands.md)
  - [JS/TS Islands & Server Bridge](docs/concepts/js-islands.md)
  - [Partials & Client Navigation](docs/concepts/partials.md)
  - [`<Head>` Management](docs/concepts/head.md)
  - [Forms, Data Fetching & Streaming](docs/concepts/forms-and-data-fetching.md)
  - [Static Files, Assets & SCSS](docs/concepts/static-files-and-assets.md)
  - [Markdown & Syntax Highlighting](docs/concepts/markdown.md)
- **Advanced & Operations**
  - [Security Middleware (CORS, CSP, CSRF, IP Filter)](docs/advanced/security.md)
  - [WebSockets & OpenTelemetry](docs/advanced/websockets-and-observability.md)
  - [CLI, Deployment & Fresh 2 Migration](docs/advanced/cli-and-deployment.md)
- **Formal Specification**: [`docs/spec/`](docs/spec/)

## Workspace Crates

| Crate | Purpose |
| --- | --- |
| [`frosh`](crates/frosh) | Umbrella crate and `frosh::prelude::*` re-exports |
| [`frosh-core`](crates/frosh-core) | Shared isomorphic primitives (`Document`, `Head`, `Partial`, `Slot`, `IslandSignal`, `JsIsland`, `IS_BROWSER`) |
| [`frosh-macros`](crates/frosh-macros) | `#[island]` proc-macro |
| [`frosh-server`](crates/frosh-server) | Poem integration, `App<S>`, `Context<S>`, `FsRouter`, SSR, streaming, partials, security, assets, Markdown, `JsBridge`, OpenTelemetry |
| [`frosh-client`](crates/frosh-client) | WASM `IslandRegistry`, Dioxus hydration, slot reviver, client `<Head>` sync, WASM ↔ JS signal bridge |
| [`frosh-build`](crates/frosh-build) | Build-time discovery & codegen for routes, Rust islands, JS islands, and SCSS |
| [`frosh-cli`](crates/frosh-cli) | `frosh` CLI (`gen`, `dev`, `build --release --embed`) |
| [`examples/kitchen-sink`](examples/kitchen-sink) | End-to-end showcase & browser E2E test app |

## License

Copyright © 2026 Necessary Innovations AB. Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
