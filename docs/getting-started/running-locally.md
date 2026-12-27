# Running Locally & Testing

## Development Loop (`frosh dev`)

Start the development watcher and live-reload loop:

```bash
frosh dev
# Options:
# frosh dev --project-dir ./my-app --poll-ms 200
```

`frosh dev` does only what an edit needs:

| Changed Path | Action |
| --- | --- |
| `static/**` | Reload the browser (no Rust compile) |
| `**/*.rs`, `Cargo.toml`, `Cargo.lock` | Re-sync `routes/mod.rs`, compile the server and the WASM, and restart the server. Cargo knows which of the two a file belongs to, so an edit to a route leaves the client assets alone. |
| Anything else (`js_islands/**`, `assets/**/*.scss`, ...) | As above, and rebuild the client assets: `wasm-bindgen`, JS/TS islands and SCSS |

That includes files outside the project: those of the crates your app uses by path, such as others in its workspace, and the scripts of your JS/TS islands, also when an import map or a linked package in `node_modules` leads to them. The import map itself, and a `deno.json`, `tsconfig.json` or `package.json` in a folder above, count as well, and so does one that you add later. Installed packages are not watched. Without Deno, Bun or esbuild, only scripts that are imported by a relative path are.

Files that git ignores are left out, except in the source directories (`src/`, `assets/`, `static/`, ...) and `.env*` files. Have git ignore what your app writes into the project, such as a SQLite database: `frosh dev` would otherwise take every write for an edit, and restart the app for it.

An edit that does not build is reported, and the last version that did keeps running. Edits made during a build, including the first, are picked up when it ends. Only one to a static file shows at once, while the build is still running. If your `build.rs` does more than call `frosh_build`, the first edit of a static file can have to wait after all: while the script runs, Frosh cannot tell the edit from a file that the script writes.

### Live reload

Open pages reload when the app can show the edit: at once for a static file, and after a rebuild when the restarted server answers. A tab in the background catches up when you return to it.

Under `frosh dev`, and nowhere else, the app adds a small script to its HTML pages and serves the event stream that the script follows at `/_frosh/live-reload`. A `Content-Security-Policy` needs no change for it: the script uses the page's nonce, and where the policy would block it or the stream, the app admits those two and nothing else. Only HTML pages can reload themselves, so a plain-text error page needs a manual refresh.

## Manual Builds (`frosh build`)

Always build Frosh apps with `frosh build` (or `frosh dev`) rather than plain `cargo build` / `cargo run`. Plain `cargo build` skips WASM island compilation, `wasm-bindgen`, JS island bundling, and `dist/frosh-assets.json`, so `frosh_build::build()` rejects direct `cargo build` / `cargo run` early while continuing to allow `cargo check`, `cargo test`, `cargo clippy`, and `rust-analyzer`.

Cargo remembers a build script's answer, so a `cargo build` that follows a `cargo check` still gets through. The server it makes warns when it starts if `dist/frosh-assets.json` is missing, or if code that islands use has changed since that build: the files in `islands/`, `js_islands/` and a route's `_islands/`, the modules that these refer to, in your crate and in others that it uses by path, and the scripts they import. It stays silent about an edit it cannot connect to an island.

To build without the watcher:

```bash
# Fast dev build (unoptimized WASM + debug server binary)
frosh build

# Optimized production build (size-optimized wasm-release + wasm-opt -Oz + release server)
frosh build --release
```

After `frosh build`, hashed client assets are written to `dist/assets/` and indexed in `dist/frosh-assets.json`. Run the resulting server binary directly:

```bash
./target/debug/my-app       # after `frosh build`
./target/release/my-app     # after `frosh build --release`
```

## Integration Testing (`App::test_client()`)

A Poem test client can send requests to an app without a TCP port, and check routes, middleware, redirects, pages and APIs. It needs Frosh's `test-client` feature. `frosh init` enables it in the dev-dependencies, so that release builds leave it out:

```toml
[dev-dependencies]
frosh = { git = "https://github.com/necessary-nu/frosh", rev = "<commit>", features = ["test-client"] }
```

Then test the app that `src/app.rs` builds:

```rust
// tests/pages.rs
use frosh::poem::http::StatusCode;
use my_app::app::build_app;

#[tokio::test]
async fn home_page_has_a_counter() {
    let client = build_app().test_client();

    let response = client.get("/").send().await;
    response.assert_status(StatusCode::OK);

    let html = response.0.into_body().into_string().await.unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("data-frosh-island=\"Counter\""));
}

#[tokio::test]
async fn unknown_urls_are_not_found() {
    let client = build_app().test_client();
    let response = client.get("/nothing-here").send().await;
    response.assert_status(StatusCode::NOT_FOUND);
}
```

Run the tests with `cargo test`.

## Headless Testing (`#[frosh::test]` and `TestApp`)

When a test needs to click buttons inside `#[island]` components, verify
cross-island `IslandSignal` updates, test `<SlotView>` or `<Head>` changes,
follow `f-client-nav` / `<Partial>` swaps, step through `render_stream`
suspense chunks, upload files, or drive WebSocket / SSE endpoints without
compiling WASM or launching Chrome, use Frosh's `test-support` feature
(`frosh init` enables it under `[dev-dependencies]` and adds a starter
`#[frosh::test]`; it implies `test-client` and stays out of production builds):

```toml
[dev-dependencies]
frosh = { git = "https://github.com/necessary-nu/frosh", rev = "<commit>", features = ["test-support"] }
```

`frosh::include_islands!()` then exposes `build_test_island_registry()` on the
server target, registering every discovered `#[island]` automatically:

```rust
// tests/headless.rs
use std::time::Duration;
use frosh::test::TestAppContext;
use my_app::app::build_app;
use my_app::build_test_island_registry;

#[frosh::test(iterations = 3)]
async fn counter_and_partial_navigation(cx: &mut TestAppContext) -> Result<(), String> {
    let app = cx.mount_app_with_islands(build_app(), build_test_island_registry())?;
    let mut page = app.open("/")?;

    page.click("button.increment")?;
    assert_eq!(page.find(".count")?.text(), "1");

    page.advance_clock(Duration::from_secs(60));
    page.click("a[href=\"/about\"]")?;
    assert_eq!(page.path(), "/about");
    Ok(())
}
```

### Deterministic seeds, virtual time, and debugging

`#[frosh::test]` expands to a normal Rust `#[test]` backed by a deterministic
scheduler and virtual clock, modeled on GPUI's test harness:

- Supported parameters: `&TestAppContext`, `&mut TestAppContext`, `StdRng`, and `TestExecutor`.
- Supported attribute arguments: `seed = N`, `seeds(N, M)`, `iterations = N`, `retries = N`, and `on_failure = "path::to::fn"`.
- Additional page/app helpers: `open_streaming` / `next_stream_chunk` / `finish_stream`, `set_file` / `set_files`, `window_event` / `document_event`, `connect_ws` / `connect_ws_with`, and `connect_sse` / `connect_sse_with`.
- Environment variables:
  - `SEED=<u64>` — reproduce a specific failing seed printed by a sweep.
  - `ITERATIONS=<usize>` — override `iterations` at runtime to sweep many interleavings.
  - `PENDING_TRACES=1` — include spawn backtraces if unfinished tasks remain at teardown (`Parking forbidden`).

Next: [Routing](../concepts/routing.md).
