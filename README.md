# Frosh

**Frosh** is a full-stack, islands-architecture web framework for Rust modeled on [Deno Fresh 2](https://fresh.deno.dev/). It renders HTML on the server with [Poem](https://github.com/poem-web/poem) and [Dioxus 0.8](https://dioxuslabs.com/) RSX (from the [necessary-nu fork](https://github.com/necessary-nu/dioxus)), ships **zero JS/WASM by default**, and selectively hydrates interactive components as either Rust/WASM islands or JS/TS islands.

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

`frosh init` generates a dual-target `Cargo.toml` (with `[package.metadata.frosh]` and `[profile.wasm-release]`), `build.rs`, `assets/styles.scss`, `static/favicon.svg`, an interactive `Counter` `#[island]`, starter `_app.rs` / `_layout.rs` / `_error.rs` / `index.rs` / `api/hello.rs` routes, a generated `src/routes/mod.rs`, and a passing `cargo test` suite. To use Frosh in a crate you already have, see [Adding Frosh to an Existing Crate](docs/getting-started/index.md#adding-frosh-to-an-existing-crate).

### Add an island and a page

An island is a Dioxus component that also runs in the browser:

```rust
// src/islands/greeter.rs
use frosh::prelude::*;

#[island]
pub fn Greeter(name: String) -> Element {
    let mut waves = use_signal(|| 0);
    rsx! {
        p { "Hello, {name}! You waved {waves} times." }
        button { onclick: move |_| waves += 1, "Wave" }
    }
}
```

Declare it in the module that holds your islands:

```rust
// src/islands/mod.rs
pub mod counter;
pub mod greeter;

pub use counter::Counter;
pub use greeter::Greeter;
```

A page is a file in `src/routes/`. This one answers at `/greet`, and at `/greet?name=Ada`:

```rust
// src/routes/greet.rs
use frosh::prelude::*;

use crate::islands::Greeter;
use crate::state::AppState;

pub async fn page(ctx: Context<AppState>) -> Element {
    let name = ctx.query_param("name").unwrap_or_else(|| "world".to_owned());
    rsx! {
        Head { title { "Hello, {name}" } }
        Greeter { name }
    }
}
```

`frosh dev` notices the new files, rebuilds, and reloads the browser.

### Build for production

```bash
# Size-optimized WASM and a release server in target/release/, with its assets in dist/ and static/
frosh build --release

# The same, with all assets inside the server binary
frosh build --release --embed
```

## Documentation

Full guides and reference documentation live in [`docs/`](docs/README.md):

- **Getting Started**
  - [Installation & Project Structure](docs/getting-started/index.md)
  - [Running Locally & Testing](docs/getting-started/running-locally.md)
  - [Upgrading](docs/getting-started/upgrading.md)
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
  - [Plausible Analytics](docs/advanced/plausible.md)
  - [GraphQL](docs/advanced/graphql.md)
  - [CLI, Deployment & Fresh 2 Migration](docs/advanced/cli-and-deployment.md)
- **Formal Specification**: [`docs/spec/`](docs/spec/)

## Workspace Crates

| Crate | Purpose |
| --- | --- |
| [`frosh`](crates/frosh) | Umbrella crate and `frosh::prelude::*` re-exports |
| [`frosh-core`](crates/frosh-core) | Shared isomorphic primitives (`Document`, `Head`, `Partial`, `Slot`, `IslandSignal`, `JsIsland`, `IS_BROWSER`) |
| [`frosh-macros`](crates/frosh-macros) | `#[island]` proc-macro |
| [`frosh-server`](crates/frosh-server) | Poem integration, `App<S>`, `Context<S>`, `FsRouter`, SSR, streaming, partials, security, assets, Markdown, `JsBridge`, OpenTelemetry |
| [`frosh-plausible`](crates/frosh-plausible) | Server-side Plausible Analytics tracker, first-party script/event proxy, dedup cache, outbound redirect tracking, and Frosh adapter |
| [`frosh-client`](crates/frosh-client) | WASM `IslandRegistry`, Dioxus hydration, slot reviver, client `<Head>` sync, WASM ↔ JS signal bridge |
| [`frosh-build`](crates/frosh-build) | Build-time discovery & codegen for routes, Rust islands, JS islands, and SCSS |
| [`frosh-cli`](crates/frosh-cli) | `frosh` CLI (`init`, `gen`, `dev`, `build`) |
| [`examples/kitchen-sink`](examples/kitchen-sink) | End-to-end showcase & browser E2E test app |

## License

Copyright © 2026 Necessary Innovations AB. Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
