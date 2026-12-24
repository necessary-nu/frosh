# Getting Started

Frosh brings [Deno Fresh 2](https://fresh.deno.dev/)'s server-first islands architecture to Rust. Pages render to HTML on the server using [Poem](https://github.com/poem-web/poem) and [Dioxus 0.8](https://dioxuslabs.com/) RSX, and **no WASM or JavaScript is shipped to the browser** unless a page opts into islands or partials.

## Prerequisites

Install the current stable Rust, the `wasm32-unknown-unknown` target, and `wasm-bindgen-cli`:

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli
```

Use the version of `wasm-bindgen-cli` that `Cargo.lock` names for `wasm-bindgen`. If the two do not fit together, the build stops and says which one to install.

Optional tools for production builds and JS/TS interop:

- **A nightly Rust**, one fixed version — compiles the standard library for size in `frosh build --release`, which goes on without it if it is not installed. Your own toolchain still does [everything else](../advanced/cli-and-deployment.md#the-nightly-toolchain). `rustup toolchain install nightly-2026-11-30 --profile minimal --component rust-src` installs it.
- **`wasm-opt`** (from [Binaryen](https://github.com/WebAssembly/binaryen), e.g. `brew install binaryen`) — shrinks the WASM bundle further in `frosh build --release`, which goes on without it if it is not installed.
- **`deno`** (or **`bun`** / **`esbuild`**) — minifies the JavaScript that starts the islands in `frosh build --release`, which goes on without it if none is installed, bundles `js_islands/` modules, and powers server-side `JsBridge` calls when interoperating with npm/JSR packages.

## Creating a Project (`frosh init`)

Install the CLI and scaffold a ready-to-develop project:

```bash
cargo install --git https://github.com/necessary-nu/frosh frosh-cli

frosh init my-app
cd my-app
frosh dev
```

`frosh init` flags:

- `frosh init [dir]` — Target directory (defaults to `.`)
- `--name <pkg>` — Override the Cargo package name (defaults to sanitized directory name)
- `--force` — Replace files that are already there (see below)
- `--frosh-path <path>` — Point `frosh` and `frosh-build` dependencies at a local Frosh checkout

You can run `frosh init .` in a directory that already has files, such as a freshly cloned repository with a `README.md` and `LICENSE`. An existing `.gitignore` keeps its contents and gains only the lines it lacks. If anything else is already at a path the scaffold needs, `frosh init` lists it all and changes nothing.

`--force` replaces exactly those files and prints each one it replaced. It never replaces a directory, and it replaces a symlink itself rather than the file it points to.

The new app depends on one fixed version of Frosh, so nothing pushed later reaches your build until you change it:

| How the `frosh` CLI was installed | Dependency in the new app |
| --- | --- |
| `cargo install --git <url>` | That repository, at the commit the CLI was built from |
| From a checkout without local edits, at a commit pushed to the public repository | The public repository, at that commit |
| From any other checkout | The checkout itself, by path |

Inside a Cargo workspace, `frosh init` leaves the `Cargo.toml` of the root as it is and prints what to add there: the app itself, unless `members` includes it already, the profiles that speed up the first build, and `resolver = "3"` if the workspace has no newer resolver than version 1. That one builds crates for the browser with the features that they have on the server.

You can immediately run `cargo test`, `frosh dev`, or `frosh build --release` in the generated directory. The server listens on `127.0.0.1:8000`; set `HOST` and `PORT` to change that, for example `HOST=0.0.0.0` in a container.

## Project Structure

A Frosh project is one Rust crate that is compiled twice: to WASM for the browser, and to a native server. `frosh init` creates the files marked `*`:

```text
my-app/
├── Cargo.toml           *
├── build.rs             * finds islands and compiles SCSS
├── assets/
│   └── styles.scss      * compiled to /styles.css
├── static/              served from /
│   └── favicon.svg      *
├── js_islands/          JS/TS, Preact and React islands
│   └── Chart.tsx
└── src/
    ├── main.rs          * starts the server
    ├── lib.rs           * declares the modules
    ├── app.rs           * middleware, static files and routes
    ├── state.rs         * AppState, which travels with every request
    ├── components/      components that only the server renders
    ├── islands/         components that also run in the browser
    │   ├── mod.rs       *
    │   └── counter.rs   *
    └── routes/
        ├── mod.rs       * generated: do not edit
        ├── _app.rs      * the HTML document around every page
        ├── _layout.rs   * the layout shared by the pages here
        ├── _middleware.rs  runs before the routes here
        ├── _error.rs    * the error page
        ├── index.rs     * /
        └── api/
            └── hello.rs * /api/hello
```

Routes may also live in `routes/` at the top level.

A new module in `src/` needs a `pub mod` line in `src/lib.rs`, and a new island one in `src/islands/mod.rs`. Route files need none: `frosh` declares them in `src/routes/mod.rs`.

## Adding Frosh to an Existing Crate

`frosh init` writes all of the following. In a crate you already have, write it yourself.

### `Cargo.toml`

The crate builds both a WASM library with the islands and a native server binary. For that, `crate-type` needs both kinds: Cargo makes the WASM file for `cdylib`, and the server uses the library as an `rlib`. `[package.metadata.frosh]` names the type that every `Context<S>` in your routes carries. Dependencies that only the server needs go under `[target.'cfg(not(target_arch = "wasm32"))'.dependencies]`, so that they stay out of the WASM:

```toml
[package]
name = "my-app"
version = "0.1.0"
edition = "2024"

[package.metadata.frosh]
state = "crate::state::AppState"

[lib]
crate-type = ["cdylib", "rlib"]

[[bin]]
name = "my-app"
path = "src/main.rs"

[dependencies]
frosh = { git = "https://github.com/necessary-nu/frosh", rev = "<commit>" }
serde = { version = "1", features = ["derive"] }
serde_json = "1"

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

[build-dependencies]
frosh-build = { git = "https://github.com/necessary-nu/frosh", rev = "<commit>" }
```

An app may have more binaries, such as `src/bin/migrate.rs`. Of several, the one with the name of the package is the server that `frosh dev` runs. Set `default-run` under `[package]` if it is another. If the server has `required-features`, they have to be in `default` under `[features]`, since Cargo leaves it out otherwise.

Replace `<commit>` with a full commit hash of [Frosh](https://github.com/necessary-nu/frosh/commits/main), the same in both places. Without `rev`, Cargo builds whatever was pushed last.

The first build generates the grammars that Markdown code blocks are highlighted with. Cargo does not optimize code that runs during a build, which here can double the time it takes. Have it optimize the two crates that do the work:

```toml
[profile.dev.package]
tree-sitter-generate = { opt-level = 2 }
smallbitvec = { opt-level = 2 }

[profile.release.package]
tree-sitter-generate = { opt-level = 2 }
smallbitvec = { opt-level = 2 }
```

In a workspace, Cargo reads profiles only from the `Cargo.toml` of the workspace root, and warns about those of a member in every build.

Dioxus comes with `frosh`: reach it through `frosh::prelude::*` or `frosh::dioxus`. Frosh builds on a fork of Dioxus, so a direct `dioxus` dependency would link a second, incompatible copy.

### `build.rs`

```rust
// build.rs
fn main() {
    frosh_build::build();
}
```

This finds the Rust and JS islands, generates the code that starts them in the browser, compiles `assets/styles.scss` to `static/styles.css` if it exists, and sets `#[cfg(browser)]` in the WASM build and `#[cfg(server)]` in the native one. [Other stylesheets](../concepts/static-files-and-assets.md#via-buildrs) take a few more lines.

### The Library

`src/lib.rs` declares the modules and lets the browser start the islands. Put `#[cfg(server)]` on a module that the browser has no use for:

```rust
// src/lib.rs
pub mod islands;
pub mod routes;

#[cfg(server)]
pub mod state;

frosh::include_islands!();
```

```rust
// src/state.rs
#[derive(Clone, Default)]
pub struct AppState {}
```

```rust
// src/islands/mod.rs
pub mod counter;

pub use counter::Counter;
```

```rust
// src/islands/counter.rs
use frosh::prelude::*;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        button { onclick: move |_| count += 1, "Count: {count}" }
    }
}
```

```rust
// src/routes/index.rs
use frosh::prelude::*;

use crate::islands::Counter;
use crate::state::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! {
        Head { title { "Hello" } }
        h1 { "Hello from Frosh" }
        Counter { initial: 3 }
    }
}
```

### The Server

`src/main.rs` puts the app together. `frosh gen`, `frosh dev` and `frosh build` write the `routes` module it uses:

```rust
// src/main.rs
use std::path::Path;

use frosh::prelude::*;
use my_app::routes::build_fs_router;
use my_app::state::AppState;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let manifest = AssetManifest::from_dir(Path::new("static")).unwrap_or_default();
    let mut app = App::<AppState>::new()
        .asset_manifest(manifest)
        .with(static_files("static"))
        .fs_routes(build_fs_router());

    // Without this, pages render but islands do not start.
    if let Ok(boot) = ClientBootConfig::from_build_manifest(Path::new("dist/frosh-assets.json")) {
        app = app.with(static_files("dist/assets")).client_boot(boot);
    }

    app.listen("127.0.0.1:8000").await
}
```

## Running

```bash
frosh dev               # build, run, and reload the browser after each edit
frosh build --release   # an optimized server in target/release/ and its assets in dist/
```

Next: [Running Locally & Testing](running-locally.md).
