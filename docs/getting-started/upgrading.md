# Upgrading

What an app written against commit `1b0c921` (22 December 2026) or earlier may have to change. The entries that most apps meet come first in each section.

To upgrade, set the new commit as `rev` for `frosh` and `frosh-build` in `Cargo.toml`, install the CLI from the same commit, and run your tests and a build:

```bash
cargo install --git https://github.com/necessary-nu/frosh --rev <commit> frosh-cli
cargo test
frosh build
```

## The Build Fails or Warns

- **`no method named test_client`.** It now needs a feature, so that release builds leave it out. Add `frosh = { ..., features = ["test-client"] }` to your [dev-dependencies](running-locally.md#integration-testing-apptest_client).
- **A route file is refused.** Files that were left out of the router without a word now stop the build with an error that names them: a route file without a page or handler, one with a `pub async fn` that is no handler, a `_middleware.rs`, `_app.rs`, `_layout.rs` or `_error.rs` without its function, and two files for the same URL. Make helpers private or `pub(crate)`, and put modules that are not routes into files whose names start with `_`. See [Route Exports](../concepts/routing.md#route-exports).
- **`missing field skip_sitemap`.** `RouteConfig` has a new field. End the struct with `..RouteConfig::default()`.
- **A `sitemap` function in a route file does not compile.** It is now [an export](../concepts/search-engines.md#pages-with-parameters) that the router reads. Rename a helper of that name, or make it private.
- **`unknown dev flag`, `unknown gen flag`.** `frosh dev --reload-port` is gone, because the app itself now serves live reload. `frosh gen --state` is gone too: set `state` under `[package.metadata.frosh]`.
- **`cargo build` is refused** on a machine where it used to pass. The check now also works when a tool such as `kache` or `sccache` wraps the compiler. Use `frosh build`, or set `FROSH_CLI=1` where you do want plain Cargo.
- **An island is refused.** Two islands cannot have the same component name, and a `wrapper` has to be the lowercase name of an element that can hold markup.
- **A link in `static/` is refused.** Replace a symbolic link that leads out of `static/` with a copy of the file.
- **`--out-dir` is refused.** `frosh build` replaces `assets/` in the output directory, so it does not take one that overlaps the project's own files, or whose `assets/` it did not write. The directories `dist/pkg` and `dist/js` are gone: a server needs `dist/assets/` and `dist/frosh-assets.json`.
- **`wasm-bindgen` warns about `strip = true`** in a release build. Remove that line from `[profile.wasm-release]`. In a workspace, the profile belongs in the `Cargo.toml` of the workspace root.
- **The app warns that another version of the CLI built the client,** and its islands do not start. Install the CLI from the commit that you set as `rev`. The WASM module and its script used to have the name of the app, and are now `/_frosh/client_bg.wasm` and `/_frosh/client.js`, with a hash in the name of the file. Change that wherever you name them yourself, as in the rules of a proxy.
- **A `serde_json::Value` is refused as a signal's value.** The functions that work on signals by their id, such as `subscribe_hub_signal` and `write_hub_signal_from_external`, now take a `frosh::json::Json`. Make one with `Json::of(&value)`, and read it with `json.read::<T>()`. `parse_frosh_state` is gone.
- **A name is missing.** `OtelConfig::otlp_endpoint` never sent anything: export spans from a [span sink](../advanced/websockets-and-observability.md#programmatic-configuration--span-sink). Show a slot with `SlotView` instead of `Slot::html()`. In tests of signals, `with_live_signals(...)` replaces `clear_signal_hub()`. `frosh_build::write_routes_module` takes only the project directory.

## The App Does Not Start

- **`cors: ...`** The configuration could not have worked: credentials without a list of sites, an origin with a path or upper case letters, or an invalid header name. The message says which.
- **`csp: ...`** The policy holds a character that no header can carry, such as a curly quote. Until now the app ran without any policy.

## The App Behaves Differently

### Security

- **CORS admits only the sites you list.** `CorsConfig::default()` used to let every site in, and now lets none in. Name each with `allow_origin("https://...")`, or use `allow_origin("*")` for data that anyone may read. Your own pages need no entry any more.
- **Exports that did nothing now work.** `pub fn middlewares()` in a `_middleware.rs`, and `config()`, `head` and `patch` in a route file, were ignored. Check that you still want what they do.
- **An `ip_filter` refuses a client whose address is unknown**, even if it only has `deny` rules. Tests have no address: use `.trust_proxy(true)` and send `X-Forwarded-For`. Behind a proxy, the address is unknown if `Forwarded` and `X-Forwarded-For` disagree, so let the proxy remove the one it does not write. Better still, name your proxies with [`trust_proxies`](../advanced/security.md#ip-cidr-filtering-ip_filter--proxy-trust).
- **`csrf` checks every method** except `GET`, `HEAD`, `OPTIONS` and `TRACE`, and accepts only tokens it has issued. A test cannot make one up: send the page's token and the cookie from `Set-Cookie`.
- **Strings hold no markup of Frosh's.** In `app_wrapper`, `layout` and `ctx.render_html`, a `<!--frosh-partial:...-->` comment or a `data-frosh-*` attribute that you write yourself no longer counts, because it may come from a user. Use the `Partial` and `Head` components in `rsx_app_wrapper`, `rsx_layout` and `ctx.render`.
- **Several `csp` policies all apply.** The one of a mounted app used to be replaced by the outer app's.

### Requests and Middleware

- **`ctx.next().await` returns error pages as `Ok`.** Pages from `.on_error(...)`, `.not_found(...)` and `_error.rs` now pass through your middleware and get its headers. A middleware that looked for `Err` has to look at the status.
- **URLs without a route show your `_error.rs`.** You can remove a `.not_found(...)` handler that only did this.
- **`base_path` covers static files.** With `.base_path("/app")`, `static/logo.svg` is at `/app/logo.svg` and no longer at `/logo.svg`, and `ctx.asset(...)` adds the prefix. Remove it where you added it yourself.
- **A static file has one URL.** `/logo%402x.png` and `/fonts//a.woff2` no longer find `logo@2x.png` and `fonts/a.woff2`.
- **Route parameters are only in `ctx.param(...)`.** Poem's `Path` extractor does not see them. In a catch-all parameter, `%2F` stays escaped.
- **Sockets have limits:** 1 MiB for a message from the client, and 4 MiB waiting for a slow one. Raise them with [`with_ws_limits`](../advanced/websockets-and-observability.md#limits-ctxwith_ws_limits).
- **Frontmatter has limits too:** 64 KiB, and 32 levels of nesting.
- **`SpanRecord::route` is the pattern of the route**, such as `/blog/:slug`, and not the path of the request.

### Pages, Islands and Client Navigation

- **A response that cannot be swapped loads as a page.** Client navigation used to leave the old page on screen when no `<Partial>` matched. This also happens with a partial response that your handler wrote by hand: use [`ctx.render`](../concepts/partials.md#detecting-partial-requests-on-the-server).
- **Forms are sent as the browser sends them,** urlencoded and not as multipart. A form with a file input needs `enctype="multipart/form-data"`.
- **An island with a key keeps its state and takes the new page's props.** It used to keep the old props, or to start over if it stood directly in the `<Partial>`. If new props should make a new island, [put them into the key](../concepts/partials.md#new-props-for-a-preserved-island). Islands in a slot that such an island shows need keys of their own to keep their state.
- **The `<head>` follows the page.** What an earlier page put there goes away, and a script in the new page's `<Head>` [runs](../concepts/partials.md#scripts-in-head). Use `data-frosh-key` where you used `key` to replace an element.
- **`<Head>` drops what a head cannot hold.** A `<div>`, an `<img>` or a `<form>` in a `<Head>` used to show up in the body, together with all head tags after it. The server now leaves it out and logs an error. Move it into the page. See [What a Head Can Hold](../concepts/head.md#what-a-head-can-hold).
- **A misplaced element in the `<head>` of your `_app.rs` moves.** On a page with a `<Head>`, a `<div>` there now comes behind the other head tags, which used to land in the body with it. Client navigation could then keep the styles of a page that was left. The server logs an error that names the element: move it into the `<body>`.
- **`stop_propagation()` works across islands.** It used to stop an event only inside the island that handled it. Now the islands around the slot do not get the event either. For an event from an island in a slot, the outer island no longer sees the slot as the `target` of the browser's event, but the element that the event came from.
- **`serde_json` is no longer part of every client,** which makes the WASM about 34 KB smaller. An island that uses it still gets it. Props with a `RawValue` of `serde_json` in them do not decode in the browser any more: use `serde_json::Value`.
- **An `ErrorBoundary` in an island keeps the first error,** and not the last, until `clear_errors()` is called. If its fallback fails, the next boundary around it takes that error.
- **An island that panics starts again** with its first state, where it used to stop working. Its effects run again then. See [When an Island Panics Later](../concepts/islands.md#when-an-island-panics-later).
- **A page whose component suspends answers `500`** instead of showing its fallback for good. Await the data in the handler, or [stream it](../concepts/forms-and-data-fetching.md#streaming-ssr-ctxrender_stream).
- **A page with a component that fails is an error.** A component or island that panics or returns an error on the server used to leave a gap in a page with status 200, and so did a function called in `rsx!`, as `{helper()}`, that returns an error. The request now answers `500`, or with the status of the component's `HttpError`, and [your error handlers](../concepts/error-pages.md#panics-and-failing-components) run. Usual causes are an island that calls the browser while it renders, which has to check `IS_BROWSER` first, and a Rust island with a `JsIsland` in it, which needs a [slot](../concepts/js-islands.md#js-islands-inside-rust-islands) for that. Where the page can do without the component, put it into an `ErrorBoundary`: its fallback is now in the server's HTML, where it used to be missing.
- **Only a link with the full path is marked as current** below a base path or a mount prefix: `/app/blog`, not `/blog`.

## Worth Taking Over

An app made by an earlier `frosh init` lacks five things that a new one has:

- **`frosh build --embed` had no effect.** The binary still looked for `dist/` and `static/`. Copy `with_client_assets` and `mod embedded` from [`src/app.rs`](../advanced/cli-and-deployment.md#single-binary-deployment---embed).
- **An app built with `frosh build --out-dir` looks for its client in `dist/`** all the same. The new `with_client_assets` in that file also reads [`DIST_DIR`](../advanced/cli-and-deployment.md#another-directory-than-dist---out-dir).
- **The server accepts connections from other machines.** A new `src/main.rs` listens on `127.0.0.1` unless `HOST` names another address.
- **`frosh build` fails once `AppState` holds something for the server only,** such as a `JsBridge` or a database pool. Put `#[cfg(server)]` before `pub mod state;` in `src/lib.rs`.
- **The first build is slow,** and so is the first one after `cargo clean` or in CI. Copy the `[profile.dev.package]` and `[profile.release.package]` tables from [`Cargo.toml`](index.md#cargotoml). In a workspace they belong in the `Cargo.toml` of the root. Remove the profiles from the app's own, about which Cargo warns in every build.
