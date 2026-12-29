# Routing

Frosh supports both **file-system routing** (`routes/` or `src/routes/`) and **programmatic routing** via `App<S>`, and you can combine both in the same application.

## File-System Routing Conventions

Place route files inside `src/routes/` (or top-level `routes/`):

| File Path | URL Pattern | Description |
| --- | --- | --- |
| `routes/index.rs` | `/` | Root index route |
| `routes/about.rs` | `/about` | Static route |
| `routes/blog/[slug].rs` | `/blog/:slug` | Single dynamic segment |
| `routes/[[lang]]/about.rs` | `/:lang?/about` | Optional dynamic segment |
| `routes/docs/[...path].rs` | `/docs/*path` | Catch-all rest segment |
| `routes/docs/[...path]/edit.rs` | `/docs/*path/edit` | Catch-all with a suffix: `/docs/a/b/edit` binds `a/b` |
| `routes/(marketing)/pricing.rs` | `/pricing` | Route group (directory omitted from URL) |
| `routes/_app.rs` | *(special)* | Outer HTML document wrapper |
| `routes/_layout.rs` | *(special)* | Nested layout wrapper for this directory and children |
| `routes/_middleware.rs` | *(special)* | Directory-scoped middleware |
| `routes/_error.rs` | *(special)* | Directory-scoped error boundary |
| `routes/blog/_islands/` | *(special)* | [Islands](islands.md#islands-beside-their-routes-_islands) that only the routes here use |

### Generated `routes/mod.rs` (`frosh gen`)

Running `frosh gen` (also run automatically by `frosh dev` and `frosh build`) scans your routes directory and generates a portable `routes/mod.rs` with relative `#[path = "..."]` module declarations, typed parameter structs, `ROUTE_MANIFEST`, and `build_fs_router() -> FsRouter<S>`:

```bash
frosh gen
```

The state type `S` comes from `Cargo.toml`, and is `()` when it is not set there:

```toml
[package.metadata.frosh]
state = "crate::state::AppState"
```

Because `routes/mod.rs` lives in-tree with strictly relative `#[path = "..."]` paths (never absolute paths in `OUT_DIR`), `rust-analyzer` resolves every route file and typed param struct cleanly.

The module has the layout that `cargo fmt` gives it, by the edition and the `rustfmt.toml` of your project, so the two never undo each other's work. Without rustfmt, as in an image with a minimal toolchain, the layout differs, and `frosh gen` leaves a file alone that has the same code.

Mount the generated router on `App`:

```rust,fragment
let app = App::<AppState>::new().fs_routes(build_fs_router());
```

## Route Exports

A route module can export any combination of:

- **HTTP method handlers:** `pub async fn get(ctx: Context<S>) -> ...`, `head`, `post`, `put`, `patch`, `delete`
- **Page renderer:** `pub async fn page(ctx: Context<S>) -> Element`
- **Route config:** `pub fn config() -> RouteConfig`
- **Sitemap paths:** `pub async fn sitemap(ctx: Context<S>) -> Vec<String>`, for a route with parameters. See [Sitemap](search-engines.md#sitemap).

Each name may also be re-exported (`pub use crate::posts::create as post;`). `frosh gen`, `frosh dev` and `frosh build` fail, naming the file, rather than leave part of a route out:

- a route file exports no page and no handler. Helper modules belong in files or directories whose names start with `_`, which are not routes;
- a route file exports another `pub async fn`, such as `options` or a misspelled `pots`. Make a helper private or `pub(crate)`;
- two files answer the same URLs, such as `blog.rs` and `blog/index.rs`, or `[id].rs` and `[slug].rs`;
- a directory below the routes root has a `mod.rs`.

A handler that comes from a macro or a glob (`pub use crate::posts::*`) cannot be seen by `frosh gen` and stops the generated module from compiling, with an error that the name is ambiguous. Export it by name.

### Page-only route

```rust
// src/routes/about.rs
use frosh::prelude::*;

use crate::state::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! {
        Head { title { "About" } }
        h1 { "About Us" }
    }
}
```

### Handler + Page route

Use a `get` handler to load data, validate parameters, and redirect or refuse. Leave what the page needs in `ctx.state_mut()`, and let `ctx.page().await` render `page()`:

```rust
// src/routes/items/[id].rs
use frosh::prelude::*;

use crate::state::{AppState, Item};

async fn load_item(id: &str) -> Option<Item> {
    // Ask your database here.
    let title = format!("Item {id}");
    (id != "0").then_some(Item { title })
}

pub async fn get(mut ctx: Context<AppState>) -> RouteResult {
    let id = ctx.param("id").unwrap_or_default().to_owned();
    let Some(item) = load_item(&id).await else {
        return Err(HttpError::not_found(format!("Item not found: {id}")).into());
    };
    ctx.state_mut().item = Some(item);
    ctx.page().await
}

pub async fn page(ctx: Context<AppState>) -> Element {
    let Some(item) = &ctx.state().item else {
        return rsx! {};
    };
    rsx! {
        Head { title { "{item.title}" } }
        h1 { "{item.title}" }
    }
}
```

`AppState` holds what handlers, middleware, layouts and pages of one request pass on to each other:

```rust
// src/state.rs
#[derive(Clone, Default)]
pub struct AppState {
    pub item: Option<Item>,
}

#[derive(Clone)]
pub struct Item {
    pub title: String,
}
```

### API routes (JSON / raw responses)

Return any type implementing `IntoRouteResult` (`String`, `&'static str`, `poem::Response`, `Result<T, poem::Error>`):

```rust
// src/routes/api/search.rs
use frosh::poem::Response;
use frosh::prelude::*;

use crate::state::AppState;

pub async fn get(ctx: Context<AppState>) -> Response {
    let q = ctx.query_param("q").unwrap_or_default();
    let body = serde_json::json!({ "query": q }).to_string();
    Response::builder()
        .content_type("application/json; charset=utf-8")
        .body(body)
}
```

## Dynamic Parameters & Percent-Decoding

Access route parameters dynamically with `ctx.param("slug")` or with the auto-generated typed struct via `ctx.typed_params()?`:

```rust
// src/routes/blog/[slug].rs
use frosh::prelude::*;

use crate::routes::RoutesBlogSlugParams;
use crate::state::AppState;

pub async fn get(ctx: Context<AppState>) -> frosh::poem::Result<frosh::poem::Response> {
    let params: RoutesBlogSlugParams = ctx.typed_params()?;
    Ok(ctx.render(rsx! {
        h1 { "Post: {params.slug}" }
    }))
}
```

The struct is named after the file's path, and its fields after the parameters: `[type].rs` gives a field `r#type`. Beside `docs/[slug].rs`, which has `RoutesDocsSlugParams`, `docs/[...slug].rs` gets `RoutesDocsSlugAllParams` and `docs/[[slug]].rs` would get `RoutesDocsSlugOptParams`; any other two names that would be equal are told apart by a number. `routes/mod.rs` lists them.

Parameters are percent-decoded: `/en/post/datamaskiner-snakker-s%C3%B8rsamisk/` gives `datamaskiner-snakker-sørsamisk`. A file route named `søk.rs` answers `/s%C3%B8k`.

Before any middleware runs, a path is rewritten to one spelling, so what middleware compares is what the router matches: `/%61dmin` becomes `/admin`, `%c3%b8` becomes `%C3%B8`, and a character that needs no escape loses it. `ctx.req().original_uri()` keeps the path as it was sent.

- `%2F` is never a separator. `/files/a%2Fb` has two segments, and both `routes/files/[name].rs` and `.get("/files/:name", ...)` get `a/b` from it. A parameter that can hold several segments (a catch-all, or a regular expression in a registered pattern) keeps it as `%2F`, so that every `/` in the parameter is one in the URL.
- Other escaped delimiters stay escaped too: `/%40me` does not match a route named `@me`.
- A path with an empty, `.` or `..` segment (`//admin`, `/a/../b`) matches no route.
- A file route ignores one trailing slash. For a registered route it is part of the pattern: `/about` and `/about/` are two routes. With [`trailing_slashes`](../advanced/security.md#trailing-slash-canonicalization-trailing_slashes), either pattern answers the form that the middleware enforces.

> **Check a parameter before you use it as a file path or in a permission check.** Even a one-segment parameter can hold `/` and `..`: `/files/..%2Fsecret` gives `:name` the value `../secret`. Middleware that refuses `/files/private/` does not take `/files/private%2Fkey` for such a path.

## Route Configuration (`RouteConfig`)

Export `pub fn config() -> RouteConfig` from a route file to render its pages without the app wrapper or the layouts it inherits, including those of `App<S>`, or to leave the route out of the [sitemap](search-engines.md#sitemap):

```rust
// src/routes/print.rs
use frosh::prelude::*;

use crate::state::AppState;

pub fn config() -> RouteConfig {
    RouteConfig {
        skip_inherited_layouts: true,
        ..RouteConfig::default()
    }
}

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! { h1 { "Without the site's header" } }
}
```

The error pages of such a route keep their wrappers. The route's URL is its place under `routes/`.

## Precedence & Method Dispatch

- Static segments take precedence over dynamic `[param]`, optional `[[param]]`, and catch-all `[...rest]` segments.
- If a path matches a route that does not handle the requested HTTP method, Frosh automatically responds with `405 Method Not Allowed` and an `Allow` header listing the supported methods (`HEAD` is automatically supported on `GET` routes).
- An app can take several routers (`.fs_routes(a).fs_routes(b)`). Their routes are ranked together, so a catch-all in one does not hide a static route in another.

## Programmatic Routing, `base_path`, and Sub-Apps

You can also register routes, mount isolated sub-apps, or set a base URL prefix directly on `App<S>`:

```rust,fragment
#[derive(Clone, Default)]
struct AdminState {}

let admin = App::<AdminState>::new()
    .get("/status", |ctx| async move { ctx.render_html("admin-ok") });

let app = App::<AppState>::new()
    .base_path("/app")
    .get("/health", |_ctx| async { "ok" })
    .page("/hello", |_ctx| async { rsx! { h1 { "Hello" } } })
    .post("/submit", |_ctx| async { "submitted" })
    .mount_app("/admin", admin)
    .fs_routes(build_fs_router());
```

Registered patterns take `:name` for a segment, `*name` for the rest of the path, and `:name<\d+>` or `<\d+>` for what a regular expression matches. A parameter may start inside a segment: `/v:major/docs`. Read them with `ctx.param("name")`; Poem's own `Path` extractor does not see them. If several patterns match, text comes before a regular expression, that before `:name`, and `*name` last. A malformed pattern panics while the app is being built.

### Base path

`.base_path("/app")` serves the whole app below `/app`, for a site that shares its host with others. The reverse proxy in front must pass the path on as it is.

- A path outside `/app` gets a plain `404`. None of the app's middleware runs for it, nor its `.not_found(...)` handler, and no static file answers.
- Middleware sees the path as the browser sent it: compare `ctx.url().path()` with `/app/admin`. Handlers see it without the base path.
- `static_files` looks up what follows the base path: `static/logo.svg` is at `/app/logo.svg`.
- `ctx.asset("/logo.svg")` and everything else Frosh writes into a page for the browser to load start with `/app`. A URL you write yourself has to include it, as in `a { href: "/app/about" }`. See [Static Files, Assets & SCSS](static-files-and-assets.md#below-a-base-path).

A mounted app can have a base path of its own. It counts as part of the mount prefix: an app with `.base_path("/v1")` that is mounted at `/api` answers for `/api/v1` and leaves the rest of `/api` to the outer app.

### Which route answers

The path alone decides who answers a request. The first that applies wins:

1. A route registered on the app with `.get(...)`, `.post(...)` and so on.
2. A mounted app, for every path under its prefix.
3. A file route.

A handler that returns a 404 answers with a 404, and a route without the requested method answers with a 405. Neither sends the request on to another route.

Every path under a mount prefix goes through the mounted app's middleware. Inside it, these are tried in order:

1. The mounted app's own routes.
2. A file route of the outer app that spells the prefix out. With an app mounted at `/admin`, that is `routes/admin/help.rs`, but not `routes/[section]/help.rs` or `routes/[...rest].rs`.
3. The mounted app's `.not_found(...)` handler or its own `_error.rs`, if it has one.
4. Any other file route of the outer app that matches, then the outer app's [error pages](error-pages.md).

With an app mounted at `/`, that covers every file route: the mounted app's middleware runs for all of them, and its routes come first.

> **A route registered on the outer app does not pass the mounted app's middleware.** `.get("/admin/report", ...)` on an app that mounts another at `/admin` answers before the mounted app is asked, so an `ip_filter` or a login check in the mounted app does not protect it. Put its access checks on the outer app. This holds only for a pattern that spells the prefix out: `.get("/:section/report", ...)` never answers under `/admin`.
