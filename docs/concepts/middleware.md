# Middleware & State

Frosh middleware follows Fresh 2's **onion model**: each middleware wraps the rest of the request pipeline by calling `ctx.next().await`, and can inspect or mutate typed per-request state (`Context<S>`), short-circuit with a response or redirect, or modify the downstream response headers.

## Typed Request State (`Context<S>`)

Define a state struct for your application. It has to be `Clone`:

```rust
// src/state.rs
#[derive(Clone, Default)]
pub struct AppState {
    pub lang: String,
    pub user_id: Option<String>,
}
```

Every request starts with a clone of the state the app was built with. For `App::<AppState>::new()` that is `AppState::default()`. To share something you set up first, such as a database pool, pass it to `App::with_state(...)`, which needs no `Default`.

Inside any middleware, handler, layout, or page:

- `ctx.state()` returns `&S`
- `ctx.state_mut()` returns `&mut S`
- `ctx.req()` / `ctx.req_mut()` accesses the underlying Poem `Request`
- `ctx.url()` returns the request `Uri`, its path in [one spelling](routing.md#dynamic-parameters--percent-decoding)
- `ctx.query_param("q")` decodes a query parameter
- `ctx.param("id")` reads a matched path parameter
- `ctx.info()` exposes remote/client connection info (as reported by the proxies you [trust](../advanced/security.md#ip-cidr-filtering-ip_filter--proxy-trust))

## File-Based Middleware (`_middleware.rs`)

Place `_middleware.rs` in any directory under `routes/` to apply it to all routes in that directory and its subdirectories. This one fills in the state for every route, and adds a header to every response:

```rust
// src/routes/_middleware.rs
use frosh::poem::http::HeaderValue;
use frosh::prelude::*;

use crate::state::AppState;

pub fn middleware() -> SharedMiddleware<AppState> {
    middleware_fn(|mut ctx: Context<AppState>| async move {
        let lang = ctx.param("lang").unwrap_or("en").to_owned();
        ctx.state_mut().lang = lang;

        let mut res = ctx.next().await?;
        res.headers_mut()
            .insert("x-powered-by", HeaderValue::from_static("frosh"));
        Ok(res)
    })
}
```

Export either a single middleware (`pub fn middleware() -> SharedMiddleware<S>`) or a list (`pub fn middlewares() -> Vec<SharedMiddleware<S>>`), not both.

### Short-circuiting (redirects or auth checks)

Return a response or an error without calling `ctx.next().await`, and nothing further in runs. This check lives in a module of its own, declared in `src/lib.rs` with `#[cfg(server)] pub mod auth;`, so that several directories can share it:

```rust
// src/auth.rs
use frosh::prelude::*;

use crate::state::AppState;

pub fn require_login() -> SharedMiddleware<AppState> {
    middleware_fn(|ctx: Context<AppState>| async move {
        if ctx.state().user_id.is_none() {
            return Err(HttpError::unauthorized("Sign in first").into());
        }
        ctx.next().await
    })
}
```

A directory uses it by re-exporting it under the name that Frosh looks for:

```rust
// src/routes/account/_middleware.rs
pub use crate::auth::require_login as middleware;
```

`frosh gen`, `frosh dev` and `frosh build` fail when a `_middleware.rs` exports neither name, or when another route file exports one of them, so a check cannot be left out unnoticed. A glob (`pub use crate::auth::*`) or a macro hides its names from `frosh gen`: name what you export.

### Execution order

Nested `_middleware.rs` files run outer-to-inner on the way in, and inner-to-outer on the way out:

1. App-level middleware (`.with(...)` / `.use_middleware(...)` in registration order)
2. `routes/_middleware.rs`
3. `routes/account/_middleware.rs`
4. Matched route handler / page

## Programmatic Middleware

Attach closure middleware with `.use_middleware(...)` or reusable `Middleware<S>` structs (such as `static_files`, `cors`, `csp`, `csrf`, `ip_filter`, `trailing_slashes`, `opentelemetry`) with `.with(...)`:

```rust,fragment
let app = App::<AppState>::new()
    .with(opentelemetry())
    .with(cors(CorsConfig::default().allow_origin("https://app.example.com")))
    .with(static_files("static"))
    .use_middleware(|ctx| async move {
        let start = std::time::Instant::now();
        let res = ctx.next().await?;
        tracing::info!("handled in {:?}", start.elapsed());
        Ok(res)
    })
    .fs_routes(build_fs_router());
```

### Middleware of a mounted app

The middleware of an app mounted with `.mount_app("/admin", admin)` runs, after the outer app's own, for every path under `/admin`. That includes the outer app's file routes, such as `routes/admin/report.rs`.

The one exception is a route registered on the outer app itself, such as `.get("/admin/report", ...)`. It answers before the mounted app is asked and skips the mounted app's middleware, so its access checks belong on the outer app. See [Which route answers](routing.md#which-route-answers).
